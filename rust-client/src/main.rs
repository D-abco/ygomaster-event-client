#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

mod carryover;
mod client;
mod game_version;
mod installer;
mod launcher;
mod log;
mod manifest;
mod mode;

use client::{
    ClientState, configure_client, inspect_client, installed_mode, installed_version,
    preserve_existing_identity, supported_game_version,
};
use eframe::egui;
use installer::install_or_repair;
use launcher::launch_client;
use manifest::Manifest;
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
            .with_inner_size([680.0, 640.0])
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
    versions: Versions,
    mode: Mode,
    server: ServerStatus,
    manifest: Result<Option<Manifest>, String>,
}

/// Each is `None` when it could not be determined.
#[derive(Default)]
struct Versions {
    /// Installed YgoMaster release, when the launcher installed it.
    ygomaster: Option<String>,
    game: Option<String>,
    /// The game version the installed YgoMaster was made for.
    supported_game: Option<String>,
}

impl Versions {
    fn read(game_path: &Path) -> Self {
        Self {
            ygomaster: installed_version(game_path),
            game: game_version::game_version(game_path),
            supported_game: supported_game_version(game_path),
        }
    }

    fn game_warning(&self) -> Option<String> {
        game_version::compatibility_warning(self.game.as_deref()?, self.supported_game.as_deref()?)
    }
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

    versions: Versions,

    /// The last manifest that loaded. Kept when a later refresh fails.
    manifest: Option<Manifest>,

    identity_window: bool,
    recovery_input: String,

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

            versions: Versions::default(),
            manifest: None,
            identity_window: false,
            recovery_input: String::new(),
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

        log::write(concat!("Started YgoLauncher ", env!("CARGO_PKG_VERSION")));

        app.start_refresh(cc.egui_ctx.clone());

        app
    }

    /// Shows a message to the player and records it in the log.
    fn report(&mut self, message: impl Into<String>) {
        self.activity = message.into();
        log::write(&self.activity);
    }

    fn game_path(&self) -> Option<PathBuf> {
        match &self.game {
            GameState::Ready(game) if game.ready => Some(game.path.clone()),
            _ => None,
        }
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

            let versions = game_path.map(Versions::read).unwrap_or_default();

            let mode = chosen_mode
                .or_else(|| game_path.and_then(installed_mode))
                .unwrap_or(Mode::Draft);

            let (server, manifest) = thread::scope(|scope| {
                let manifest = scope.spawn(manifest::fetch);

                (check_server(mode), manifest.join().unwrap_or(Ok(None)))
            });

            let _ = sender.send(RefreshResult {
                game,
                client,
                versions,
                mode,
                server,
                manifest,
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
        self.report("Preparing YgoMaster setup...");

        let sender = self.install_tx.clone();
        let mode = self.mode;
        let known_manifest = self.manifest.clone();

        thread::spawn(move || {
            let result = (|| {
                preserve_existing_identity(&game_path)?;

                // The server may have moved on since the last refresh.
                let manifest = manifest::fetch().unwrap_or(known_manifest);
                let version = manifest.and_then(|manifest| manifest.ygomaster_version);

                install_or_repair(&game_path, version.as_deref(), |stage| {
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
        self.report(format!("Launching {}...", self.mode.label()));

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

            self.report(match result {
                Ok(()) => "YgoMaster launched.".to_owned(),
                Err(error) => format!("Launch failed: {error}"),
            });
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
            self.versions = result.versions;
            self.mode = result.mode;
            self.mode_chosen = true;
            self.server = ServerState::Known(result.server);

            match result.manifest {
                Ok(manifest) => self.manifest = manifest,
                // Only news is missing, so this is not worth alarming anyone.
                Err(error) => log::write(&error),
            }

            self.refreshing = false;

            let activity = match (&self.game, &self.client, &self.server) {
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

            self.report(activity);
        }
    }

    fn receive_install_messages(&mut self, ctx: &egui::Context) {
        let mut refresh_after = false;

        while let Ok(message) = self.install_rx.try_recv() {
            match message {
                InstallMessage::Progress(progress) => {
                    self.report(progress);
                }

                InstallMessage::Finished(Ok(())) => {
                    self.installing = false;
                    self.report("Setup complete.");

                    refresh_after = true;
                }

                InstallMessage::Finished(Err(error)) => {
                    self.installing = false;

                    self.report(format!("Setup failed: {error}"));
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

        self.show_identity_window(&ctx);

        egui::Panel::bottom("footer").show(ui, |ui| self.show_footer(ui));

        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink(false)
                .show(ui, |ui| self.show_main(ui));
        });
    }
}

impl YgoLauncherApp {
    fn show_main(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let active_mode = self.mode;
        ui.add_space(12.0);

        ui.heading(egui::RichText::new("YgoLauncher").size(27.0));

        self.show_news(ui);

        ui.add_space(12.0);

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

                    if let Some(version) = &self.versions.game {
                        ui.weak(format!("Version {version}"));
                    }

                    if let Some(warning) = self.versions.game_warning() {
                        ui.colored_label(ui.visuals().warn_fg_color, warning);
                    }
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

                    if let Some(required) = self.required_change() {
                        ui.colored_label(
                            ui.visuals().warn_fg_color,
                            format!(
                                "The server uses YgoMaster {required}, but you have {}. \
                                     Click Update before playing.",
                                self.versions
                                    .ygomaster
                                    .as_deref()
                                    .unwrap_or("another version")
                            ),
                        );
                    }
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

        let game_path = self.game_path();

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

            let action = match &self.client {
                ClientState::Missing => Some("Set Up"),
                ClientState::Ready if self.required_change().is_some() => Some("Update"),
                ClientState::Ready | ClientState::Error(_) => Some("Repair"),
                ClientState::NeedsSetup { .. } => Some("Configure"),
                ClientState::Checking | ClientState::Unavailable => None,
            };

            if let Some(label) = action {
                let button = ui.add_enabled(
                    !busy && game_path.is_some(),
                    egui::Button::new(label).min_size(egui::vec2(104.0, 30.0)),
                );

                if button.clicked()
                    && let Some(path) = game_path.clone()
                {
                    if matches!(&self.client, ClientState::NeedsSetup { .. }) {
                        self.configure(&path, &ctx);
                    } else {
                        self.start_install(path, ctx.clone());
                    }
                }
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
    }

    fn required_change(&self) -> Option<&str> {
        self.manifest
            .as_ref()?
            .required_change(self.versions.ygomaster.as_deref())
    }

    fn configure(&mut self, game_path: &Path, ctx: &egui::Context) {
        match configure_client(game_path, self.mode) {
            Ok(()) => {
                self.report("Event client configured.");
                self.start_refresh(ctx.clone());
            }
            Err(error) => self.report(format!("Configuration failed: {error}")),
        }
    }

    fn show_news(&self, ui: &mut egui::Ui) {
        let Some(manifest) = &self.manifest else {
            return;
        };

        let update = manifest.launcher_update();

        if update.is_none() && manifest.event.is_none() && manifest.news.is_none() {
            return;
        }

        ui.add_space(10.0);

        ui.group(|ui| {
            ui.set_width(ui.available_width());

            if let Some(event) = &manifest.event {
                ui.strong(event);
            }

            if let Some(news) = &manifest.news {
                ui.label(news);
            }

            if let Some(update) = update {
                ui.horizontal(|ui| {
                    ui.label(format!("YgoLauncher {} is available.", update.version));

                    if ui.button("Download").on_hover_text(&update.url).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(&update.url));
                    }
                });
            }
        });
    }

    fn show_footer(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);

        ui.horizontal(|ui| {
            let launcher = concat!("YgoLauncher ", env!("CARGO_PKG_VERSION"));

            ui.weak(match &self.versions.ygomaster {
                Some(version) => format!("{launcher} · YgoMaster {version}"),
                None => launcher.to_owned(),
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("Copy diagnostics").clicked() {
                    ui.ctx().copy_text(self.diagnostics());
                    self.report("Diagnostics copied. Paste them where you asked for help.");
                }

                if ui.button("Player identity").clicked() {
                    self.identity_window = true;
                }
            });
        });

        ui.add_space(4.0);
    }

    fn show_identity_window(&mut self, ctx: &egui::Context) {
        let mut open = self.identity_window;

        egui::Window::new("Player identity")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .default_width(460.0)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(
                    "Your progress belongs to an identity stored on this computer. \
                     Keep a recovery code somewhere safe in case you lose it.",
                );

                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    "Anyone who has your code can play as you. Never share it.",
                );

                ui.add_space(6.0);

                if ui
                    .add_enabled(!self.busy(), egui::Button::new("Copy recovery code"))
                    .clicked()
                {
                    self.copy_recovery_code(ctx);
                }

                ui.separator();

                ui.label("Restore an identity on this computer. This replaces the current one.");

                ui.add(
                    egui::TextEdit::multiline(&mut self.recovery_input)
                        .hint_text("Paste a recovery code")
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );

                let can_restore = !self.busy() && !self.recovery_input.trim().is_empty();

                if ui
                    .add_enabled(can_restore, egui::Button::new("Restore"))
                    .clicked()
                {
                    self.restore_identity();
                }

                ui.separator();
                ui.label(&self.activity);
            });

        // Do not leave a pasted code on screen for the next visit.
        if !open {
            self.recovery_input.clear();
        }

        self.identity_window = open;
    }

    fn copy_recovery_code(&mut self, ctx: &egui::Context) {
        // The settings may hold an identity that has not been saved yet.
        let preserved = self
            .game_path()
            .map_or(Ok(()), |path| preserve_existing_identity(&path));

        match preserved.and_then(|()| client::recovery_code()) {
            Ok(code) => {
                ctx.copy_text(code);
                self.report("Recovery code copied. Save it somewhere private.");
            }
            Err(error) => self.report(format!("Could not create a recovery code: {error}")),
        }
    }

    fn restore_identity(&mut self) {
        // Keep whatever is in use now, in case it exists only in the settings.
        let preserved = self
            .game_path()
            .map_or(Ok(()), |path| preserve_existing_identity(&path));

        let modes = match preserved.and_then(|()| client::restore_identities(&self.recovery_input))
        {
            Ok(modes) => modes,
            Err(error) => {
                self.report(format!("Restore failed: {error}"));
                return;
            }
        };

        self.recovery_input.clear();

        // Play writes the settings too, so this only matters for clients that
        // are started some other way.
        if matches!(&self.client, ClientState::Ready)
            && let Some(path) = self.game_path()
            && let Err(error) = configure_client(&path, self.mode)
        {
            self.report(format!("Identity restored, but: {error}"));
            return;
        }

        let names: Vec<_> = modes.into_iter().map(Mode::label).collect();
        self.report(format!("Restored identity: {}.", names.join(" and ")));
    }

    fn diagnostics(&self) -> String {
        let known = |value: &Option<String>| value.clone().unwrap_or_else(|| "unknown".to_owned());

        let server = match &self.server {
            ServerState::Checking => "Checking",
            ServerState::Known(server) => server.label(),
        };

        let text = format!(
            "YgoLauncher {} on {}\n\
             Master Duel: {} (version {}, YgoMaster supports {})\n\
             Game folder: {}\n\
             YgoMaster: {} (version {}, server uses {})\n\
             Server: {} {server}\n\
             \n--- Launcher log ---\n{}\n\
             \n--- Client output ---\n{}\n",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            self.game_status(),
            known(&self.versions.game),
            known(&self.versions.supported_game),
            self.game_path()
                .map_or("unknown".to_owned(), |path| path.display().to_string()),
            self.client_status(),
            known(&self.versions.ygomaster),
            known(
                &self
                    .manifest
                    .as_ref()
                    .and_then(|manifest| manifest.ygomaster_version.clone())
            ),
            self.mode.label(),
            log::recent(40),
            log::recent_client(40),
        );

        client::redact(&text, self.game_path().as_deref())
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
