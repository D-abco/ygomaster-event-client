use serde_json::{Number, Value};

use std::{
    env, fs,
    path::{Path, PathBuf},
};

const SERVER_HOST: &str = "ygo.jabco.page";
const BASE_PORT: u16 = 27_080;
const SESSION_PORT: u16 = 27_081;

#[derive(Clone, Debug)]
pub enum ClientState {
    Checking,
    Unavailable,
    Missing,
    Ready,
    NeedsSetup { identity_present: bool },
    Error(String),
}

pub fn inspect_client(game_path: &Path) -> ClientState {
    let ygo_master = game_path.join("YgoMaster");

    if !ygo_master.join("YgoMasterClient.exe").is_file() {
        return ClientState::Missing;
    }

    let settings_path = settings_path(game_path);

    if !settings_path.is_file() {
        return ClientState::NeedsSetup {
            identity_present: stored_identity_exists(),
        };
    }

    let text = match fs::read_to_string(&settings_path) {
        Ok(text) => text,
        Err(error) => {
            return ClientState::Error(format!("Could not read ClientSettings.json: {error}"));
        }
    };

    let root: Value = match json5::from_str(&text) {
        Ok(root) => root,
        Err(error) => {
            return ClientState::Error(format!("Could not parse ClientSettings.json: {error}"));
        }
    };

    let settings_token = root
        .get("MultiplayerToken")
        .and_then(Value::as_str)
        .filter(|token| !token.trim().is_empty());

    let identity_present = settings_token.is_some() || stored_identity_exists();

    if identity_present && configuration_matches(&root) {
        ClientState::Ready
    } else {
        ClientState::NeedsSetup { identity_present }
    }
}

pub fn configure_client(game_path: &Path) -> Result<String, String> {
    let client_exe = game_path.join("YgoMaster").join("YgoMasterClient.exe");

    if !client_exe.is_file() {
        return Err("YgoMasterClient.exe is not installed.".to_owned());
    }

    let settings_path = settings_path(game_path);

    let text = fs::read_to_string(&settings_path)
        .map_err(|error| format!("Could not read {}: {error}", settings_path.display()))?;

    let mut root: Value = json5::from_str(&text)
        .map_err(|error| format!("Could not parse ClientSettings.json: {error}"))?;

    let existing_token = root
        .get("MultiplayerToken")
        .and_then(Value::as_str)
        .filter(|token| !token.trim().is_empty())
        .map(str::to_owned);

    let token = get_or_create_identity(existing_token.as_deref())?;

    let object = root
        .as_object_mut()
        .ok_or_else(|| "ClientSettings.json is not an object.".to_owned())?;

    object.insert("BaseIP".to_owned(), Value::String(SERVER_HOST.to_owned()));

    object.insert(
        "BasePort".to_owned(),
        Value::Number(Number::from(BASE_PORT)),
    );

    object.insert(
        "SessionServerPort".to_owned(),
        Value::Number(Number::from(SESSION_PORT)),
    );

    object.insert(
        "SessionServerIP".to_owned(),
        Value::String("{BaseIP}".to_owned()),
    );

    object.insert("MultiplayerToken".to_owned(), Value::String(token.clone()));

    object.insert("DontAutoRunServerExe".to_owned(), Value::Bool(true));

    let output = serde_json::to_string_pretty(&root)
        .map_err(|error| format!("Could not serialize ClientSettings.json: {error}"))?;

    fs::write(&settings_path, format!("{output}\n"))
        .map_err(|error| format!("Could not write {}: {error}", settings_path.display()))?;

    Ok(token)
}

fn configuration_matches(root: &Value) -> bool {
    root.get("BaseIP").and_then(Value::as_str) == Some(SERVER_HOST)
        && root.get("BasePort").and_then(Value::as_u64) == Some(BASE_PORT as u64)
        && root.get("SessionServerPort").and_then(Value::as_u64) == Some(SESSION_PORT as u64)
        && root.get("SessionServerIP").and_then(Value::as_str) == Some("{BaseIP}")
        && root.get("DontAutoRunServerExe").and_then(Value::as_bool) == Some(true)
}

fn settings_path(game_path: &Path) -> PathBuf {
    game_path
        .join("YgoMaster")
        .join("Data")
        .join("ClientData")
        .join("ClientSettings.json")
}

fn get_or_create_identity(existing_ygo_master_token: Option<&str>) -> Result<String, String> {
    if let Some(token) = read_identity()? {
        return Ok(token);
    }

    if let Some(token) = existing_ygo_master_token {
        let token = token.trim().to_owned();

        if !token.is_empty() {
            save_identity(&token)?;
            return Ok(token);
        }
    }

    let mut bytes = [0_u8; 32];

    getrandom::fill(&mut bytes)
        .map_err(|error| format!("Could not generate player identity: {error}"))?;

    let token = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();

    save_identity(&token)?;

    Ok(token)
}

fn stored_identity_exists() -> bool {
    matches!(
        read_identity(),
        Ok(Some(token)) if !token.is_empty()
    )
}

fn read_identity() -> Result<Option<String>, String> {
    let path = identity_path()?;

    if !path.is_file() {
        return Ok(None);
    }

    let token = fs::read_to_string(&path)
        .map_err(|error| format!("Could not read player identity: {error}"))?
        .trim()
        .to_owned();

    if token.is_empty() {
        Ok(None)
    } else {
        Ok(Some(token))
    }
}

fn save_identity(token: &str) -> Result<(), String> {
    let path = identity_path()?;

    let parent = path
        .parent()
        .ok_or_else(|| "Could not determine identity directory.".to_owned())?;

    fs::create_dir_all(parent)
        .map_err(|error| format!("Could not create identity directory: {error}"))?;

    fs::write(&path, token).map_err(|error| format!("Could not save player identity: {error}"))
}

fn identity_path() -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    {
        let root =
            env::var_os("LOCALAPPDATA").ok_or_else(|| "LOCALAPPDATA is unavailable.".to_owned())?;

        return Ok(PathBuf::from(root)
            .join("YgoLauncher")
            .join("multiplayer-token.txt"));
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(root) = env::var_os("XDG_DATA_HOME") {
            return Ok(PathBuf::from(root)
                .join("YgoLauncher")
                .join("multiplayer-token.txt"));
        }

        let home = env::var_os("HOME").ok_or_else(|| "HOME is unavailable.".to_owned())?;

        return Ok(PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("YgoLauncher")
            .join("multiplayer-token.txt"));
    }

    #[allow(unreachable_code)]
    Err("Unsupported operating system.".to_owned())
}

pub fn preserve_existing_identity(game_path: &Path) -> Result<(), String> {
    if read_identity()?.is_some() {
        return Ok(());
    }

    let settings_path = settings_path(game_path);

    if !settings_path.is_file() {
        return Ok(());
    }

    let text = fs::read_to_string(&settings_path)
        .map_err(|error| format!("Could not read existing YgoMaster identity: {error}"))?;

    let root: Value = json5::from_str(&text)
        .map_err(|error| format!("Could not parse existing YgoMaster identity: {error}"))?;

    let token = root
        .get("MultiplayerToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty());

    if let Some(token) = token {
        save_identity(token)?;
    }

    Ok(())
}
