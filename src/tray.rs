use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    time::Instant,
};

use anyhow::{Context, Result, anyhow};
use eframe::{UserEvent, egui};
use notify_rust::Notification;
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem},
};
use winit::event_loop::EventLoopProxy;

const OPEN_ID: &str = "walltaker_desktop_open";
const QUIT_ID: &str = "walltaker_desktop_quit";
const PANIC_ID: &str = "walltaker_desktop_panic";

#[derive(Debug, Clone, Copy)]
pub enum TrayCommand {
    Open,
    Quit,
    Panic,
}

pub struct AppTray {
    _tray_icon: TrayIcon,
    pub command_rx: Receiver<TrayCommand>,
}

impl AppTray {
    pub fn new(
        ctx: egui::Context,
        event_loop_proxy: EventLoopProxy<UserEvent>,
        native_window: Option<isize>,
        settings_path: PathBuf,
    ) -> Result<Self> {
        let (command_tx, command_rx) = mpsc::channel();
        let open_item = MenuItem::with_id(OPEN_ID, "Open", true, None);
        let quit_item = MenuItem::with_id(QUIT_ID, "Quit", true, None);
        let panic_item = MenuItem::with_id(PANIC_ID, "PANIC", true, None);
        let menu = Menu::with_items(&[&open_item, &quit_item, &panic_item])?;

        let menu_command_tx = command_tx.clone();
        let menu_ctx = ctx.clone();
        let menu_proxy = event_loop_proxy.clone();
        let menu_settings_path = settings_path.clone();
        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let command = match event.id().as_ref() {
                OPEN_ID => Some(TrayCommand::Open),
                QUIT_ID => Some(TrayCommand::Quit),
                PANIC_ID => Some(TrayCommand::Panic),
                _ => None,
            };

            if let Some(command) = command {
                execute_direct_command(command, native_window, &menu_settings_path);
                let _ = menu_command_tx.send(command);
                wake_app(&menu_ctx, &menu_proxy);
            }
        }));

        let tray_command_tx = command_tx.clone();
        let tray_ctx = ctx;
        let tray_proxy = event_loop_proxy;
        let tray_native_window = native_window;
        TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| match event {
            TrayIconEvent::Click {
                button,
                button_state,
                ..
            } if button == tray_icon::MouseButton::Left
                && button_state == tray_icon::MouseButtonState::Up =>
            {
                open_window_direct(tray_native_window);
                let _ = tray_command_tx.send(TrayCommand::Open);
                wake_app(&tray_ctx, &tray_proxy);
            }
            TrayIconEvent::DoubleClick { .. } => {
                open_window_direct(tray_native_window);
                let _ = tray_command_tx.send(TrayCommand::Open);
                wake_app(&tray_ctx, &tray_proxy);
            }
            _ => {}
        }));

        let tray_icon = TrayIconBuilder::new()
            .with_tooltip("Walltaker Desktop")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_icon(tray_icon()?)
            .build()?;

        Ok(Self {
            _tray_icon: tray_icon,
            command_rx,
        })
    }
}

fn execute_direct_command(
    command: TrayCommand,
    native_window: Option<isize>,
    settings_path: &PathBuf,
) {
    match command {
        TrayCommand::Open => open_window_direct(native_window),
        TrayCommand::Quit => {
            std::process::exit(0);
        }
        TrayCommand::Panic => match crate::apply_panic_wallpaper().context("PANIC failed") {
            Ok(_) => {
                let _ = set_auto_reconnect(settings_path, false);
                std::process::exit(0);
            }
            Err(err) => {
                let _ = Notification::new()
                    .summary("Walltaker Desktop PANIC failed")
                    .body(&format!("{err:#}"))
                    .show();
            }
        },
    }
}

fn set_auto_reconnect(settings_path: &PathBuf, auto_reconnect: bool) -> Result<()> {
    let text = std::fs::read_to_string(settings_path)
        .with_context(|| format!("Could not read {}", settings_path.display()))?;
    let mut value: serde_json::Value =
        serde_json::from_str(&text).context("Settings file was not valid JSON")?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| anyhow!("Settings file root was not a JSON object"))?;
    object.insert("auto_reconnect".to_owned(), auto_reconnect.into());
    let text = serde_json::to_string_pretty(&value).context("Could not serialize settings")?;
    std::fs::write(settings_path, text)
        .with_context(|| format!("Could not write {}", settings_path.display()))
}

#[cfg(target_os = "windows")]
fn open_window_direct(native_window: Option<isize>) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
    };

    let Some(hwnd) = native_window else {
        return;
    };

    unsafe {
        ShowWindow(hwnd as _, SW_SHOW);
        ShowWindow(hwnd as _, SW_RESTORE);
        SetForegroundWindow(hwnd as _);
    }
}

#[cfg(not(target_os = "windows"))]
fn open_window_direct(_native_window: Option<isize>) {}

fn wake_app(ctx: &egui::Context, event_loop_proxy: &EventLoopProxy<UserEvent>) {
    let viewport_id = egui::ViewportId::ROOT;
    let _ = event_loop_proxy.send_event(UserEvent::RequestRepaint {
        viewport_id,
        when: Instant::now(),
        cumulative_pass_nr: ctx.cumulative_pass_nr_for(viewport_id),
    });
}

fn tray_icon() -> Result<Icon> {
    let (rgba, width, height) = crate::app_icon_rgba()?;
    Ok(Icon::from_rgba(rgba, width, height)?)
}
