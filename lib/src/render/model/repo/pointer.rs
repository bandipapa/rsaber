use std::cell::RefCell;

use glam::{Quat, Vec3};
use wgpu::PrimitiveTopology;

use crate::asset::AssetManagerRc;
use crate::output::OutputDeviceRc;
use crate::render::model::{Color, InstShaderImplType, InstShaderType, InstPointerBuf, Mesh, MeshData, Model, ModelFactory, ModelHandle, Submesh, SABER_DIR, get_default_primitive_state};
use crate::ui::UIManagerRc;

pub struct PointerParam {
    color: Color,
}

impl PointerParam {
    pub fn new(color: &Color) -> Self {
        Self {
            color: *color,
        }
    }    
}

impl ModelFactory for PointerParam {
    type Model = Pointer;

    fn get_mesh(_asset_mgr: AssetManagerRc, _output_device: OutputDeviceRc) -> Mesh {
        let mut primitive_state = get_default_primitive_state();
        primitive_state.topology = PrimitiveTopology::LineList;

        let submesh = Submesh::new(0, 2, 0, primitive_state, InstShaderType::Pointer); // 0

        let submeshes = Box::from([submesh]);

        Mesh::new(MeshData::Builtin, submeshes)
    }

    fn create(self, handle: ModelHandle, _output_device: OutputDeviceRc, _inst_sh_impls: &mut [InstShaderImplType], _ui_manager: UIManagerRc) -> Self::Model {
        Pointer::new(self, handle)
    }
}

pub struct Pointer {
    param: PointerParam,
    handle: ModelHandle,
    inner: RefCell<Inner>,    
}

struct Inner {
    scale: f32,
    pos: Vec3,
    rot: Quat,
}

impl Pointer { // TODO: would be nice if we can integrate this one to saber model
    fn new(param: PointerParam, handle: ModelHandle) -> Self {
        Self {
            param,
            handle,
            inner: RefCell::new(Inner {
                scale: 1.0,
                pos: Vec3::ZERO,
                rot: Quat::IDENTITY,
            }),
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.handle.set_visible(0, visible);
    }

    pub fn set_scale(&self, scale: f32) {
        self.inner.borrow_mut().scale = scale;
    }

    pub fn set_pos(&self, pos: &Vec3) {
        self.inner.borrow_mut().pos = *pos;
    }

    pub fn set_rot(&self, rot: &Quat) {
        self.inner.borrow_mut().rot = *rot;
    }
}

impl Model for Pointer {
    fn fill_pointer(&self, inst_index: u16) -> InstPointerBuf {
        assert!(inst_index == 0);

        let inner = self.inner.borrow();
        let scale = SABER_DIR * inner.scale;
        InstPointerBuf::fill(&self.param.color, &scale, &inner.rot, &inner.pos)
    }
}
