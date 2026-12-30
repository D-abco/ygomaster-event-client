use crate::mode::{Mode, SERVER_HOST};

use serde_json::Value;
use sha2::{Digest, Sha256};

use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// YgoMaster expands this to the value of `BaseIP`.
const BASE_IP_PLACEHOLDER: &str = "{BaseIP}";

/// Relative to the YgoMaster folder.
pub const SETTINGS_FILE: &str = "Data/ClientData/ClientSettings.json";

/// Marks a recovery code and the version of its format.
const RECOVERY_PREFIX: &str = "YGO1-";

#[derive(Clone, Debug, PartialEq)]
pub enum ClientState {
    Checking,
    Unavailable,
    Missing,
    Ready,
    NeedsSetup { identity_present: bool },
    Error(String),
}

pub fn inspect_client(game_path: &Path) -> ClientState {
    if !game_path
        .join("YgoMaster")
        .join("YgoMasterClient.exe")
        .is_file()
    {
        return ClientState::Missing;
    }

    // Reported as an error, not NeedsSetup: configuring edits this file, so
    // only a repair can bring it back.
    if !settings_path(game_path).is_file() {
        return ClientState::Error(
            "ClientSettings.json is missing. Use Repair to restore it.".to_owned(),
        );
    }

    let settings = match read_settings(game_path) {
        Ok(settings) => settings,
        Err(error) => return ClientState::Error(error),
    };

    if configured_mode(&settings).is_some() {
        ClientState::Ready
    } else {
        let identity_present = settings_token(&settings).is_some()
            || data_dir()
                .and_then(|dir| read_identity(&dir, Mode::Draft))
                .is_ok_and(|token| token.is_some());

        ClientState::NeedsSetup { identity_present }
    }
}

/// The mode the installed client is currently pointed at, if any.
pub fn installed_mode(game_path: &Path) -> Option<Mode> {
    configured_mode(&read_settings(game_path).ok()?)
}

/// The YgoMaster release recorded by the installer.
pub fn installed_version(game_path: &Path) -> Option<String> {
    let version = fs::read_to_string(
        game_path
            .join("YgoMaster")
            .join(crate::carryover::VERSION_FILE),
    )
    .ok()?;

    Some(version.trim().to_owned()).filter(|version| !version.is_empty())
}

/// The Master Duel version the installed YgoMaster was made for.
pub fn supported_game_version(game_path: &Path) -> Option<String> {
    read_settings(game_path)
        .ok()?
        .get("SupportedGameVersion")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

pub fn configure_client(game_path: &Path, mode: Mode) -> Result<(), String> {
    configure_client_in(game_path, &data_dir()?, mode)
}

fn configure_client_in(game_path: &Path, identities: &Path, mode: Mode) -> Result<(), String> {
    let mut settings = read_settings(game_path)?;

    // The settings file may hold the only copy of the other mode's token,
    // and it is about to be overwritten.
    preserve_identities(&settings, identities)?;

    let token = match read_identity(identities, mode)? {
        Some(token) => token,
        None => {
            let token = generate_token()?;
            save_identity(identities, mode, &token)?;
            token
        }
    };

    let object = settings
        .as_object_mut()
        .ok_or_else(|| "ClientSettings.json is not an object.".to_owned())?;

    for (key, value) in [
        ("BaseIP", Value::from(SERVER_HOST)),
        ("BasePort", Value::from(mode.base_port())),
        ("SessionServerIP", Value::from(BASE_IP_PLACEHOLDER)),
        ("SessionServerPort", Value::from(mode.session_port())),
        ("MultiplayerToken", Value::from(token)),
        ("DontAutoRunServerExe", Value::from(true)),
    ] {
        object.insert(key.to_owned(), value);
    }

    write_settings_file(&settings_path(game_path), &settings)
}

/// Settings that `configure_client` always sets itself.
pub fn is_managed_setting(key: &str) -> bool {
    matches!(
        key,
        "BaseIP"
            | "BasePort"
            | "SessionServerIP"
            | "SessionServerPort"
            | "MultiplayerToken"
            | "DontAutoRunServerExe"
    )
}

/// Encodes every identity on this computer. Whoever has the code can play as
/// this player.
pub fn recovery_code() -> Result<String, String> {
    recovery_code_in(&data_dir()?)
}

fn recovery_code_in(identities: &Path) -> Result<String, String> {
    let mut tokens = serde_json::Map::new();

    for mode in Mode::ALL {
        if let Some(token) = read_identity(identities, mode)? {
            tokens.insert(mode.label().to_owned(), Value::from(token));
        }
    }

    if tokens.is_empty() {
        return Err("There is no player identity yet. Finish setup first.".to_owned());
    }

    let payload = Value::Object(tokens).to_string();

    Ok(format!(
        "{RECOVERY_PREFIX}{}{}",
        hex(payload.as_bytes()),
        checksum(payload.as_bytes())
    ))
}

/// Replaces the identities contained in the code and returns their modes. The
/// current ones are kept beside them as `*.replaced-<time>`.
pub fn restore_identities(code: &str) -> Result<Vec<Mode>, String> {
    restore_identities_in(&data_dir()?, code)
}

fn restore_identities_in(identities: &Path, code: &str) -> Result<Vec<Mode>, String> {
    let tokens = decode_recovery_code(code)
        .ok_or_else(|| "That recovery code is incomplete or mistyped.".to_owned())?;

    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    for (mode, token) in &tokens {
        let path = identities.join(mode.token_filename());

        if path.exists() && read_identity(identities, *mode).ok().flatten().as_ref() != Some(token)
        {
            let kept = identities.join(format!("{}.replaced-{seconds}", mode.token_filename()));

            fs::copy(&path, kept).map_err(|error| {
                format!(
                    "Could not keep the current {} identity: {error}",
                    mode.label()
                )
            })?;
        }

        save_identity(identities, *mode, token)?;
    }

    Ok(tokens.into_iter().map(|(mode, _)| mode).collect())
}

fn decode_recovery_code(code: &str) -> Option<Vec<(Mode, String)>> {
    // Chat apps and line wrapping like to add whitespace.
    let code: String = code.split_whitespace().collect();
    let body = code.strip_prefix(RECOVERY_PREFIX)?;

    let (payload, check) = body.split_at_checked(body.len().checked_sub(8)?)?;
    let payload = unhex(payload)?;

    if !checksum(&payload).eq_ignore_ascii_case(check) {
        return None;
    }

    let tokens: Value = serde_json::from_slice(&payload).ok()?;

    let tokens: Vec<_> = Mode::ALL
        .into_iter()
        .filter_map(|mode| {
            let token = tokens.get(mode.label())?.as_str()?.trim();
            (!token.is_empty()).then(|| (mode, token.to_owned()))
        })
        .collect();

    (!tokens.is_empty()).then_some(tokens)
}

/// Catches truncated or mistyped codes.
fn checksum(payload: &[u8]) -> String {
    hex(&Sha256::digest(payload)[..4])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }

    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).ok())
        .collect()
}

/// Removes identities and the home folder, which contains the user's name,
/// from text that is about to be shared.
pub fn redact(text: &str, game_path: Option<&Path>) -> String {
    let mut secrets: Vec<String> = data_dir()
        .map(|dir| {
            Mode::ALL
                .into_iter()
                .filter_map(|mode| read_identity(&dir, mode).ok().flatten())
                .collect()
        })
        .unwrap_or_default();

    if let Some(settings) = game_path.and_then(|path| read_settings(path).ok()) {
        secrets.extend(settings_token(&settings).map(str::to_owned));
    }

    let home = env::home_dir().map(|home| home.display().to_string());

    redact_values(text, &secrets, home.as_deref())
}

fn redact_values(text: &str, secrets: &[String], home: Option<&str>) -> String {
    let mut text = text.to_owned();

    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        text = text.replace(secret.as_str(), "[identity]");
    }

    match home.filter(|home| home.len() > 1) {
        Some(home) => text.replace(home, "~"),
        None => text,
    }
}

/// Saves any token in the installed settings before a repair replaces them.
pub fn preserve_existing_identity(game_path: &Path) -> Result<(), String> {
    // Missing or corrupt settings are exactly what a repair fixes, so they
    // must not stop it. The old file survives in the installer's backup.
    match read_settings(game_path) {
        Ok(settings) => preserve_identities(&settings, &data_dir()?),
        Err(_) => Ok(()),
    }
}

fn preserve_identities(settings: &Value, identities: &Path) -> Result<(), String> {
    let Some(token) = settings_token(settings) else {
        return Ok(());
    };

    // A token always belongs to the mode its port selects. Anything else is a
    // pre-launcher setup, whose identity becomes the Draft one.
    let port = settings.get("BasePort").and_then(Value::as_u64);

    let owner = Mode::ALL
        .into_iter()
        .find(|mode| port == Some(mode.base_port().into()))
        .unwrap_or(Mode::Draft);

    if read_identity(identities, owner)?.is_none() {
        save_identity(identities, owner, token)?;
    }

    Ok(())
}

fn configured_mode(settings: &Value) -> Option<Mode> {
    let text = |key| settings.get(key).and_then(Value::as_str);
    let port = |key| settings.get(key).and_then(Value::as_u64);

    let connected = text("BaseIP") == Some(SERVER_HOST)
        // Earlier launcher versions wrote the host name out in full.
        && matches!(
            text("SessionServerIP"),
            Some(BASE_IP_PLACEHOLDER | SERVER_HOST)
        )
        && settings.get("DontAutoRunServerExe").and_then(Value::as_bool) == Some(true)
        && settings_token(settings).is_some();

    Mode::ALL.into_iter().find(|mode| {
        connected
            && port("BasePort") == Some(mode.base_port().into())
            && port("SessionServerPort") == Some(mode.session_port().into())
    })
}

fn settings_token(settings: &Value) -> Option<&str> {
    settings
        .get("MultiplayerToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
}

fn settings_path(game_path: &Path) -> PathBuf {
    game_path.join("YgoMaster").join(SETTINGS_FILE)
}

fn read_settings(game_path: &Path) -> Result<Value, String> {
    read_settings_file(&settings_path(game_path))
}

pub fn read_settings_file(path: &Path) -> Result<Value, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;

    json5::from_str(&text).map_err(|error| format!("Could not parse ClientSettings.json: {error}"))
}

pub fn write_settings_file(path: &Path, settings: &Value) -> Result<(), String> {
    let output = serde_json::to_string_pretty(settings)
        .map_err(|error| format!("Could not serialize ClientSettings.json: {error}"))?;

    write_atomic(path, &format!("{output}\n"), false)
        .map_err(|error| format!("Could not write {}: {error}", path.display()))
}

fn generate_token() -> Result<String, String> {
    let mut bytes = [0_u8; 32];

    getrandom::fill(&mut bytes)
        .map_err(|error| format!("Could not generate player identity: {error}"))?;

    Ok(hex(&bytes))
}

fn read_identity(identities: &Path, mode: Mode) -> Result<Option<String>, String> {
    match fs::read_to_string(identities.join(mode.token_filename())) {
        Ok(token) => Ok(Some(token.trim().to_owned()).filter(|token| !token.is_empty())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        // Never treat an unreadable identity as absent: replacing it would
        // cost the player their account.
        Err(error) => Err(format!(
            "Could not read {} player identity: {error}",
            mode.label()
        )),
    }
}

fn save_identity(identities: &Path, mode: Mode, token: &str) -> Result<(), String> {
    fs::create_dir_all(identities)
        .map_err(|error| format!("Could not create identity directory: {error}"))?;

    write_atomic(
        &identities.join(mode.token_filename()),
        &format!("{token}\n"),
        true,
    )
    .map_err(|error| format!("Could not save {} player identity: {error}", mode.label()))
}

/// Writes through a sibling file so a crash cannot leave a truncated one.
fn write_atomic(path: &Path, contents: &str, private: bool) -> io::Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);

    // A leftover from an interrupted write would keep its old permissions.
    let _ = fs::remove_file(&temporary);

    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);

    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    #[cfg(not(unix))]
    let _ = private;

    let result = (|| {
        let mut file = options.open(&temporary)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }

    result
}

/// Where the launcher keeps player identities and its Proton prefix.
pub fn data_dir() -> Result<PathBuf, String> {
    let base = if cfg!(target_os = "windows") {
        env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| "LOCALAPPDATA is unavailable.".to_owned())?
    } else if cfg!(target_os = "linux") {
        match env::var_os("XDG_DATA_HOME").filter(|path| !path.is_empty()) {
            Some(path) => PathBuf::from(path),
            None => env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".local").join("share"))
                .ok_or_else(|| "HOME is unavailable.".to_owned())?,
        }
    } else {
        return Err("Unsupported operating system.".to_owned());
    };

    Ok(base.join("YgoLauncher"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installer::WorkDirectory;

    struct Fixture {
        root: WorkDirectory,
    }

    impl Fixture {
        fn new(settings: &str) -> Self {
            let root = WorkDirectory::create().unwrap();
            let path = settings_path(&root.path);

            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, settings).unwrap();
            fs::write(root.path.join("YgoMaster/YgoMasterClient.exe"), "").unwrap();

            Self { root }
        }

        fn game(&self) -> &Path {
            &self.root.path
        }

        fn identities(&self) -> PathBuf {
            self.root.path.join("identities")
        }

        fn configure(&self, mode: Mode) {
            configure_client_in(self.game(), &self.identities(), mode).unwrap();
        }

        fn token(&self) -> String {
            let settings = read_settings(self.game()).unwrap();
            settings_token(&settings).unwrap().to_owned()
        }
    }

    // Same shape as the upstream file, comments and all.
    const UPSTREAM: &str = r#"{
        "BaseIP": "localhost",
        "BasePort": 4989,
        "SessionServerPort": 4988,
        "SessionServerIP": "{BaseIP}",
        "MultiplayerToken": "",// [WARNING] comment
        "DontAutoRunServerExe": false,
        "ShowConsole": false,
    }"#;

    #[test]
    fn every_mode_is_ready_after_configuring() {
        let fixture = Fixture::new(UPSTREAM);
        assert_eq!(installed_mode(fixture.game()), None);

        for mode in Mode::ALL {
            fixture.configure(mode);
            assert_eq!(installed_mode(fixture.game()), Some(mode));
            assert_eq!(inspect_client(fixture.game()), ClientState::Ready);
        }
    }

    #[test]
    fn settings_written_by_the_old_launcher_are_ready() {
        for (base, session, mode) in [(27080, 27081, Mode::Draft), (27082, 27083, Mode::Sandbox)] {
            let fixture = Fixture::new(&format!(
                r#"{{"BaseIP": "{SERVER_HOST}", "BasePort": {base},
                    "SessionServerIP": "{SERVER_HOST}", "SessionServerPort": {session},
                    "MultiplayerToken": "abc", "DontAutoRunServerExe": true}}"#
            ));

            assert_eq!(installed_mode(fixture.game()), Some(mode));
        }
    }

    #[test]
    fn modes_keep_separate_stable_identities() {
        let fixture = Fixture::new(UPSTREAM);

        fixture.configure(Mode::Draft);
        let draft = fixture.token();
        fixture.configure(Mode::Sandbox);
        let sandbox = fixture.token();

        assert_ne!(draft, sandbox);

        fixture.configure(Mode::Draft);
        assert_eq!(fixture.token(), draft);
        fixture.configure(Mode::Sandbox);
        assert_eq!(fixture.token(), sandbox);
    }

    #[test]
    fn lost_identity_files_are_recovered_from_the_settings() {
        let fixture = Fixture::new(UPSTREAM);

        fixture.configure(Mode::Sandbox);
        let sandbox = fixture.token();
        fs::remove_dir_all(fixture.identities()).unwrap();

        // The Sandbox token must not become the Draft one, nor be lost.
        fixture.configure(Mode::Draft);
        assert_ne!(fixture.token(), sandbox);
        fixture.configure(Mode::Sandbox);
        assert_eq!(fixture.token(), sandbox);
    }

    #[test]
    fn a_pre_launcher_token_becomes_the_draft_identity() {
        let fixture = Fixture::new(r#"{"BasePort": 4989, "MultiplayerToken": "mine"}"#);

        fixture.configure(Mode::Draft);
        assert_eq!(fixture.token(), "mine");
    }

    #[test]
    fn an_unreadable_identity_is_an_error_not_a_new_player() {
        let fixture = Fixture::new(UPSTREAM);
        let path = fixture.identities().join(Mode::Draft.token_filename());

        // Invalid UTF-8 fails the read on every platform.
        fs::create_dir_all(fixture.identities()).unwrap();
        fs::write(&path, [0xff, 0xfe]).unwrap();

        assert!(configure_client_in(fixture.game(), &fixture.identities(), Mode::Draft).is_err());
        assert_eq!(fs::read(&path).unwrap(), [0xff, 0xfe]);
    }

    #[test]
    fn missing_or_corrupt_settings_ask_for_a_repair_and_do_not_block_it() {
        let fixture = Fixture::new("{ nope");
        assert!(matches!(
            inspect_client(fixture.game()),
            ClientState::Error(_)
        ));
        assert!(preserve_existing_identity(fixture.game()).is_ok());

        fs::remove_file(settings_path(fixture.game())).unwrap();
        assert!(matches!(
            inspect_client(fixture.game()),
            ClientState::Error(_)
        ));
        assert!(preserve_existing_identity(fixture.game()).is_ok());
    }

    #[test]
    fn unrelated_settings_survive() {
        let fixture = Fixture::new(UPSTREAM);
        fixture.configure(Mode::Draft);

        let settings = read_settings(fixture.game()).unwrap();
        assert_eq!(settings["ShowConsole"], Value::Bool(false));
    }

    #[test]
    fn a_recovery_code_moves_a_player_to_another_computer() {
        let first = Fixture::new(UPSTREAM);
        first.configure(Mode::Sandbox);
        let sandbox = first.token();
        first.configure(Mode::Draft);
        let draft = first.token();

        let code = recovery_code_in(&first.identities()).unwrap();
        assert!(!code.contains(&draft));

        // The other computer already created an identity of its own.
        let second = Fixture::new(UPSTREAM);
        second.configure(Mode::Draft);
        let replaced = second.token();

        // Wrapped by a chat app.
        let wrapped = format!(" {}\n {} ", &code[..40], &code[40..]);
        assert_eq!(
            restore_identities_in(&second.identities(), &wrapped).unwrap(),
            Mode::ALL
        );

        second.configure(Mode::Draft);
        assert_eq!(second.token(), draft);
        second.configure(Mode::Sandbox);
        assert_eq!(second.token(), sandbox);

        let kept = fs::read_dir(second.identities())
            .unwrap()
            .flatten()
            .find(|entry| entry.file_name().to_string_lossy().contains(".replaced-"))
            .unwrap();
        assert_eq!(fs::read_to_string(kept.path()).unwrap().trim(), replaced);
    }

    #[test]
    fn damaged_recovery_codes_change_nothing() {
        let fixture = Fixture::new(UPSTREAM);
        assert!(recovery_code_in(&fixture.identities()).is_err());

        fixture.configure(Mode::Draft);
        let token = fixture.token();
        let code = recovery_code_in(&fixture.identities()).unwrap();

        let mut mistyped = code.clone().into_bytes();
        mistyped[30] = if mistyped[30] == b'0' { b'1' } else { b'0' };
        let mistyped = String::from_utf8(mistyped).unwrap();

        for bad in [
            "",
            "YGO1-",
            "YGO1-ééééé",
            "hello",
            &code[..code.len() - 1],
            &mistyped,
        ] {
            assert!(
                restore_identities_in(&fixture.identities(), bad).is_err(),
                "{bad}"
            );
        }

        assert_eq!(
            read_identity(&fixture.identities(), Mode::Draft).unwrap(),
            Some(token)
        );
    }

    #[test]
    fn shared_text_has_no_identity_or_home_folder() {
        assert_eq!(
            redact_values(
                "/home/sam/game token=secret",
                &["secret".to_owned(), String::new()],
                Some("/home/sam")
            ),
            "~/game token=[identity]"
        );
    }

    #[cfg(unix)]
    #[test]
    fn identities_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = Fixture::new(UPSTREAM);
        fixture.configure(Mode::Draft);

        let path = fixture.identities().join(Mode::Draft.token_filename());
        let mode = fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
