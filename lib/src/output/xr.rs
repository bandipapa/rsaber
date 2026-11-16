use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::CString;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ash::vk::Handle;
use cgmath::{Angle, Deg, Matrix4, Quaternion, Rad, Rotation3, Vector2, Vector3, Zero};
use wgpu::{DeviceDescriptor, Extent3d, Features, Instance, TextureDescriptor, TextureDimension, TextureFormat, TextureUsages, TextureView};

#[cfg(target_os = "android")]
use android_activity::AndroidApp;

use crate::{APP_NAME, APP_VERSION_MAJOR, APP_VERSION_MINOR, APP_VERSION_PATCH, Main};
use crate::config::OutputConfig;
use crate::scene::{SceneInput, ScenePose, ScenePoseScroll};
use crate::output::{DEPTH_FORMAT, NEAR_Z, FAR_Z, Frame, OutputDevice, OutputDeviceRc, OutputInfo, ViewMat, get_default_features, get_default_limits, get_sample_counts};

#[cfg(feature = "diag")]
use crate::diagdata::DiagData;

type OutputViewMat = [ViewMat; 2];

const XR_VALVE_FRAME_CONTROLLER_INTERACTION_EXTENSION_NAME: &[u8] = b"XR_VALVE_frame_controller_interaction\0"; // See https://partner.steamgames.com/doc/steamframe/engines/custom .

const WGPU_FORMATS: [TextureFormat; 2] = [TextureFormat::Bgra8UnormSrgb, TextureFormat::Rgba8UnormSrgb];
const NOTRUNNING_SLEEP: f32 = 0.1; // [s]
const MY_TO_OPENXR_M: Matrix4<f32> = Matrix4::new( // my -> openxr
    1.0, 0.0, 0.0, 0.0,
    0.0, 0.0, -1.0, 0.0,
    0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 0.0, 1.0
);
const SCROLL_SPEED: f32 = 1000.0; // [pixels/s]

const VENDOR_ID_META: u32 = 0x2833;
const VENDOR_ID_VALVE: u32 = 0x28de;

pub struct XROutput {
    color_views: Box<[TextureView]>,
    width: u32,
    height: u32,
    #[cfg(feature = "diag")]
    xr_system_prop: openxr::SystemProperties,
    xr_session: openxr::Session<openxr::Vulkan>,
    output_device: OutputDeviceRc,
    inner: RefCell<Inner>,
    xr_space: openxr::Space,
    xr_action_set: openxr::ActionSet,
    xr_left_space: openxr::Space,
    xr_right_space: openxr::Space,
    xr_left_click: openxr::Action<bool>,
    xr_right_click: openxr::Action<bool>,
    xr_left_scroll: XRScroll,
    xr_right_scroll: XRScroll,
    xr_left_haptic: openxr::Action<openxr::Haptic>,
    xr_right_haptic: openxr::Action<openxr::Haptic>,
    xr_inst: openxr::Instance,
}

struct Inner {
    state: State,
    event_buf: openxr::EventDataBuffer,
    origin_opt: Option<Origin>,
    prev_ts_opt: Option<Instant>,
    xr_waiter: openxr::FrameWaiter,
    xr_stream: openxr::FrameStream<openxr::Vulkan>,
    xr_swapchain: openxr::Swapchain<openxr::Vulkan>,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Stopped,
    Ready,
    Visible,
    Focused,
    Exit,
}

struct Origin {
    pos: Vector3<f32>,
    rot: Quaternion<f32>,
}

#[expect(clippy::large_enum_variant)]
enum Begin<'a> {
    NoRender,
    Frame((XRFrame<'a>, Option<XRPose>, Option<XRPose>)),
}

struct XRScroll {
    x: openxr::Action<f32>,
    y: openxr::Action<f32>,
}

#[expect(non_camel_case_types)]
enum XRHardware {
    Generic,
    Oculus_Quest2,
    Sony_PlayStationVR2,
    // TODO: Do we need tweaks for Valve_SteamFrame?
}

impl XROutput {
    pub fn new<T: openxr::PlatformInfo>(xr_entry: openxr::Entry, xr_platform_info: &T) -> Self {
        // This code is based on:
        // - https://openxr-tutorial.com/index.html
        // - https://github.com/rust-mobile/rust-android-examples/blob/main/na-openxr-wgpu/src/lib.rs
        // - https://github.com/philpax/wgpu-openxr-example
        // TODO: Implement (Eye-Tracked) Foveated Rendering.

        let app_version_major: u8 = APP_VERSION_MAJOR.parse().unwrap();
        let app_version_minor: u8 = APP_VERSION_MINOR.parse().unwrap();
        let app_version_patch: u8 = APP_VERSION_PATCH.parse().unwrap();

        let app_version = (app_version_major as u32) << 24 | (app_version_minor as u32) << 16 | app_version_patch as u32;

        let wgpu_hal_flags = wgpu::InstanceFlags::default();

        // Use fullly qualified names for Vulkan/OpenXR, since they have
        // similar named structs.

        // Load Vulkan.

        let vk_entry = unsafe { ash::Entry::load() }.expect("Unable to load Vulkan");
        let drop_guard = Arc::new(Mutex::new(DropGuard::new(vk_entry.clone())));

        // Create OpenXR instance:
        // - Don't let OpenXR to create vulkan instance and device (khr_vulkan_enable2).
        // - Instead, we create it manually (khr_vulkan_enable), since we need to tell
        //   wgpu which extensions are actually enabled.
        
        let xr_app_info = openxr::ApplicationInfo {
            application_name: APP_NAME,
            application_version: app_version,
            engine_name: APP_NAME,
            engine_version: app_version,
            ..Default::default()
        };

        let xr_ext_avail = xr_entry.enumerate_extensions().expect("Unable to query OpenXR extensions");

        let mut xr_ext = openxr::ExtensionSet::default();
        xr_ext.khr_vulkan_enable = true;

        if xr_ext_avail.fb_display_refresh_rate {
            xr_ext.fb_display_refresh_rate = true;
        }

        // For the time being, OpenXR rust binding doesn't support Steam Frame interaction
        // profile extension natively, so we have to use ExtensionSet->other.
        // TODO: On openxr upgrade, check if it is supporting extension.

        if let Some(ext_name) = xr_ext_avail.other.iter().find(|ext_name| *ext_name == XR_VALVE_FRAME_CONTROLLER_INTERACTION_EXTENSION_NAME) {
            xr_ext.other.push(ext_name.to_vec());
        }

        #[cfg(target_os = "android")]
        {
            xr_ext.khr_android_create_instance = true;
        }

        let xr_inst = xr_entry.create_instance(&xr_app_info, &xr_ext, &[], xr_platform_info).expect("Unable to create OpenXR instance");
        let xr_system = xr_inst.system(openxr::FormFactor::HEAD_MOUNTED_DISPLAY).expect("OpenXR system() failed, make sure the headset is connected");

        // TODO: Use array/hashmap to search for tweaks.
        let xr_system_prop = xr_inst.system_properties(xr_system).expect("OpenXR system_properties() failed");
        let xr_hardware = if xr_system_prop.vendor_id == VENDOR_ID_META && xr_system_prop.system_name == "Oculus Quest2" {
            XRHardware::Oculus_Quest2
        } else if xr_system_prop.vendor_id == VENDOR_ID_VALVE && xr_system_prop.system_name == "SteamVR/OpenXR : playstation_vr2" {
            XRHardware::Sony_PlayStationVR2
        } else {
            XRHardware::Generic
        };

        // Check Vulkan/OpenXR compatibility.

        let xr_gfx_req = xr_inst.graphics_requirements::<openxr::Vulkan>(xr_system).expect("OpenXR graphics_requirements() failed");
        let vk_version = unsafe { vk_entry.try_enumerate_instance_version() }.expect("Vulkan try_enumerate_instance_version() failed").unwrap_or(ash::vk::API_VERSION_1_0);
        let vk_version_conv = openxr::Version::new(ash::vk::api_version_major(vk_version).try_into().unwrap(), ash::vk::api_version_minor(vk_version).try_into().unwrap(), ash::vk::api_version_patch(vk_version));

        // TODO: versions on my system: vk_version_conv = 1.4.309, xr_gfx_req.max_api_version_supported = 1.2.0
        // So at the moment, don't check for max_api_version_supported.

        if vk_version_conv < xr_gfx_req.min_api_version_supported {
            panic!("Vulkan version {} mismatch, OpenXR min supported version = {}", vk_version_conv, xr_gfx_req.min_api_version_supported);
        }

        // Create Vulkan instance:
        // - Query wgpu required extensions.
        // - Query OpenXR required extensions.

        let vk_app_name = CString::new(APP_NAME).unwrap();

        let vk_app_info = ash::vk::ApplicationInfo::default()
            .application_name(&vk_app_name)
            .application_version(app_version)
            .engine_name(&vk_app_name)
            .engine_version(app_version);

        let wgpu_exts = wgpu::hal::vulkan::Instance::desired_extensions(&vk_entry, vk_version, wgpu_hal_flags).expect("wgpu desired_extensions() failed").into_iter().map(|s| s.to_str().unwrap());
        let xr_exts_str = xr_inst.vulkan_legacy_instance_extensions(xr_system).expect("OpenXR vulkan_legacy_instance_extensions() failed");
        let xr_exts = xr_exts_str.split_ascii_whitespace();

        let exts: HashSet<_> = HashSet::from_iter(wgpu_exts.chain(xr_exts)); // Deduplicate.
        let exts_c: Box<[_]> = exts.into_iter().map(|s| CString::new(s).unwrap()).collect();
        let exts_c_ptr: Box<[_]> = exts_c.iter().map(|s| s.as_ptr()).collect();

        let vk_inst_create_info = ash::vk::InstanceCreateInfo::default()
            .application_info(&vk_app_info)
            .enabled_extension_names(&exts_c_ptr);

        let vk_inst = unsafe { vk_entry.create_instance(&vk_inst_create_info, None) }.expect("Unable to create Vulkan instance");
        drop_guard.lock().unwrap().set_vk_inst(vk_inst.clone());

        // Get suitable Vulkan physical device.

        let vk_phys_dev_handle = unsafe { xr_inst.vulkan_graphics_device(xr_system, vk_inst.handle().as_raw() as _) }.expect("OpenXR vulkan_graphics_device() failed");
        let vk_phys_dev = ash::vk::PhysicalDevice::from_raw(vk_phys_dev_handle as _);

        // Find graphics queue.

        let vk_queue_families = unsafe { vk_inst.get_physical_device_queue_family_properties(vk_phys_dev) };
        let vk_queue_family_index = vk_queue_families
            .into_iter()
            .enumerate()
            .find_map(|(family_index, family)| {
                if family.queue_flags.contains(ash::vk::QueueFlags::GRAPHICS) {
                    Some(family_index.try_into().unwrap())
                } else {
                    None
                }
            })
            .expect("Unable to find suitable graphics queue");

        let vk_queue_create_info = ash::vk::DeviceQueueCreateInfo::default()
            .queue_family_index(vk_queue_family_index)
            .queue_priorities(&[1.0]);
        let vk_queue_create_infos = [vk_queue_create_info];

        // Init wgpu.

        let wgpu_hal_exts: Vec<_> = exts_c.into_iter().map(|s| Box::leak(Box::new(s)).as_c_str()).collect(); // TODO: How to do it without leak?

        cfg_select! {
            target_os = "android" => {
                let android_sdk_version = AndroidApp::sdk_version().try_into().unwrap();
            },
            _ => {
                let android_sdk_version = 0;
            },
        }

        // Dummy closure is created to hold drop_guard.

        let drop_callback: Option<wgpu::hal::DropCallback> = {
            let drop_guard = Arc::clone(&drop_guard);
            Some(Box::new(move || { let _ = Arc::strong_count(&drop_guard); }))
        };
        let wgpu_hal_inst = unsafe { wgpu::hal::vulkan::Instance::from_raw(vk_entry, vk_inst.clone(), vk_version, android_sdk_version, None, wgpu_hal_exts, wgpu_hal_flags, Default::default(), false, wgpu::wgt::VulkanSwapchainKind::Native, None, drop_callback) }.expect("wgpu from_raw() failed");
        let wgpu_hal_adapter = wgpu_hal_inst.expose_adapter(vk_phys_dev).expect("wgpu expose_adapter() failed");

        // Create Vulkan device:
        // - Query wgpu required extensions.
        // - Query OpenXR required extensions.

        let wgpu_features = get_default_features() | Features::MULTIVIEW | Features::MULTISAMPLE_ARRAY;

        let wgpu_exts = wgpu_hal_adapter.adapter.required_device_extensions(wgpu_features).into_iter().map(|s| s.to_str().unwrap());
        let xr_exts_str = xr_inst.vulkan_legacy_device_extensions(xr_system).expect("OpenXR vulkan_legacy_device_extensions() failed");
        let xr_exts = xr_exts_str.split_ascii_whitespace();

        let mut exts: HashSet<_> = HashSet::from_iter(wgpu_exts.chain(xr_exts)); // Deduplicate.
        exts.insert(ash::khr::multiview::NAME.to_str().unwrap()); // TODO: Why do we need it to put multiview into exts, since we have it in wgpu_features?
        let exts_c: Box<[_]> = exts.iter().map(|s| CString::new(*s).unwrap()).collect();
        let exts_c_ptr: Box<[_]> = exts_c.iter().map(|s| s.as_ptr()).collect();

        let vk_dev_create_info = ash::vk::DeviceCreateInfo::default()
            .queue_create_infos(&vk_queue_create_infos)
            .enabled_extension_names(&exts_c_ptr);

        let wgpu_phys_exts: Box<[_]> = exts_c.into_iter().map(|s| Box::leak(Box::new(s)).as_c_str()).collect(); // TODO: How to do it without leak?
        let mut wgpu_phys_features = wgpu_hal_adapter.adapter.physical_device_features(&wgpu_phys_exts, wgpu_features);
        let vk_dev_create_info2 = wgpu_phys_features.add_to_device_create(vk_dev_create_info);

        let vk_dev = unsafe { vk_inst.create_device(vk_phys_dev, &vk_dev_create_info2, None) }.expect("Vulkan create_device() failed");
        drop_guard.lock().unwrap().set_vk_dev(vk_dev.clone());

        // Create OpenXR session.

        let xr_session_create_info = openxr::vulkan::SessionCreateInfo {
            instance: vk_inst.handle().as_raw() as _,
            physical_device: vk_phys_dev_handle,
            device: vk_dev.handle().as_raw() as _,
            queue_family_index: vk_queue_family_index,
            queue_index: 0,
        };

        let (xr_session, xr_waiter, xr_stream) = unsafe { xr_inst.create_session_with_guard::<openxr::Vulkan>(xr_system, &xr_session_create_info, Box::new(Arc::clone(&drop_guard))) }.expect("Unable to create OpenXR session");

        // Query display refresh rates.

        let mut refresh_rates = Vec::new();

        if xr_ext.fb_display_refresh_rate {
            refresh_rates = xr_session.enumerate_display_refresh_rates().expect("Unable to query display refresh rates");
        }

        // Query color formats.

        let xr_formats = xr_session.enumerate_swapchain_formats().expect("OpenXR enumerate_swapchain_formats() failed");
        let mut format_info = None;

        for xr_format in xr_formats { // TODO: how to figure out wgpu TextureFormat from raw format?
            format_info = WGPU_FORMATS.iter().find_map(|wgpu_format| {
                if wgpu_hal_adapter.adapter.texture_format_as_raw(*wgpu_format).as_raw() == xr_format as i32 {
                    Some((xr_format, *wgpu_format))
                } else {
                    None
                }
            });

            if format_info.is_some() {
                break;
            }
        }

        let format_info = format_info.expect("Unable to select swapchain format");
        let color_format = format_info.1;

        // Create wgpu device.

        // Dummy closure is created to hold drop_guard.

        let drop_callback: Option<wgpu::hal::DropCallback> = {
            let drop_guard = Arc::clone(&drop_guard);
            Some(Box::new(move || { let _ = Arc::strong_count(&drop_guard); }))
        };
        let wgpu_hal_dev = unsafe { wgpu_hal_adapter.adapter.device_from_raw(vk_dev.clone(), drop_callback, &wgpu_phys_exts, wgpu_features, &Default::default(), &Default::default(), vk_queue_family_index, 0) }.expect("wgpu device_from_raw() failed");
        
        let wgpu_inst = unsafe { Instance::from_hal::<wgpu::hal::vulkan::Api>(wgpu_hal_inst) };
        let wgpu_adapter = unsafe { wgpu_inst.create_adapter_from_hal(wgpu_hal_adapter) };

        let mut wgpu_limits = get_default_limits();
        wgpu_limits.max_multiview_view_count = 2;

        let device_desc = DeviceDescriptor {
            required_features: wgpu_features,
            required_limits: wgpu_limits,
            ..Default::default()
        };
        let (device, queue) = unsafe { wgpu_adapter.create_device_from_hal(wgpu_hal_dev, &device_desc) }.expect("wgpu create_device_from_hal() failed");

        let adapter_info = device.adapter_info();
        let diags = vec![
            format!("Adapter: {}", adapter_info.name),
            format!("Driver: {}/{}", adapter_info.driver, adapter_info.driver_info),
            format!("XR: {:x}/{:x}/{}", xr_system_prop.system_id.into_raw(), xr_system_prop.vendor_id, xr_system_prop.system_name),
        ];

        // Setup swapchain.

        let xr_views = xr_inst.enumerate_view_configuration_views(xr_system, openxr::ViewConfigurationType::PRIMARY_STEREO).expect("OpenXR enumerate_view_configuration_views() failed");
        assert!(xr_views.len() == 2); // Make sure we have stereo configuration.
        assert!(xr_views[0] == xr_views[1]);

        let mut width = xr_views[0].recommended_image_rect_width;
        let mut height = xr_views[0].recommended_image_rect_height;

        match xr_hardware {
            XRHardware::Oculus_Quest2 => {
                // Tweak Quest 2 resolution from default (1440x1584) to maximum.

                width = 1832;
                height = 1920;
            },
            XRHardware::Sony_PlayStationVR2 => {
                // Tweak view size, since OpenXR reported values are incorrect:
                // - recommended_image_rect_width: 4080
                // - recommended_image_rect_height: 4160

                width = 2000;
                height = 2040;
            },
            _ => (),
        }
        
        let xr_swapchain_create_info = openxr::SwapchainCreateInfo {
            create_flags: openxr::SwapchainCreateFlags::EMPTY,
            usage_flags: openxr::SwapchainUsageFlags::COLOR_ATTACHMENT,
            format: format_info.0,
            sample_count: 1,
            width,
            height,
            face_count: 1,
            array_size: 2,
            mip_count: 1,
        };

        let xr_swapchain = xr_session.create_swapchain(&xr_swapchain_create_info).expect("OpenXR create_swapchain() failed");
        let xr_swapchain_imgs = xr_swapchain.enumerate_images().expect("OpenXR enumerate_images() failed");

        let wgpu_color_descr_hal = wgpu::hal::TextureDescriptor {
            label: None,
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 2,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: color_format,
            usage: wgpu::wgt::TextureUses::COLOR_TARGET,
            memory_flags: wgpu::hal::MemoryFlags::empty(),
            view_formats: vec![],
            texture_binding_view_dimension: None,
        };

        let wgpu_color_descr = TextureDescriptor {
            label: None,
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 2,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: color_format,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        };

        let wgpu_hal_dev = unsafe { device.as_hal::<wgpu::hal::vulkan::Api>().unwrap() };

        let color_views = xr_swapchain_imgs.into_iter().map(|texture_raw| {
            let texture_handle = ash::vk::Image::from_raw(texture_raw);
            let texture_hal = unsafe { wgpu_hal_dev.texture_from_raw(texture_handle, &wgpu_color_descr_hal, Some(Box::new(|| {})), wgpu::hal::vulkan::TextureMemory::External) }; // Don't take ownership of the texture. // TODO: use dropguard?
            let texture = unsafe { device.create_texture_from_hal::<wgpu::hal::vulkan::Api>(texture_hal, &wgpu_color_descr, wgpu::wgt::TextureUses::UNINITIALIZED, false) };
            texture.create_view(&Default::default())
        }).collect();

        let sample_counts = get_sample_counts(&wgpu_adapter, color_format);

        // Setup input.

        let xr_space = xr_session.create_reference_space(openxr::ReferenceSpaceType::STAGE, openxr::Posef::IDENTITY).expect("OpenXR create_reference_space() failed");

        let xr_action_set = xr_inst.create_action_set("input", "Input", 0).expect("OpenXR create_action_set() failed");

        let xr_left_action = xr_action_set.create_action::<openxr::Posef>("left_hand", "Left Hand", &[]).expect("OpenXR create_action() failed");
        let xr_right_action = xr_action_set.create_action::<openxr::Posef>("right_hand", "Right Hand", &[]).expect("OpenXR create_action() failed");

        let xr_left_click = xr_action_set.create_action::<bool>("left_click", "Left Click", &[]).expect("OpenXR create_action() failed");
        let xr_right_click = xr_action_set.create_action::<bool>("right_click", "Right Click", &[]).expect("OpenXR create_action() failed");

        let xr_left_scroll_x = xr_action_set.create_action::<f32>("left_scroll_x", "Left Scroll X", &[]).expect("OpenXR create_action() failed");
        let xr_left_scroll_y = xr_action_set.create_action::<f32>("left_scroll_y", "Left Scroll Y", &[]).expect("OpenXR create_action() failed");
        let xr_right_scroll_x = xr_action_set.create_action::<f32>("right_scroll_x", "Right Scroll X", &[]).expect("OpenXR create_action() failed");
        let xr_right_scroll_y = xr_action_set.create_action::<f32>("right_scroll_y", "Right Scroll Y", &[]).expect("OpenXR create_action() failed");

        let xr_left_haptic = xr_action_set.create_action::<openxr::Haptic>("left_haptic", "Left Haptic", &[]).expect("OpenXR create_action() failed");
        let xr_right_haptic = xr_action_set.create_action::<openxr::Haptic>("right_haptic", "Right Haptic", &[]).expect("OpenXR create_action() failed");

        // Register known interaction profiles.

        let xr_left_hand = "/user/hand/left";
        let xr_right_hand = "/user/hand/right";

        let mut xr_ok = false;

        for (interaction_profile, aim, click, scroll_opt, haptic) in [ // TODO: use const structs here
            // Generic
            (
                "/khr/simple_controller",
                "/input/aim/pose",
                "/input/select/click",
                None,
                "/output/haptic",
            ),

            // Oculus_Quest2
            // Sony_PlayStationVR2: SteamVR PSVR2: It doesn't have dedicated interaction profile, but it can emulate oculus/touch_controller.
            (
                "/oculus/touch_controller",
                "/input/aim/pose",
                "/input/trigger/value",
                Some(("/input/thumbstick/x", "/input/thumbstick/y")),
                "/output/haptic",
            ),

            // Valve_SteamFrame
            (
                "/valve/frame_controller_valve",
                "/input/aim/pose",
                "/input/trigger/click",
                Some(("/input/thumbstick/x", "/input/thumbstick/y")),
                "/output/haptic",
            ),
        ] {
            let mut interaction_bindings = vec![
                openxr::Binding::new(
                    &xr_left_action,
                    xr_inst.string_to_path(&format!("{}{}", xr_left_hand, aim)).expect("OpenXR string_to_path() failed"),
                ),
                openxr::Binding::new(
                    &xr_right_action,
                    xr_inst.string_to_path(&format!("{}{}", xr_right_hand, aim)).expect("OpenXR string_to_path() failed"),
                ),
                openxr::Binding::new(
                    &xr_left_click,
                    xr_inst.string_to_path(&format!("{}{}", xr_left_hand, click)).expect("OpenXR string_to_path() failed"),
                ),
                openxr::Binding::new(
                    &xr_right_click,
                    xr_inst.string_to_path(&format!("{}{}", xr_right_hand, click)).expect("OpenXR string_to_path() failed"),
                ),
                openxr::Binding::new(
                    &xr_left_haptic,
                    xr_inst.string_to_path(&format!("{}{}", xr_left_hand, haptic)).expect("OpenXR string_to_path() failed"),
                ),
                openxr::Binding::new(
                    &xr_right_haptic,
                    xr_inst.string_to_path(&format!("{}{}", xr_right_hand, haptic)).expect("OpenXR string_to_path() failed"),
                ),
            ];

            if let Some(scroll) = scroll_opt {
                let mut scroll_interaction_bindings = vec![
                    openxr::Binding::new(
                        &xr_left_scroll_x,
                        xr_inst.string_to_path(&format!("{}{}", xr_left_hand, scroll.0)).expect("OpenXR string_to_path() failed"),
                    ),
                    openxr::Binding::new(
                        &xr_left_scroll_y,
                        xr_inst.string_to_path(&format!("{}{}", xr_left_hand, scroll.1)).expect("OpenXR string_to_path() failed"),
                    ),
                    openxr::Binding::new(
                        &xr_right_scroll_x,
                        xr_inst.string_to_path(&format!("{}{}", xr_right_hand, scroll.0)).expect("OpenXR string_to_path() failed"),
                    ),
                    openxr::Binding::new(
                        &xr_right_scroll_y,
                        xr_inst.string_to_path(&format!("{}{}", xr_right_hand, scroll.1)).expect("OpenXR string_to_path() failed"),
                    ),
                ];

                interaction_bindings.append(&mut scroll_interaction_bindings);
            }

            xr_ok |= xr_inst.suggest_interaction_profile_bindings(
                xr_inst.string_to_path(&format!("/interaction_profiles{}", interaction_profile)).expect("OpenXR string_to_path() failed"),
                &interaction_bindings
            ).is_ok();
        }

        if !xr_ok {
            panic!("No supported OpenXR interaction profile found");
        }

        let xr_left_scroll = XRScroll {
            x: xr_left_scroll_x,
            y: xr_left_scroll_y,
        };

        let xr_right_scroll = XRScroll {
            x: xr_right_scroll_x,
            y: xr_right_scroll_y,
        };

        xr_session.attach_action_sets(&[&xr_action_set]).expect("OpenXR attach_action_sets() failed");

        let xr_left_space = xr_left_action.create_space(&xr_session, openxr::Path::NULL, openxr::Posef::IDENTITY).expect("OpenXR create_space() failed");
        let xr_right_space = xr_right_action.create_space(&xr_session, openxr::Path::NULL, openxr::Posef::IDENTITY).expect("OpenXR create_space() failed");

        let have_refresh_rates = !refresh_rates.is_empty();
        let output_info = OutputInfo::new(color_format, DEPTH_FORMAT, 2, sample_counts, refresh_rates, diags);
        let output_device = Rc::new(OutputDevice::new(&device, &queue, output_info, {
            let xr_session = xr_session.clone();

            move |config| Self::configure(config, &xr_session, have_refresh_rates)
        }));

        Self {
            color_views,
            width,
            height,
            #[cfg(feature = "diag")]
            xr_system_prop,
            xr_session,
            output_device,
            inner: RefCell::new(Inner {
                state: State::Stopped,
                event_buf: openxr::EventDataBuffer::new(),
                origin_opt: None, // Recenter on startup.
                prev_ts_opt: None,
                xr_waiter,
                xr_stream,
                xr_swapchain,
            }),
            xr_space,
            xr_action_set,
            xr_left_space,
            xr_right_space,
            xr_left_click,
            xr_right_click,
            xr_left_scroll,
            xr_right_scroll,
            xr_left_haptic,
            xr_right_haptic,
            xr_inst,
        }
    }

    pub fn get_width(&self) -> u32 {
        self.width
    }

    pub fn get_height(&self) -> u32 {
        self.height
    }

    pub fn get_output_device(&self) -> OutputDeviceRc {
        Rc::clone(&self.output_device)
    }

    #[cfg(feature = "diag")]
    pub fn fill_diag_data(&self, diag_data: &mut DiagData) {
        diag_data.set_xr(self.xr_system_prop.system_id.into_raw(), self.xr_system_prop.vendor_id, &self.xr_system_prop.system_name);
    }

    pub fn poll(&self, main: &Main) -> bool {
        // This is a common main loop method, which is shared by all VR targets.

        let inner = &mut *self.inner.borrow_mut();

        let old_state = inner.state;
        assert!(!matches!(old_state, State::Exit)); // Once exited, no more poll is possible.

        self.poll_impl(inner);
        let new_state = inner.state;

        match new_state {
            State::Stopped => {
                thread::sleep(Duration::from_secs_f32(NOTRUNNING_SLEEP));
            },
            State::Ready | State::Visible | State::Focused => {
                match self.begin(inner) {
                    Begin::NoRender => (),
                    Begin::Frame((frame, pose_l_opt, pose_r_opt)) => {
                        let scene_input = SceneInput {
                            pose_l_opt: pose_l_opt.as_ref().map(|pose| pose as &dyn ScenePose),
                            pose_r_opt: pose_r_opt.as_ref().map(|pose| pose as &dyn ScenePose),
                        };

                        main.render(frame, &scene_input);
                    },
                }
            },
            State::Exit => {
                return false;
            },
        }
        
        if old_state != new_state {
            let audio_engine = main.get_audio_engine();

            if matches!(new_state, State::Focused) {
                audio_engine.start();
            } else {
                audio_engine.pause();
            }
        }

        true
    }

    fn poll_impl(&self, inner: &mut Inner) {
        while let Some(event) = self.xr_inst.poll_event(&mut inner.event_buf).expect("OpenXR poll_event() failed") {
            match event {
                openxr::Event::SessionStateChanged(event) => {
                    match event.state() {
                        openxr::SessionState::READY => {
                            self.xr_session.begin(openxr::ViewConfigurationType::PRIMARY_STEREO).expect("OpenXR begin() failed");
                            inner.state = State::Ready;
                        },
                        openxr::SessionState::STOPPING => {
                            self.xr_session.end().expect("OpenXR end() failed");
                            inner.state = State::Stopped;
                        },
                        openxr::SessionState::FOCUSED => {
                            inner.state = State::Focused;
                        },
                        openxr::SessionState::VISIBLE => {
                            inner.state = State::Visible;
                        },
                        openxr::SessionState::EXITING | openxr::SessionState::LOSS_PENDING => {
                            inner.state = State::Exit;
                        },
                        _ => (),
                    }
                },
                openxr::Event::ReferenceSpaceChangePending(_) => {
                    inner.origin_opt = None;
                },
                openxr::Event::InstanceLossPending(_) => {
                    inner.state = State::Exit;
                },
                _ => (),
            }
        }
    }

    fn begin<'a>(&'a self, inner: &'a mut Inner) -> Begin<'a> {
        let xr_stream = &mut inner.xr_stream;

        let frame_state = inner.xr_waiter.wait().expect("OpenXR wait() failed");
        xr_stream.begin().expect("OpenXR begin() failed");

        let display_t = frame_state.predicted_display_time;

        if !frame_state.should_render { // See openxr::SessionState::SYNCHRONIZED.
            xr_stream.end(display_t, openxr::EnvironmentBlendMode::OPAQUE, &[]).expect("OpenXR end() failed");
            return Begin::NoRender;
        }

        // Acquire next image from swapchain.
        // TODO: xr_swapchain.wait_image() can be moved just before output_device.submit(), but whats
        // the performance gain?

        let xr_swapchain = &mut inner.xr_swapchain;
        let color_index = xr_swapchain.acquire_image().expect("OpenXR acquire_image() failed");
        xr_swapchain.wait_image(openxr::Duration::INFINITE).expect("OpenXR wait_image() failed");
        let color_view = self.color_views[color_index as usize].clone();

        // Calculate view matrices.

        let (_, views) = self.xr_session.locate_views(openxr::ViewConfigurationType::PRIMARY_STEREO, display_t, &self.xr_space).expect("OpenXR locate_views() failed");
        assert!(views.len() == 2);

        let mut view_calc_m = [Matrix4::zero(), Matrix4::zero()];
        let mut cam_pos = Vector3::zero();
        let mut yaw = Vector2::zero();

        for (view, view_calc_m_single) in views.iter().zip(view_calc_m.iter_mut()) {
            let pose = view.pose;

            // We are doing the pose matrix inversion manually, since it is trivial.

            let pos = pose.position;
            let pos_m = Matrix4::from_translation(Vector3::new(-pos.x, -pos.y, -pos.z));

            let rot = pose.orientation;
            let rot_m = Matrix4::from(Quaternion::new(rot.w, rot.x, rot.y, rot.z).conjugate());

            let cam_m = rot_m * pos_m;
            let proj_m = perspective(&view.fov, NEAR_Z, FAR_Z);
            *view_calc_m_single = proj_m * cam_m;

            // Camera position is the averaged position of the two views.

            cam_pos.x += pos.x / 2.0;
            cam_pos.y -= pos.z / 2.0;
            cam_pos.z += pos.y / 2.0;

            let dir = Quaternion::new(rot.w, rot.x, -rot.z, rot.y) * Vector3::new(0.0, 1.0, 0.0);
            yaw += dir.truncate() / 2.0;
        }

        // If recenter requested, then we need to calculate origin transformation, which
        // is transforming from game space to xr space:
        // - Position: taken from headset position.
        // - Rotation: taken from headset yaw.

        if inner.origin_opt.is_none() {
            let angle = yaw.x.atan2(yaw.y);

            let origin = Origin {
                pos: Vector3::new(cam_pos.x, cam_pos.y, 0.0),
                rot: Quaternion::from_angle_z(Rad(-angle)),
            };

            inner.origin_opt = Some(origin);
        }

        let mut view_m = [Matrix4::zero().into(), Matrix4::zero().into()];

        let origin = inner.origin_opt.as_ref().unwrap();
        let origin_calc_m = MY_TO_OPENXR_M * Matrix4::from_translation(origin.pos) * Matrix4::from(origin.rot);

        for (view_calc_m_single, view_m_single) in view_calc_m.iter().zip(view_m.iter_mut()) {
            *view_m_single = (view_calc_m_single * origin_calc_m).into();
        }

        // Handle input.

        self.xr_session.sync_actions(&[(&self.xr_action_set).into()]).expect("OpenXR sync_actions() failed");

        let focused = matches!(inner.state, State::Focused);
        let mut ts_diff = 0.0;

        if !focused {
            inner.prev_ts_opt = None;
        } else {
            let ts: Instant = Instant::now();

            if let Some(prev_ts) = inner.prev_ts_opt {
                ts_diff = ts.duration_since(prev_ts).as_secs_f32();
            }

            inner.prev_ts_opt = Some(ts);
        }

        let left_location = self.xr_left_space.locate(&self.xr_space, display_t).expect("OpenXR locate() failed");
        let right_location = self.xr_right_space.locate(&self.xr_space, display_t).expect("OpenXR locate() failed");

        let click_l = self.xr_left_click.state(&self.xr_session, openxr::Path::NULL).expect("OpenXR state() failed").current_state;
        let click_r = self.xr_right_click.state(&self.xr_session, openxr::Path::NULL).expect("OpenXR state() failed").current_state;

        let scroll_l = self.calc_scroll(&self.xr_left_scroll, ts_diff);
        let scroll_r = self.calc_scroll(&self.xr_right_scroll, ts_diff);

        let pose_l_opt = self.calc_pose(focused, origin, &left_location, click_l, scroll_l, &self.xr_left_haptic);
        let pose_r_opt = self.calc_pose(focused, origin, &right_location, click_r, scroll_r, &self.xr_right_haptic);
        
        let frame = XRFrame::new(xr_swapchain, xr_stream, &self.xr_space, self.width, self.height, display_t, views, color_view, view_m, cam_pos);
        Begin::Frame((frame, pose_l_opt, pose_r_opt))
    }

    fn calc_scroll(&self, scroll: &XRScroll, ts_diff: f32) -> ScenePoseScroll {
        let calc = |action: &openxr::Action<f32>| {
            let state = action.state(&self.xr_session, openxr::Path::NULL).expect("OpenXR state() failed");

            if state.is_active {
                SCROLL_SPEED * ts_diff * state.current_state
            } else {
                0.0
            }
        };

        (
            -calc(&scroll.x),
            calc(&scroll.y),
        )
    }

    fn calc_pose(&self, focused: bool, origin: &Origin, location: &openxr::SpaceLocation, click: bool, scroll: ScenePoseScroll, haptic: &openxr::Action<openxr::Haptic>) -> Option<XRPose> {
        if focused && location.location_flags.contains(openxr::SpaceLocationFlags::POSITION_VALID | openxr::SpaceLocationFlags::ORIENTATION_VALID) {
            let offset = Quaternion::from_angle_x(Deg(-45.0));

            let xr_pos = location.pose.position;
            let xr_rot = location.pose.orientation;

            // We need the inverse of the origin transformation, since we are
            // transforming from xr space to game space.

            let origin_rot_inv = origin.rot.conjugate();

            let pos = origin_rot_inv * (Vector3::new(xr_pos.x, -xr_pos.z, xr_pos.y) - origin.pos); // inverse(origin.rot) * inverse(origin.pos) * xr_pos
            let rot = origin_rot_inv * Quaternion::new(xr_rot.w, xr_rot.x, -xr_rot.z, xr_rot.y) * offset;

            Some(XRPose::new(&pos, &rot, click, scroll, self.xr_session.clone(), haptic.clone()))
        } else {
            None
        }
    }

    fn configure(config: &OutputConfig, xr_session: &openxr::Session<openxr::Vulkan>, have_refresh_rates: bool) {
        let refresh_rate_opt = config.get_refresh_rate_opt();

        if !have_refresh_rates {
            assert!(refresh_rate_opt.is_none());
        } else {
            xr_session.request_display_refresh_rate(refresh_rate_opt.unwrap()).expect("Unable to set display refresh rate");
        }
    }
}

struct DropGuard {
    vk_inst: Option<ash::Instance>,
    vk_dev: Option<ash::Device>,
    _vk_entry: ash::Entry, // Make sure it is dropped last.
}

impl DropGuard {
    fn new(vk_entry: ash::Entry) -> Self {
        Self {
            vk_inst: None,
            vk_dev: None,
            _vk_entry: vk_entry,
        }
    }

    fn set_vk_inst(&mut self, vk_inst: ash::Instance) {
        assert!(self.vk_inst.is_none());
        self.vk_inst = Some(vk_inst);
    }

    fn set_vk_dev(&mut self, vk_dev: ash::Device) {
        assert!(self.vk_dev.is_none());
        self.vk_dev = Some(vk_dev);
    }
}

impl Drop for DropGuard {
    fn drop(&mut self) {
        // Implementation notes:
        // - OpenXR/wgpu are not going to take the ownership of the Vulkan handles created in XROutput->new().
        // - DropGuard is wrapped into an Arc, which is referenced by drop guards of OpenXR/wgpu. The handles
        //   are actually dropped, once the Arc reference count reaches 0.

        if let Some(vk_dev) = &self.vk_dev {
            // From https://docs.rs/ash/latest/ash/struct.Instance.html#method.create_device :
            // The application must not destroy the parent Instance object before first destroying the returned Device child object. Device does not implement drop semantics and can only be destroyed via destroy_device().
            
            unsafe { vk_dev.destroy_device(None) };
        }

        if let Some(vk_inst) = &self.vk_inst {
            // From https://docs.rs/ash/latest/ash/struct.Entry.html#method.create_instance :
            // Instance does not implement drop semantics and can only be destroyed via destroy_instance().
            
            unsafe { vk_inst.destroy_instance(None) };
        }

        // From https://docs.rs/ash/latest/ash/struct.Entry.html#method.load :
        // No Vulkan functions loaded directly or indirectly from this Entry may be called after it is dropped.
    }
}

struct XRFrame<'a> {
    xr_swapchain: &'a mut openxr::Swapchain<openxr::Vulkan>,
    xr_stream: &'a mut openxr::FrameStream<openxr::Vulkan>,
    xr_space: &'a openxr::Space,
    width: u32,
    height: u32,
    display_t: openxr::Time,
    views: Vec<openxr::View>,
    color_view: TextureView,
    view_m: OutputViewMat,
    cam_pos: Vector3<f32>,
}

impl<'a> XRFrame<'a> {
    #[expect(clippy::too_many_arguments)]
    fn new(xr_swapchain: &'a mut openxr::Swapchain<openxr::Vulkan>, xr_stream: &'a mut openxr::FrameStream<openxr::Vulkan>, xr_space: &'a openxr::Space, width: u32, height: u32, display_t: openxr::Time, views: Vec<openxr::View>, color_view: TextureView, view_m: OutputViewMat, cam_pos: Vector3<f32>) -> Self {
        Self {
            xr_swapchain,
            xr_stream,
            xr_space,
            width,
            height,
            display_t,
            views,
            color_view,
            view_m,
            cam_pos,
        }
    }
}

impl<'a> Frame for XRFrame<'a> {
    fn get_color_view(&self) -> &TextureView {
        &self.color_view
    }

    fn get_cam_pos(&self) -> &Vector3<f32> {
        &self.cam_pos
    }

    fn get_view_m(&self) -> &[u8] {
        bytemuck::cast_slice(&self.view_m)
    }

    fn end(self) {
        self.xr_swapchain.release_image().expect("OpenXR release_image() failed");

        let rect = openxr::Rect2Di { // TODO: Precreate this object?
            offset: openxr::Offset2Di {
                x: 0,
                y: 0,
            },
            extent: openxr::Extent2Di {
                width: self.width.try_into().unwrap(),
                height: self.height.try_into().unwrap(),
            }
        };

        let views = [
            openxr::CompositionLayerProjectionView::new()
                .pose(self.views[0].pose)
                .fov(self.views[0].fov)
                .sub_image(openxr::SwapchainSubImage::new()
                    .swapchain(self.xr_swapchain)
                    .image_array_index(0)
                    .image_rect(rect)
                ),
            openxr::CompositionLayerProjectionView::new()
                .pose(self.views[1].pose)
                .fov(self.views[1].fov)
                .sub_image(openxr::SwapchainSubImage::new()
                    .swapchain(self.xr_swapchain)
                    .image_array_index(1)
                    .image_rect(rect)
                ),
        ];

        let layer = openxr::CompositionLayerProjection::new()
            .space(self.xr_space)
            .views(&views);

        self.xr_stream.end(self.display_t, openxr::EnvironmentBlendMode::OPAQUE, &[&layer]).expect("OpenXR end() failed");
    }
}

struct XRPose {
    pos: Vector3<f32>,
    rot: Quaternion<f32>,
    click: bool,
    scroll: ScenePoseScroll,
    xr_session: openxr::Session<openxr::Vulkan>,
    haptic: openxr::Action<openxr::Haptic>,
}

impl XRPose {
    fn new(pos: &Vector3<f32>, rot: &Quaternion<f32>, click: bool, scroll: ScenePoseScroll, xr_session: openxr::Session<openxr::Vulkan>, haptic: openxr::Action<openxr::Haptic>) -> Self {
        Self {
            pos: *pos,
            rot: *rot,
            click,
            scroll,
            xr_session,
            haptic,
        }
    }
}

impl ScenePose for XRPose {
    fn get_pos(&self) -> &Vector3<f32> {
        &self.pos
    }

    fn get_rot(&self) -> &Quaternion<f32> {
        &self.rot
    }

    fn get_click(&self) -> bool {
        self.click
    }

    fn get_scroll(&self) -> ScenePoseScroll {
        self.scroll
    }

    fn get_render(&self) -> bool {
        true
    }

    fn apply_haptic(&self) {
        let event = openxr::HapticVibration::new().duration(openxr::Duration::MIN_HAPTIC).frequency(openxr::FREQUENCY_UNSPECIFIED).amplitude(1.0);
        self.haptic.apply_feedback(&self.xr_session, openxr::Path::NULL, &event).expect("OpenXR apply_feedback() failed");
    }
}

fn perspective(fov: &openxr::Fovf, near: f32, far: f32) -> Matrix4<f32> {
    // Calculate projection matrix.
    // Taken from https://github.com/KhronosGroup/OpenXR-SDK/blob/main/src/common/xr_linear.h->XrMatrix4x4f_CreateProjectionFov.
    // The matrix has been tweaked for Reverse-Z.

    let tan_left = Rad(fov.angle_left).tan();
    let tan_right = Rad(fov.angle_right).tan();
    let tan_up = Rad(fov.angle_up).tan();
    let tan_down = Rad(fov.angle_down).tan();

    let tan_width = tan_right - tan_left;
    let tan_height = tan_up - tan_down;

    Matrix4::new(
        2.0 / tan_width, 0.0, 0.0, 0.0,
        0.0, 2.0 / tan_height, 0.0, 0.0,
        (tan_right + tan_left) / tan_width, (tan_up + tan_down) / tan_height, near / (far - near), -1.0,
        0.0, 0.0, (far * near) / (far - near), 0.0
    )
}
