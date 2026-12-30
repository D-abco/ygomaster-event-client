#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod client;
mod installer;
mod launcher;
mod mode;

use client::{ClientState, configure_client, preserve_existing_identity};
use eframe::egui;
use installer::install_or_repair;
use launcher::launch_client;
use mode::{
    Mode, check_mode_server, configure_mode, inspect_client_any_mode as inspect_client,
    selected_mode, set_selected_mode,
};

use std::{
    net::{TcpStream, ToSocketAddrs},
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

const MASTER_DUEL_APP_ID: u32 = 1_449_850;

const SERVER_HOST: &str = "ygo.jabco.page";
fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([680.0, 580.0])
            .with_min_inner_size([600.0, 500.0]),
        ..Default::default()
    };

    eframe::run_native(
        "YgoLauncher",
        options,
        Box::new(|cc| Ok(Box::new(YgoLauncherApp::new(cc)))),
    )
}

struct GameInfo {
    path: PathBuf,
    ready: bool,
}

enum GameState {
    Checking,
    Ready(GameInfo),
    Missing,
    Error(String),
}

enum ServerState {
    Checking,
    Ready { base_port: bool, session_port: bool },
}

struct RefreshResult {
    game: GameState,
    client: ClientState,
    base_port: bool,
    session_port: bool,
}

struct ServerRefreshResult {
    mode: Mode,
    base_port: bool,
    session_port: bool,
}

enum InstallMessage {
    Progress(String),
    Finished(Result<(), String>),
}

struct YgoLauncherApp {
    game: GameState,
    client: ClientState,
    server: ServerState,

    activity: String,

    refresh_tx: Sender<RefreshResult>,
    refresh_rx: Receiver<RefreshResult>,

    server_refresh_tx: Sender<ServerRefreshResult>,
    server_refresh_rx: Receiver<ServerRefreshResult>,

    install_tx: Sender<InstallMessage>,
    install_rx: Receiver<InstallMessage>,

    refreshing: bool,
    installing: bool,
}

impl YgoLauncherApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (refresh_tx, refresh_rx) = mpsc::channel();
        let (server_refresh_tx, server_refresh_rx) = mpsc::channel();
        let (install_tx, install_rx) = mpsc::channel();

        let mut app = Self {
            game: GameState::Checking,
            client: ClientState::Checking,
            server: ServerState::Checking,

            activity: "Checking your system...".to_owned(),

            refresh_tx,
            refresh_rx,

            server_refresh_tx,
            server_refresh_rx,

            install_tx,
            install_rx,

            refreshing: false,
            installing: false,
        };

        app.start_refresh(cc.egui_ctx.clone());

        app
    }

    fn start_refresh(&mut self, ctx: egui::Context) {
        let mode = selected_mode();
        if self.refreshing || self.installing {
            return;
        }

        self.refreshing = true;

        self.game = GameState::Checking;
        self.client = ClientState::Checking;
        self.server = ServerState::Checking;

        self.activity = "Checking Master Duel, client, and server...".to_owned();

        let sender = self.refresh_tx.clone();

        thread::spawn(move || {
            let game = find_master_duel();

            let client = match &game {
                GameState::Ready(game) if game.ready => inspect_client(&game.path),

                GameState::Checking => ClientState::Checking,

                _ => ClientState::Unavailable,
            };

            let (base_port, session_port) = thread::scope(|scope| {
                let base = scope.spawn(|| check_port(SERVER_HOST, mode.base_port()));

                let session = scope.spawn(|| check_port(SERVER_HOST, mode.session_port()));

                (
                    base.join().unwrap_or(false),
                    session.join().unwrap_or(false),
                )
            });

            let _ = sender.send(RefreshResult {
                game,
                client,
                base_port,
                session_port,
            });

            ctx.request_repaint();
        });
    }

    fn start_server_refresh(&mut self, ctx: egui::Context) {
        let mode = selected_mode();

        self.server = ServerState::Checking;

        let sender = self.server_refresh_tx.clone();

        thread::spawn(move || {
            let (base_port, session_port) = thread::scope(|scope| {
                let base = scope.spawn(|| check_port(SERVER_HOST, mode.base_port()));

                let session = scope.spawn(|| check_port(SERVER_HOST, mode.session_port()));

                (
                    base.join().unwrap_or(false),
                    session.join().unwrap_or(false),
                )
            });

            let _ = sender.send(ServerRefreshResult {
                mode,
                base_port,
                session_port,
            });

            ctx.request_repaint();
        });
    }

    fn start_install(&mut self, game_path: PathBuf, ctx: egui::Context) {
        if self.refreshing || self.installing {
            return;
        }

        self.installing = true;
        self.activity = "Preparing YgoMaster setup...".to_owned();

        let sender = self.install_tx.clone();

        thread::spawn(move || {
            let result = (|| {
                preserve_existing_identity(&game_path)?;

                install_or_repair(&game_path, |stage| {
                    let _ = sender.send(InstallMessage::Progress(stage.to_owned()));

                    ctx.request_repaint();
                })?;

                configure_client(&game_path)?;

                Ok::<(), String>(())
            })();

            let _ = sender.send(InstallMessage::Finished(result));

            ctx.request_repaint();
        });
    }

    fn receive_server_refresh(&mut self) {
        while let Ok(result) = self.server_refresh_rx.try_recv() {
            if result.mode != selected_mode() {
                continue;
            }

            self.server = ServerState::Ready {
                base_port: result.base_port,
                session_port: result.session_port,
            };
        }
    }

    fn receive_refresh(&mut self) {
        self.receive_server_refresh();

        while let Ok(result) = self.refresh_rx.try_recv() {
            self.game = result.game;
            self.client = result.client;

            self.server = ServerState::Ready {
                base_port: result.base_port,
                session_port: result.session_port,
            };

            self.refreshing = false;

            self.activity = match (&self.game, &self.client, &self.server) {
                (
                    GameState::Ready(game),
                    ClientState::Ready,
                    ServerState::Ready {
                        base_port: true,
                        session_port: true,
                    },
                ) if game.ready => "Ready.".to_owned(),

                (GameState::Ready(game), _, _) if !game.ready => {
                    "Master Duel was found, but the installation is incomplete.".to_owned()
                }

                (GameState::Missing, _, _) => "Install Master Duel through Steam first.".to_owned(),

                (GameState::Error(error), _, _) => {
                    format!("Steam check failed: {error}")
                }

                (_, ClientState::Missing, _) => "YgoMaster is not installed yet.".to_owned(),

                (_, ClientState::NeedsSetup { .. }, _) => "Needs configuration.".to_owned(),

                (_, ClientState::Error(error), _) => {
                    format!("YgoMaster check failed: {error}")
                }

                (
                    _,
                    _,
                    ServerState::Ready {
                        base_port: false, ..
                    },
                )
                | (
                    _,
                    _,
                    ServerState::Ready {
                        session_port: false,
                        ..
                    },
                ) => "The event server is not fully reachable.".to_owned(),

                _ => "Ready.".to_owned(),
            };
        }
    }

    fn receive_install_messages(&mut self, ctx: &egui::Context) {
        let mut refresh_after = false;

        while let Ok(message) = self.install_rx.try_recv() {
            match message {
                InstallMessage::Progress(progress) => {
                    self.activity = progress;
                }

                InstallMessage::Finished(Ok(())) => {
                    self.installing = false;
                    self.activity = "Setup complete.".to_owned();

                    refresh_after = true;
                }

                InstallMessage::Finished(Err(error)) => {
                    self.installing = false;

                    self.activity = format!("Setup failed: {error}");
                }
            }
        }

        if refresh_after {
            self.start_refresh(ctx.clone());
        }
    }

    fn game_status(&self) -> &'static str {
        match &self.game {
            GameState::Checking => "Checking",

            GameState::Ready(game) if game.ready => "Ready",

            GameState::Ready(_) => "Incomplete",
            GameState::Missing => "Not found",
            GameState::Error(_) => "Error",
        }
    }

    fn client_status(&self) -> &'static str {
        match &self.client {
            ClientState::Checking => "Checking",
            ClientState::Unavailable => "Unavailable",
            ClientState::Missing => "Not installed",
            ClientState::Ready => "Ready",
            ClientState::NeedsSetup { .. } => "Needs setup",
            ClientState::Error(_) => "Error",
        }
    }
}

impl eframe::App for YgoLauncherApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.receive_refresh();
        self.receive_install_messages(&ctx);

        egui::CentralPanel::default().show(ui, |ui| {
            let active_mode = selected_mode();
            ui.add_space(12.0);

            ui.heading(egui::RichText::new("YgoLauncher").size(27.0));

            ui.add_space(22.0);

            ui.group(|ui| {
                ui.set_width(ui.available_width());

                ui.horizontal(|ui| {
                    ui.heading("Master Duel");

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.strong(self.game_status());
                    });
                });

                match &self.game {
                    GameState::Ready(game) => {
                        ui.add_space(6.0);

                        ui.monospace(game.path.display().to_string());

                        ui.add_space(4.0);

                        ui.weak(format!("Platform: {}", std::env::consts::OS));
                    }

                    GameState::Error(error) => {
                        ui.add_space(6.0);
                        ui.label(error);
                    }

                    GameState::Missing => {
                        ui.add_space(6.0);

                        ui.label("Yu-Gi-Oh! Master Duel was not found.");
                    }

                    GameState::Checking => {
                        ui.add_space(6.0);

                        ui.horizontal(|ui| {
                            ui.spinner();

                            ui.label("Searching Steam libraries...");
                        });
                    }
                }
            });

            ui.add_space(12.0);

            ui.group(|ui| {
                ui.set_width(ui.available_width());

                ui.horizontal(|ui| {
                    ui.heading("Client");

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.strong(self.client_status());
                    });
                });

                ui.add_space(6.0);

                match &self.client {
                    ClientState::Checking => {
                        ui.horizontal(|ui| {
                            ui.spinner();

                            ui.label("Checking YgoMaster...");
                        });
                    }

                    ClientState::Unavailable => {
                        ui.weak("Install Master Duel first.");
                    }

                    ClientState::Missing => {
                        ui.label("Not installed.");
                    }

                    ClientState::Ready => {
                        ui.label("Installed and configured.");
                    }

                    ClientState::NeedsSetup { identity_present } => {
                        if *identity_present {
                            ui.label("Player identity found; configuration needs updating.");
                        } else {
                            ui.label("A player identity will be created during setup.");
                        }
                    }

                    ClientState::Error(error) => {
                        ui.label(error);
                    }
                }
            });

            ui.add_space(12.0);

            ui.group(|ui| {
                ui.set_min_width(ui.available_width());

                ui.horizontal(|ui| {
                    ui.heading(format!("Server · {}", active_mode.label(),));

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        match &self.server {
                            ServerState::Checking => {
                                ui.label("Checking");
                            }

                            ServerState::Ready {
                                base_port,
                                session_port,
                            } => {
                                if *base_port && *session_port {
                                    ui.label("Online");
                                } else {
                                    ui.label("Partial");
                                }
                            }
                        }
                    });
                });

                ui.monospace(format!("ygo.jabco.page:{}", active_mode.base_port(),));

                ui.add_space(4.0);

                match &self.server {
                    ServerState::Checking => {
                        ui.horizontal(|ui| {
                            ui.label(format!("Port {}", active_mode.base_port(),));

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.weak("Checking");
                                },
                            );
                        });

                        ui.horizontal(|ui| {
                            ui.label(format!("Port {}", active_mode.session_port(),));

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.weak("Checking");
                                },
                            );
                        });
                    }

                    ServerState::Ready {
                        base_port,
                        session_port,
                    } => {
                        ui.horizontal(|ui| {
                            ui.label(format!("Port {}", active_mode.base_port(),));

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.weak(if *base_port {
                                        "Reachable"
                                    } else {
                                        "Unavailable"
                                    });
                                },
                            );
                        });

                        ui.horizontal(|ui| {
                            ui.label(format!("Port {}", active_mode.session_port(),));

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.weak(if *session_port {
                                        "Reachable"
                                    } else {
                                        "Unavailable"
                                    });
                                },
                            );
                        });
                    }
                }
            });

            ui.add_space(18.0);

            ui.group(|ui| {
                ui.set_width(ui.available_width());

                ui.strong("Activity");
                ui.add_space(5.0);

                if self.refreshing || self.installing {
                    ui.horizontal(|ui| {
                        ui.spinner();

                        ui.label(&self.activity);
                    });
                } else {
                    ui.label(&self.activity);
                }
            });

            ui.add_space(18.0);

            let busy = self.refreshing || self.installing;

            let game_path = match &self.game {
                GameState::Ready(game) if game.ready => Some(game.path.clone()),

                _ => None,
            };

            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        !busy,
                        egui::Button::new("Refresh").min_size(egui::vec2(92.0, 30.0)),
                    )
                    .clicked()
                {
                    self.start_refresh(ctx.clone());
                }

                ui.separator();

                match &self.client {
                    ClientState::Missing => {
                        if ui
                            .add_enabled(
                                !busy && game_path.is_some(),
                                egui::Button::new("Set Up").min_size(egui::vec2(104.0, 30.0)),
                            )
                            .clicked()
                        {
                            if let Some(path) = game_path.clone() {
                                self.start_install(path, ctx.clone());
                            }
                        }
                    }

                    ClientState::Ready => {
                        if ui
                            .add_enabled(
                                !busy && game_path.is_some(),
                                egui::Button::new("Repair").min_size(egui::vec2(104.0, 30.0)),
                            )
                            .clicked()
                        {
                            if let Some(path) = game_path.clone() {
                                self.start_install(path, ctx.clone());
                            }
                        }
                    }

                    ClientState::NeedsSetup { .. } => {
                        if ui
                            .add_enabled(
                                !busy && game_path.is_some(),
                                egui::Button::new("Configure").min_size(egui::vec2(104.0, 30.0)),
                            )
                            .clicked()
                        {
                            if let Some(path) = game_path.clone() {
                                match configure_client(&path) {
                                    Ok(_) => {
                                        self.activity = "Event client configured.".to_owned();

                                        self.start_refresh(ctx.clone());
                                    }

                                    Err(error) => {
                                        self.activity = format!("Configuration failed: {error}");
                                    }
                                }
                            }
                        }
                    }

                    ClientState::Error(_) => {
                        if ui
                            .add_enabled(
                                !busy && game_path.is_some(),
                                egui::Button::new("Repair").min_size(egui::vec2(104.0, 30.0)),
                            )
                            .clicked()
                        {
                            if let Some(path) = game_path.clone() {
                                self.start_install(path, ctx.clone());
                            }
                        }
                    }

                    _ => {}
                }

                ui.separator();

                let mode = selected_mode();

                ui.horizontal(|ui| {
                    ui.label("Mode:");

                    if ui.selectable_label(mode == Mode::Draft, "Draft").clicked() {
                        if mode != Mode::Draft && !self.refreshing && !self.installing {
                            set_selected_mode(Mode::Draft);
                            self.start_server_refresh(ctx.clone());
                        }
                    }

                    if ui
                        .selectable_label(mode == Mode::Sandbox, "Sandbox")
                        .clicked()
                    {
                        if mode != Mode::Sandbox && !self.refreshing && !self.installing {
                            set_selected_mode(Mode::Sandbox);
                            self.start_server_refresh(ctx.clone());
                        }
                    }
                });

                ui.add_space(6.0);

                ui.small("Draft keeps progression. Sandbox uses a separate unlimited profile.");
                ui.add_space(4.0);

                let client_ready = matches!(&self.client, ClientState::Ready);

                let can_play = !busy
                    && game_path.is_some()
                    && client_ready
                    && cfg!(any(target_os = "windows", target_os = "linux"));

                if ui
                    .add_enabled(
                        can_play,
                        egui::Button::new(format!("Play {}", mode.label()))
                            .min_size(egui::vec2(132.0, 30.0)),
                    )
                    .clicked()
                {
                    if let Some(path) = game_path.clone() {
                        let result = configure_client(&path)
                            .and_then(|_| configure_mode(&path, mode))
                            .and_then(|_| check_mode_server(mode))
                            .and_then(|_| launch_client(&path));

                        match result {
                            Ok(()) => {
                                self.activity = "YgoMaster launched.".to_owned();
                            }

                            Err(error) => {
                                self.activity = format!("Launch failed: {error}");
                            }
                        }
                    }
                }

                if cfg!(target_os = "linux") {
                    ui.weak("Play is currently enabled in the Windows build.");
                }
            });

            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                ui.weak(format!(
                    "YgoLauncher {} · YgoMaster v1.77",
                    env!("CARGO_PKG_VERSION"),
                ));
            });
        });
    }
}

fn find_master_duel() -> GameState {
    let steam = match steamlocate::locate() {
        Ok(steam) => steam,

        Err(error) => {
            return GameState::Error(error.to_string());
        }
    };

    let found = match steam.find_app(MASTER_DUEL_APP_ID) {
        Ok(found) => found,

        Err(error) => {
            return GameState::Error(error.to_string());
        }
    };

    let Some((app, library)) = found else {
        return GameState::Missing;
    };

    let path = library.resolve_app_dir(&app);

    let ready = path.join("masterduel.exe").is_file() && path.join("masterduel_Data").is_dir();

    GameState::Ready(GameInfo { path, ready })
}

fn check_port(host: &str, port: u16) -> bool {
    let addresses = match (host, port).to_socket_addrs() {
        Ok(addresses) => addresses.collect::<Vec<_>>(),

        Err(_) => return false,
    };

    addresses
        .into_iter()
        .any(|address| TcpStream::connect_timeout(&address, Duration::from_secs(3)).is_ok())
}
