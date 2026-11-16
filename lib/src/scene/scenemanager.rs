use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use cgmath::{Quaternion, Vector3};
use tokio::runtime::Runtime;
use wgpu::CommandEncoder;

use crate::asset::AssetManagerRc;
use crate::audio::AudioEngineRc;
use crate::config::{Config, ConfigManager};
use crate::net::NetManager;
use crate::output::{Frame, OutputDeviceRc};
use crate::render::RenderGraph;
use crate::ui::{UIManager, UIManagerRc, UISubr};
use crate::util::StatsRc;

#[cfg(feature = "diag")]
use crate::diagdata::DiagData;

pub trait SceneFactory {
    type Scene: Scene + 'static;
    type Error;

    #[expect(clippy::too_many_arguments)]
    fn load(self, asset_mgr: AssetManagerRc, output_device: OutputDeviceRc, stats: StatsRc, audio_engine: AudioEngineRc, scene_subr: SceneSubr, ui_manager: UIManagerRc, net_manager: &NetManager) -> Result<Self::Scene, Self::Error>; // TODO: Put all these parameters into a struct?
}

pub trait Scene { // TODO: add lifecycle methods?
    fn update(&self, scene_input: &SceneInput);
    fn get_rg(&self) -> &RenderGraph;
}

pub struct SceneInput<'a> {
    // As we are using Scene as a trait object, we can't have type parameters
    // for SceneInput. Therefore, use trait object for ScenePose.
    
    pub pose_l_opt: Option<&'a dyn ScenePose>,
    pub pose_r_opt: Option<&'a dyn ScenePose>,
}

pub trait ScenePose {
    fn get_pos(&self) -> &Vector3<f32>;
    fn get_rot(&self) -> &Quaternion<f32>;
    fn get_click(&self) -> bool;
    fn get_scroll(&self) -> ScenePoseScroll;
    fn get_render(&self) -> bool;
    fn apply_haptic(&self);
}

pub type ScenePoseScroll = (f32, f32);

type InnerRc = Rc<Inner>;
type SceneBox = Box<dyn Scene>;

// Scene management has been split into two parts. They are operating on the same data,
// but they are called from different contexts:
// - SceneManager: called by renderer
// - SceneSubr: called by scenes

struct Inner {
    asset_mgr: AssetManagerRc,
    output_device: OutputDeviceRc,
    config_manager: ConfigManager,
    #[cfg(feature = "diag")]
    diag_data: DiagData,
    stats: StatsRc,
    audio_engine: AudioEngineRc,
    ui_manager: UIManagerRc,
    ui_subr: UISubr,
    net_manager: NetManager,
    data: RefCell<SceneData>,
    next_scene_opt: RefCell<Option<SceneBox>>, // While render() is running, data is borrowed already, so SceneSubr::load() we can't mutate SceneData.
}

struct SceneData {
    scene_opt: Option<SceneBox>,
    size_opt: Option<(u32, u32)>,
}

pub struct SceneManager {
    inner: InnerRc,
}

impl SceneManager {
    pub fn new(asset_mgr: AssetManagerRc, output_device: OutputDeviceRc, config_manager: ConfigManager, #[cfg(feature = "diag")] diag_data: DiagData, stats: StatsRc, audio_engine: AudioEngineRc) -> Self {
        // Init output.

        let config = config_manager.get_config();
        output_device.configure(config.get_output());

        // Init UI subsystem.

        let ui_manager = Rc::new(UIManager::new(Rc::clone(&output_device)));
        let ui_subr = UISubr::new();

        // Init async runtime: at the moment it is created outside of NetManager,
        // since in the future we can have additional subsystems which are using the
        // async runtime.

        let async_runtime = Arc::new(Runtime::new().expect("Failed to initialize async runtime")); // TODO: Specify config parameters?
        let net_manager = NetManager::new(async_runtime);

        let data = SceneData {
            scene_opt: None,
            size_opt: None,
        };

        let inner = Inner {
            asset_mgr,
            output_device,
            config_manager,
            #[cfg(feature = "diag")]
            diag_data,
            stats,
            audio_engine,
            ui_manager,
            ui_subr,
            net_manager,
            data: RefCell::new(data),
            next_scene_opt: RefCell::new(None),
        };

        Self {
            inner: Rc::new(inner),
        }
    }

    pub fn load<F: SceneFactory>(&self, factory: F) -> Result<(), F::Error> {
        load(Rc::clone(&self.inner), factory)?;
        change_scene(&self.inner);

        Ok(())
    }

    pub fn set_resolution(&self, width: u32, height: u32) {
        let inner = &self.inner;
 
        let mut data = inner.data.borrow_mut();
        data.size_opt = Some((width, height));

        let scene = data.scene_opt.as_ref().unwrap();
        let rg = scene.get_rg();
        let config = inner.config_manager.get_config();
        rg.configure(width, height, config.get_output());
    }

    pub fn render(&self, scene_input: &SceneInput, encoder: &mut CommandEncoder, frame: &dyn Frame) {
        let inner = &self.inner;

        // Frame is received as a trait object, so we don't have to
        // utilize type parameters.

        {
            let data = inner.data.borrow();
            assert!(data.size_opt.is_some());
            let scene = data.scene_opt.as_ref().unwrap();            
            scene.update(scene_input);
        }

        // If we have loaded a next scene:
        // - Don't do rendering of the current scene.
        // - The next invocation of render() will render the next scene to have scene.update() called.

        if !change_scene(inner) {
            let data = inner.data.borrow();
            let scene = data.scene_opt.as_ref().unwrap();
            let rg = scene.get_rg();
            rg.render(encoder, frame);
        }
    }
}

pub struct SceneSubr {
    inner: InnerRc,
}

impl SceneSubr {
    fn new(inner: InnerRc) -> Self {
        Self {
            inner,
        }
    }

    pub fn load<F: SceneFactory>(&self, factory: F) -> Result<(), F::Error> {
        load(Rc::clone(&self.inner), factory)
    }

    pub fn get_ui_subr(&self) -> &UISubr {
        let inner = &self.inner;
        &inner.ui_subr
    }

    pub fn get_config(&self) -> Config {
        let inner = &self.inner;
        inner.config_manager.get_config()
    }

    pub fn set_config(&self, config: &Config) {
        let inner = &self.inner;
        inner.config_manager.set_config(config);

        let output_config = config.get_output();
        inner.output_device.configure(output_config);

        let data = inner.data.borrow();
        let (width, height) = data.size_opt.unwrap();
        let scene = data.scene_opt.as_ref().unwrap();
        let rg = scene.get_rg();
        rg.configure(width, height, output_config);
    }

    #[cfg(feature = "diag")]
    pub fn get_diag_data(&self) -> &DiagData {
        &self.inner.diag_data
    }
}

fn load<F: SceneFactory>(inner: InnerRc, factory: F) -> Result<(), F::Error> {
    let mut next_scene_opt = inner.next_scene_opt.borrow_mut();
    assert!(next_scene_opt.is_none());

    let scene_subr = SceneSubr::new(Rc::clone(&inner));
    let next_scene = factory.load(Arc::clone(&inner.asset_mgr), Rc::clone(&inner.output_device), Arc::clone(&inner.stats), Rc::clone(&inner.audio_engine), scene_subr, Rc::clone(&inner.ui_manager), &inner.net_manager);

    // Drop cache after scene load, so the next load will be
    // started with empty cache.

    inner.output_device.clear_cache();

    let next_scene = Box::new(next_scene?); // TODO: Load next scene: this is going to block the renderloop. Do it on different thread?
    *next_scene_opt = Some(next_scene);

    Ok(())
}

fn change_scene(inner: &Inner) -> bool {
    let mut next_scene_opt = inner.next_scene_opt.borrow_mut();
    if let Some(next_scene) = next_scene_opt.take() {
        // Replace current scene with next scene.

        let mut data = inner.data.borrow_mut();

        if let Some((width, height)) = data.size_opt {
            let rg = next_scene.get_rg();
            let config = inner.config_manager.get_config();
            rg.configure(width, height, config.get_output());
        }

        data.scene_opt = Some(next_scene); // TODO: Drop current scene: this is going to block the renderloop. Do it on different thread?

        inner.ui_subr.reset();

        true
    } else {
        false
    }
}
