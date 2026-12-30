//! Keeps the player's own changes when an installation is replaced.
//!
//! Each installation records what the release originally contained. Whatever
//! differs from that record later was changed or added by the player.

use crate::client::{SETTINGS_FILE, is_managed_setting, read_settings_file, write_settings_file};

use std::{
    collections::HashSet,
    fs, io,
    mem::discriminant,
    path::{Path, PathBuf},
};

pub const VERSION_FILE: &str = ".ygolauncher-version";

const FILES_RECORD: &str = ".ygolauncher-files";
const SETTINGS_RECORD: &str = ".ygolauncher-default-settings.json";

/// Local profiles and decks. Never part of a release.
const PLAYERS_DIR: &str = "Data/Players";

/// Records a fresh, unmodified installation.
pub fn record_release(installation: &Path) -> Result<(), String> {
    let result = (|| {
        let files = list_files(installation)?.join("\n");
        fs::write(installation.join(FILES_RECORD), files)?;
        fs::copy(
            installation.join(SETTINGS_FILE),
            installation.join(SETTINGS_RECORD),
        )
    })();

    result
        .map(|_| ())
        .map_err(|error: io::Error| format!("Could not record the installed files: {error}"))
}

/// Copies the player's settings and files from `old` into the freshly
/// recorded `new`.
pub fn carry_over(old: &Path, new: &Path) -> Result<(), String> {
    // Installations from older launchers have no record of their own, but an
    // identical release has identical contents.
    let same_release = || {
        let version = |path: &Path| fs::read_to_string(path.join(VERSION_FILE)).ok();
        version(old).is_some() && version(old) == version(new)
    };

    let record = if old.join(FILES_RECORD).is_file() {
        Some(old)
    } else if same_release() {
        Some(new)
    } else {
        None
    };

    if let Some(record) = record {
        carry_settings(old, record, new)?;
    }

    carry_files(old, record, new)
        .map_err(|error| format!("Could not keep your YgoMaster files: {error}"))
}

fn carry_settings(old: &Path, record: &Path, new: &Path) -> Result<(), String> {
    // Damaged settings are a reason to repair, not a reason to fail one.
    let (Ok(current), Ok(defaults)) = (
        read_settings_file(&old.join(SETTINGS_FILE)),
        read_settings_file(&record.join(SETTINGS_RECORD)),
    ) else {
        return Ok(());
    };

    let path = new.join(SETTINGS_FILE);
    let mut settings = read_settings_file(&path)?;

    let (Some(current), Some(target)) = (current.as_object(), settings.as_object_mut()) else {
        return Ok(());
    };

    let mut changed = false;

    for (key, value) in current {
        if defaults.get(key) == Some(value) || is_managed_setting(key) || is_version_bound(key) {
            continue;
        }

        // Skip settings the new release dropped or gave a different type.
        if let Some(slot) = target.get_mut(key)
            && discriminant(slot) == discriminant(value)
        {
            *slot = value.clone();
            changed = true;
        }
    }

    if changed {
        write_settings_file(&path, &settings)
    } else {
        Ok(())
    }
}

/// Settings that describe one specific game build. Old values would crash it.
fn is_version_bound(key: &str) -> bool {
    key == "SupportedGameVersion" || key.starts_with("UnityPlayer")
}

fn carry_files(old: &Path, record: Option<&Path>, new: &Path) -> io::Result<()> {
    let released: Option<HashSet<String>> = match record {
        Some(record) => Some(
            fs::read_to_string(record.join(FILES_RECORD))?
                .lines()
                .map(str::to_owned)
                .collect(),
        ),
        None => None,
    };

    for file in list_files(old)? {
        let added_by_player = match &released {
            Some(released) => !released.contains(&file),
            // Without a record, a file might just be left over from the old
            // release, so only take what is certain to be the player's.
            None => file.starts_with(&format!("{PLAYERS_DIR}/")),
        };

        let destination = new.join(&file);

        if !added_by_player || destination.exists() {
            continue;
        }

        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }

        fs::copy(old.join(&file), destination)?;
    }

    Ok(())
}

/// Every regular file below `root` as a `/`-separated relative path, except
/// the launcher's own records.
fn list_files(root: &Path) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    let mut pending = vec![PathBuf::new()];

    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(root.join(&directory))? {
            let entry = entry?;
            let relative = directory.join(entry.file_name());
            let kind = entry.file_type()?;

            if kind.is_dir() {
                pending.push(relative);
            } else if kind.is_file()
                && !entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".ygolauncher-")
                && let Some(name) = relative.to_str()
            {
                files.push(name.replace(std::path::MAIN_SEPARATOR, "/"));
            }
        }
    }

    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::WorkDirectory;
    use serde_json::json;

    fn install(root: &Path, name: &str, version: &str, settings: &str, record: bool) -> PathBuf {
        let path = root.join(name);
        write(&path, SETTINGS_FILE, settings);
        write(&path, VERSION_FILE, version);
        write(&path, "Data/Shop.json", version);

        if record {
            record_release(&path).unwrap();
        }

        path
    }

    fn write(root: &Path, file: &str, contents: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn settings(root: &Path) -> serde_json::Value {
        read_settings_file(&root.join(SETTINGS_FILE)).unwrap()
    }

    #[test]
    fn player_changes_survive_an_update() {
        let work = WorkDirectory::create().unwrap();

        let old = install(
            &work.path,
            "old",
            "v1",
            r#"{"Stats": false, "Kept": 1, "Gone": 1, "Retyped": 1,
                "BasePort": 4989, "SupportedGameVersion": "1.0", "UnityPlayerRVA_X": 1}"#,
            true,
        );

        write(
            &old,
            SETTINGS_FILE,
            r#"{"Stats": true, "Kept": 1, "Gone": 2, "Retyped": 2,
                "BasePort": 27080, "SupportedGameVersion": "9.9", "UnityPlayerRVA_X": 9}"#,
        );
        write(&old, "Data/ClientData/Images/mine.png", "art");
        write(&old, "Data/Players/Local/Decks/a.json", "deck");

        let new = install(
            &work.path,
            "new",
            "v2",
            r#"{"Stats": false, "Kept": 5, "Retyped": "x",
                "BasePort": 4989, "SupportedGameVersion": "2.0", "UnityPlayerRVA_X": 2}"#,
            true,
        );

        carry_over(&old, &new).unwrap();

        assert_eq!(
            settings(&new),
            json!({"Stats": true, "Kept": 5, "Retyped": "x",
                "BasePort": 4989, "SupportedGameVersion": "2.0", "UnityPlayerRVA_X": 2})
        );
        assert!(new.join("Data/ClientData/Images/mine.png").is_file());
        assert!(new.join("Data/Players/Local/Decks/a.json").is_file());
        assert_eq!(
            fs::read_to_string(new.join("Data/Shop.json")).unwrap(),
            "v2"
        );
    }

    #[test]
    fn unrecorded_installs_of_the_same_release_are_compared_with_it() {
        let work = WorkDirectory::create().unwrap();
        let old = install(&work.path, "old", "v1", r#"{"Stats": true}"#, false);
        let new = install(&work.path, "new", "v1", r#"{"Stats": false}"#, true);
        write(&old, "Data/mine.txt", "x");

        carry_over(&old, &new).unwrap();

        assert_eq!(settings(&new), json!({"Stats": true}));
        assert!(new.join("Data/mine.txt").is_file());
    }

    #[test]
    fn unrecorded_installs_of_another_release_only_keep_local_players() {
        let work = WorkDirectory::create().unwrap();
        let old = install(&work.path, "old", "v1", r#"{"Stats": true}"#, false);
        let new = install(&work.path, "new", "v2", r#"{"Stats": false}"#, true);
        write(&old, "Data/obsolete.json", "x");
        write(&old, "Data/Players/Local/Player.json", "x");

        carry_over(&old, &new).unwrap();

        assert_eq!(settings(&new), json!({"Stats": false}));
        assert!(!new.join("Data/obsolete.json").exists());
        assert!(new.join("Data/Players/Local/Player.json").is_file());
    }

    #[test]
    fn corrupt_settings_do_not_block_a_repair() {
        let work = WorkDirectory::create().unwrap();
        let old = install(&work.path, "old", "v1", "{}", true);
        let new = install(&work.path, "new", "v1", r#"{"Stats": false}"#, true);
        write(&old, SETTINGS_FILE, "{ nope");

        carry_over(&old, &new).unwrap();
        assert_eq!(settings(&new), json!({"Stats": false}));
    }
}
