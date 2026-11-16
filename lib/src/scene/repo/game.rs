use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

#[cfg(feature = "test")]
use std::time::Instant;

use cgmath::{Angle, Deg, InnerSpace, Matrix4, One, Quaternion, Rotation3, Vector3};

use crate::asset::AssetManagerRc;
use crate::audio::{AudioEngineRc, AudioFile, AudioFileHandle, AudioTimestamp};
use crate::net::NetManager;
use crate::output::OutputDeviceRc;
use crate::render::{RenderGraph, RenderGraphBuilder, RenderNodeInOut};
use crate::render::model::*;
use crate::scene::{MenuParam, Scene, SceneFactory, SceneInput, SceneSubr, ScenePose, create_floor, create_saber, create_stats_window};
use crate::songinfo::{NoteCutDir, NoteType, ObstacleDepth, SongInfo};
use crate::ui::{GameStatsWindow, UILoop, UIManagerRc};
use crate::ui::slintimpl;
use crate::util::StatsRc;

const GRID_SIZE: f32 = 0.6; // [m]
const OBJ_SIZE: f32 = 0.5; // [m]
const CUBE_BOMB_FLOOR: f32 = 0.6; // [m]
const OBSTACLE_FLOOR: f32 = 0.1; // [m]

const OFFSET_Y: f32 = 1.0; // When ts == obj.ts, then distance between the player and the front side of the object [m]

const OUTLINE_WIDTH: f32 = 0.05;

// TODO: These are depending on songinfo + environmental geometry:
const ZONE_IN1_DIST: f32 = 100.0; // [m]
const ZONE_IN1_V: f32 = 200.0; // [m/s]
const ZONE_IN2_DIST: f32 = 10.0; // [m]
const ZONE_IN3_DIST: f32 = 10.0; // [m]
const ZONE_OUT_DIST: f32 = 15.0; // [m]

const OBSTACLE_SPEED_TWEAK: f32 = 5.0;
const OBSTACLE_SCALE_MIN: f32 = 0.025;

const BOMB_COLOR: Color = Color([0.1, 0.1, 0.1]);
const BOMB_PHONG_PARAM: PhongParam = PhongParam::new(0.1, 0.2, 0.3, 64.0);

const G: f32 = 9.8; // [m/s2]

pub struct GameParam {
    asset_mgr: AssetManagerRc,
    song_info: SongInfo,
    beatmap_info_index: usize, // TODO: usize or smaller?
    #[cfg(feature = "test")]
    test: bool,
}

impl GameParam {
    pub fn new(asset_mgr: AssetManagerRc, song_info: SongInfo, beatmap_info_index: usize, #[cfg(feature = "test")] test: bool) -> Self {
        Self {
            asset_mgr,
            song_info,
            beatmap_info_index,
            #[cfg(feature = "test")]
            test,
        }
    }
}

impl SceneFactory for GameParam {
    type Scene = Game;
    type Error = String;

    fn load(self, asset_mgr: AssetManagerRc, output_device: OutputDeviceRc, stats: StatsRc, audio_engine: AudioEngineRc, scene_subr: SceneSubr, ui_manager: UIManagerRc, _net_manager: &NetManager) -> Result<Self::Scene, Self::Error> {
        Game::new(self, asset_mgr, output_device, stats, audio_engine, scene_subr, ui_manager)
    }
}

pub struct Game {
    scene_subr: SceneSubr,
    ui_loop: UILoop,
    cube_infos: Box<[Rc<CubeInfo>]>,
    obstacle_infos: Box<[Rc<ObstacleInfo>]>,
    bomb_infos: Box<[Rc<BombInfo>]>,
    game_stats_window_weak: slintimpl::Weak<GameStatsWindow>,
    saber_l: Rc<Saber>,
    saber_r: Rc<Saber>,
    rg: RenderGraph,
    audio_info_opt: Option<AudioInfo>,
    inner: RefCell<Inner>,
}

struct ZoneInfo {
    in1_dist: f32,
    in1_v: f32,
    in2_dist: f32,
    in2_v: f32,
    in3_dist: f32,
    in3_v: f32,
    out_dist: f32,
    out_v: f32,
    in3_t: f32,
    in23_t: f32,
    in123_t: f32,
    out_t: f32,
}

enum ZoneInfoState {
    In1,
    In2(f32),
    In3,
    Out,
}

impl ZoneInfo {
    #[expect(clippy::too_many_arguments)]
    fn new(in1_dist: f32, in1_v: f32, in2_dist: f32, in2_v: f32, in3_dist: f32, in3_v: f32, out_dist: f32, out_v: f32) -> Self {
        let in1_t = in1_dist / in1_v;
        let in2_t = in2_dist / in2_v;
        let in3_t = in3_dist / in3_v;
        let in23_t = in2_t + in3_t;
        let in123_t = in1_t + in2_t + in3_t;
        let out_t = out_dist / out_v;

        Self {
            in1_dist,
            in1_v,
            in2_dist,
            in2_v,
            in3_dist,
            in3_v,
            out_dist,
            out_v,
            in3_t,
            in23_t,
            in123_t,
            out_t,
        }
    }

    fn get_in1_dist(&self) -> f32 {
        self.in1_dist
    }

    fn get_in1_v(&self) -> f32 {
        self.in1_v
    }

    fn get_in2_dist(&self) -> f32 {
        self.in2_dist
    }

    fn get_in2_v(&self) -> f32 {
        self.in2_v
    }

    fn get_in3_dist(&self) -> f32 {
        self.in3_dist
    }

    fn get_in3_v(&self) -> f32 {
        self.in3_v
    }

    fn get_out_dist(&self) -> f32 {
        self.out_dist
    }

    fn get_out_v(&self) -> f32 {
        self.out_v
    }

    fn get_in123_t(&self) -> f32 {
        self.in123_t
    }

    fn get_out_t(&self) -> f32 {
        self.out_t
    }

    fn calc<F: FnOnce(ZoneInfoState) -> R, R>(&self, ts: f32, func: F) -> (f32, R) {
        if ts <= 0.0 {
            (ts * self.out_v, func(ZoneInfoState::Out))
        } else if ts <= self.in3_t {
            (ts * self.in3_v, func(ZoneInfoState::In3))
        } else if ts <= self.in23_t {
            let factor = (self.in23_t - ts) / (self.in23_t - self.in3_t);
            (self.in2_dist * (1.0 - factor) + self.in3_dist, func(ZoneInfoState::In2(factor)))
        } else {
            let factor = (self.in123_t - ts) / (self.in123_t - self.in23_t);
            (self.in1_dist * (1.0 - factor) + self.in2_dist + self.in3_dist, func(ZoneInfoState::In1))
        }
    }
}

struct CubeInfo {
    ts: f32,
    ts_spawn: f32,
    zone_info: ZoneInfo,
    x: f32,
    z: f32,
    note_type: NoteType,
    angle: f32,
    any: bool,
    cube: Rc<Cube>,
}

struct ObstacleInfo {
    ts_start: f32,
    ts_end: f32,
    ts_spawn: f32,
    zone_info: ZoneInfo,
    x: f32,
    z: f32,
    offset_y: f32,
    obstacle: Rc<Obstacle>,
}

struct BombInfo {
    ts: f32,
    ts_spawn: f32,
    zone_info: ZoneInfo,
    x: f32,
    z: f32,
    bomb: Rc<Bomb>,
}

struct AudioInfo {
    handle: AudioFileHandle,
    ts: AudioTimestamp,
}

struct Inner {
    start: bool,
    #[cfg(feature = "test")]
    start_time: Instant,
    alive_objs: AliveObjs,
    cube_range_end: usize,
    obstacle_range_end: usize,
    bomb_range_end: usize,
    prev_audio_ts: f32,
    prev_click: bool,
    game_stats: GameStats,
}

type AliveObjs = Vec<Box<dyn Obj>>;

// Implementors of the Obj trait are providing the actual object behaviour.
trait Obj {
    fn update(&mut self, audio_ts: f32, ts_diff: f32, scene_input: &SceneInput, game_stats: &mut GameStats) -> UpdateResult;

    #[cfg(feature = "test")]
    fn get_type(&self) -> ObjType;
}

enum UpdateResult {
    Keep,
    Remove,
    Replace(AliveObjs),
}

impl Game {
    fn new(param: GameParam, asset_mgr: AssetManagerRc, output_device: OutputDeviceRc, stats: StatsRc, audio_engine: AudioEngineRc, scene_subr: SceneSubr, ui_manager: UIManagerRc) -> Result<Self, String> {
        // Prepare.

        let mut model_reg = ModelRegistry::new(Arc::clone(&asset_mgr), Rc::clone(&output_device), Rc::clone(&ui_manager));
        let ui_loop = ui_manager.get_ui_loop();

        // Determine color scheme.

        let song_info = param.song_info;

        let beatmap_info = &song_info.get_beatmap_infos()[param.beatmap_info_index];

        let color_scheme = if let Some(color_scheme_index) = beatmap_info.get_color_scheme_index_opt() && let Some(color_scheme) = song_info.get_color_scheme(color_scheme_index) { // TODO: provide strict mode
            color_scheme
        } else {
            beatmap_info.get_def_color_scheme()
        };

        let color_l = color_scheme.get_color_l();
        let color_r = color_scheme.get_color_r();

        // Setup base zone info:
        // - Individual objects can have their own settings (e.g. speed),
        //   so zone info is determined and stored for each object.
        // - Because of bpm map (variable bpm), the exact time interval of
        //   bpm_offset is depending on the actual bpm.
        //   TODO: which bpm to consider: bpm_pos + notejump_bpm_offset or
        //   bpm_pos - notejump_bpm_offset?
        // - The objects are sorted by ts_spawn to avoid scanning the full
        //   object list during spawn (see update_objs).

        let notejump_speed = beatmap_info.get_notejump_speed();
        let notejump_bpm_offset = beatmap_info.get_notejump_bpm_offset();

        let base_zone_info = ZoneInfo::new(
            ZONE_IN1_DIST,
            ZONE_IN1_V,
            ZONE_IN2_DIST,
            notejump_speed,
            ZONE_IN3_DIST,
            notejump_speed,
            ZONE_OUT_DIST,
            notejump_speed
        );

        let bpm_info = song_info.get_bpm_info().map_err(|e| format!("Unable to load bpm info: {:?}", e))?; // TODO: instead of debug, use display trait for formatting error msg?
        let beatmap = beatmap_info.load().map_err(|e| format!("Unable to load beatmap: {:?}", e))?; // TODO: instead of debug, use display trait for formatting error msg?

        // Setup cubes.
        // TODO: instead of creating model object for each note/obstacle/bomb, calculate the upper
        // limit of visible objects, so we can pool and reuse them -> smaller GPU buffers are needed.

        let body_phong_param = PhongParam::new(0.1, 0.3, 0.6, 16.0);
        let symbol_phong_param = PhongParam::new(0.5, 0.3, 0.6, 16.0);

        let mut cube_infos = Box::from_iter(beatmap.get_notes().iter().filter_map(|note_data| {
            let bpm_pos = note_data.get_bpm_pos();

            let ts = match bpm_info.get_ts(bpm_pos) {
                Some(ts) => ts,
                None => return None,
            };

            let ts_notejump = match bpm_info.get_ts(bpm_pos + note_data.get_notejump_bpm_offset_opt().unwrap_or(notejump_bpm_offset)) {
                Some(ts_notejump) => ts_notejump,
                None => return None,
            };

            let in23_out_v = note_data.get_notejump_speed_opt().unwrap_or(notejump_speed);
            let zone_info = Self::calc_zone_info(&base_zone_info, in23_out_v, ts_notejump - ts);
            let ts_spawn = ts - zone_info.get_in123_t();

            let note_type = note_data.get_note_type();
            let mut any = false;
            let mut symbol = CubeSymbol::Arrow;

            let angle = match note_data.get_cut_dir() {
                NoteCutDir::Up => match note_type {
                    NoteType::Left => -180.0,
                    NoteType::Right => 180.0,
                },
                NoteCutDir::Down => 0.0,
                NoteCutDir::Left => 90.0,
                NoteCutDir::Right => -90.0,
                NoteCutDir::UpLeft => 135.0,
                NoteCutDir::UpRight => -135.0,
                NoteCutDir::DownLeft => 45.0,
                NoteCutDir::DownRight => -45.0,
                NoteCutDir::Any => {
                    any = true;
                    symbol = CubeSymbol::Dot;
                    0.0
                }
            };

            let color = match note_data.get_color_opt() {
                Some(color) => color,
                None => match note_type {
                    NoteType::Left => color_l,
                    NoteType::Right => color_r,
                },
            };

            let cube_param = CubeParam::new(symbol, color, &body_phong_param, &COLOR_WHITE, &symbol_phong_param);
            let cube = model_reg.create(cube_param);
            cube.set_scale(OBJ_SIZE);

            let (x, z) = Self::calc_xz_center(note_data.get_x(), note_data.get_y());

            let cube_info = Rc::new(CubeInfo {
                ts,
                ts_spawn,
                zone_info,
                x,
                z,
                note_type,
                angle,
                any,
                cube,
            });

            Some(cube_info)
        }));

        cube_infos.sort_unstable_by(|cube_info1, cube_info2| cube_info1.ts_spawn.total_cmp(&cube_info2.ts_spawn));

        // Setup obstacles.

        let mut obstacle_infos = Box::from_iter(beatmap.get_obstacles().iter().filter_map(|obstacle_data| {
            let bpm_pos = obstacle_data.get_bpm_pos();

            let ts_start = match bpm_info.get_ts(bpm_pos) {
                Some(ts_start) => ts_start,
                None => return None,
            };

            let ts_notejump = match bpm_info.get_ts(bpm_pos + obstacle_data.get_notejump_bpm_offset_opt().unwrap_or(notejump_bpm_offset)) {
                Some(ts_notejump) => ts_notejump,
                None => return None,
            };

            let in23_out_v = obstacle_data.get_notejump_speed_opt().unwrap_or(notejump_speed);
            let mut zone_info = Self::calc_zone_info(&base_zone_info, in23_out_v, ts_notejump - ts_start);

            if obstacle_data.get_fast() {
                // TODO: OBSTACLE_SPEED_TWEAK: What is the correct formula for tweaking speed
                // in case of negative duration (fast/hyper walls)?

                zone_info = ZoneInfo::new(
                    zone_info.get_in1_dist(),
                    zone_info.get_in1_v(),
                    zone_info.get_in2_dist(),
                    zone_info.get_in2_v() * OBSTACLE_SPEED_TWEAK,
                    zone_info.get_in3_dist(),
                    zone_info.get_in3_v() * OBSTACLE_SPEED_TWEAK,
                    zone_info.get_out_dist(),
                    zone_info.get_out_v() * OBSTACLE_SPEED_TWEAK
                );
            }
            
            let ts_spawn = ts_start - zone_info.get_in123_t(); // TODO: Do we need to tweak ts_spawn because of scaling/rotation?

            let mut x = (2.0 * obstacle_data.get_x() + obstacle_data.get_width()) * GRID_SIZE / 2.0;
            let mut z = obstacle_data.get_y() * GRID_SIZE + OBSTACLE_FLOOR;

            let mut scale_x = obstacle_data.get_width() * GRID_SIZE;
            let mut scale_y = match obstacle_data.get_depth() {
                ObstacleDepth::Duration(duration) => {
                    let ts_end = match bpm_info.get_ts(bpm_pos + duration) {
                        Some(ts_end) => ts_end,
                        None => return None,
                    };

                    (ts_end - ts_start) * in23_out_v
                },
                ObstacleDepth::Scale(scale) => {
                    scale * GRID_SIZE
                },
            };
            let mut scale_z = obstacle_data.get_height() * GRID_SIZE;

            // Make really small objects visible.

            scale_x = scale_x.max(OBSTACLE_SCALE_MIN);
            scale_y = scale_y.max(OBSTACLE_SCALE_MIN);
            scale_z = scale_z.max(OBSTACLE_SCALE_MIN);

            let color = match obstacle_data.get_color_opt() {
                Some(color) => color,
                None => color_scheme.get_obstacle(),
            };

            let obstacle_param = ObstacleParam::new(color, OUTLINE_WIDTH);
            let obstacle = model_reg.create(obstacle_param);

            obstacle.set_scale(scale_x, scale_y, scale_z);

            let rot_one = Quaternion::one();
            let rot = obstacle_data.get_rot_opt().unwrap_or(&rot_one);
            obstacle.set_rot(rot);

            // The object center is at the origin, but according to https://heck.aeroluna.dev/assets/items/frontcenter.png
            // we need to move it to center-front-buttom (p0). The translation needs to
            // be tweaked:
            //
            // p' = ROT * SCALE * (p + p0) + TRANS
            //                               ^^^^^
            // p' = (ROT * SCALE * p) + (ROT * SCALE * p0) + TRANS
            //                          ^^^^^^^^^^^^^^^^^^^^^^^^^^

            let offset = rot * Vector3::new(0.0 * scale_x, 0.5 * scale_y, 0.5 * scale_z);

            x += offset.x;
            z += offset.z;
            let offset_y = offset.y;

            // Determine the timestamp, when the back side is reaching the player. Make sure
            // that the position is initial when calling calc_box().

            let (_, box_max) = obstacle.calc_box();
            let ts_end = ts_start + (box_max.y + offset_y) / zone_info.get_out_v();

            let obstacle_info = Rc::new(ObstacleInfo {
                ts_start,
                ts_end,
                ts_spawn,
                zone_info,
                x,
                z,
                offset_y,
                obstacle,
            });

            Some(obstacle_info)
        }));

        obstacle_infos.sort_unstable_by(|obstacle_info1, obstacle_info2| obstacle_info1.ts_spawn.total_cmp(&obstacle_info2.ts_spawn));

        // Setup bombs.

        let mut bomb_infos = Box::from_iter(beatmap.get_bombs().iter().filter_map(|bomb_data| {
            let bpm_pos = bomb_data.get_bpm_pos();

            let ts = match bpm_info.get_ts(bpm_pos) {
                Some(ts) => ts,
                None => return None,
            };

            let ts_notejump = match bpm_info.get_ts(bpm_pos + notejump_bpm_offset) {
                Some(ts_notejump) => ts_notejump,
                None => return None,
            };

            let zone_info = Self::calc_zone_info(&base_zone_info, notejump_speed, ts_notejump - ts);
            let ts_spawn = ts - zone_info.get_in123_t();

            let bomb_param = BombParam::new(&BOMB_COLOR, &BOMB_PHONG_PARAM);
            let bomb = model_reg.create(bomb_param);
            bomb.set_scale(OBJ_SIZE);

            let (x, z) = Self::calc_xz_center(bomb_data.get_x(), bomb_data.get_y());

            let bomb_info = Rc::new(BombInfo {
                ts,
                ts_spawn,
                zone_info,
                x,
                z,
                bomb,
            });

            Some(bomb_info)
        }));

        bomb_infos.sort_unstable_by(|bomb_info1, bomb_info2| bomb_info1.ts_spawn.total_cmp(&bomb_info2.ts_spawn));

        // Setup stat window.

        let window_param = WindowParam::new(500, 250, || {
            GameStatsWindow::new().unwrap()
        });

        let game_stats_window = model_reg.create(window_param);
        game_stats_window.set_visible(true);
        game_stats_window.set_scale(2.0, 1.0);
        game_stats_window.set_pos(&Vector3::new(-3.0, 6.0, 3.0));
        game_stats_window.set_rot(&Quaternion::from_angle_z(Deg(20.0)));

        let game_stats_window_weak = game_stats_window.as_weak();

        // Setup floor.
        // TODO: This is not correct, just a quick hack to make wallmaps look good.

        let (div_x, div_y) = if beatmap_info.get_env_removal().is_empty() {
            (30, 30)
        } else {
            (6, 6)
        };
        
        create_floor(&mut model_reg, div_x, div_y);
        create_stats_window(&mut model_reg, Arc::clone(&stats), ui_loop);

        // Setup sabers.

        let (saber_l, saber_r) = create_saber(&mut model_reg, color_l, color_r);

        // Setup render graph.

        let rgb = RenderGraphBuilder::new(asset_mgr, output_device, stats);

        let model_renderer: Rc<ModelRenderer> = rgb
            .create_node()
            .build_with_param(model_reg);

        let rg = rgb.build(model_renderer.get_out("out_color"));

        // Setup audio.

        cfg_select! {
            feature = "test" => {
                let test = param.test;
            },
            _ => {
                let test = false;
            },
        }

        let audio_info_opt = if !test {
            let asset_file = param.asset_mgr.open(song_info.get_song_filename()).map_err(|e| format!("Unable to open audio file: {:?}", e))?; // TODO: instead of debug, use display trait for formatting error msg?

            let (input, handle) = AudioFile::new(asset_file);
            let ts = audio_engine.add(input);

            let audio_info = AudioInfo {
                handle,
                ts,
            };

            Some(audio_info)
        } else {
            None
        };

        let inner = Inner {
            start: true,
            #[cfg(feature = "test")]
            start_time: Instant::now(),
            alive_objs: Vec::new(),
            cube_range_end: 0,
            obstacle_range_end: 0,
            bomb_range_end: 0,
            prev_audio_ts: 0.0, // TODO: is this correct to default it to 0?
            prev_click: true,
            game_stats: GameStats::new(cube_infos.len().try_into().unwrap(), bomb_infos.len().try_into().unwrap()),
        };
        
        Ok(Self {
            scene_subr,
            ui_loop: ui_loop.clone(),
            cube_infos,
            obstacle_infos,
            bomb_infos,
            game_stats_window_weak,
            saber_l,
            saber_r,
            rg,
            audio_info_opt,
            inner: RefCell::new(inner),
        })
    }

    fn update_objs(&self, inner: &mut Inner, audio_ts: f32, scene_input: &SceneInput) {
        let alive_objs = &mut inner.alive_objs;

        // Spawn incoming objects.

        let cube_infos = &self.cube_infos;
        let cube_range_end = &mut inner.cube_range_end;

        let obstacle_infos = &self.obstacle_infos;
        let obstacle_range_end = &mut inner.obstacle_range_end;

        let bomb_infos = &self.bomb_infos;
        let bomb_range_end = &mut inner.bomb_range_end;

        if self.audio_info_opt.is_some() {
            // Handle cubes.

            for i in *cube_range_end..cube_infos.len() {
                let cube_info = &cube_infos[i];

                if cube_info.ts_spawn <= audio_ts {
                    let obj = CubeObj::new(Rc::clone(cube_info), #[cfg(feature = "test")] false);
                    alive_objs.push(Box::new(obj));

                    *cube_range_end = i + 1;
                } else {
                    break;
                }
            }

            // Handle obstacles.

            for i in *obstacle_range_end..obstacle_infos.len() {
                let obstacle_info = &obstacle_infos[i];

                if obstacle_info.ts_spawn <= audio_ts {
                    let obj = ObstacleObj::new(Rc::clone(obstacle_info), #[cfg(feature = "test")] false);
                    alive_objs.push(Box::new(obj));

                    *obstacle_range_end = i + 1;
                } else {
                    break;
                }
            }

            // Handle bombs.

            for i in *bomb_range_end..bomb_infos.len() {
                let bomb_info = &bomb_infos[i];

                if bomb_info.ts_spawn <= audio_ts {
                    let obj = BombObj::new(Rc::clone(bomb_info), #[cfg(feature = "test")] false);
                    alive_objs.push(Box::new(obj));

                    *bomb_range_end = i + 1;
                } else {
                    break;
                }
            }
        } else {
            #[cfg(feature = "test")]
            {
                let mut count_info = CountInfo {
                    cube: 0,
                    obstacle: 0,
                    bomb: 0,
                };

                for obj in alive_objs.iter() {
                    match obj.get_type() {
                        ObjType::Cube => count_info.cube += 1,
                        ObjType::Obstacle => count_info.obstacle += 1,
                        ObjType::Bomb => count_info.bomb += 1,
                    }
                }

                // Handle cubes.

                if count_info.cube == 0 && *cube_range_end < cube_infos.len() {
                    let cube_info = &cube_infos[*cube_range_end];

                    let obj = CubeObj::new(Rc::clone(cube_info), true);
                    alive_objs.push(Box::new(obj));

                    *cube_range_end += 1;
                }

                // Handle obstacles.
                
                if count_info.obstacle == 0 && *obstacle_range_end < obstacle_infos.len() {
                    let obstacle_info = &obstacle_infos[*obstacle_range_end];

                    let obj = ObstacleObj::new(Rc::clone(obstacle_info), true);
                    alive_objs.push(Box::new(obj));

                    *obstacle_range_end += 1;
                }

                // Handle bombs.
                
                if count_info.bomb == 0 && *bomb_range_end < bomb_infos.len() {
                    let bomb_info = &bomb_infos[*bomb_range_end];

                    let obj = BombObj::new(Rc::clone(bomb_info), true);
                    alive_objs.push(Box::new(obj));

                    *bomb_range_end += 1;
                }
            }
        }

        // Update objects.

        let prev_audio_ts = &mut inner.prev_audio_ts;
        let game_stats = &mut inner.game_stats;

        let ts_diff = audio_ts - *prev_audio_ts;
        let mut i = 0;

        while i < alive_objs.len() {
            let obj = &mut alive_objs[i];

            match obj.update(audio_ts, ts_diff, scene_input, game_stats) {
                UpdateResult::Keep => {
                    i += 1;
                },
                UpdateResult::Remove => {
                    alive_objs.swap_remove(i);
                },
                UpdateResult::Replace(mut new_alive_objs) => {
                    alive_objs.swap_remove(i);
                    alive_objs.append(&mut new_alive_objs);
                },
            }
        }

        // Display game stats, if changed.

        if game_stats.is_changed() {
            self.ui_loop.add_callback({
                let stats_inner = game_stats.get_inner();
                let window_weak = self.game_stats_window_weak.clone();

                move || { // TODO: use slint struct?
                    let window = window_weak.unwrap();

                    window.set_note_count(stats_inner.note_count.try_into().unwrap());
                    window.set_note_total(stats_inner.note_total.try_into().unwrap());
                    window.set_bomb_count(stats_inner.bomb_count.try_into().unwrap());
                    window.set_bomb_total(stats_inner.bomb_total.try_into().unwrap());
                }
            });
        }

        *prev_audio_ts = audio_ts;
    }

    fn calc_zone_info(base_zone_info: &ZoneInfo, in23_out_v: f32, in23_t_offset: f32) -> ZoneInfo {
        // If in23_t_offset > 0, then:
        // - Enlarge zone 2 and 3.
        // - Shorten zone 1 to compensate for distance difference.
        // TODO: Clamp values to prevent incorrect geometry.

        let in23_t_offset_half = in23_t_offset / 2.0;

        let in2_dist_diff = in23_out_v * in23_t_offset_half;
        let in3_dist_diff = in23_out_v * in23_t_offset_half;
        let in1_dist_diff = -(in2_dist_diff + in3_dist_diff);

        ZoneInfo::new(
            base_zone_info.get_in1_dist() + in1_dist_diff,
            base_zone_info.get_in1_v(),
            base_zone_info.get_in2_dist() + in2_dist_diff,
            in23_out_v,
            base_zone_info.get_in3_dist() + in3_dist_diff,
            in23_out_v,
            base_zone_info.get_out_dist(),
            in23_out_v
        )
    }

    fn calc_xz_center(x_val: f32, y_val: f32) -> (f32, f32) {
        // Calculate position on the grid.

        let x = (x_val + 0.5) * GRID_SIZE;
        let z = (y_val + 0.5) * GRID_SIZE;

        (x, z)
    }

    fn update_saber(saber: &Saber, pose_opt: &Option<&dyn ScenePose>) {
        if let Some(pose) = pose_opt && pose.get_render() {
            saber.set_visible(SaberVisibility::HandleRay);
            saber.set_pos(pose.get_pos());
            saber.set_rot(pose.get_rot());
        } else {
            saber.set_visible(SaberVisibility::Hidden);
        }
    }
}

impl Scene for Game {
    fn update(&self, scene_input: &SceneInput) {
        let inner = &mut *self.inner.borrow_mut();
        let mut done = false;

        if let Some(audio_info) = &self.audio_info_opt {
            // Start audio on first update.
            // TODO: implement lifecycle methods?

            if inner.start {
                audio_info.handle.play();
                inner.start = false;
            }

            // Update cubes.

            if audio_info.handle.at_eof() {
                done = true;
            } else if let Some(ts) = audio_info.ts.get_timestamp() {
                self.update_objs(inner, ts as f32, scene_input); // TODO: or use 64 bit ts?
            }
        } else {
            #[cfg(feature = "test")]
            {
                if inner.start {
                    inner.start_time = Instant::now();
                    inner.start = false;
                }

                let ts = inner.start_time.elapsed().as_secs_f32();
                self.update_objs(inner, ts, scene_input);
            }
        }

        // Update sabers.

        Self::update_saber(&self.saber_l, &scene_input.pose_l_opt);
        Self::update_saber(&self.saber_r, &scene_input.pose_r_opt);

        // TODO: Implement pause menu.

        let mut click = false;

        if let Some(pose_l) = &scene_input.pose_l_opt {
            click |= pose_l.get_click();
        }

        if let Some(pose_r) = &scene_input.pose_r_opt {
            click |= pose_r.get_click();
        }

        if !inner.prev_click && click {
            done = true;
        }

        inner.prev_click = click;

        // If we are finished, then go to menu.

        if done {
            self.scene_subr.load(MenuParam::new()).expect("Unable to load scene");
        }
    }

    fn get_rg(&self) -> &RenderGraph {
        &self.rg
    }
}

struct CubeObj {
    cube_info: Rc<CubeInfo>,
    sliced_status: SlicedStatus,
    #[cfg(feature = "test")]
    test: bool,
}

#[derive(Clone, Copy)]
enum SlicedStatus {
    WaitForAbove,
    WaitForBelow(f32, f32),
    AtBelow,
}

impl CubeObj {
    fn new(cube_info: Rc<CubeInfo>, #[cfg(feature = "test")] test: bool) -> Self {
        cube_info.cube.set_visible(true);

        Self {
            cube_info,
            sliced_status: SlicedStatus::WaitForAbove,
            #[cfg(feature = "test")]
            test,
        }
    }

    fn test_touch(&self, cube_pos: &Vector3<f32>, cube_rot: &Quaternion<f32>, pose: &dyn ScenePose) -> Option<f32> {
        // Short circuit calculation, if the cube and the saber are too far from each other.

        let d = cube_pos - pose.get_pos();
        if d.magnitude() > SABER_LEN + 3.0_f32.sqrt() * (OBJ_SIZE / 2.0) { // TODO: precalculate sqrt(3)?
            return None;
        }

        // Define hitbox. If changed, then short circuit (see above) needs to be adjusted as well.

        let x_range = -(OBJ_SIZE / 2.0)..=(OBJ_SIZE / 2.0);
        let y_range = -(OBJ_SIZE / 2.0)..=(OBJ_SIZE / 2.0);
        let z_range = -(OBJ_SIZE / 2.0)..=(OBJ_SIZE / 2.0);

        // Calculate the shortest length of saber which just intersects the cube.
        // TODO: faster implementation?

        let center_m = self.calc_center_m(cube_pos, cube_rot);
        let saber_pos = center_m * pose.get_pos().extend(1.0);
        let saber_dir = center_m * Matrix4::from(*pose.get_rot()) * SABER_DIR.extend(0.0);

        // p = saber_pos + saber_dir * len

        let calc_len = |p, pos, dir, compare_x: bool, compare_y: bool, compare_z: bool| {
            if dir != 0.0 {
                let len = (p - pos) / dir;
                if (0.0..=SABER_LEN).contains(&len) && (
                    (!compare_x || x_range.contains(&(saber_pos.x + saber_dir.x * len))) &&
                    (!compare_y || y_range.contains(&(saber_pos.y + saber_dir.y * len))) &&
                    (!compare_z || z_range.contains(&(saber_pos.z + saber_dir.z * len)))
                ) {
                    Some(len)
                } else {
                    None
                }
            } else {
                None // TODO: Handle edge case: saber is on the plane defined by p.
            }
        };

        [
            calc_len(x_range.start(), saber_pos.x, saber_dir.x, false, true, true),
            calc_len(x_range.end(), saber_pos.x, saber_dir.x, false, true, true),
            calc_len(y_range.start(), saber_pos.y, saber_dir.y, true, false, true),
            calc_len(y_range.end(), saber_pos.y, saber_dir.y, true, false, true),
            calc_len(z_range.start(), saber_pos.z, saber_dir.z, true, true, false),
            calc_len(z_range.end(), saber_pos.z, saber_dir.z, true, true, false)
        ].into_iter().flatten().reduce(f32::min)
    }

    fn test_slice(&self, cube_pos: &Vector3<f32>, cube_rot: &Quaternion<f32>, pose: &dyn ScenePose, len: f32, sliced_status: SlicedStatus) -> SlicedStatus {
        // Check whether the [saber handle..len] passes through the center plane.
        // TODO: A fast swing can skip past the cube between frames, so quick valid cuts are missed.

        let calc_z = |len| {
            let center_m = self.calc_center_m(cube_pos, cube_rot);
            let saber_pos = pose.get_pos() + pose.get_rot() * SABER_DIR * len;
            let pos = center_m * saber_pos.extend(1.0);
            pos.z
        };

        let mut new_sliced_status = sliced_status;

        match new_sliced_status {
            SlicedStatus::WaitForAbove => {
                let z = calc_z(len);
                if z > 0.0 {
                    // Remember the shortest length of saber which intersects the cube. This point on
                    // the saber has to move into the direction of the cube center.

                    new_sliced_status = SlicedStatus::WaitForBelow(len, z); 
                }
            },
            SlicedStatus::WaitForBelow(len, z) => {
                if z - calc_z(len) >= OBJ_SIZE / 4.0 {
                    new_sliced_status = SlicedStatus::AtBelow;
                }
            },
            _ => panic!("Invalid status"),
        }

        new_sliced_status
    }

    fn calc_center_m(&self, cube_pos: &Vector3<f32>, cube_rot: &Quaternion<f32>) -> Matrix4<f32> {
        // The matrix (see below) is used to transform cube center to
        // the XY plane, depending on the angle.

        Matrix4::from(cube_rot.conjugate()) * Matrix4::from_translation(-*cube_pos)
    }
}

impl Obj for CubeObj {
    fn update(&mut self, audio_ts: f32, _ts_diff: f32, scene_input: &SceneInput, game_stats: &mut GameStats) -> UpdateResult {
        cfg_select! {
            feature = "test" => {
                let test = self.test;
            },
            _ => {
                let test = false;
            },
        }

        // Hide outgoing cube.

        let cube_info = &self.cube_info;
        let zone_info = &cube_info.zone_info;

        if !test {
            let ts_out = audio_ts - zone_info.get_out_t();

            if cube_info.ts < ts_out {
                cube_info.cube.set_visible(false);
                return UpdateResult::Remove;
            }
        }

        // Update position.
        // TODO: shorter rotation time? z_base is fine.
        // TODO: always display cubes at z=0 and then move them up?

        let ts = if !test { cube_info.ts - audio_ts } else { 0.0 };

        let (y, (z_base, angle)) = zone_info.calc(ts, |state| {
            match state {
                ZoneInfoState::In1 => (0.0, 0.0),
                ZoneInfoState::In2(factor) => (calc_z_base(factor), cube_info.angle * factor),
                ZoneInfoState::In3 => (CUBE_BOMB_FLOOR, cube_info.angle),
                ZoneInfoState::Out => (CUBE_BOMB_FLOOR, cube_info.angle),
            }
        });

        let pos = Vector3::new(cube_info.x, y + OBJ_SIZE / 2.0 + OFFSET_Y, cube_info.z + z_base); // TODO: ts_in/ts_out should be offseted because of OFFSET_Y.
        cube_info.cube.set_pos(&pos);

        let rot = Quaternion::from_angle_y(Deg(angle));
        cube_info.cube.set_rot(&rot);

        // Select matching saber.

        let pose_opt = match cube_info.note_type {
            NoteType::Left => scene_input.pose_l_opt,
            NoteType::Right => scene_input.pose_r_opt,
        };

        // Do hit detection.
        // TODO: implement procedural obj fracturing.

        if let Some(pose) = pose_opt && pose.get_render() && let Some(len) = self.test_touch(&pos, &rot, pose) {
            let mut sliced = false;

            if cube_info.any {
                // Once the saber touches cube, the cube is becoming sliced.

                sliced = true;
            } else {
                // The saber should stay in contact with the cube (see test_touch above),
                // while the slicing test is still in progress.
                
                self.sliced_status = self.test_slice(&pos, &rot, pose, len, self.sliced_status);
                if matches!(self.sliced_status, SlicedStatus::AtBelow) {
                    sliced = true;
                }
            }

            if sliced {
                cube_info.cube.sliced();

                let new_alive_objs: AliveObjs = vec![
                    Box::new(CubeSlicedObj::new(Rc::clone(cube_info), &pos, false)),
                    Box::new(CubeSlicedObj::new(Rc::clone(cube_info), &pos, true)),
                ];

                game_stats.inc_note_count();
                pose.apply_haptic();

                return UpdateResult::Replace(new_alive_objs);
            }
        } else {
            // If the saber disappears or it is not touching cube, then restart detection.

            self.sliced_status = SlicedStatus::WaitForAbove;
        }

        UpdateResult::Keep
    }

    #[cfg(feature = "test")]
    fn get_type(&self) -> ObjType {
        ObjType::Cube
    }
}

struct CubeSlicedObj {
    cube_info: Rc<CubeInfo>,
    pos: Vector3<f32>,
    right: bool,
    v: Vector3<f32>, // [m/s]
    rot_axis: Vector3<f32>,
    rot_angle: f32, // [deg/s]
    ts_diff_acc: f32,
}

impl CubeSlicedObj {
    fn new(cube_info: Rc<CubeInfo>, pos: &Vector3<f32>, right: bool) -> Self {
        let factor = if !right {
            -1.0
        } else {
            1.0
        };

        let angle = cube_info.angle;

        Self {
            cube_info,
            pos: *pos,
            right,
            v: Quaternion::from_angle_y(Deg(angle)) * Vector3::new(factor * 3.0 + rand::random_range(-1.0..1.0), rand::random_range(-1.0..0.0), rand::random_range(-1.0..1.0)),
            rot_axis: Vector3::new(rand::random_range(-1.0..1.0), rand::random_range(-1.0..1.0), rand::random_range(-1.0..1.0)).normalize(),
            rot_angle: 4.0 * rand::random_range(30.0..100.0),
            ts_diff_acc: 0.0,
        }
    }
}

impl Obj for CubeSlicedObj {
    fn update(&mut self, _audio_ts: f32, ts_diff: f32, _scene_input: &SceneInput, _game_stats: &mut GameStats) -> UpdateResult {
        let cube_info = &self.cube_info;

        self.ts_diff_acc += ts_diff;

        // Handle gravity and position.

        self.v.z -= G * ts_diff;
        self.pos += self.v * ts_diff;

        let visible = self.pos.z > -OBJ_SIZE; // Should be enough.
        let rot = Quaternion::from_angle_y(Deg(cube_info.angle)) * Quaternion::from_axis_angle(self.rot_axis, Deg(self.rot_angle) * self.ts_diff_acc); // TODO: Calculate rot from previous rot + delta (like self.pos)?

        if !self.right {
            if visible {
                cube_info.cube.set_pos_l(&self.pos);
                cube_info.cube.set_rot_l(&rot);
            } else {
                cube_info.cube.set_visible_l(false);
            }
        } else {
            if visible {
                cube_info.cube.set_pos_r(&self.pos);
                cube_info.cube.set_rot_r(&rot);
            } else {
                cube_info.cube.set_visible_r(false);
            }
        }

        if visible {
            UpdateResult::Keep
        } else {
            UpdateResult::Remove
        }
    }

    #[cfg(feature = "test")]
    fn get_type(&self) -> ObjType {
        ObjType::Cube
    }
}

struct ObstacleObj {
    obstacle_info: Rc<ObstacleInfo>,
    #[cfg(feature = "test")]
    test: bool,
}

impl ObstacleObj {
    fn new(obstacle_info: Rc<ObstacleInfo>, #[cfg(feature = "test")] test: bool) -> Self {
        obstacle_info.obstacle.set_visible(true);

        Self {
            obstacle_info,
            #[cfg(feature = "test")]
            test,
        }
    }
}

impl Obj for ObstacleObj {
    fn update(&mut self, audio_ts: f32, _ts_diff: f32, _scene_input: &SceneInput, _game_stats: &mut GameStats) -> UpdateResult {
        cfg_select! {
            feature = "test" => {
                let test = self.test;
            },
            _ => {
                let test = false;
            },
        }

        // Hide outgoing obstacle.

        let obstacle_info = &self.obstacle_info;
        let zone_info = &obstacle_info.zone_info;

        if !test {
            let ts_out = audio_ts - zone_info.get_out_t();

            if obstacle_info.ts_end < ts_out {
                obstacle_info.obstacle.set_visible(false);
                return UpdateResult::Remove;
            }
        }

        // Update position.

        let ts_start = if !test { obstacle_info.ts_start - audio_ts } else { 0.0 };
        let (y, _) = zone_info.calc(ts_start, |_| {});

        let pos = Vector3::new(obstacle_info.x, y + OFFSET_Y + obstacle_info.offset_y, obstacle_info.z);
        obstacle_info.obstacle.set_pos(&pos);
        
        UpdateResult::Keep
    }

    #[cfg(feature = "test")]
    fn get_type(&self) -> ObjType {
        ObjType::Obstacle
    }
}

struct BombObj {
    bomb_info: Rc<BombInfo>,
    #[cfg(feature = "test")]
    test: bool,
}

impl BombObj {
    fn new(bomb_info: Rc<BombInfo>, #[cfg(feature = "test")] test: bool) -> Self {
        bomb_info.bomb.set_visible(true);

        Self {
            bomb_info,
            #[cfg(feature = "test")]
            test,
        }
    }

    fn test(&self, bomb_pos: &Vector3<f32>, pose: &dyn ScenePose) -> bool {
        // Short circuit calculation, if the bomb and the saber are too far from each other.

        let d = bomb_pos - pose.get_pos();
        if d.magnitude() > SABER_LEN + OBJ_SIZE / 2.0 {
            return false;
        }

        // Determine if saber intersects bomb bounding sphere:
        // - Saber: p(t) = saber_pos + saber_dir * t, t should be in [0, SABER_LEN]
        // - Intersection: |p - bomb_pos|^2 = r^2

        let saber_pos = pose.get_pos();
        let saber_dir = pose.get_rot() * SABER_DIR;

        let e = saber_pos - *bomb_pos;
        let a = saber_dir.dot(saber_dir);
        let b = 2.0 * e.dot(saber_dir);
        let c = e.dot(e) - (OBJ_SIZE / 2.0).powi(2);

        let d = b.powi(2) - 4.0 * a * c;
        if d < 0.0 {
            return false;
        }

        let d = d.sqrt();

        for t in [-1.0, 1.0].iter().map(|sign| (-b + sign * d) / (2.0 * a)) {
            if (0.0..=SABER_LEN).contains(&t) {
                return true;
            }
        }

        false
    }
}

impl Obj for BombObj {
    fn update(&mut self, audio_ts: f32, _ts_diff: f32, scene_input: &SceneInput, game_stats: &mut GameStats) -> UpdateResult {
        cfg_select! {
            feature = "test" => {
                let test = self.test;
            },
            _ => {
                let test = false;
            },
        }

        // Hide outgoing bomb.

        let bomb_info = &self.bomb_info;
        let zone_info = &bomb_info.zone_info;

        if !test {
            let ts_out = audio_ts - zone_info.get_out_t();

            if bomb_info.ts < ts_out {
                bomb_info.bomb.set_visible(false);
                return UpdateResult::Remove;
            }
        }

        // Update position.

        let ts = if !test { bomb_info.ts - audio_ts } else { 0.0 };

        let (y, z_base) = zone_info.calc(ts, |state| {
            match state {
                ZoneInfoState::In1 => 0.0,
                ZoneInfoState::In2(factor) => calc_z_base(factor),
                ZoneInfoState::In3 => CUBE_BOMB_FLOOR,
                ZoneInfoState::Out => CUBE_BOMB_FLOOR,
            }
        });

        let pos = Vector3::new(bomb_info.x, y + OBJ_SIZE / 2.0 + OFFSET_Y, bomb_info.z + z_base); // TODO: ts_in/ts_out should be offseted because of OFFSET_Y.
        bomb_info.bomb.set_pos(&pos);

        // Do hit detection.
        // TODO: implement procedural obj fracturing.

        for pose_opt in [scene_input.pose_l_opt, scene_input.pose_r_opt] {
            if let Some(pose) = pose_opt && pose.get_render() && self.test(&pos, pose) {
                let new_alive_objs: AliveObjs = vec![
                    Box::new(BombSlicedObj::new(Rc::clone(bomb_info), &pos)),
                ];

                game_stats.inc_bomb_count();
                pose.apply_haptic();

                return UpdateResult::Replace(new_alive_objs);
            }
        }
        
        UpdateResult::Keep
    }

    #[cfg(feature = "test")]
    fn get_type(&self) -> ObjType {
        ObjType::Bomb
    }
}

struct BombSlicedObj {
    bomb_info: Rc<BombInfo>,
    pos: Vector3<f32>,
    v: Vector3<f32>, // [m/s]
}

impl BombSlicedObj {
    fn new(bomb_info: Rc<BombInfo>, pos: &Vector3<f32>) -> Self {
        Self {
            bomb_info,
            pos: *pos,
            v: Vector3::new(rand::random_range(-1.0..1.0), rand::random_range(-1.0..0.0), rand::random_range(-2.0..0.0)),
        }
    }
}

impl Obj for BombSlicedObj {
    fn update(&mut self, _audio_ts: f32, ts_diff: f32, _scene_input: &SceneInput, _game_stats: &mut GameStats) -> UpdateResult {
        let bomb_info = &self.bomb_info;

        // Handle gravity and position.

        self.v.z -= G * ts_diff;
        self.pos += self.v * ts_diff;

        let visible = self.pos.z > -OBJ_SIZE; // Should be enough.

        if visible {
            bomb_info.bomb.set_pos(&self.pos);
            UpdateResult::Keep
        } else {
            bomb_info.bomb.set_visible(false);
            UpdateResult::Remove
        }
    }

    #[cfg(feature = "test")]
    fn get_type(&self) -> ObjType {
        ObjType::Bomb
    }
}

struct GameStats {
    changed: bool,
    inner: GameStatsInner,
}

#[derive(Copy, Clone)]
struct GameStatsInner {
    note_count: u32,
    note_total: u32,
    bomb_count: u32,
    bomb_total: u32,
}

impl GameStats {
    fn new(note_total: u32, bomb_total: u32) -> Self {
        let inner = GameStatsInner {
            note_count: 0,
            note_total,
            bomb_count: 0,
            bomb_total,
        };

        Self {
            changed: true, // Force change on first update.
            inner,
        }
    }

    fn get_inner(&self) -> GameStatsInner {
        self.inner
    }

    fn inc_note_count(&mut self) {
        self.inner.note_count += 1;
        self.changed()
    }

    fn inc_bomb_count(&mut self) {
        self.inner.bomb_count += 1;
        self.changed()
    }

    fn changed(&mut self) {
        self.changed = true;
    }

    fn is_changed(&mut self) -> bool {
        let changed = self.changed;
        self.changed = false;
        changed
    }
}

cfg_select! {
    feature = "test" => {
        enum ObjType {
            Cube,
            Obstacle,
            Bomb,
        }

        struct CountInfo {
            cube: usize,
            obstacle: usize,
            bomb: usize,
        }
    },
    _ => {},
}

fn calc_z_base(factor: f32) -> f32 {
    CUBE_BOMB_FLOOR * Deg(90.0 * factor).sin()    
}
