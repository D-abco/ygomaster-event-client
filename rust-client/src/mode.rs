use std::net::{TcpStream, ToSocketAddrs};
use std::thread;
use std::time::Duration;

pub const SERVER_HOST: &str = "ygo.jabco.page";

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Draft,
    Sandbox,
}

impl Mode {
    pub const ALL: [Self; 2] = [Self::Draft, Self::Sandbox];

    pub fn label(self) -> &'static str {
        match self {
            Self::Draft => "Draft",
            Self::Sandbox => "Sandbox",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Draft => "Draft keeps your progression.",
            Self::Sandbox => "Sandbox uses a separate, unlimited profile.",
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

    pub fn token_filename(self) -> &'static str {
        match self {
            // Keep the original Draft identity path exactly as-is:
            // existing players' progression depends on it.
            Self::Draft => "multiplayer-token.txt",
            Self::Sandbox => "multiplayer-token-sandbox.txt",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerStatus {
    pub base_port: bool,
    pub session_port: bool,
}

impl ServerStatus {
    pub fn online(self) -> bool {
        self.base_port && self.session_port
    }

    pub fn label(self) -> &'static str {
        match (self.base_port, self.session_port) {
            (true, true) => "Online",
            (false, false) => "Offline",
            _ => "Partial",
        }
    }
}

/// Probes both ports at once. Blocks, so never call this on the UI thread.
pub fn check_server(mode: Mode) -> ServerStatus {
    thread::scope(|scope| {
        let base = scope.spawn(|| port_reachable(mode.base_port()));
        let session = scope.spawn(|| port_reachable(mode.session_port()));

        ServerStatus {
            base_port: base.join().unwrap_or(false),
            session_port: session.join().unwrap_or(false),
        }
    })
}

pub fn require_server(mode: Mode) -> Result<(), String> {
    let status = check_server(mode);

    let port = if !status.base_port {
        mode.base_port()
    } else if !status.session_port {
        mode.session_port()
    } else {
        return Ok(());
    };

    Err(format!(
        "The {} server is unreachable on port {port}.",
        mode.label()
    ))
}

fn port_reachable(port: u16) -> bool {
    let Ok(addresses) = (SERVER_HOST, port).to_socket_addrs() else {
        return false;
    };

    addresses
        .into_iter()
        .any(|address| TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_ports_down_is_offline_not_partial() {
        let status = |base_port, session_port| {
            ServerStatus {
                base_port,
                session_port,
            }
            .label()
        };

        assert_eq!(status(true, true), "Online");
        assert_eq!(status(true, false), "Partial");
        assert_eq!(status(false, true), "Partial");
        assert_eq!(status(false, false), "Offline");
    }
}
