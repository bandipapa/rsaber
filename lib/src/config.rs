use std::cell::RefCell;
use std::fs::{self, File};
use std::io::{Error as io_Error, Read, Write};
use std::path::{Path, PathBuf};
use std::result::{Result as result_Result};

use serde::{Deserialize, Serialize};
use serde_json::{Error as json_Error};

use crate::output::OutputInfo;

const CONFIG_NAME: &str = "config.json";

type Result<T> = result_Result<T, Error>;

#[expect(dead_code)]
enum Error {
    Io(io_Error),
    Parse(json_Error),
}

impl From<io_Error> for Error {
    fn from(value: io_Error) -> Self {
        Error::Io(value)
    }
}

impl From<json_Error> for Error {
    fn from(value: json_Error) -> Self {
        Error::Parse(value)
    }
}

pub struct ConfigManager {
    config_path: PathBuf,
    config: RefCell<Config>,
}

impl ConfigManager {
    pub fn new(dir_path: &Path, output_info: &OutputInfo) -> Self {
        let mut config_path = dir_path.to_path_buf();
        config_path.push(CONFIG_NAME);

        let mut config = Self::read_impl(&config_path).unwrap_or_default(); // TODO: report errors?
        Self::init(&mut config, output_info);

        Self {
            config_path,
            config: RefCell::new(config),
        }
    }

    pub fn get_config(&self) -> Config {
        self.config.borrow().clone()
    }

    pub fn set_config(&self, config: &Config) {
        *self.config.borrow_mut() = config.clone();
        let _ = Self::write_impl(&self.config_path, config); // TODO: report errors?
    }

    fn read_impl(config_path: &Path) -> Result<Config> {
        // From https://docs.rs/serde_json/latest/serde_json/fn.from_reader.html :
        // Note that counter to intuition, this function is usually slower than reading a file completely into memory and then applying from_str or from_slice on it.

        let mut file = File::open(config_path)?;

        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;

        Ok(serde_json::from_slice(&buf)?)
    }

    fn write_impl(config_path: &Path, config: &Config) -> Result<()> {
        // Create config dir.

        let dir_path = config_path.parent().expect("Unable to determine parent path");
        fs::create_dir_all(dir_path)?;

        // Write config file atomically.

        let mut config_path_tmp = config_path.to_path_buf();
        config_path_tmp.add_extension("tmp");

        {
            let mut file = File::create(&config_path_tmp)?;

            let buf = serde_json::to_string_pretty(config)?;
            file.write_all(buf.as_bytes())?;
        }

        Ok(fs::rename(config_path_tmp, config_path)?)
    }

    fn init(config: &mut Config, output_info: &OutputInfo) {
        // Sanitize parameters to match output device capabilities.

        // output_config

        let output_config = config.get_output_mut();

        // sample_count

        let mut sample_count = output_config.get_sample_count();

        let mut avail_sample_infos: Box<_> = output_info.get_sample_counts().iter().map(|avail_sample_count| (*avail_sample_count, (*avail_sample_count as i32 - sample_count as i32).abs())).collect();
        avail_sample_infos.sort_unstable_by_key(|(_, diff)| *diff);
        sample_count = avail_sample_infos[0].0; // Select closest.
        output_config.set_sample_count(sample_count);

        // refresh_rate

        let mut refresh_rate_opt = output_config.get_refresh_rate_opt();
        let avail_refresh_rates = output_info.get_refresh_rates();

        refresh_rate_opt = if avail_refresh_rates.is_empty() {
            None // Refresh rate change not supported.
        } else if refresh_rate_opt.is_none() {
            avail_refresh_rates.last().copied() // Select highest refresh rate.
        } else {
            let refresh_rate = refresh_rate_opt.unwrap();
            let mut avail_refresh_infos: Box<_> = avail_refresh_rates.iter().map(|avail_refresh_rate| (*avail_refresh_rate, (*avail_refresh_rate - refresh_rate).abs())).collect();
            avail_refresh_infos.sort_unstable_by(|(_, diff1), (_, diff2)| diff1.total_cmp(diff2));
            Some(avail_refresh_infos[0].0) // Select closest.
        };

        output_config.set_refresh_rate_opt(refresh_rate_opt);
    }
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Config {
    output: OutputConfig,
    misc: MiscConfig,
}

impl Config {
    pub fn get_output(&self) -> &OutputConfig {
        &self.output
    }

    pub fn get_output_mut(&mut self) -> &mut OutputConfig {
        &mut self.output
    }

    pub fn get_misc(&self) -> &MiscConfig {
        &self.misc
    }

    pub fn get_misc_mut(&mut self) -> &mut MiscConfig {
        &mut self.misc
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct OutputConfig {
    sample_count: u32,
    #[serde(rename = "refresh_rate")]
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh_rate_opt: Option<f32>,
}

impl OutputConfig {
    pub fn get_sample_count(&self) -> u32 {
        self.sample_count
    }

    pub fn set_sample_count(&mut self, sample_count: u32) {
        self.sample_count = sample_count;
    }

    pub fn get_refresh_rate_opt(&self) -> Option<f32> {
        self.refresh_rate_opt
    }

    pub fn set_refresh_rate_opt(&mut self, refresh_rate_opt: Option<f32>) {
        self.refresh_rate_opt = refresh_rate_opt;
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            sample_count: 4,
            refresh_rate_opt: None,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct MiscConfig {
    #[cfg(feature = "diag")]
    diag_send: bool,
}

impl MiscConfig {
    #[cfg(feature = "diag")]
    pub fn get_diag_send(&self) -> bool {
        self.diag_send
    }

    #[cfg(feature = "diag")]
    pub fn set_diag_send(&mut self, diag_send: bool) {
        self.diag_send = diag_send;
    }
}

#[expect(clippy::derivable_impls)]
impl Default for MiscConfig {
    fn default() -> Self {
        Self {
            #[cfg(feature = "diag")]
            diag_send: false,
        }
    }
}
