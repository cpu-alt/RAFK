use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::{actions, hotkey, sys};

/// Roblox disconnects after 20 minutes without input.
pub const ROBLOX_KICK_SECONDS: f64 = 1200.0;
const EXAMPLE: &str = include_str!("../config.example.toml");

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The file it comes from, which may not exist.
    #[serde(skip)]
    pub path: PathBuf,
    pub interval_seconds: f64,
    pub jitter_seconds: f64,
    pub actions: Vec<String>,
    pub user_idle_seconds: f64,
    pub force_after_seconds: f64,
    pub process_names: Vec<String>,
    pub restore_focus: bool,
    pub restore_minimized: bool,
    pub stealth: bool,
    pub place_id: Option<u64>,
    pub auto_rejoin: bool,
    pub rejoin_after_seconds: f64,
    pub hang_timeout_seconds: f64,
    pub detect_disconnect: bool,
    pub disconnect_patterns: Vec<String>,
    pub launch_wait_seconds: f64,
    pub prevent_sleep: bool,
    pub pause_hotkey: String,
    pub dashboard: bool,
    pub dashboard_port: u16,
    pub discord_webhook: String,
    pub log_file: String,
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            path: PathBuf::new(),
            // Roblox can miss an action: twice this must fit before the kick.
            interval_seconds: 480.0,
            jitter_seconds: 60.0,
            actions: strings(&["jump", "camera"]),
            user_idle_seconds: 30.0,
            force_after_seconds: 1080.0,
            process_names: strings(&[sys::PROCESS_NAME]),
            restore_focus: true,
            restore_minimized: true,
            stealth: true,
            place_id: None,
            auto_rejoin: true,
            rejoin_after_seconds: 30.0,
            hang_timeout_seconds: 90.0,
            detect_disconnect: true,
            // Lines current Roblox clients write (checked against real logs, 12/2026):
            // 277/279 connection lost, 278 idle kick, 267 kicked. 285 (you left) is deliberately absent.
            disconnect_patterns: strings(&[
                "disconnect reason to 277",
                "disconnect reason to 278",
                "disconnect reason to 279",
                "disconnect reason to 267",
                "Lost connection to the game server",
            ]),
            launch_wait_seconds: 90.0,
            prevent_sleep: true,
            pause_hotkey: "F8".into(),
            dashboard: true,
            dashboard_port: 8765,
            discord_webhook: String::new(),
            log_file: String::new(),
        }
    }
}

impl Config {
    fn validate(&self) -> Result<(), String> {
        if self.actions.is_empty() {
            return Err("actions must not be empty".into());
        }
        self.actions.iter().try_for_each(|spec| actions::check(spec))?;
        if self.interval_seconds.is_nan() || self.jitter_seconds.is_nan() || self.force_after_seconds.is_nan() {
            return Err("interval_seconds, jitter_seconds and force_after_seconds must be numbers".into());
        }
        if self.jitter_seconds < 0.0 || self.interval_seconds <= self.jitter_seconds {
            return Err("interval_seconds must be greater than jitter_seconds (>= 0)".into());
        }
        if self.force_after_seconds >= ROBLOX_KICK_SECONDS {
            return Err(format!("force_after_seconds must be < {ROBLOX_KICK_SECONDS} (Roblox kick)"));
        }
        if self.interval_seconds + self.jitter_seconds > self.force_after_seconds {
            return Err("interval_seconds + jitter_seconds must be <= force_after_seconds".into());
        }
        if self.dashboard_port == 0 {
            return Err("dashboard_port must be 1..65535".into());
        }
        if !self.pause_hotkey.is_empty() {
            hotkey::parse(&self.pause_hotkey)?;
        }
        Ok(())
    }

    /// Set when a closed or disconnected Roblox must be started again.
    pub fn rejoin(&self) -> Option<u64> {
        self.place_id.filter(|_| self.auto_rejoin)
    }
}

/// Settings of the 0.1 format, and their name since.
const RENAMED: [(&str, &str); 3] = [("keys", "actions"), ("process_name", "process_names"), ("launch_place_id", "place_id")];

fn migrate(data: &mut toml::Table) {
    for (old, new) in RENAMED {
        let Some(mut value) = data.remove(old) else { continue };
        warning!("Config : '{old}' est obsolète, utilise '{new}'");
        if old == "process_name" {
            value = toml::Value::Array(vec![value]);
        } else if let toml::Value::Array(keys) = &mut value {
            for key in keys {
                if let toml::Value::String(name) = key {
                    name.insert_str(0, "key:");
                }
            }
        }
        data.entry(new).or_insert(value);
    }
}

pub fn parse(text: &str) -> Result<Config, String> {
    // Windows' Notepad can put a byte order mark in front.
    let text = text.trim_start_matches('\u{feff}');
    let mut data: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    migrate(&mut data);
    let config: Config = data.try_into().map_err(|e: toml::de::Error| e.to_string())?;
    config.validate()?;
    Ok(config)
}

pub fn load(path: &Path) -> Result<Config, String> {
    if !path.exists() {
        return Ok(Config::default());
    }
    parse(&fs::read_to_string(path).map_err(|e| e.to_string())?)
}

fn create_if_missing(path: &Path) -> io::Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    File::create_new(path)?.write_all(EXAMPLE.as_bytes())
}

/// What the dashboard may change. Not the rest: `process_names` decides what gets killed.
const CHANGEABLE: [&str; 8] = [
    "place_id", "auto_rejoin", "interval_seconds", "actions", "stealth", "pause_hotkey", "prevent_sleep", "discord_webhook",
];

fn to_toml(value: &serde_json::Value) -> Option<toml_edit::Value> {
    use serde_json::Value::*;
    Some(match value {
        Bool(b) => (*b).into(),
        Number(n) => n.as_i64().map(Into::into).or_else(|| n.as_f64().map(Into::into))?,
        String(s) => s.as_str().into(),
        Array(items) => items.iter().map(to_toml).collect::<Option<toml_edit::Array>>()?.into(),
        _ => return None,
    })
}

fn is_discord(webhook: &str) -> bool {
    let hosts = ["discord.com", "discordapp.com", "ptb.discord.com", "canary.discord.com"];
    hosts.iter().any(|host| webhook.starts_with(&format!("https://{host}/api/webhooks/")))
}

/// The file with these settings changed (null removes one), and what it now means. Writes nothing.
pub fn change(path: &Path, changes: &serde_json::Map<String, serde_json::Value>) -> Result<(String, Config), String> {
    let text = if path.exists() { fs::read_to_string(path).map_err(|e| e.to_string())? } else { EXAMPLE.to_owned() };
    let mut file: toml_edit::DocumentMut =
        text.trim_start_matches('\u{feff}').parse().map_err(|_| "config.toml has a mistake in it")?;
    for (key, value) in changes {
        if !CHANGEABLE.contains(&key.as_str()) {
            return Err(format!("{key} can't be changed here"));
        }
        if key == "discord_webhook" && value.as_str().is_some_and(|url| !url.is_empty() && !is_discord(url)) {
            return Err("Not a Discord webhook".into());
        }
        for (old, _) in RENAMED.iter().filter(|(_, new)| new == key) {
            file.remove(old);
        }
        if value.is_null() {
            file.remove(key);
            continue;
        }
        let mut value = to_toml(value).ok_or("Wrong value")?;
        match file.get_mut(key).and_then(|item| item.as_value_mut()) {
            Some(current) => {
                *value.decor_mut() = current.decor().clone(); // the comment on its line
                *current = value;
            }
            None => drop(file.insert(key, value.into())),
        }
    }
    let text = file.to_string();
    let config = parse(&text)?;
    Ok((text, config))
}

/// In one go: a crash can't leave half a file.
pub fn save(path: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let new = path.with_extension("toml.new");
    fs::write(&new, text)?;
    fs::rename(new, path)
}

/// Opens the settings in a text editor, all of them written down the first time.
pub fn edit(path: &Path) {
    if let Err(e) = create_if_missing(path).map_err(|e| e.to_string()).and_then(|()| sys::edit(path)) {
        warning!("Impossible d'ouvrir les réglages ({} : {e})", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rejected(text: &str, why: &str) {
        let error = parse(text).unwrap_err();
        assert!(error.contains(why), "{text}: {error}");
    }

    #[test]
    fn the_example_is_the_defaults() {
        let example = parse(EXAMPLE).unwrap();
        assert_eq!(format!("{example:?}"), format!("{:?}", Config::default()));
        Config::default().validate().unwrap();
    }

    #[test]
    fn one_missed_action_is_not_a_kick() {
        let cfg = Config::default();
        assert!(2.0 * (cfg.interval_seconds + cfg.jitter_seconds) < ROBLOX_KICK_SECONDS);
    }

    #[test]
    fn settings_are_created_once() {
        let path = crate::logwatch::tests::folder("settings").join("new/config.toml");
        create_if_missing(&path).unwrap();
        load(&path).unwrap();
        fs::write(&path, "place_id = 42").unwrap();
        create_if_missing(&path).unwrap();
        assert_eq!(load(&path).unwrap().place_id, Some(42), "the user's settings are kept");
    }

    #[test]
    fn migrates_v01_keys() {
        let cfg = parse("keys = ['space']\nprocess_name = 'X.exe'\nlaunch_place_id = 42").unwrap();
        assert_eq!(cfg.actions, ["key:space"]);
        assert_eq!(cfg.process_names, ["X.exe"]);
        assert_eq!(cfg.place_id, Some(42));
    }

    #[test]
    fn rejects_mistakes() {
        rejected("nope = 1", "nope");
        rejected("actions = ['dance']", "Unknown action");
        rejected("actions = ['key:f13']", "Unknown key");
        rejected("actions = []", "empty");
        rejected("interval_seconds = 1100", "force_after_seconds");
        rejected("force_after_seconds = 1200", "kick");
        rejected("interval_seconds = nan", "interval_seconds");
        rejected("pause_hotkey = 'ctrl+x'", "hotkey");
        rejected("dashboard_port = 0", "dashboard_port");
        rejected("interval_seconds = 'x'", "interval_seconds");
    }

    #[test]
    fn accepts_a_byte_order_mark_and_no_hotkey() {
        assert_eq!(parse("\u{feff}pause_hotkey = ''").unwrap().pause_hotkey, "");
    }
}
