use cosmic_config::{Config as CosmicConfig, ConfigGet, ConfigSet};
use cosmic_settings_audio_core::{LISTEN_KEY, Listen};
use std::collections::BTreeMap;

const AUDIO_CONFIG: &str = "fun.wmde.Audio";
const AMPLIFICATION_SINK: &str = "amplification_sink";
const VOLUME_STEP: &str = "volume_step";

pub async fn amplification_sink() -> bool {
    match CosmicConfig::new(AUDIO_CONFIG, 1) {
        Ok(config) => config.get::<bool>(AMPLIFICATION_SINK).unwrap_or(true),
        Err(e) => {
            tracing::debug!("Failed to read audio amplification config: {}", e);
            true
        }
    }
}

/// WMDE: the inputs listened to, by node name.
pub fn listen() -> BTreeMap<String, Listen> {
    CosmicConfig::new(AUDIO_CONFIG, 1)
        .ok()
        .and_then(|config| config.get(LISTEN_KEY).ok())
        .unwrap_or_default()
}

/// WMDE: saves the inputs listened to.
pub fn set_listen(inputs: &BTreeMap<String, Listen>) -> Result<(), cosmic_config::Error> {
    CosmicConfig::new(AUDIO_CONFIG, 1)?.set(LISTEN_KEY, inputs)
}

pub async fn volume_step() -> u32 {
    match CosmicConfig::new(AUDIO_CONFIG, 1) {
        Ok(config) => config
            .get::<u32>(VOLUME_STEP)
            .map(|v| v.max(1))
            .unwrap_or(5),
        Err(e) => {
            tracing::debug!("Failed to read volume step config: {}", e);
            5
        }
    }
}
