#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod client;
mod installer;
mod launcher;
mod mode;

use client::{
    ClientState, configure_client, inspect_client, installed_mode, installed_version,
    preserve_existing_identity,
};
use eframe::egui;
use installer::install_or_repair;
use launcher::launch_client;
use mode::{Mode, SERVER_HOST, ServerStatus, check_server, require_server};

use std::{
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

const MASTER_DUEL_APP_ID: u32 = 1_449_850;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([680.0, 580.0])
            .with_min_inner_size([600.0, 560.0]),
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
    steam_root: PathBuf,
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
    Known(ServerStatus),
}

struct RefreshResult {
    game: GameState,
    client: ClientState,
    version: Option<String>,
    mode: Mode,
    server: ServerStatus,
}

struct ServerRefreshResult {
    mode: Mode,
    server: ServerStatus,
}

enum InstallMessage {
    Progress(String),
    Finished(Result<(), String>),
}

struct YgoLauncherApp {
    game: GameState,
    client: ClientState,
    server: ServerState,

    /// Installed YgoMaster release, when the launcher installed it.
    version: Option<String>,

    /// The mode Play starts. Taken from the installed client on startup.
    mode: Mode,
    mode_chosen: bool,

    activity: String,

    refresh_tx: Sender<RefreshResult>,
    refresh_rx: Receiver<RefreshResult>,

    server_refresh_tx: Sender<ServerRefreshResult>,
    server_refresh_rx: Receiver<ServerRefreshResult>,

    install_tx: Sender<InstallMessage>,
    install_rx: Receiver<InstallMessage>,

    launch_tx: Sender<Result<(), String>>,
    launch_rx: Receiver<Result<(), String>>,

    refreshing: bool,
    installing: bool,
    launching: bool,
}

impl YgoLauncherApp {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let (refresh_tx, refresh_rx) = mpsc::channel();
        let (server_refresh_tx, server_refresh_rx) = mpsc::channel();
        let (install_tx, install_rx) = mpsc::channel();
        let (launch_tx, launch_rx) = mpsc::channel();

        let mut app = Self {
            game: GameState::Checking,
            client: ClientState::Checking,
            server: ServerState::Checking,

            version: None,
            mode: Mode::Draft,
            mode_chosen: false,

            activity: "Checking your system...".to_owned(),

            refresh_tx,
            refresh_rx,

            server_refresh_tx,
            server_refresh_rx,

            install_tx,
            install_rx,

            launch_tx,
            launch_rx,

            refreshing: false,
            installing: false,
            launching: false,
        };

        app.start_refresh(cc.egui_ctx.clone());

        app
    }

    fn busy(&self) -> bool {
        self.refreshing || self.installing || self.launching
    }

    fn start_refresh(&mut self, ctx: egui::Context) {
        if self.busy() {
            return;
        }

        self.refreshing = true;

        self.game = GameState::Checking;
        self.client = ClientState::Checking;
        self.server = ServerState::Checking;

        self.activity = "Checking Master Duel, client, and server...".to_owned();

        let sender = self.refresh_tx.clone();
        let chosen_mode = self.mode_chosen.then_some(self.mode);

        thread::spawn(move || {
            let game = find_master_duel();

            let client = match &game {
                GameState::Ready(game) if game.ready => inspect_client(&game.path),

                GameState::Checking => ClientState::Checking,

                _ => ClientState::Unavailable,
            };

            let game_path = match &game {
                GameState::Ready(game) => Some(game.path.as_path()),
                _ => None,
            };

            let version = game_path.and_then(installed_version);

            let mode = chosen_mode
                .or_else(|| game_path.and_then(installed_mode))
                .unwrap_or(Mode::Draft);

            let server = check_server(mode);

            let _ = sender.send(RefreshResult {
                game,
                client,
                version,
                mode,
                server,
            });

            ctx.request_repaint();
        });
    }

    fn start_server_refresh(&mut self, ctx: egui::Context) {
        let mode = self.mode;

        self.server = ServerState::Checking;

        let sender = self.server_refresh_tx.clone();

        thread::spawn(move || {
            let server = check_server(mode);

            let _ = sender.send(ServerRefreshResult { mode, server });

            ctx.request_repaint();
        });
    }

    fn start_install(&mut self, game_path: PathBuf, ctx: egui::Context) {
        if self.busy() {
            return;
        }

        self.installing = true;
        self.activity = "Preparing YgoMaster setup...".to_owned();

        let sender = self.install_tx.clone();
        let mode = self.mode;

        thread::spawn(move || {
            let result = (|| {
                preserve_existing_identity(&game_path)?;

                install_or_repair(&game_path, |stage| {
                    let _ = sender.send(InstallMessage::Progress(stage.to_owned()));

                    ctx.request_repaint();
                })?;

                configure_client(&game_path, mode)?;

                Ok::<(), String>(())
            })();

            let _ = sender.send(InstallMessage::Finished(result));

            ctx.request_repaint();
        });
    }

    fn start_launch(&mut self, game_path: PathBuf, steam_root: PathBuf, ctx: egui::Context) {
        if self.busy() {
            return;
        }

        self.launching = true;
        self.activity = format!("Launching {}...", self.mode.label());

        let sender = self.launch_tx.clone();
        let mode = self.mode;

        thread::spawn(move || {
            let _ = sender.send(launch(&game_path, &steam_root, mode));

            ctx.request_repaint();
        });
    }

    fn receive_launch(&mut self) {
        while let Ok(result) = self.launch_rx.try_recv() {
            self.launching = false;

            self.activity = match result {
                Ok(()) => "YgoMaster launched.".to_owned(),
                Err(error) => format!("Launch failed: {error}"),
            };
        }
    }

    fn receive_server_refresh(&mut self) {
        while let Ok(result) = self.server_refresh_rx.try_recv() {
            // The player switched modes again while this check was running.
            if result.mode != self.mode {
                continue;
            }

            self.server = ServerState::Known(result.server);
        }
    }

    fn receive_refresh(&mut self) {
        self.receive_server_refresh();

        while let Ok(result) = self.refresh_rx.try_recv() {
            self.game = result.game;
            self.client = result.client;
            self.version = result.version;
            self.mode = result.mode;
            self.mode_chosen = true;
            self.server = ServerState::Known(result.server);

            self.refreshing = false;

            self.activity = match (&self.game, &self.client, &self.server) {
                (GameState::Ready(game), ClientState::Ready, ServerState::Known(server))
                    if game.ready && server.online() =>
                {
                    "Ready.".to_owned()
                }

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

                (_, _, ServerState::Known(server)) if !server.online() => {
                    format!("The {} server is not fully reachable.", self.mode.label())
                }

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
        self.receive_launch();

        egui::CentralPanel::default().show(ui, |ui| {
            let active_mode = self.mode;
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
                        ui.strong(match &self.server {
                            ServerState::Checking => "Checking",
                            ServerState::Known(server) => server.label(),
                        });
                    });
                });

                ui.monospace(SERVER_HOST);

                ui.add_space(4.0);

                let status = |select: fn(&ServerStatus) -> bool| match &self.server {
                    ServerState::Checking => "Checking",
                    ServerState::Known(server) if select(server) => "Reachable",
                    ServerState::Known(_) => "Unavailable",
                };

                for (port, status) in [
                    (active_mode.base_port(), status(|server| server.base_port)),
                    (
                        active_mode.session_port(),
                        status(|server| server.session_port),
                    ),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(format!("Port {port}"));

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.weak(status);
                        });
                    });
                }
            });

            ui.add_space(18.0);

            ui.group(|ui| {
                ui.set_width(ui.available_width());

                ui.strong("Activity");
                ui.add_space(5.0);

                if self.busy() {
                    ui.horizontal(|ui| {
                        ui.spinner();

                        ui.label(&self.activity);
                    });
                } else {
                    ui.label(&self.activity);
                }
            });

            ui.add_space(18.0);

            let busy = self.busy();

            ui.horizontal(|ui| {
                ui.label("Mode:");

                for mode in Mode::ALL {
                    let clicked = ui
                        .add_enabled(
                            !busy,
                            egui::Button::selectable(self.mode == mode, mode.label()),
                        )
                        .clicked();

                    if clicked && self.mode != mode {
                        self.mode = mode;
                        self.start_server_refresh(ctx.clone());
                    }
                }

                ui.weak(self.mode.description());
            });

            ui.add_space(8.0);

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
                                match configure_client(&path, self.mode) {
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

                let can_play = !busy && matches!(&self.client, ClientState::Ready);

                let play = ui.add_enabled(
                    can_play,
                    egui::Button::new(format!("Play {}", self.mode.label()))
                        .min_size(egui::vec2(132.0, 30.0)),
                );

                if play.clicked()
                    && let GameState::Ready(game) = &self.game
                {
                    let (path, steam_root) = (game.path.clone(), game.steam_root.clone());

                    self.start_launch(path, steam_root, ctx.clone());
                }
            });

            ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                let launcher = concat!("YgoLauncher ", env!("CARGO_PKG_VERSION"));

                ui.weak(match &self.version {
                    Some(version) => format!("{launcher} · YgoMaster {version}"),
                    None => launcher.to_owned(),
                });
            });
        });
    }
}

/// Blocks on the network and on process startup, so runs on a worker thread.
fn launch(game_path: &Path, steam_root: &Path, mode: Mode) -> Result<(), String> {
    require_server(mode)?;
    configure_client(game_path, mode)?;
    launch_client(game_path, steam_root)
}

fn find_master_duel() -> GameState {
    // There can be several Steam installations, such as a leftover Flatpak
    // one next to a native one, and only one of them may have the game.
    let installations = match steamlocate::locate_all() {
        Ok(installations) => installations,
        Err(error) => return GameState::Error(error.to_string()),
    };

    if installations.is_empty() {
        return GameState::Error("Steam was not found.".to_owned());
    }

    let mut failure = None;

    for steam in installations {
        match steam.find_app(MASTER_DUEL_APP_ID) {
            Ok(Some((app, library))) => {
                let path = library.resolve_app_dir(&app);

                let ready =
                    path.join("masterduel.exe").is_file() && path.join("masterduel_Data").is_dir();

                return GameState::Ready(GameInfo {
                    path,
                    steam_root: steam.path().to_owned(),
                    ready,
                });
            }
            Ok(None) => {}
            Err(error) => failure = Some(error.to_string()),
        }
    }

    failure.map_or(GameState::Missing, GameState::Error)
}
