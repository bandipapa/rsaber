use rsaber_lib::{APP_NAME, Main};
use rsaber_lib::asset::EmbedAssetManager;
use rsaber_lib::openxr;
use rsaber_lib::output::XROutput;
use rsaber_lib::util::Stats;

#[cfg(feature = "diag")]
use rsaber_lib::diagdata::DiagData;

fn main() {
    let asset_mgr = EmbedAssetManager::new();

    let xr_platform_info = ();
    let xr_entry = openxr::Entry::linked(&xr_platform_info).expect("Unable to load OpenXR");
    let output = XROutput::new(xr_entry, &xr_platform_info); // Use compiled-in OpenXR loader.

    let name = format!("{}_pcvr", APP_NAME);

    let mut dir_path = dirs::config_dir().expect("Unable to determine config dir");
    dir_path.push(&name);

    cfg_select! {
        feature = "diag" => {
            let mut diag_data = DiagData::new(name);
            output.fill_diag_data(&mut diag_data);
        },
        _ => {},
    }

    let stats = Stats::new("");

    let main = Main::new(asset_mgr, output.get_output_device(), &dir_path, #[cfg(feature = "diag")] diag_data, stats);
    main.set_resolution(output.get_width(), output.get_height());

    // Do XR loop.

    while output.poll(&main) {
    }
}
