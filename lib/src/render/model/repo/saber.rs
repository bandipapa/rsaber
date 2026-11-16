use std::cell::RefCell;

use cgmath::{One, Quaternion, Vector3, Zero};

use crate::asset::AssetManagerRc;
use crate::output::OutputDeviceRc;
use crate::render::model::{Color, InstPhongColorBuf, InstShaderImplType, InstShaderType, Mesh, Model, ModelFactory, ModelHandle, Obj, PhongParam};
use crate::ui::UIManagerRc;

pub const SABER_DIR: Vector3<f32> = Vector3::new(0.0, 0.0, 1.0); // Saber direction in case of neutral/identity rotation, normalized.
pub const SABER_LEN: f32 = 1.0; // [m]

pub enum SaberVisibility {
    Hidden,
    Handle,
    HandleRay,
}

pub struct SaberParam {
    handle_color: Color,
    handle_phong_param: PhongParam,
    ray_color: Color,
    ray_phong_param: PhongParam,
}

impl SaberParam {
    pub fn new(handle_color: &Color, handle_phong_param: &PhongParam, ray_color: &Color, ray_phong_param: &PhongParam) -> Self {
        Self {
            handle_color: *handle_color,
            handle_phong_param: *handle_phong_param,
            ray_color: *ray_color,
            ray_phong_param: *ray_phong_param,
        }
    }
}

impl ModelFactory for SaberParam {
    type Model = Saber;

    fn get_mesh(asset_mgr: AssetManagerRc, output_device: OutputDeviceRc) -> Mesh {
        Obj::open(asset_mgr, output_device, "saber", &[
            ("handle", &InstShaderType::PhongColor), // 0
            ("ray", &InstShaderType::PhongColor), // 1
        ])
    }

    fn create(self, handle: ModelHandle, _output_device: OutputDeviceRc, _inst_sh_impls: &mut [InstShaderImplType], _ui_manager: UIManagerRc) -> Self::Model {
        Saber::new(self, handle)
    }
}

pub struct Saber {
    param: SaberParam,
    handle: ModelHandle,
    inner: RefCell<Inner>,
}

struct Inner {
    pos: Vector3<f32>,
    rot: Quaternion<f32>,
}

impl Saber {
    fn new(param: SaberParam, handle: ModelHandle) -> Self {
        Self {
            param,
            handle,
            inner: RefCell::new(Inner {
                pos: Vector3::zero(),
                rot: Quaternion::one(),
            }),
        }
    }

    pub fn set_visible(&self, visibility: SaberVisibility) {
        let (handle, ray) = match visibility {
            SaberVisibility::Hidden => (false, false),
            SaberVisibility::Handle => (true, false),
            SaberVisibility::HandleRay => (true, true),
        };

        self.handle.set_visible(0, handle);
        self.handle.set_visible(1, ray);
    }

    pub fn set_pos(&self, pos: &Vector3<f32>) {
        self.inner.borrow_mut().pos = *pos;
    }

    pub fn set_rot(&self, rot: &Quaternion<f32>) {
        self.inner.borrow_mut().rot = *rot;
    }
}

impl Model for Saber {
    fn fill_phong_color(&self, inst_index: u16) -> InstPhongColorBuf {
        let (color, phong_param) = match inst_index {
            0 => (&self.param.handle_color, &self.param.handle_phong_param),
            1 => (&self.param.ray_color, &self.param.ray_phong_param),
            _ => panic!("Unknown inst_index"),
        };

        let inner = self.inner.borrow();
        InstPhongColorBuf::fill(color, phong_param, &Vector3::new(1.0, 1.0, 1.0), &inner.rot, &inner.pos)
    }
}
