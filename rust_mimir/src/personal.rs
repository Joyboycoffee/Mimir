//! Everything about the person and the home: names, town, addresses, device lists. The repository is public, so none
//! of it stands in the code. It is read from `personal.json` next to `.env`, which stays on this PC;
//! `personal.example.json` shows the fields, with made-up names, and is what the tests use.

use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const EXAMPLE: &str = include_str!("../../personal.example.json");

#[derive(Deserialize, Debug)]
pub struct Personal {
    pub name: String,
    /// The name as the voice has to read it to say it right.
    pub name_spoken: String,
    pub pc_name: String,
    /// What the chat model knows about the PC, the people and the devices at home.
    pub about_home: String,
    /// The names at the end of the speech-to-text hint, comma separated.
    pub stt_names: String,
    /// Words that make a sentence one about the home, lowercase: whose room, whose TV.
    pub home_words: Vec<String>,
    /// Words in the phone's line of `adb devices -l`, lowercase.
    pub phone_adb: Vec<String>,
    /// The phone in Home Assistant: `sensor.<this>_battery_level`.
    pub phone_entity: String,
    /// The sensors the chat model gets to see.
    pub sensors: Vec<String>,
    /// Pages of the house by the name they are asked for: "immich" and its address.
    #[serde(default)]
    pub sites: std::collections::BTreeMap<String, String>,
}

/// The folder with `.env` and `personal.json`: next to the program, else the repository it was built from.
pub fn base() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    match exe.parent() {
        Some(dir) if dir.join(".env").exists() => dir.to_path_buf(),
        _ => Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap_or(Path::new(".")).to_path_buf(),
    }
}

/// `C:\Users\<name>`
pub fn user_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

fn read() -> Result<Personal, String> {
    let path = match std::env::var_os("MIMIR_PERSONAL") {
        Some(p) => PathBuf::from(p),
        None if cfg!(test) => return Err("the tests use the example".into()),
        None => base().join("personal.json"),
    };
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())
}

fn loaded() -> &'static (Personal, Option<String>) {
    static P: OnceLock<(Personal, Option<String>)> = OnceLock::new();
    P.get_or_init(|| match read() {
        Ok(p) => (p, None),
        Err(why) => (serde_json::from_str(EXAMPLE).expect("personal.example.json"), Some(why)),
    })
}

pub fn get() -> &'static Personal {
    &loaded().0
}

/// Why the example is in use instead of `personal.json`, for the log.
pub fn problem() -> Option<&'static str> {
    loaded().1.as_deref()
}

/// What the user is called.
pub fn me() -> &'static str {
    &get().name
}

/// Home Assistant's address, from `.env`.
pub fn ha_url() -> String {
    static URL: OnceLock<String> = OnceLock::new();
    URL.get_or_init(|| {
        let env = std::fs::read_to_string(base().join(".env")).unwrap_or_default();
        env.lines()
            .filter_map(|l| l.trim_start_matches('\u{feff}').trim().split_once('='))
            .find(|(k, _)| k.trim() == "HA_URL")
            .map(|(_, v)| v.trim().trim_end_matches('/').to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "http://homeassistant.local:8123".into())
    })
    .clone()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_example_has_every_field() {
        let p: super::Personal = serde_json::from_str(super::EXAMPLE).unwrap();
        assert!(!p.name.is_empty() && !p.sensors.is_empty() && !p.home_words.is_empty());
        assert!(super::base().join("rust_mimir").exists());
    }
}
