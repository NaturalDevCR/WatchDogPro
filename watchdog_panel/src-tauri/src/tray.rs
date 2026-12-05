//! Notification-area (tray) icon: the panel keeps running there when its
//! window is closed, and can be opened again or quit from the icon.

use crate::autostart;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Runtime};

pub const TRAY_ID: &str = "main";

/// Set when the user picks "Quit", so closing the window really exits.
pub struct Quitting(pub AtomicBool);

/// Menu items kept around so the UI can translate them.
pub struct TrayItems<R: Runtime> {
    pub open: MenuItem<R>,
    pub autostart: CheckMenuItem<R>,
    pub quit: MenuItem<R>,
}

pub fn show_main<R: Runtime>(app: &AppHandle<R>) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

pub fn quit<R: Runtime>(app: &AppHandle<R>) {
    app.state::<Quitting>().0.store(true, Ordering::SeqCst);
    app.exit(0);
}

pub fn create<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Abrir WatchDogPro", true, None::<&str>)?;
    let autostart_item = CheckMenuItem::with_id(
        app,
        "autostart",
        "Iniciar con Windows",
        true,
        autostart::is_enabled(),
        None::<&str>,
    )?;
    let quit_item = MenuItem::with_id(app, "quit", "Salir", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &autostart_item, &separator, &quit_item])?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("WatchDogPro")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main(app),
            "quit" => quit(app),
            "autostart" => {
                let wanted = !autostart::is_enabled();
                let result = autostart::set(wanted);
                let enabled = autostart::is_enabled();
                if let Some(items) = app.try_state::<TrayItems<R>>() {
                    let _ = items.autostart.set_checked(enabled);
                }
                let _ = app.emit("autostart-changed", enabled);
                if let Err(e) = result {
                    let _ = app.emit("tray-error", e);
                }
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;

    app.manage(TrayItems {
        open,
        autostart: autostart_item,
        quit: quit_item,
    });
    Ok(())
}
