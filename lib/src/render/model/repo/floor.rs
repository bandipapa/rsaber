use std::cell::RefCell;

use cgmath::{One, Quaternion, Vector3, Zero};

use crate::asset::AssetManagerRc;
use crate::output::OutputDeviceRc;
use crate::render::model::{Color, InstGridBuf, InstShaderImplType, InstShaderType, Mesh, MeshData, Model, ModelFactory, ModelHandle, Submesh, get_default_primitive_state};
use crate::ui::UIManagerRc;

pub struct FloorParam {
    color: Color,
    div: (u32, u32),
}

impl FloorParam {
    pub fn new(color: &Color, div_x: u32, div_y: u32) -> Self {
        assert!(div_x > 0 && div_y > 0);

        Self {
            color: *color,
            div: (div_x, div_y),
        }
    }    
}

impl ModelFactory for FloorParam {
    type Model = Floor;

    fn get_mesh(_asset_mgr: AssetManagerRc, _output_device: OutputDeviceRc) -> Mesh {
        let submesh = Submesh::new(0, 6, 0, get_default_primitive_state(), InstShaderType::Grid); // 0

        let submeshes = Box::from([submesh]);

        Mesh::new(MeshData::Builtin, submeshes)
    }

    fn create(self, handle: ModelHandle, _output_device: OutputDeviceRc, _inst_sh_impls: &mut [InstShaderImplType], _ui_manager: UIManagerRc) -> Self::Model {
        Floor::new(self, handle)
    }
}

pub struct Floor {
    param: FloorParam,
    handle: ModelHandle,
    inner: RefCell<Inner>,
}

struct Inner {
    scale: (f32, f32),
    pos: Vector3<f32>,
}

impl Floor {
    fn new(param: FloorParam, handle: ModelHandle) -> Self {
        Self {
            param,
            handle,
            inner: RefCell::new(Inner {
                scale: (1.0, 1.0),
                pos: Vector3::zero(),
            }),
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.handle.set_visible(0, visible);
    }

    pub fn set_scale(&self, scale_x: f32, scale_y: f32) {
        self.inner.borrow_mut().scale = (scale_x, scale_y);
    }

    pub fn set_pos(&self, pos: &Vector3<f32>) {
        self.inner.borrow_mut().pos = *pos;
    }
}

impl Model for Floor {
    fn fill_grid(&self, inst_index: u16) -> InstGridBuf {
        assert!(inst_index == 0);

        let inner = self.inner.borrow();
        InstGridBuf::fill(&self.param.color, &self.param.div, &Vector3::new(inner.scale.0, inner.scale.1, 1.0), &Quaternion::one(), &inner.pos)
    }
}
