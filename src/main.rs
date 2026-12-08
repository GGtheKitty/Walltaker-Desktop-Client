#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    collections::hash_map::DefaultHasher,
    fs,
    hash::{Hash, Hasher},
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use eframe::egui;
use futures_util::{SinkExt, StreamExt};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_tungstenite::{connect_async, tungstenite::Message};
use url::Url;
use winit::event_loop::{ControlFlow, EventLoop};

mod tray;
mod wallpaper;

const DEFAULT_BASE_URL: &str = "https://www.walltaker.com";
const CLIENT_NAME: &str = "Walltaker Client";
const APP_ICON: &[u8] = include_bytes!("../assets/app_icon.png");
const PANIC_WALLPAPER: &[u8] = include_bytes!("../assets/panic_wallpaper.bmp");
const WEBSOCKET_PING_INTERVAL: Duration = Duration::from_secs(60);
const WEBSOCKET_IDLE_TIMEOUT: Duration = Duration::from_secs(180);
const RECONNECT_INITIAL_DELAY: Duration = Duration::from_secs(30);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(300);

fn main() -> eframe::Result<()> {
    #[cfg(target_os = "linux")]
    gtk::init().expect("Could not initialize GTK for the system tray");

    let viewport = egui::ViewportBuilder::default()
        .with_app_id("walltaker-desktop-client")
        .with_inner_size([260.0, 320.0]);
    let viewport = match app_window_icon() {
        Ok(icon) => viewport.with_icon(icon),
        Err(err) => {
            eprintln!("Could not load app icon: {err:#}");
            viewport
        }
    };

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let mut event_loop_builder = EventLoop::<eframe::UserEvent>::with_user_event();
    #[cfg(target_os = "linux")]
    if std::env::var_os("DISPLAY").is_some() {
        use winit::platform::x11::EventLoopBuilderExtX11;
        event_loop_builder.with_x11();
    }
    let event_loop = event_loop_builder.build()?;
    event_loop.set_control_flow(ControlFlow::Wait);
    let event_loop_proxy = event_loop.create_proxy();
    let mut app = eframe::create_native(
        "Walltaker Desktop Client",
        options,
        Box::new(move |cc| Ok(Box::new(WalltakerApp::new(cc, event_loop_proxy.clone())))),
        &event_loop,
    );

    event_loop.run_app(&mut app)?;
    Ok(())
}

fn app_window_icon() -> Result<egui::IconData> {
    let (rgba, width, height) = app_icon_rgba()?;
    Ok(egui::IconData {
        rgba,
        width,
        height,
    })
}

pub(crate) fn app_icon_rgba() -> Result<(Vec<u8>, u32, u32)> {
    let rgba = image::load_from_memory(APP_ICON)
        .context("Bundled app icon could not be decoded")?
        .to_rgba8();
    let (width, height) = rgba.dimensions();
    Ok((rgba.into_raw(), width, height))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AppSettings {
    base_url: String,
    link_id: String,
    #[serde(default)]
    auto_reconnect: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            link_id: String::new(),
            auto_reconnect: false,
        }
    }
}

#[derive(Debug)]
enum WorkerEvent {
    Status(String),
    Connected(String),
    Wallpaper {
        post_url: String,
        set_by: Option<String>,
        updated_at: Option<String>,
    },
    Applied(PathBuf),
    Error(String),
    Stopped,
}

struct WorkerHandle {
    stop_tx: Option<oneshot::Sender<()>>,
    join: Option<thread::JoinHandle<()>>,
}

impl WorkerHandle {
    fn stop(&mut self) {
        if let Some(stop_tx) = self.stop_tx.take() {
            let _ = stop_tx.send(());
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

struct WalltakerApp {
    settings: AppSettings,
    status: String,
    last_post_url: String,
    last_set_by: String,
    last_updated_at: String,
    event_rx: Receiver<WorkerEvent>,
    event_tx: Sender<WorkerEvent>,
    worker: Option<WorkerHandle>,
    settings_path: PathBuf,
    tray: Option<tray::AppTray>,
    tray_attempted: bool,
    event_loop_proxy: winit::event_loop::EventLoopProxy<eframe::UserEvent>,
    native_window: Option<isize>,
    hidden_to_tray: bool,
    exiting: bool,
    startup_reconnect_attempted: bool,
}

impl WalltakerApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        event_loop_proxy: winit::event_loop::EventLoopProxy<eframe::UserEvent>,
    ) -> Self {
        let (event_tx, event_rx) = mpsc::channel();
        let settings_path = settings_path();
        let settings = load_settings(&settings_path).unwrap_or_default();

        Self {
            settings,
            status: "Disconnected".to_owned(),
            last_post_url: String::new(),
            last_set_by: String::new(),
            last_updated_at: String::new(),
            event_rx,
            event_tx,
            worker: None,
            settings_path,
            tray: None,
            tray_attempted: false,
            event_loop_proxy,
            native_window: native_window_handle(cc),
            hidden_to_tray: false,
            exiting: false,
            startup_reconnect_attempted: false,
        }
    }

    fn connect(&mut self) {
        self.disconnect();

        let base_url = self.settings.base_url.trim().to_owned();
        let link_id = self.settings.link_id.trim().to_owned();
        if base_url.is_empty() || link_id.is_empty() {
            self.status = "Enter both a base URL and link ID before connecting.".to_owned();
            return;
        }

        self.settings.auto_reconnect = true;
        if let Err(err) = save_settings(&self.settings_path, &self.settings) {
            self.status = format!("Could not save settings: {err:#}");
        }

        let (stop_tx, stop_rx) = oneshot::channel();
        let event_tx = self.event_tx.clone();
        let join = thread::spawn(move || {
            let runtime = match tokio::runtime::Runtime::new() {
                Ok(runtime) => runtime,
                Err(err) => {
                    send_event(
                        &event_tx,
                        WorkerEvent::Error(format!("Tokio startup failed: {err:#}")),
                    );
                    return;
                }
            };

            runtime.block_on(async move {
                if let Err(err) =
                    run_link_worker(base_url, link_id, event_tx.clone(), stop_rx).await
                {
                    send_event(&event_tx, WorkerEvent::Error(format!("{err:#}")));
                }
                send_event(&event_tx, WorkerEvent::Stopped);
            });
        });

        self.worker = Some(WorkerHandle {
            stop_tx: Some(stop_tx),
            join: Some(join),
        });
        self.status = "Connecting...".to_owned();
    }

    fn disconnect(&mut self) {
        if let Some(mut worker) = self.worker.take() {
            worker.stop();
        }
    }

    fn disconnect_manually(&mut self) {
        self.disconnect();
        self.settings.auto_reconnect = false;
        if let Err(err) = save_settings(&self.settings_path, &self.settings) {
            self.status = format!("Could not save settings: {err:#}");
        }
    }

    fn process_events(&mut self) {
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                WorkerEvent::Status(status) => self.status = status,
                WorkerEvent::Connected(url) => self.status = format!("Connected to {url}"),
                WorkerEvent::Wallpaper {
                    post_url,
                    set_by,
                    updated_at,
                } => {
                    self.last_post_url = post_url;
                    self.last_set_by = set_by.unwrap_or_else(|| "Unknown".to_owned());
                    self.last_updated_at = updated_at.unwrap_or_else(|| "Unknown".to_owned());
                    self.status = "Received wallpaper; applying...".to_owned();
                }
                WorkerEvent::Applied(path) => {
                    self.status = format!("Wallpaper applied from {}", path.display());
                }
                WorkerEvent::Error(err) => self.status = err,
                WorkerEvent::Stopped => {
                    if self.worker.is_some() {
                        self.worker = None;
                    }
                }
            }
        }
    }

    fn ensure_tray(&mut self, ctx: &egui::Context) {
        if self.tray.is_some() || self.tray_attempted {
            return;
        }

        self.tray_attempted = true;
        match tray::AppTray::new(
            ctx.clone(),
            self.event_loop_proxy.clone(),
            self.native_window,
            self.settings_path.clone(),
        ) {
            Ok(tray) => self.tray = Some(tray),
            Err(err) => {
                eprintln!("Could not create app tray icon: {err:#}");
                self.status = "Disconnected. Tray icon could not be created.".to_owned();
            }
        }
    }

    fn maybe_auto_reconnect(&mut self) {
        if self.startup_reconnect_attempted {
            return;
        }

        self.startup_reconnect_attempted = true;
        if self.settings.auto_reconnect
            && !self.settings.base_url.trim().is_empty()
            && !self.settings.link_id.trim().is_empty()
        {
            self.connect();
        }
    }

    fn process_tray_commands(&mut self, ctx: &egui::Context) {
        let Some(tray) = &self.tray else {
            return;
        };

        let commands: Vec<_> = tray.command_rx.try_iter().collect();
        for command in commands {
            match command {
                tray::TrayCommand::Open => self.open_window(ctx),
                tray::TrayCommand::Quit => self.quit(ctx),
                tray::TrayCommand::Panic => self.panic_quit(ctx),
            }
        }
    }

    fn handle_close_request(&mut self, ctx: &egui::Context) {
        if self.exiting || !ctx.input(|input| input.viewport().close_requested()) {
            return;
        }

        if self.tray.is_none() {
            self.exiting = true;
            return;
        }

        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        self.hide_to_tray(ctx);
    }

    fn hide_to_tray(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
        if !self.hidden_to_tray {
            self.hidden_to_tray = true;
            send_background_notification();
        }
    }

    fn open_window(&mut self, ctx: &egui::Context) {
        self.hidden_to_tray = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.exiting = true;
        self.settings.auto_reconnect = self.worker.is_some();
        let _ = save_settings(&self.settings_path, &self.settings);
        self.disconnect();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn panic_quit(&mut self, ctx: &egui::Context) {
        self.exiting = true;
        self.settings.auto_reconnect = false;
        let _ = save_settings(&self.settings_path, &self.settings);
        self.disconnect();
        if let Err(err) = apply_panic_wallpaper() {
            self.status = format!("PANIC wallpaper failed: {err:#}");
            self.exiting = false;
            self.open_window(ctx);
            return;
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

impl eframe::App for WalltakerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(target_os = "linux")]
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }

        self.ensure_tray(ctx);
        self.maybe_auto_reconnect();
        self.process_events();
        self.process_tray_commands(ctx);
        self.handle_close_request(ctx);

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Walltaker Desktop Client");
            ui.add_space(8.0);

            ui.label("Base URL");
            ui.text_edit_singleline(&mut self.settings.base_url);
            ui.add_space(6.0);

            ui.label("Link ID");
            ui.text_edit_singleline(&mut self.settings.link_id);
            ui.add_space(12.0);

            ui.horizontal(|ui| {
                let connected = self.worker.is_some();
                if ui
                    .add_enabled(!connected, egui::Button::new("Connect"))
                    .clicked()
                {
                    self.connect();
                }
                if ui
                    .add_enabled(connected, egui::Button::new("Disconnect"))
                    .clicked()
                {
                    self.disconnect_manually();
                    self.status = "Disconnected".to_owned();
                }
                if ui.button("Save Settings").clicked() {
                    match save_settings(&self.settings_path, &self.settings) {
                        Ok(()) => self.status = "Settings saved.".to_owned(),
                        Err(err) => self.status = format!("Could not save settings: {err:#}"),
                    }
                }
            });

            ui.separator();
            ui.label(format!("Status: {}", self.status));

            if !self.last_post_url.is_empty() {
                ui.add_space(8.0);
                ui.label(format!("Last set by: {}", self.last_set_by));
                ui.label(format!("Last updated: {}", self.last_updated_at));
                ui.hyperlink_to("Open current wallpaper URL", &self.last_post_url);
            }
        });

        // GTK/AppIndicator work is dispatched from this update loop on Linux.
        // A short interval keeps the tray menu responsive without busy-polling.
        let repaint_interval = if cfg!(target_os = "linux") { 16 } else { 250 };
        ctx.request_repaint_after(std::time::Duration::from_millis(repaint_interval));
    }
}

fn send_background_notification() {
    let _ = notify_rust::Notification::new()
        .summary("Walltaker Desktop is still running")
        .body("Use the tray icon to reopen or quit the app.")
        .show();
}

pub(crate) fn apply_panic_wallpaper() -> Result<PathBuf> {
    let image = image::load_from_memory(PANIC_WALLPAPER)
        .context("Bundled PANIC wallpaper could not be decoded")?;
    let (path, image_format) = wallpaper_file("panic")?;
    image
        .save_with_format(&path, image_format)
        .with_context(|| format!("Could not save PANIC wallpaper to {}", path.display()))?;
    wallpaper::set_desktop_wallpaper(&path)?;
    Ok(path)
}

fn native_window_handle(cc: &eframe::CreationContext<'_>) -> Option<isize> {
    let handle = cc.window_handle().ok()?.as_raw();
    match handle {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

async fn run_link_worker(
    base_url: String,
    link_id: String,
    event_tx: Sender<WorkerEvent>,
    mut stop_rx: oneshot::Receiver<()>,
) -> Result<()> {
    let cable_url = cable_url(&base_url)?;
    let mut reconnect_delay = RECONNECT_INITIAL_DELAY;
    let mut wallpaper_state = WallpaperState::default();

    loop {
        match run_link_connection(
            &cable_url,
            &link_id,
            &event_tx,
            &mut stop_rx,
            &mut wallpaper_state,
        )
        .await
        {
            Ok(ConnectionExit::Stopped) => break,
            Err(err) => {
                send_event(
                    &event_tx,
                    WorkerEvent::Error(format!(
                        "{err:#}. Reconnecting in {} seconds...",
                        reconnect_delay.as_secs()
                    )),
                );

                tokio::select! {
                    _ = &mut stop_rx => break,
                    _ = tokio::time::sleep(reconnect_delay) => {}
                }

                reconnect_delay = (reconnect_delay * 2).min(RECONNECT_MAX_DELAY);
            }
        }
    }

    Ok(())
}

enum ConnectionExit {
    Stopped,
}

async fn run_link_connection(
    cable_url: &Url,
    link_id: &str,
    event_tx: &Sender<WorkerEvent>,
    stop_rx: &mut oneshot::Receiver<()>,
    wallpaper_state: &mut WallpaperState,
) -> Result<ConnectionExit> {
    send_event(
        event_tx,
        WorkerEvent::Status(format!("Opening WebSocket {cable_url}")),
    );

    let (socket, _) = tokio::select! {
        _ = &mut *stop_rx => return Ok(ConnectionExit::Stopped),
        result = connect_async(cable_url.as_str()) => {
            result.context("WebSocket connection failed")?
        }
    };
    send_event(event_tx, WorkerEvent::Connected(cable_url.to_string()));

    let (mut write, mut read) = socket.split();
    let identifier = serde_json::json!({
        "channel": "LinkChannel",
        "link_id": link_id,
        "client": CLIENT_NAME,
    })
    .to_string();

    tokio::select! {
        _ = &mut *stop_rx => return Ok(ConnectionExit::Stopped),
        result = write.send(Message::Text(
            serde_json::json!({
                "command": "subscribe",
                "identifier": identifier,
            })
            .to_string()
            .into(),
        )) => {
            result.context("LinkChannel subscription failed")?;
        }
    }

    let mut ping_interval = tokio::time::interval(WEBSOCKET_PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = &mut *stop_rx => return Ok(ConnectionExit::Stopped),
            message = tokio::time::timeout(WEBSOCKET_IDLE_TIMEOUT, read.next()) => {
                let Some(message) = message.context("No WebSocket heartbeat received before timeout")? else {
                    return Err(anyhow!("WebSocket closed by server"));
                };
                let message = message.context("WebSocket read failed")?;
                if let Message::Text(text) = message {
                    handle_socket_text(text.as_str(), event_tx, wallpaper_state).await?;
                }
            }
            _ = ping_interval.tick() => {
                write
                    .send(Message::Ping(Vec::new().into()))
                    .await
                    .context("WebSocket heartbeat ping failed")?;
            }
        }
    }
}

async fn handle_socket_text(
    text: &str,
    event_tx: &Sender<WorkerEvent>,
    wallpaper_state: &mut WallpaperState,
) -> Result<()> {
    let envelope: serde_json::Value =
        serde_json::from_str(text).context("Invalid WebSocket JSON")?;

    if let Some(kind) = envelope.get("type").and_then(|value| value.as_str()) {
        match kind {
            "welcome" => send_event(
                event_tx,
                WorkerEvent::Status("WebSocket opened.".to_owned()),
            ),
            "confirm_subscription" => send_event(
                event_tx,
                WorkerEvent::Status("Subscribed to link updates.".to_owned()),
            ),
            "ping" => {}
            _ => {}
        }
        return Ok(());
    }

    let Some(link) = envelope.get("message") else {
        return Ok(());
    };

    if !link
        .get("success")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
    {
        let why = link
            .get("why")
            .and_then(|value| value.as_str())
            .unwrap_or("Walltaker returned an error for this link.");
        send_event(event_tx, WorkerEvent::Error(why.to_owned()));
        return Ok(());
    }

    let Some(post_url) = link.get("post_url").and_then(|value| value.as_str()) else {
        send_event(
            event_tx,
            WorkerEvent::Status("Link has no wallpaper URL yet.".to_owned()),
        );
        return Ok(());
    };

    send_event(
        event_tx,
        WorkerEvent::Wallpaper {
            post_url: post_url.to_owned(),
            set_by: link
                .get("set_by")
                .and_then(|value| value.as_str())
                .map(ToOwned::to_owned),
            updated_at: link
                .get("updated_at")
                .and_then(|value| value.as_str())
                .map(ToOwned::to_owned),
        },
    );

    match download_and_apply_wallpaper(post_url, wallpaper_state).await {
        Ok(Some(path)) => send_event(event_tx, WorkerEvent::Applied(path)),
        Ok(None) => send_event(
            event_tx,
            WorkerEvent::Status("Wallpaper unchanged; skipped applying.".to_owned()),
        ),
        Err(err) => send_event(event_tx, WorkerEvent::Error(format!("{err:#}"))),
    }

    Ok(())
}

#[derive(Default)]
struct WallpaperState {
    last_applied_hash: Option<u64>,
}

impl WallpaperState {
    fn apply_if_changed(
        &mut self,
        bytes: &[u8],
        apply: impl FnOnce(&str) -> Result<PathBuf>,
    ) -> Result<Option<PathBuf>> {
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        let hash = hasher.finish();
        if self.last_applied_hash == Some(hash) {
            return Ok(None);
        }

        let path = apply(&format!("{hash:016x}"))?;
        // Failed downloads, decoding, saves, and OS changes must remain retryable.
        self.last_applied_hash = Some(hash);
        Ok(Some(path))
    }
}

async fn download_and_apply_wallpaper(
    post_url: &str,
    wallpaper_state: &mut WallpaperState,
) -> Result<Option<PathBuf>> {
    let client = reqwest::Client::builder()
        .user_agent(CLIENT_NAME)
        .build()
        .context("Could not create HTTP client")?;

    let response = client
        .get(post_url)
        .send()
        .await
        .with_context(|| format!("Could not download wallpaper from {post_url}"))?
        .error_for_status()
        .context("Wallpaper download returned an error status")?;

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_owned();

    if content_type.starts_with("video/") || content_type.contains("gif") {
        return Err(anyhow!(
            "Unsupported wallpaper media type: {content_type}. This baseline app applies static images only."
        ));
    }

    let bytes = response
        .bytes()
        .await
        .context("Could not read wallpaper bytes")?;
    wallpaper_state.apply_if_changed(&bytes, |wallpaper_id| {
        let image = image::load_from_memory(&bytes).with_context(|| {
            format!("Downloaded wallpaper was not a supported static image: {post_url}")
        })?;
        let (path, image_format) = wallpaper_file(wallpaper_id)?;
        image
            .save_with_format(&path, image_format)
            .with_context(|| format!("Could not save decoded wallpaper to {}", path.display()))?;
        wallpaper::set_desktop_wallpaper(&path)?;
        Ok(path)
    })
}

#[cfg(test)]
mod wallpaper_state_tests {
    use super::*;

    #[test]
    fn identical_content_skips_apply_but_previous_images_can_return() -> Result<()> {
        let mut state = WallpaperState::default();
        let mut applied = Vec::new();
        for bytes in [b"image A", b"image A", b"image B", b"image A"] {
            state.apply_if_changed(bytes, |id| {
                applied.push(bytes.to_vec());
                Ok(PathBuf::from(id))
            })?;
        }
        assert_eq!(applied, vec![b"image A", b"image B", b"image A"]);
        Ok(())
    }

    #[test]
    fn failed_apply_preserves_previous_hash_and_allows_retry() -> Result<()> {
        let mut state = WallpaperState::default();
        state.apply_if_changed(b"image A", |id| Ok(PathBuf::from(id)))?;
        assert!(
            state
                .apply_if_changed(b"image B", |_| Err(anyhow!("OS failure")))
                .is_err()
        );
        assert!(
            state
                .apply_if_changed(b"image A", |_| panic!("already applied"))
                .is_ok_and(|path| path.is_none())
        );
        assert!(
            state
                .apply_if_changed(b"image B", |id| Ok(PathBuf::from(id)))?
                .is_some()
        );
        Ok(())
    }
}

fn cable_url(base_url: &str) -> Result<Url> {
    let mut normalized = base_url.trim().to_owned();
    if !normalized.contains("://") {
        normalized = format!("https://{normalized}");
    }
    normalized = normalized
        .replacen("https://", "wss://", 1)
        .replacen("http://", "ws://", 1);

    let mut url = Url::parse(&normalized).context("Base URL is not valid")?;
    if !url.path().trim_end_matches('/').ends_with("/cable") {
        url.set_path("/cable");
    }
    Ok(url)
}

fn wallpaper_file(wallpaper_id: &str) -> Result<(PathBuf, image::ImageFormat)> {
    let dir = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("WalltakerDesktopClient");
    fs::create_dir_all(&dir).with_context(|| format!("Could not create {}", dir.display()))?;

    if cfg!(target_os = "windows") {
        Ok((
            dir.join(format!("wallpaper_{wallpaper_id}.bmp")),
            image::ImageFormat::Bmp,
        ))
    } else {
        Ok((
            dir.join(format!("wallpaper_{wallpaper_id}.png")),
            image::ImageFormat::Png,
        ))
    }
}

fn settings_path() -> PathBuf {
    dirs::config_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("WalltakerDesktopClient")
        .join("settings.json")
}

fn load_settings(path: &PathBuf) -> Result<AppSettings> {
    let text =
        fs::read_to_string(path).with_context(|| format!("Could not read {}", path.display()))?;
    serde_json::from_str(&text).context("Settings file was not valid JSON")
}

fn save_settings(path: &PathBuf, settings: &AppSettings) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Could not create {}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(settings).context("Could not serialize settings")?;
    fs::write(path, text).with_context(|| format!("Could not write {}", path.display()))
}

fn send_event(event_tx: &Sender<WorkerEvent>, event: WorkerEvent) {
    let _ = event_tx.send(event);
}
