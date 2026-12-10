//! Window management. On Windows, building a webview window from a synchronous command or the main
//! thread can deadlock (WebView2), so every window is created from an async task.

use std::time::Duration;

use tauri::webview::PageLoadEvent;
use tauri::window::Color;
use tauri::{AppHandle, Emitter, Manager, Runtime, Theme, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use uuid::Uuid;

pub const DETAIL_WIDTH: f64 = 580.0;
pub const DETAIL_HEIGHT: f64 = 560.0;
pub const DETAIL_COMPLETED_HEIGHT: f64 = 290.0;

fn on_ui(app: &AppHandle, f: impl FnOnce(&AppHandle) + Send + 'static) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move { f(&app) });
}

fn focus<R: Runtime>(w: &WebviewWindow<R>) {
    let _ = w.unminimize();
    let _ = w.show();
    let _ = w.set_focus();
}

/// Linux: the desktop's colour scheme as GNOME and the desktops following it store it, or a dark GTK theme set by
/// hand. Only the colour a window is painted in before its page shows depends on it; the pages follow the desktop.
#[cfg(not(windows))]
pub fn system_dark() -> bool {
    let dark = |s: &str| s.to_lowercase().contains("dark");
    if std::env::var("GTK_THEME").is_ok_and(|t| dark(&t)) {
        return true;
    }
    // GNOME: the Dark style (42+), or a dark GTK theme picked by hand.
    let gsettings = |key: &str| {
        std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", key])
            .stderr(std::process::Stdio::null())
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    };
    if gsettings("color-scheme").contains("prefer-dark") || dark(&gsettings("gtk-theme")) {
        return true;
    }
    // KDE Plasma: the colour scheme (Breeze Dark) in kdeglobals.
    dirs::config_dir()
        .and_then(|c| std::fs::read_to_string(c.join("kdeglobals")).ok())
        .is_some_and(|text| text.lines().any(|l| l.trim_start().starts_with("ColorScheme=") && dark(l)))
}

/// Windows "apps" theme (Settings ▸ Personalization ▸ Colors), which the pages follow via prefers-color-scheme.
#[cfg(windows)]
pub fn system_dark() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    winreg::RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
        .map(|light| light == 0)
        .unwrap_or(false)
}

/// Paints the window and its webview in the page's background colour (--bg in app.css) instead of WebView2's
/// default white, with a matching title bar.
pub fn painted<'a, R: Runtime, M: Manager<R>>(b: WebviewWindowBuilder<'a, R, M>) -> WebviewWindowBuilder<'a, R, M> {
    let dark = system_dark();
    let bg = if dark { Color(0x20, 0x20, 0x20, 0xff) } else { Color(0xf3, 0xf3, 0xf3, 0xff) };
    // Linux: dark when the desktop is (GTK 3 does not follow GNOME's Dark style by itself, and the page's
    // prefers-color-scheme follows GTK); otherwise the desktop's own GTK theme is kept, never forced to light.
    let theme = match (cfg!(windows), dark) {
        (_, true) => Some(Theme::Dark),
        (true, false) => Some(Theme::Light),
        (false, false) => None,
    };
    b.background_color(bg).theme(theme)
}

/// No white flash while a window opens: painted in the page's colours, and hidden until its page has loaded.
fn without_flash<'a, R: Runtime, M: Manager<R>>(b: WebviewWindowBuilder<'a, R, M>) -> WebviewWindowBuilder<'a, R, M> {
    painted(b).visible(false).on_page_load(|w, p| {
        if p.event() == PageLoadEvent::Finished && !w.is_visible().unwrap_or(true) {
            focus(&w);
        }
    })
}

/// Shows a window built `without_flash` once its page has loaded, or after a moment if that event never comes.
fn reveal(w: WebviewWindow) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        if !w.is_visible().unwrap_or(true) {
            focus(&w);
        }
    });
}

/// Opens (or brings forward) the main window. `action` is handed to the page: "add" opens the New Download
/// dialog, "playlist" or "playlist:<url>" the playlist dialog.
pub fn show_main(app: &AppHandle, action: Option<String>) {
    on_ui(app, move |app| {
        if let Some(w) = app.get_webview_window("main") {
            focus(&w);
            if let Some(a) = action {
                let _ = w.emit_to("main", "main-action", a);
            }
            return;
        }
        let url = match action {
            Some(a) => {
                let a = percent_encoding::utf8_percent_encode(&a, percent_encoding::NON_ALPHANUMERIC);
                format!("index.html?action={a}")
            }
            None => "index.html".into(),
        };
        let built = WebviewWindowBuilder::new(app, "main", WebviewUrl::App(url.into()))
            .title("EDM")
            .inner_size(1180.0, 680.0)
            .min_inner_size(860.0, 480.0)
            // Links dropped on the window are handled by the page (HTML5 drag and drop).
            .disable_drag_drop_handler()
            .center();
        let built = without_flash(built).build();
        match built {
            Ok(w) => {
                let handle = app.clone();
                w.on_window_event(move |e| {
                    if matches!(e, tauri::WindowEvent::Destroyed) {
                        // Off the UI thread: it asks the session bus.
                        let handle = handle.clone();
                        tauri::async_runtime::spawn_blocking(move || crate::tray::explain_background_without_tray(&handle));
                    }
                });
                reveal(w)
            }
            Err(e) => eprintln!("main window: {e}"),
        }
    });
}

pub fn show_settings(app: &AppHandle, tab: Option<String>) {
    on_ui(app, move |app| {
        if let Some(w) = app.get_webview_window("settings") {
            focus(&w);
            if let Some(t) = tab {
                let _ = w.emit_to("settings", "settings-tab", t);
            }
            return;
        }
        let url = format!("settings.html#{}", tab.unwrap_or_else(|| "general".into()));
        let built = WebviewWindowBuilder::new(app, "settings", WebviewUrl::App(url.into()))
            .title(crate::i18n::t("Settings"))
            .inner_size(720.0, 640.0)
            .min_inner_size(600.0, 480.0)
            .center();
        let built = without_flash(built).build();
        match built {
            Ok(w) => reveal(w),
            Err(e) => eprintln!("settings window: {e}"),
        }
    });
}

pub fn show_wizard(app: &AppHandle) {
    on_ui(app, |app| {
        if let Some(w) = app.get_webview_window("wizard") {
            focus(&w);
            return;
        }
        let built = WebviewWindowBuilder::new(app, "wizard", WebviewUrl::App("wizard.html".into()))
            .title(crate::i18n::t("Browser Extension Setup"))
            .inner_size(680.0, 520.0)
            .resizable(false)
            .maximizable(false)
            .center();
        let built = without_flash(built).build();
        match built {
            Ok(w) => reveal(w),
            Err(e) => eprintln!("wizard window: {e}"),
        }
    });
}

pub fn detail_label(id: Uuid) -> String {
    format!("detail-{id}")
}

/// Per-download window (IDM style): status, segment bar and connection table.
pub fn show_detail(app: &AppHandle, id: Uuid, completed: bool) {
    on_ui(app, move |app| {
        let label = detail_label(id);
        if let Some(w) = app.get_webview_window(&label) {
            focus(&w);
            return;
        }
        let height = if completed { DETAIL_COMPLETED_HEIGHT } else { DETAIL_HEIGHT };
        let built = WebviewWindowBuilder::new(app, &label, WebviewUrl::App(format!("detail.html?id={id}").into()))
            .title("EDM")
            .inner_size(DETAIL_WIDTH, height)
            .min_inner_size(480.0, 240.0)
            .maximizable(false)
            .center();
        // Shown by the page itself once it has sized the window to its content (detail.js fit), so it does not
        // appear large and then shrink; `reveal` is the fallback.
        let built = painted(built).visible(false).build();
        match built {
            Ok(w) => reveal(w),
            Err(e) => eprintln!("detail window: {e}"),
        }
    });
}

pub fn close_detail(app: &AppHandle, id: Uuid) {
    if let Some(w) = app.get_webview_window(&detail_label(id)) {
        let _ = w.close();
    }
}
