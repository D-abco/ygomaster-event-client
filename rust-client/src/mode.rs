use crate::client::{self, ClientState};

use serde_json::Value;
use std::fmt::Write as _;
use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

const SERVER_HOST: &str = "ygo.jabco.page";

static SELECTED_MODE: AtomicU8 = AtomicU8::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Draft,
    Sandbox,
}

impl Mode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Draft => "Draft",
            Self::Sandbox => "Sandbox",
        }
    }

    pub fn base_port(self) -> u16 {
        match self {
            Self::Draft => 27080,
            Self::Sandbox => 27082,
        }
    }

    pub fn session_port(self) -> u16 {
        match self {
            Self::Draft => 27081,
            Self::Sandbox => 27083,
        }
    }

    fn token_filename(self) -> &'static str {
        match self {
            // Keep the existing Draft identity path exactly as-is.
            Self::Draft => "multiplayer-token.txt",
            Self::Sandbox => "multiplayer-token-sandbox.txt",
        }
    }
}

pub fn selected_mode() -> Mode {
    match SELECTED_MODE.load(Ordering::Relaxed) {
        1 => Mode::Sandbox,
        _ => Mode::Draft,
    }
}

pub fn set_selected_mode(mode: Mode) {
    SELECTED_MODE.store(
        match mode {
            Mode::Draft => 0,
            Mode::Sandbox => 1,
        },
        Ordering::Relaxed,
    );
}

fn identity_dir() -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .ok_or_else(|| "LOCALAPPDATA is not available.".to_owned())?;

        return Ok(PathBuf::from(base).join("YgoLauncher"));
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(base) = std::env::var_os("XDG_DATA_HOME") {
            return Ok(PathBuf::from(base).join("YgoLauncher"));
        }

        let home = std::env::var_os("HOME").ok_or_else(|| "HOME is not available.".to_owned())?;

        return Ok(PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("YgoLauncher"));
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        Err("Unsupported operating system.".to_owned())
    }
}

fn settings_path(game_path: &Path) -> PathBuf {
    game_path
        .join("YgoMaster")
        .join("Data")
        .join("ClientData")
        .join("ClientSettings.json")
}

fn read_settings(game_path: &Path) -> Result<Value, String> {
    let path = settings_path(game_path);

    let text = fs::read_to_string(&path)
        .map_err(|error| format!("Could not read {}: {error}", path.display()))?;

    json5::from_str::<Value>(&text)
        .map_err(|error| format!("Could not parse {}: {error}", path.display()))
}

fn current_mode_token(settings: &Value, mode: Mode) -> Option<String> {
    let port = settings.get("BasePort").and_then(Value::as_u64)?;

    if port != u64::from(mode.base_port()) {
        return None;
    }

    let token = settings
        .get("MultiplayerToken")
        .and_then(Value::as_str)?
        .trim();

    if token.is_empty() {
        None
    } else {
        Some(token.to_owned())
    }
}

fn generate_token() -> Result<String, String> {
    let mut bytes = [0_u8; 32];

    getrandom::fill(&mut bytes)
        .map_err(|error| format!("Could not generate player identity: {error}"))?;

    let mut token = String::with_capacity(64);

    for byte in bytes {
        write!(&mut token, "{byte:02x}").map_err(|error| error.to_string())?;
    }

    Ok(token)
}

fn mode_token(settings: &Value, mode: Mode) -> Result<String, String> {
    let dir = identity_dir()?;
    let path = dir.join(mode.token_filename());

    if let Ok(token) = fs::read_to_string(&path) {
        let token = token.trim();

        if !token.is_empty() {
            return Ok(token.to_owned());
        }
    }

    // If this mode is already active in ClientSettings,
    // adopt its current token instead of creating a new
    // server-side player.
    let token = if let Some(token) = current_mode_token(settings, mode) {
        token
    } else {
        generate_token()?
    };

    fs::create_dir_all(&dir)
        .map_err(|error| format!("Could not create {}: {error}", dir.display()))?;

    fs::write(&path, format!("{token}\n"))
        .map_err(|error| format!("Could not save {} identity: {error}", mode.label()))?;

    Ok(token)
}

pub fn configure_mode(game_path: &Path, mode: Mode) -> Result<(), String> {
    let path = settings_path(game_path);
    let mut settings = read_settings(game_path)?;

    let token = mode_token(&settings, mode)?;

    settings["BaseIP"] = Value::String(SERVER_HOST.to_owned());

    settings["BasePort"] = Value::from(mode.base_port());

    settings["SessionServerIP"] = Value::String(SERVER_HOST.to_owned());

    settings["SessionServerPort"] = Value::from(mode.session_port());

    settings["MultiplayerToken"] = Value::String(token);

    settings["DontAutoRunServerExe"] = Value::Bool(true);

    let output = serde_json::to_string_pretty(&settings)
        .map_err(|error| format!("Could not serialize ClientSettings: {error}"))?;

    fs::write(&path, format!("{output}\n"))
        .map_err(|error| format!("Could not write {}: {error}", path.display()))
}

fn mode_config_is_valid(game_path: &Path, mode: Mode) -> bool {
    let Ok(settings) = read_settings(game_path) else {
        return false;
    };

    settings.get("BaseIP").and_then(Value::as_str) == Some(SERVER_HOST)
        && settings.get("BasePort").and_then(Value::as_u64) == Some(u64::from(mode.base_port()))
        && settings.get("SessionServerPort").and_then(Value::as_u64)
            == Some(u64::from(mode.session_port()))
        && settings
            .get("MultiplayerToken")
            .and_then(Value::as_str)
            .is_some_and(|token| !token.trim().is_empty())
        && settings
            .get("DontAutoRunServerExe")
            .and_then(Value::as_bool)
            == Some(true)
}

pub fn inspect_client_any_mode(game_path: &Path) -> ClientState {
    let state = client::inspect_client(game_path);

    match state {
        ClientState::NeedsSetup { .. } if mode_config_is_valid(game_path, Mode::Sandbox) => {
            ClientState::Ready
        }

        other => other,
    }
}

fn port_reachable(port: u16) -> bool {
    let Ok(addresses) = (SERVER_HOST, port).to_socket_addrs() else {
        return false;
    };

    for address in addresses {
        if TcpStream::connect_timeout(&address, Duration::from_millis(1500)).is_ok() {
            return true;
        }
    }

    false
}

pub fn check_mode_server(mode: Mode) -> Result<(), String> {
    if !port_reachable(mode.base_port()) {
        return Err(format!(
            "{} server is unreachable on port {}.",
            mode.label(),
            mode.base_port()
        ));
    }

    if !port_reachable(mode.session_port()) {
        return Err(format!(
            "{} session server is unreachable on port {}.",
            mode.label(),
            mode.session_port()
        ));
    }

    Ok(())
}
