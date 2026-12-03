use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SystemConfig {
    pub common: CommonConfig,
    pub tx: TxConfig,
    pub rx: RxConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct CommonConfig {
    pub spi_hz: u32,
    pub nss_gpio: u32,
    pub frequency_hz: u32,
    pub coding_rate: String,
    pub pulse_shape: String,
    pub stream_id: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TxConfig {
    pub tx_power_dbm: i8,
    pub width: u32,
    pub height: u32,
    pub framerate: u32,
    pub bitrate: u32,
    pub intra: u32,
    pub buffer_count: u32,
    pub shutter_us: u32,
    pub sharpness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub exposure: String,
    pub metering: String,
    pub awb: String,
    pub denoise: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RxConfig {
    pub hwdec: String,
    pub drm_device: String,
    pub drm_connector: String,
    pub drm_mode: String,
    pub rotate: u16,
    pub overlay_position: String,
    pub overlay_rotate: u16,
    pub framerate: u32,
    pub timing: String,
    pub output_queue_nals: usize,
    pub start_timeout: u64,
}

impl Default for CommonConfig {
    fn default() -> Self {
        Self {
            spi_hz: 16_000_000,
            nss_gpio: 5,
            frequency_hz: 920_500_000,
            coding_rate: "none".into(),
            pulse_shape: "bt-05".into(),
            stream_id: 3001,
        }
    }
}

impl Default for TxConfig {
    fn default() -> Self {
        Self {
            tx_power_dbm: 0,
            width: 1280,
            height: 720,
            framerate: 30,
            bitrate: 1_000_000,
            intra: 10,
            buffer_count: 3,
            shutter_us: 10_000,
            sharpness: 1.1,
            contrast: 1.05,
            saturation: 1.0,
            exposure: "normal".into(),
            metering: "centre".into(),
            awb: "auto".into(),
            denoise: "auto".into(),
        }
    }
}

impl Default for RxConfig {
    fn default() -> Self {
        Self {
            hwdec: "no".into(),
            drm_device: "/dev/dri/card1".into(),
            drm_connector: "DSI-1".into(),
            drm_mode: "720x1280".into(),
            rotate: 90,
            overlay_position: "auto".into(),
            overlay_rotate: 180,
            framerate: 30,
            timing: "realtime".into(),
            output_queue_nals: 8,
            start_timeout: 60,
        }
    }
}

impl SystemConfig {
    pub fn from_env(tx: &BTreeMap<String, String>, rx: &BTreeMap<String, String>) -> Self {
        let mut value = Self::default();
        let common = |key: &str| rx.get(key).or_else(|| tx.get(key));
        assign_parse(common("SPI_HZ"), &mut value.common.spi_hz);
        assign_parse(common("NSS_GPIO"), &mut value.common.nss_gpio);
        assign_parse(common("FREQUENCY_HZ"), &mut value.common.frequency_hz);
        assign_string(common("CODING_RATE"), &mut value.common.coding_rate);
        assign_string(common("PULSE_SHAPE"), &mut value.common.pulse_shape);
        assign_parse(common("STREAM_ID"), &mut value.common.stream_id);
        assign_parse(tx.get("TX_POWER_DBM"), &mut value.tx.tx_power_dbm);
        assign_parse(tx.get("VIDEO_WIDTH"), &mut value.tx.width);
        assign_parse(tx.get("VIDEO_HEIGHT"), &mut value.tx.height);
        assign_parse(tx.get("VIDEO_FRAMERATE"), &mut value.tx.framerate);
        assign_parse(tx.get("VIDEO_BITRATE"), &mut value.tx.bitrate);
        assign_parse(tx.get("VIDEO_INTRA"), &mut value.tx.intra);
        assign_parse(tx.get("VIDEO_BUFFER_COUNT"), &mut value.tx.buffer_count);
        assign_parse(tx.get("VIDEO_SHUTTER_US"), &mut value.tx.shutter_us);
        assign_parse(tx.get("VIDEO_SHARPNESS"), &mut value.tx.sharpness);
        assign_parse(tx.get("VIDEO_CONTRAST"), &mut value.tx.contrast);
        assign_parse(tx.get("VIDEO_SATURATION"), &mut value.tx.saturation);
        assign_string(tx.get("VIDEO_EXPOSURE"), &mut value.tx.exposure);
        assign_string(tx.get("VIDEO_METERING"), &mut value.tx.metering);
        assign_string(tx.get("VIDEO_AWB"), &mut value.tx.awb);
        assign_string(tx.get("VIDEO_DENOISE"), &mut value.tx.denoise);
        assign_string(rx.get("VIDEO_HWDEC"), &mut value.rx.hwdec);
        assign_string(rx.get("DRM_DEVICE"), &mut value.rx.drm_device);
        assign_string(rx.get("DRM_CONNECTOR"), &mut value.rx.drm_connector);
        assign_string(rx.get("DRM_MODE"), &mut value.rx.drm_mode);
        assign_parse(rx.get("VIDEO_ROTATE"), &mut value.rx.rotate);
        assign_string(rx.get("OVERLAY_POSITION"), &mut value.rx.overlay_position);
        assign_parse(rx.get("OVERLAY_ROTATE"), &mut value.rx.overlay_rotate);
        assign_parse(rx.get("VIDEO_FRAMERATE"), &mut value.rx.framerate);
        assign_string(rx.get("VIDEO_TIMING"), &mut value.rx.timing);
        assign_parse(rx.get("OUTPUT_QUEUE_NALS"), &mut value.rx.output_queue_nals);
        assign_parse(rx.get("START_TIMEOUT"), &mut value.rx.start_timeout);
        value
    }

    pub fn validate(&self) -> Result<()> {
        if !(1_000_000..=20_000_000).contains(&self.common.spi_hz) {
            bail!("SPI frequency must be 1-20 MHz");
        }
        if self.common.nss_gpio > 53 {
            bail!("NSS GPIO is outside the Raspberry Pi GPIO range");
        }
        if !(850_000_000..=940_000_000).contains(&self.common.frequency_hz) {
            bail!("RF frequency must be 850-940 MHz");
        }
        if !matches!(self.common.coding_rate.as_str(), "none" | "3-4") {
            bail!("coding rate must be none or 3-4");
        }
        if !matches!(self.common.pulse_shape.as_str(), "off" | "bt-05" | "bt-1") {
            bail!("invalid pulse shape");
        }
        if self.common.stream_id == 0 {
            bail!("stream ID must be non-zero");
        }
        if !(-9..=22).contains(&self.tx.tx_power_dbm) {
            bail!("TX power must be -9 through 22 dBm");
        }
        if !(160..=3840).contains(&self.tx.width) || !(120..=2160).contains(&self.tx.height) {
            bail!("video dimensions are outside supported bounds");
        }
        if !(1..=60).contains(&self.tx.framerate) || !(1..=60).contains(&self.rx.framerate) {
            bail!("frame rate must be 1-60 fps");
        }
        if !(100_000..=2_000_000).contains(&self.tx.bitrate) {
            bail!("video bitrate must be 100 kbps-2 Mbps");
        }
        if self.tx.intra == 0 || self.tx.intra > 300 {
            bail!("intra period must be 1-300 frames");
        }
        if self.tx.buffer_count > 16 {
            bail!("camera buffer count must be 0-16");
        }
        if self.tx.shutter_us != 0
            && u64::from(self.tx.shutter_us) * u64::from(self.tx.framerate) > 1_000_000
        {
            bail!("camera shutter must fit within one video frame, or be 0 for automatic exposure");
        }
        if [self.tx.sharpness, self.tx.contrast, self.tx.saturation]
            .iter()
            .any(|value| !value.is_finite() || !(0.0..=4.0).contains(value))
        {
            bail!(
                "camera sharpness, contrast, and saturation must be finite values from 0 through 4"
            );
        }
        if !matches!(self.tx.exposure.as_str(), "sport" | "normal" | "long") {
            bail!("invalid camera exposure profile");
        }
        if !matches!(
            self.tx.metering.as_str(),
            "centre" | "spot" | "average" | "custom"
        ) {
            bail!("invalid camera metering mode");
        }
        if !matches!(
            self.tx.awb.as_str(),
            "auto"
                | "incandescent"
                | "tungsten"
                | "fluorescent"
                | "indoor"
                | "daylight"
                | "cloudy"
                | "custom"
        ) {
            bail!("invalid camera white-balance mode");
        }
        if !matches!(
            self.tx.denoise.as_str(),
            "auto" | "off" | "cdn_off" | "cdn_fast" | "cdn_hq"
        ) {
            bail!("invalid camera denoise mode");
        }
        validate_token(&self.rx.hwdec, "hardware decoder", 32)?;
        validate_path(&self.rx.drm_device, "DRM device")?;
        validate_token(&self.rx.drm_connector, "DRM connector", 32)?;
        validate_token(&self.rx.drm_mode, "DRM mode", 32)?;
        if !matches!(self.rx.rotate, 0 | 90 | 180 | 270) {
            bail!("video rotation must be 0, 90, 180, or 270");
        }
        if !matches!(self.rx.overlay_rotate, 0 | 180) {
            bail!("overlay rotation must be 0 or 180");
        }
        if !matches!(
            self.rx.overlay_position.as_str(),
            "auto" | "top-right" | "top-left" | "bottom-right" | "bottom-left"
        ) {
            bail!("invalid overlay position");
        }
        if !(3..=128).contains(&self.rx.output_queue_nals) {
            bail!("output queue must contain 3-128 NALs");
        }
        if !matches!(self.rx.timing.as_str(), "realtime" | "smooth") {
            bail!("video timing must be realtime or smooth");
        }
        if !(1..=600).contains(&self.rx.start_timeout) {
            bail!("start timeout must be 1-600 seconds");
        }
        Ok(())
    }

    pub fn tx_env(&self) -> BTreeMap<String, String> {
        let mut env = self.common_env();
        env.extend([
            ("TX_POWER_DBM".into(), self.tx.tx_power_dbm.to_string()),
            ("VIDEO_WIDTH".into(), self.tx.width.to_string()),
            ("VIDEO_HEIGHT".into(), self.tx.height.to_string()),
            ("VIDEO_FRAMERATE".into(), self.tx.framerate.to_string()),
            ("VIDEO_BITRATE".into(), self.tx.bitrate.to_string()),
            ("VIDEO_INTRA".into(), self.tx.intra.to_string()),
            (
                "VIDEO_BUFFER_COUNT".into(),
                self.tx.buffer_count.to_string(),
            ),
            ("VIDEO_SHUTTER_US".into(), self.tx.shutter_us.to_string()),
            ("VIDEO_SHARPNESS".into(), self.tx.sharpness.to_string()),
            ("VIDEO_CONTRAST".into(), self.tx.contrast.to_string()),
            ("VIDEO_SATURATION".into(), self.tx.saturation.to_string()),
            ("VIDEO_EXPOSURE".into(), self.tx.exposure.clone()),
            ("VIDEO_METERING".into(), self.tx.metering.clone()),
            ("VIDEO_AWB".into(), self.tx.awb.clone()),
            ("VIDEO_DENOISE".into(), self.tx.denoise.clone()),
            (
                "VIDEO_STATUS".into(),
                "/run/lr2021/video-tx.status.json".into(),
            ),
            (
                "VIDEO_REPORT".into(),
                "/var/lib/lr2021/video-tx.json".into(),
            ),
        ]);
        env
    }

    pub fn rx_env(&self) -> BTreeMap<String, String> {
        let mut env = self.common_env();
        env.extend([
            ("VIDEO_HWDEC".into(), self.rx.hwdec.clone()),
            ("DRM_DEVICE".into(), self.rx.drm_device.clone()),
            ("DRM_CONNECTOR".into(), self.rx.drm_connector.clone()),
            ("DRM_MODE".into(), self.rx.drm_mode.clone()),
            ("VIDEO_ROTATE".into(), self.rx.rotate.to_string()),
            ("OVERLAY_POSITION".into(), self.rx.overlay_position.clone()),
            ("OVERLAY_ROTATE".into(), self.rx.overlay_rotate.to_string()),
            ("VIDEO_FRAMERATE".into(), self.rx.framerate.to_string()),
            ("VIDEO_TIMING".into(), self.rx.timing.clone()),
            (
                "OUTPUT_QUEUE_NALS".into(),
                self.rx.output_queue_nals.to_string(),
            ),
            ("START_TIMEOUT".into(), self.rx.start_timeout.to_string()),
            (
                "VIDEO_STATUS".into(),
                "/run/lr2021/video-rx.status.json".into(),
            ),
            (
                "VIDEO_REPORT".into(),
                "/var/lib/lr2021/video-rx.json".into(),
            ),
        ]);
        env
    }

    fn common_env(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("SPI_HZ".into(), self.common.spi_hz.to_string()),
            ("NSS_GPIO".into(), self.common.nss_gpio.to_string()),
            ("FREQUENCY_HZ".into(), self.common.frequency_hz.to_string()),
            ("CODING_RATE".into(), self.common.coding_rate.clone()),
            ("PULSE_SHAPE".into(), self.common.pulse_shape.clone()),
            ("STREAM_ID".into(), self.common.stream_id.to_string()),
        ])
    }
}

fn assign_parse<T: std::str::FromStr>(source: Option<&String>, target: &mut T) {
    if let Some(parsed) = source.and_then(|value| value.parse().ok()) {
        *target = parsed;
    }
}

fn assign_string(source: Option<&String>, target: &mut String) {
    if let Some(value) = source {
        *target = value.clone();
    }
}

fn validate_token(value: &str, name: &str, max: usize) -> Result<()> {
    if value.is_empty()
        || value.len() > max
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        bail!("{name} contains unsupported characters");
    }
    Ok(())
}

fn validate_path(value: &str, name: &str) -> Result<()> {
    if !value.starts_with('/')
        || value.len() > 128
        || value.contains("..")
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/-_.".contains(&b))
    {
        bail!("{name} must be a safe absolute path");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_common_radio_settings_match() {
        let config = SystemConfig::default();
        config.validate().unwrap();
        assert_eq!(config.tx.framerate, 30);
        assert_eq!(config.tx.bitrate, 1_000_000);
        assert_eq!(config.tx.intra, 10);
        assert_eq!(config.tx.buffer_count, 3);
        assert_eq!(config.tx.shutter_us, 10_000);
        assert_eq!(config.tx.sharpness, 1.1);
        assert_eq!(config.rx.framerate, 30);
        assert_eq!(config.rx.timing, "realtime");
        let tx = config.tx_env();
        assert_eq!(
            tx.get("VIDEO_SHUTTER_US").map(String::as_str),
            Some("10000")
        );
        assert_eq!(tx.get("VIDEO_EXPOSURE").map(String::as_str), Some("normal"));
        let rx = config.rx_env();
        for key in [
            "SPI_HZ",
            "NSS_GPIO",
            "FREQUENCY_HZ",
            "CODING_RATE",
            "PULSE_SHAPE",
            "STREAM_ID",
        ] {
            assert_eq!(tx.get(key), rx.get(key));
        }
    }

    #[test]
    fn environment_values_reject_shell_syntax() {
        let mut config = SystemConfig::default();
        config.rx.drm_device = "/dev/dri/card1;reboot".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn camera_controls_round_trip_from_environment_and_validate() {
        let tx = BTreeMap::from([
            ("VIDEO_SHUTTER_US".into(), "15000".into()),
            ("VIDEO_SHARPNESS".into(), "1.2".into()),
            ("VIDEO_EXPOSURE".into(), "sport".into()),
            ("VIDEO_AWB".into(), "daylight".into()),
        ]);
        let config = SystemConfig::from_env(&tx, &BTreeMap::new());
        config.validate().unwrap();
        assert_eq!(config.tx.shutter_us, 15_000);
        assert_eq!(config.tx.sharpness, 1.2);
        assert_eq!(config.tx.exposure, "sport");
        assert_eq!(config.tx.awb, "daylight");

        let mut invalid = config;
        invalid.tx.shutter_us = 40_000;
        assert!(invalid.validate().is_err());
    }
}
