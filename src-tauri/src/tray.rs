//! Tray icon with menu; the app keeps running when the window is closed.

use mailbrain_core::i18n::{tray_open, tray_quit, Lang};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::commands::AppState;

pub const MAIN_WINDOW: &str = "main";

/// Shows and focuses the main window.
pub fn show_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(MAIN_WINDOW) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        crate::events::set_window_visible(app, true);
    }
}

/// Stops the MCP server, the index service and all sync loops (bounded), then ends the process.
fn quit(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        app.state::<AppState>().shutdown().await;
        app.exit(0);
    });
}

/// The menu items, kept so a language change can relabel them.
struct TrayItems {
    open: MenuItem<Wry>,
    quit: MenuItem<Wry>,
}

/// Relabels the tray menu; does nothing before the tray is built.
pub fn set_language(app: &AppHandle, lang: Lang) {
    if let Some(items) = app.try_state::<TrayItems>() {
        let _ = items.open.set_text(tray_open(lang));
        let _ = items.quit.set_text(tray_quit(lang));
    }
}

pub fn build(app: &AppHandle, lang: Lang) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", tray_open(lang), true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", tray_quit(lang), true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit_item])?;

    let mut tray = TrayIconBuilder::new()
        .tooltip("OSULZER Mailbrain")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main_window(app),
            "quit" => quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    app.manage(TrayItems {
        open,
        quit: quit_item,
    });
    Ok(())
}
