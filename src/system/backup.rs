//! Export and import of everything Omarchist keeps for the person, as one
//! JSON file: `settings.json` (which includes the notification focus
//! switch), the Hyprland settings (`hyprland/state.json`), the keybind
//! overrides (`hyprland/keybinds.json`), every flow (`flows/*.toml`), and
//! whether the automations service is on.
//!
//! Importing replaces those files with the backup's (flows the backup does
//! not have are kept), after saving the current ones to
//! `~/.config/omarchist/backups/`. Every file is checked first, the same
//! way the app reads it, so a backup that does not parse changes nothing;
//! `omarchist.lua` is then regenerated from the imported files through the
//! usual validated writer, so a hand-edited backup cannot inject Lua.
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::system::config::config_setup::{SettingsSchema, settings};
use crate::system::flows::share::SHARED_SUFFIX;
use crate::system::flows::{is_slug, parse_flow, service, store};
use crate::system::fs::write_atomic;
use crate::system::hyprland_config::manager;
use crate::system::keybinds::overrides::KeybindOverrides;
use crate::system::notification_focus;

pub const FORMAT: &str = "omarchist-backup";
pub const VERSION: u32 = 1;
const SETTINGS: &str = "settings.json";
const STATE: &str = "hyprland/state.json";
const KEYBINDS: &str = "hyprland/keybinds.json";
const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_FILES: usize = 2000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    pub format: String,
    pub version: u32,
    #[serde(default)]
    pub app_version: String,
    #[serde(default)]
    pub created_at: String,
    /// Paths under `~/.config/omarchist`, and their text.
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub services: Services,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Services {
    #[serde(default)]
    pub automations: bool,
}

/// What an import did, for the message after it.
#[derive(Debug, Clone)]
pub struct ImportReport {
    pub files: usize,
    pub flows: usize,
    pub previous: PathBuf,
    pub hyprland_errors: Option<String>,
}

/// `~/.config/omarchist`
pub fn config_dir() -> Result<PathBuf> {
    dirs::home_dir()
        .map(|h| h.join(".config").join("omarchist"))
        .ok_or(Error::UnknownDirectory("home"))
}

/// Where the files from before an import are kept.
pub fn backups_dir() -> Result<PathBuf> {
    Ok(config_dir()?.join("backups"))
}

pub fn export_file_name() -> String {
    format!(
        "omarchist-backup-{}.json",
        chrono::Local::now().format("%Y-%m-%d-%H%M%S")
    )
}

fn is_flow_path(path: &str) -> bool {
    let Some(name) = path.strip_prefix("flows/") else {
        return false;
    };
    let stem = name
        .strip_suffix(SHARED_SUFFIX)
        .or_else(|| name.strip_suffix(".toml"));
    stem.is_some_and(is_slug)
}

/// Only the files Omarchist itself reads may be in a backup.
pub fn is_allowed_path(path: &str) -> bool {
    matches!(path, SETTINGS | STATE | KEYBINDS) || is_flow_path(path)
}

/// Collects the current files.
pub fn collect_from(dir: &Path) -> Result<Backup> {
    let mut files = BTreeMap::new();
    for name in [SETTINGS, STATE, KEYBINDS] {
        let path = dir.join(name);
        if path.is_file() {
            let text = fs::read_to_string(&path)
                .map_err(|e| Error::io(format!("Failed to read {name}"), e))?;
            files.insert(name.to_string(), text);
        }
    }
    let flows = dir.join("flows");
    if flows.is_dir() {
        let entries =
            fs::read_dir(&flows).map_err(|e| Error::io("Failed to read the flows folder", e))?;
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(|n| format!("flows/{n}")) else {
                continue;
            };
            if is_flow_path(&name) && entry.path().is_file() {
                let text = fs::read_to_string(entry.path())
                    .map_err(|e| Error::io(format!("Failed to read {name}"), e))?;
                files.insert(name, text);
            }
        }
    }
    Ok(Backup {
        format: FORMAT.to_string(),
        version: VERSION,
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
        files,
        services: Services {
            automations: service::is_enabled(),
        },
    })
}

pub fn to_json(backup: &Backup) -> Result<String> {
    serde_json::to_string_pretty(backup).map_err(|e| Error::json("Failed to write the backup", e))
}

/// Writes a backup of the current files to `path`.
pub fn export_to(path: &Path) -> Result<Backup> {
    let backup = collect_from(&config_dir()?)?;
    write_atomic(path, to_json(&backup)?, "the backup")?;
    Ok(backup)
}

/// Reads and checks a backup without changing anything.
pub fn parse(text: &str) -> Result<Backup> {
    let backup: Backup =
        serde_json::from_str(text).map_err(|e| Error::json("Not an Omarchist backup", e))?;
    if backup.format != FORMAT {
        return Err(Error::Invalid("Not an Omarchist backup".to_string()));
    }
    if backup.version > VERSION {
        return Err(Error::Invalid(format!(
            "This backup is from a newer Omarchist (format {}); update Omarchist first",
            backup.version
        )));
    }
    if backup.files.len() > MAX_FILES {
        return Err(Error::Invalid("The backup has too many files".to_string()));
    }
    for (path, text) in &backup.files {
        if !is_allowed_path(path) {
            return Err(Error::Invalid(format!(
                "The backup has a file Omarchist does not use: {path}"
            )));
        }
        if text.len() > MAX_FILE_BYTES {
            return Err(Error::Invalid(format!("{path} in the backup is too big")));
        }
        check_file(path, text)
            .map_err(|e| Error::Invalid(format!("{path} in the backup is not valid: {e}")))?;
    }
    Ok(backup)
}

fn check_file(path: &str, text: &str) -> Result<()> {
    match path {
        SETTINGS => {
            serde_json::from_str::<SettingsSchema>(text).map_err(|e| Error::json("settings", e))?;
        }
        STATE => {
            let value: serde_json::Value =
                serde_json::from_str(text).map_err(|e| Error::json("Hyprland settings", e))?;
            if !value.is_object() {
                return Err(Error::Invalid("not an object".to_string()));
            }
        }
        KEYBINDS => {
            let overrides: KeybindOverrides =
                serde_json::from_str(text).map_err(|e| Error::json("keybinds", e))?;
            overrides.validate()?;
        }
        _ => {
            parse_flow(text)?;
        }
    }
    Ok(())
}

pub fn read(path: &Path) -> Result<Backup> {
    let meta = fs::metadata(path).map_err(|e| Error::io("Failed to read the backup", e))?;
    if meta.len() > (MAX_FILES * 4 * 1024) as u64 + MAX_FILE_BYTES as u64 * 3 {
        return Err(Error::Invalid(
            "The file is too big to be a backup".to_string(),
        ));
    }
    let text = fs::read_to_string(path).map_err(|e| Error::io("Failed to read the backup", e))?;
    parse(&text)
}

/// Writes the backup's files into `dir`, after saving the current ones to
/// `dir/backups/`. Returns the saved copy's path.
pub fn restore_into(backup: &Backup, dir: &Path) -> Result<PathBuf> {
    let saved_dir = dir.join("backups");
    fs::create_dir_all(&saved_dir)
        .map_err(|e| Error::io("Failed to create the backups folder", e))?;
    let previous = saved_dir.join(format!(
        "before-import-{}.json",
        chrono::Local::now().format("%Y-%m-%d-%H%M%S")
    ));
    write_atomic(&previous, to_json(&collect_from(dir)?)?, "the backup")?;
    for (path, text) in &backup.files {
        if !is_allowed_path(path) {
            continue;
        }
        let target = dir.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| Error::io(format!("Failed to create the folder for {path}"), e))?;
        }
        write_atomic(&target, text, path)?;
    }
    Ok(previous)
}

/// Imports a checked backup and makes Hyprland, the flows' launchers and
/// the services match it.
pub fn import(backup: &Backup) -> Result<ImportReport> {
    let backup = parse(&to_json(backup)?)?;
    let previous = restore_into(&backup, &config_dir()?)?;
    let flows = store::load_flows().unwrap_or_default();
    for flow in &flows {
        crate::system::flows::launcher::sync_triggers(flow)?;
    }
    manager::write_omarchist_lua(&manager::saved_overrides())?;
    let hyprland_errors = manager::reload_hyprland_checked()?;
    notification_focus::apply(settings().focus_on_notification_click)?;
    if backup.services.automations != service::is_enabled() {
        if backup.services.automations {
            service::enable()?;
        } else {
            service::disable()?;
        }
    }
    Ok(ImportReport {
        files: backup.files.len(),
        flows: backup.files.keys().filter(|p| is_flow_path(p)).count(),
        previous,
        hyprland_errors,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "omarchist-backup-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn settings_text() -> String {
        let schema = SettingsSchema {
            version: "1.4.0".to_string(),
            settings: Default::default(),
            metadata: Default::default(),
        };
        serde_json::to_string(&schema).unwrap()
    }

    #[test]
    fn only_omarchists_own_files_are_allowed() {
        assert!(is_allowed_path("settings.json"));
        assert!(is_allowed_path("hyprland/keybinds.json"));
        assert!(is_allowed_path("flows/morning-start.toml"));
        assert!(is_allowed_path("flows/morning-start.flow.toml"));
        assert!(!is_allowed_path("flows/../../.bashrc.toml"));
        assert!(!is_allowed_path("../hypr/hyprland.lua"));
        assert!(!is_allowed_path("/etc/passwd"));
        assert!(!is_allowed_path("flows/a/b.toml"));
        assert!(!is_allowed_path("hyprland/state.json.legacy"));
    }

    #[test]
    fn export_then_import_round_trips() {
        let from = scratch("from");
        fs::create_dir_all(from.join("hyprland")).unwrap();
        fs::write(from.join("settings.json"), settings_text()).unwrap();
        fs::write(
            from.join("hyprland/state.json"),
            r#"{"version":2,"overrides":{"general":{"gaps_in":3}}}"#,
        )
        .unwrap();
        fs::write(
            from.join("hyprland/keybinds.json"),
            serde_json::to_string(&KeybindOverrides::default()).unwrap(),
        )
        .unwrap();
        fs::write(from.join("notes.txt"), "not included").unwrap();
        let backup = collect_from(&from).unwrap();
        assert_eq!(backup.files.len(), 3);
        let parsed = parse(&to_json(&backup).unwrap()).unwrap();

        let to = scratch("to");
        fs::create_dir_all(to.join("hyprland")).unwrap();
        fs::write(
            to.join("hyprland/state.json"),
            r#"{"version":2,"overrides":{}}"#,
        )
        .unwrap();
        let previous = restore_into(&parsed, &to).unwrap();
        assert_eq!(
            fs::read_to_string(to.join("hyprland/state.json")).unwrap(),
            r#"{"version":2,"overrides":{"general":{"gaps_in":3}}}"#
        );
        let saved = parse(&fs::read_to_string(previous).unwrap()).unwrap();
        assert_eq!(
            saved.files["hyprland/state.json"],
            r#"{"version":2,"overrides":{}}"#
        );
        let _ = fs::remove_dir_all(&from);
        let _ = fs::remove_dir_all(&to);
    }

    #[test]
    fn a_bad_backup_is_refused() {
        let mut backup = Backup {
            format: FORMAT.to_string(),
            version: VERSION,
            app_version: String::new(),
            created_at: String::new(),
            files: BTreeMap::new(),
            services: Services::default(),
        };
        backup.files.insert(
            "../hypr/hyprland.lua".to_string(),
            "os.execute('x')".to_string(),
        );
        assert!(parse(&to_json(&backup).unwrap()).is_err());

        backup.files.clear();
        backup.files.insert(
            "hyprland/keybinds.json".to_string(),
            "{ not json".to_string(),
        );
        assert!(parse(&to_json(&backup).unwrap()).is_err());

        backup.files.clear();
        backup.version = VERSION + 1;
        assert!(parse(&to_json(&backup).unwrap()).is_err());

        assert!(parse(r#"{"format":"something-else","version":1,"files":{}}"#).is_err());
    }
}
