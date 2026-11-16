use std::env::consts;

use serde::Serialize;

#[derive(Clone, Serialize)]
pub struct DiagData {
    app_name: String,
    os_name: &'static str,
    arch: &'static str,
    xr_system_id: u64,
    xr_vendor_id: u32,
    xr_system_name: String,
}

impl DiagData {
    pub fn new<S: AsRef<str>>(app_name: S) -> Self {
        Self {
            app_name: app_name.as_ref().to_string(),
            os_name: consts::OS,
            arch: consts::ARCH,
            xr_system_id: 0,
            xr_vendor_id: 0,
            xr_system_name: String::new(),
        }
    }

    pub fn set_xr<S: AsRef<str>>(&mut self, system_id: u64, vendor_id: u32, system_name: S) {
        self.xr_system_id = system_id;
        self.xr_vendor_id = vendor_id;
        self.xr_system_name = system_name.as_ref().to_string();
    }
}
