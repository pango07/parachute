//! Preferences kept as JSON in %APPDATA%\Parachute\prefs.json. Each change
//! rewrites the file through a temporary one and a rename, so a crash or a
//! second Parachute process never sees half a file.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value};

/// Keeps this process's read-modify-write cycles from interleaving.
static WRITING: Mutex<()> = Mutex::new(());

fn path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA").filter(|v| !v.is_empty())?;
    Some(PathBuf::from(appdata).join("Parachute").join("prefs.json"))
}

fn read(path: &Path) -> Map<String, Value> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).unwrap_or_else(|| {
            tracing::warn!("{} is not a JSON object; using the defaults", path.display());
            Map::new()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(e) => {
            tracing::warn!("could not read {}: {e}", path.display());
            Map::new()
        }
    }
}

fn parse(text: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str(text) {
        Ok(Value::Object(prefs)) => Some(prefs),
        _ => None,
    }
}

fn write(path: &Path, prefs: &Map<String, Value>) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(serde_json::to_string_pretty(prefs)?.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

fn update_at(path: &Path, change: impl FnOnce(&mut Map<String, Value>)) {
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut prefs = read(path);
    change(&mut prefs);
    if let Err(e) = write(path, &prefs) {
        tracing::warn!("could not save {}: {e}", path.display());
    }
}

fn update(change: impl FnOnce(&mut Map<String, Value>)) {
    match path() {
        Some(path) => update_at(&path, change),
        None => tracing::warn!("APPDATA is not set, so the setting is not saved"),
    }
}

fn get(key: &str) -> Option<Value> {
    read(&path()?).remove(key)
}

pub fn flag(key: &str) -> Option<bool> {
    get(key)?.as_bool()
}

pub fn set_flag(key: &str, on: bool) {
    update(|prefs| {
        prefs.insert(key.to_string(), Value::Bool(on));
    });
}

pub fn string(key: &str) -> Option<String> {
    match get(key)? {
        Value::String(value) => Some(value),
        _ => None,
    }
}

pub fn set_string(key: &str, value: &str) {
    update(|prefs| {
        prefs.insert(key.to_string(), Value::String(value.to_string()));
    });
}

pub fn remove(key: &str) {
    update(|prefs| {
        prefs.remove(key);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_prefs(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("parachute-prefs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("Parachute").join("prefs.json")
    }

    #[test]
    fn settings_survive_a_round_trip_through_the_file() {
        let path = temp_prefs("round-trip");
        update_at(&path, |p| {
            p.insert("speakReplies".into(), Value::Bool(false));
        });
        update_at(&path, |p| {
            p.insert("speed".into(), Value::String("slow".into()));
        });
        let prefs = read(&path);
        assert_eq!(prefs.get("speakReplies"), Some(&Value::Bool(false)));
        assert_eq!(prefs.get("speed"), Some(&Value::String("slow".into())));
        update_at(&path, |p| {
            p.remove("speed");
        });
        assert!(!read(&path).contains_key("speed"));
        assert_eq!(read(&path).get("speakReplies"), Some(&Value::Bool(false)));
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().flatten().filter(|e| e.path() != path).collect();
        assert!(leftovers.is_empty(), "temporary files left behind: {leftovers:?}");
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn a_missing_or_damaged_file_means_the_defaults() {
        let path = temp_prefs("damaged");
        assert!(read(&path).is_empty());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ not json").unwrap();
        assert!(read(&path).is_empty());
        std::fs::write(&path, "[1, 2]").unwrap();
        assert!(read(&path).is_empty());
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn only_a_json_object_is_read_as_settings() {
        assert_eq!(parse(r#"{"setUp": true}"#).unwrap().get("setUp"), Some(&Value::Bool(true)));
        assert!(parse("null").is_none());
        assert!(parse("\"text\"").is_none());
    }
}
