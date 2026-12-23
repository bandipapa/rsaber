use std::cell::RefCell;
use std::rc::Rc;

use glam::{Mat3, Mat4, Vec3};
use glam::camera::rh::view::look_to_mat4;
use wgpu::{CompositeAlphaMode, CurrentSurfaceTexture, Device, DeviceDescriptor, Instance, InstanceDescriptor, PresentMode, Queue, RequestAdapterOptions, Surface, SurfaceColorSpace, SurfaceConfiguration, SurfaceTarget, SurfaceTexture, TextureUsages, TextureView};

use crate::config::OutputConfig;
use crate::output::{DEPTH_FORMAT, FAR_Z, NEAR_Z, Frame, OutputDevice, OutputDeviceRc, OutputInfo, ViewMat, get_default_features, get_default_limits, get_sample_counts};
use crate::util::deg;

type OutputViewMat = ViewMat;

const FOVY: f32 = deg(45.0);

pub struct WindowOutput {
    device: Device,
    queue: Queue,
    surface: Surface<'static>,
    output_device: OutputDeviceRc,
    inner: RefCell<Inner>,
}

struct Inner { // TODO: We have only a single field, keep struct?
    surface_config: SurfaceConfiguration,
}

impl WindowOutput {
    // Do not include any winit dependency into WindowOutput.

    pub async fn new(instance_desc: InstanceDescriptor, surface_target: SurfaceTarget<'static>) -> Self {
        let instance = Instance::new(instance_desc);
        let surface = instance.create_surface(surface_target).expect("Unable to create render surface");

        let adapter_opt = RequestAdapterOptions {
            power_preference: Default::default(),
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        };
        let adapter = instance.request_adapter(&adapter_opt).await.expect("Unable to request adapter");

        let features = get_default_features();
        let limits = get_default_limits();

        let device_desc = DeviceDescriptor {
            required_features: features,
            required_limits: limits,
            ..Default::default()
        };
        let (device, queue) = adapter.request_device(&device_desc).await.expect("Unable to request device");

        let adapter_info = device.adapter_info();
        let diags = vec![
            format!("Adapter: {}", adapter_info.name),
            format!("Driver: {}/{}", adapter_info.driver, adapter_info.driver_info),
        ];

        let surface_caps = surface.get_capabilities(&adapter);
        let color_format = *surface_caps.formats.iter().find(|format| format.has_srgb_suffix()).expect("Missing sRGB texture format");

        let sample_counts = get_sample_counts(&adapter, color_format);

        let surface_config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format: color_format,
            color_space: SurfaceColorSpace::Auto,
            width: 0,
            height: 0,
            present_mode: PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: CompositeAlphaMode::Opaque,
            view_formats: vec![],
        };

        let output_info = OutputInfo::new(color_format, DEPTH_FORMAT, 1, sample_counts, Vec::new(), diags);
        let output_device = Rc::new(OutputDevice::new(&device, &queue, output_info, Self::configure));

        Self {
            device,
            queue,
            surface,
            output_device,
            inner: RefCell::new(Inner {
                surface_config,
            })
        }
    }

    pub fn get_output_device(&self) -> OutputDeviceRc {
        Rc::clone(&self.output_device)
    }

    pub fn set_resolution(&self, width: u32, height: u32) {
        assert!(width > 0 && height > 0);

        // Setup surface.

        let mut inner = self.inner.borrow_mut();

        inner.surface_config.width = width;
        inner.surface_config.height = height;

        self.surface.configure(&self.device, &inner.surface_config);
    }

    pub fn begin(&self, cam_pos: &Vec3, cam_dir: &Vec3) -> WindowBegin {
        let inner = self.inner.borrow();
        
        let surface_texture = match self.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(surface_texture) => surface_texture,
            CurrentSurfaceTexture::Occluded | CurrentSurfaceTexture::Timeout => return WindowBegin::Skip,
            CurrentSurfaceTexture::Suboptimal(_) | CurrentSurfaceTexture::Lost | CurrentSurfaceTexture::Outdated => return WindowBegin::ResizeNeeded,
            _ => panic!("Surface error"),
        };

        // Calculate view matrix.

        let surface_config = &inner.surface_config;
        let aspect = surface_config.width as f32 / surface_config.height as f32;
        
        let cam_m = look_to_mat4(*cam_pos, *cam_dir, Vec3::Z); // my -> rh
        let proj_m = perspective(aspect, FOVY, NEAR_Z, FAR_Z); // rh -> lh
        let view_m = proj_m * cam_m;

        // Calculate inverse. I hope transpose is faster than cam_m.invert() :).

        let inv_cam_m = Mat3::from_cols(cam_m.x_axis.truncate(), cam_m.y_axis.truncate(), cam_m.z_axis.truncate()).transpose();
        
        let frame = WindowFrame::new(&self.queue, surface_texture, view_m.to_cols_array_2d(), *cam_pos, inv_cam_m, aspect);
        WindowBegin::Frame(frame)
    }

    fn configure(config: &OutputConfig) {
        assert!(config.get_refresh_rate_opt().is_none());
    }
}

pub enum WindowBegin {
    Skip,
    ResizeNeeded,
    Frame(WindowFrame),
}

pub struct WindowFrame {
    queue: Queue,
    surface_texture: SurfaceTexture,
    color_view: TextureView,
    view_m: OutputViewMat,
    cam_pos: Vec3,
    inv_cam_m: Mat3,
    aspect: f32,
}

impl WindowFrame {
    fn new(queue: &Queue, surface_texture: SurfaceTexture, view_m: OutputViewMat, cam_pos: Vec3, inv_cam_m: Mat3, aspect: f32) -> Self {
        let color_view = surface_texture.texture.create_view(&Default::default());

        Self {
            queue: queue.clone(),
            surface_texture,
            color_view,
            view_m,
            cam_pos,
            inv_cam_m,
            aspect,
        }
    }

    pub fn raycast(&self, x: f32, y: f32) -> Vec3 {
        // For raycasting theory, see:
        // - https://antongerdelan.net/opengl/raycasting.html
        // - https://www.youtube.com/watch?v=lj5hx6pa_jE

        let tan_half_fovy = (FOVY / 2.0).tan();

        let dir = self.inv_cam_m * Vec3::new(x * self.aspect * tan_half_fovy, y * tan_half_fovy, -1.0);
        dir.normalize()
    }
}

impl Frame for WindowFrame {
    fn get_color_view(&self) -> &TextureView {
        &self.color_view
    }

    fn get_cam_pos(&self) -> &Vec3 {
        &self.cam_pos
    }

    fn get_view_m(&self) -> &[u8] {
        bytemuck::cast_slice(&self.view_m)
    }

    fn end(self) {
        self.queue.present(self.surface_texture);
    }
}

fn perspective(aspect: f32, fovy: f32, near: f32, far: f32) -> Mat4 {
    // Calculate projection matrix suitable for wgpu NDC: (-1, -1, 0) ... (1, 1, 1).
    // Taken from nalgebra-glm->perspective_rh_zo.
    // The matrix has been tweaked for Reverse-Z.

    let tan_half_fovy = (fovy / 2.0).tan();

    Mat4::from_cols_array(&[
        1.0 / (aspect * tan_half_fovy), 0.0, 0.0, 0.0,
        0.0, 1.0 / tan_half_fovy, 0.0, 0.0,
        0.0, 0.0, near / (far - near), -1.0,
        0.0, 0.0, (far * near) / (far - near), 0.0
    ])
}
