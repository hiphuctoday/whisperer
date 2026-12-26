//! Settings and the sound list, kept as JSON in the app's data folder.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use global_hotkey::hotkey::HotKey;
use serde::{Deserialize, Serialize};

pub type SoundId = u64;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sound {
    pub id: SoundId,
    pub name: String,
    /// File name inside [`sounds_dir`].
    pub file: String,
    #[serde(default = "one")]
    pub volume: f32,
    #[serde(default)]
    pub hotkey: Option<HotKey>,
}

/// Which device to use for one purpose.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Selection {
    /// VB-CABLE for the output, the Windows default for everything else.
    #[default]
    Auto,
    Off,
    /// The name is kept so a missing device can still be shown.
    Device {
        id: String,
        name: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub sounds: Vec<Sound>,
    pub stop_all: Option<HotKey>,
    pub output: Selection,
    pub mic: Selection,
    pub monitor: Selection,
    pub sound_volume: f32,
    pub monitor_volume: f32,
    pub mic_volume: f32,
    pub mic_muted: bool,
    pub check_for_updates: bool,
}

fn one() -> f32 {
    1.0
}

impl Default for Config {
    fn default() -> Self {
        Self {
            sounds: Vec::new(),
            stop_all: None,
            output: Selection::Auto,
            mic: Selection::Auto,
            monitor: Selection::Auto,
            sound_volume: 0.7,
            monitor_volume: 0.5,
            mic_volume: 1.0,
            mic_muted: false,
            check_for_updates: true,
        }
    }
}

/// `%APPDATA%\whisperer`, or `WHISPERER_DATA_DIR` when that is set.
pub fn data_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("WHISPERER_DATA_DIR") {
        return Ok(dir.into());
    }
    let dirs = directories::BaseDirs::new().context("could not find your AppData folder")?;
    Ok(dirs.data_dir().join("whisperer"))
}

pub fn sounds_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("sounds")
}

impl Config {
    /// Loads the settings. An unreadable file is set aside, never overwritten,
    /// and described in the returned message.
    pub fn load(data_dir: &Path) -> Result<(Self, Option<String>)> {
        let path = data_dir.join("config.json");
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
            Err(e) => return Err(e).with_context(|| format!("could not read {}", path.display())),
        };
        match serde_json::from_str(&text) {
            Ok(config) => Ok((config, None)),
            Err(e) => {
                let seconds = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs());
                let backup = data_dir.join(format!("config.damaged-{seconds}.json"));
                fs::rename(&path, &backup).context("could not set the damaged settings aside")?;
                let message = format!(
                    "Settings were damaged ({e}), so defaults are in use. The old file is {}",
                    backup.display()
                );
                Ok((Self::default(), Some(message)))
            }
        }
    }

    /// Writes to a second file first, so a crash cannot leave half a config.
    pub fn save(&self, data_dir: &Path) -> Result<()> {
        let temporary = data_dir.join("config.json.tmp");
        fs::write(&temporary, serde_json::to_string_pretty(self)?)?;
        fs::rename(&temporary, data_dir.join("config.json"))?;
        Ok(())
    }

    /// An id that no sound has used, not even one whose file was left behind.
    pub fn new_sound_id(&self) -> SoundId {
        let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_millis() as u64);
        self.sounds.iter().map(|s| s.id + 1).max().unwrap_or(0).max(now)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("whisperer-{}-{name}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn survives_a_round_trip() {
        let dir = temp_dir("round-trip");
        let config = Config {
            sounds: vec![Sound {
                id: 7,
                name: "Chiến thắng 🎺".into(),
                file: "7.mp3".into(),
                volume: 0.4,
                hotkey: Some("ctrl+alt+Numpad1".parse().unwrap()),
            }],
            stop_all: Some("F9".parse().unwrap()),
            output: Selection::Device { id: "wasapi:x".into(), name: "CABLE Input".into() },
            monitor: Selection::Off,
            mic_muted: true,
            ..Default::default()
        };
        config.save(&dir).unwrap();
        config.save(&dir).unwrap(); // overwriting works too
        assert_eq!(Config::load(&dir).unwrap(), (config, None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_file_and_missing_fields_use_defaults() {
        let dir = temp_dir("missing");
        assert_eq!(Config::load(&dir).unwrap(), Default::default());
        fs::write(dir.join("config.json"), r#"{"mic_volume": 0.5}"#).unwrap();
        let (config, warning) = Config::load(&dir).unwrap();
        assert_eq!((config.mic_volume, config.sound_volume), (0.5, 0.7));
        assert!(warning.is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn damaged_file_is_kept_aside() {
        let dir = temp_dir("damaged");
        fs::write(dir.join("config.json"), "{oops").unwrap();
        let (config, warning) = Config::load(&dir).unwrap();
        assert_eq!(config, Config::default());
        assert!(warning.is_some());
        let kept = fs::read_dir(&dir).unwrap().next().unwrap().unwrap().path();
        assert_eq!(fs::read_to_string(kept).unwrap(), "{oops");
        fs::remove_dir_all(dir).unwrap();
    }
}
