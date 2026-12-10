//! Browser extension helpers. Supported browsers for the guided setup: Google Chrome, Chromium (ungoogled-chromium
//! too), Microsoft Edge, Brave, Vivaldi, Mozilla Firefox and Zen. Chromium browsers only install extensions
//! silently from their stores, so the extension is loaded unpacked from a folder the app prepares; Firefox and Zen
//! install the add-on signed by Mozilla (or load it as a temporary add-on when that file is not bundled).

use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use crate::paths;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Browser {
    Chrome,
    Chromium,
    Edge,
    Brave,
    Vivaldi,
    Firefox,
    Zen,
}

impl Browser {
    pub const ALL: [Browser; 7] =
        [Browser::Chrome, Browser::Chromium, Browser::Edge, Browser::Brave, Browser::Vivaldi, Browser::Firefox, Browser::Zen];

    pub fn key(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Chromium => "chromium",
            Self::Edge => "edge",
            Self::Brave => "brave",
            Self::Vivaldi => "vivaldi",
            Self::Firefox => "firefox",
            Self::Zen => "zen",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|b| b.key() == key)
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Chrome => "Google Chrome",
            Self::Chromium => "Chromium",
            Self::Edge => "Microsoft Edge",
            Self::Brave => "Brave",
            Self::Vivaldi => "Vivaldi",
            Self::Firefox => "Mozilla Firefox",
            Self::Zen => "Zen Browser",
        }
    }

    /// Firefox and the browsers built on it: they take the Firefox add-on.
    pub fn firefox_family(self) -> bool {
        matches!(self, Self::Firefox | Self::Zen)
    }

    pub fn extensions_page(self) -> &'static str {
        match self {
            Self::Chrome | Self::Chromium => "chrome://extensions",
            Self::Edge => "edge://extensions",
            Self::Brave => "brave://extensions",
            Self::Vivaldi => "vivaldi://extensions",
            Self::Firefox | Self::Zen => "about:debugging#/runtime/this-firefox",
        }
    }

    /// Install location from the "App Paths" registration, then the default install folders.
    #[cfg(windows)]
    pub fn exe_path(self) -> Option<PathBuf> {
        use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
        use winreg::RegKey;
        // Chromium's program is "chrome.exe" too, and that registration belongs to Google Chrome: folders only.
        let (registered, rel): (Option<&str>, &str) = match self {
            Self::Chrome => (Some("chrome.exe"), r"Google\Chrome\Application\chrome.exe"),
            Self::Chromium => (None, r"Chromium\Application\chrome.exe"),
            Self::Edge => (Some("msedge.exe"), r"Microsoft\Edge\Application\msedge.exe"),
            Self::Brave => (Some("brave.exe"), r"BraveSoftware\Brave-Browser\Application\brave.exe"),
            Self::Vivaldi => (Some("vivaldi.exe"), r"Vivaldi\Application\vivaldi.exe"),
            Self::Firefox => (Some("firefox.exe"), r"Mozilla Firefox\firefox.exe"),
            Self::Zen => (Some("zen.exe"), r"Zen Browser\zen.exe"),
        };
        if let Some(exe) = registered {
            let sub = format!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
            for hive in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
                if let Ok(key) = RegKey::predef(hive).open_subkey(&sub) {
                    if let Ok(p) = key.get_value::<String, _>("") {
                        let p = PathBuf::from(p.trim_matches('"'));
                        if p.is_file() {
                            return Some(p);
                        }
                    }
                }
            }
        }
        ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"]
            .iter()
            .filter_map(|v| std::env::var_os(v))
            .map(|base| PathBuf::from(base).join(rel))
            .find(|p| p.is_file())
    }

    /// The browser's launcher: a distribution package (on PATH), a Snap (/snap/bin) or a Flatpak (the launcher
    /// Flatpak exports under the application's ID). All three are started the same way.
    #[cfg(not(windows))]
    pub fn exe_path(self) -> Option<PathBuf> {
        let (names, flatpaks): (&[&str], &[&str]) = match self {
            Self::Chrome => (&["google-chrome", "google-chrome-stable"], &["com.google.Chrome"]),
            Self::Chromium => (
                &["chromium", "chromium-browser", "ungoogled-chromium"],
                &["org.chromium.Chromium", "io.github.ungoogled_software.ungoogled_chromium"],
            ),
            Self::Edge => (&["microsoft-edge", "microsoft-edge-stable"], &["com.microsoft.Edge"]),
            Self::Brave => (&["brave-browser", "brave", "brave-browser-stable"], &["com.brave.Browser"]),
            Self::Vivaldi => (&["vivaldi", "vivaldi-stable"], &["com.vivaldi.Vivaldi"]),
            Self::Firefox => (&["firefox", "firefox-esr"], &["org.mozilla.firefox"]),
            Self::Zen => (&["zen", "zen-browser"], &["app.zen_browser.zen"]),
        };
        let mut export_dirs = vec![PathBuf::from("/var/lib/flatpak/exports/bin")];
        if let Some(data) = dirs::data_dir() {
            export_dirs.push(data.join("flatpak/exports/bin"));
        }
        names
            .iter()
            .find_map(|n| paths::search_path(n))
            .or_else(|| names.iter().map(|n| Path::new("/snap/bin").join(n)).find(|p| p.is_file()))
            .or_else(|| flatpaks.iter().flat_map(|id| export_dirs.iter().map(move |d| d.join(id))).find(|p| p.is_file()))
    }

    pub fn plugin_folder(self) -> PathBuf {
        plugins_root().join(self.name())
    }

    pub fn files_prepared(self) -> bool {
        self.plugin_folder().join("manifest.json").is_file()
    }
}

/// Windows: %LOCALAPPDATA%\com.edm.downloadmanager\Browser Extension (kept out of the Downloads folder, which
/// receives the downloads themselves).
#[cfg(windows)]
pub fn plugins_root() -> PathBuf {
    paths::data_dir().join("Browser Extension")
}

/// Linux: ~/EDM Browser Extension. Browsers installed as a Snap cannot read hidden folders such as ~/.local/share,
/// where the app's own data lives, so the extension has to sit in a visible folder of the home directory.
#[cfg(not(windows))]
pub fn plugins_root() -> PathBuf {
    dirs::home_dir().unwrap_or_else(paths::data_dir).join("EDM Browser Extension")
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct BrowserInfo {
    pub key: &'static str,
    pub name: &'static str,
    pub installed: bool,
    pub files_prepared: bool,
    pub folder: String,
    pub extensions_page: &'static str,
    /// A signed add-on is bundled (Firefox, Zen): one-click install instead of loading a folder.
    pub signed_package: bool,
    /// Firefox or built on it: the wizard's Firefox steps and wording apply.
    pub firefox_family: bool,
}

pub fn list() -> Vec<BrowserInfo> {
    Browser::ALL
        .into_iter()
        .map(|b| BrowserInfo {
            key: b.key(),
            name: b.name(),
            installed: b.exe_path().is_some(),
            files_prepared: b.files_prepared(),
            folder: b.plugin_folder().to_string_lossy().into_owned(),
            extensions_page: b.extensions_page(),
            signed_package: signed_package(b).is_some(),
            firefox_family: b.firefox_family(),
        })
        .collect()
}

fn signed_package(b: Browser) -> Option<PathBuf> {
    b.firefox_family().then(paths::bundled_firefox_addon).filter(|p| p.is_file())
}

/// Where the browser is given the signed add-on from. Windows: the bundled file itself.
#[cfg(windows)]
fn addon_for_browser(xpi: &Path) -> Result<PathBuf, String> {
    Ok(xpi.to_path_buf())
}

/// Linux: a copy in the Downloads folder. A Firefox installed as a Snap or Flatpak is sandboxed and cannot read
/// the app's own files under /usr; Downloads is the one folder both kinds may read.
#[cfg(not(windows))]
fn addon_for_browser(xpi: &Path) -> Result<PathBuf, String> {
    let dir = dirs::download_dir().unwrap_or_else(plugins_root);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let copy = dir.join("edm-firefox.xpi");
    std::fs::copy(xpi, &copy).map_err(|e| e.to_string())?;
    Ok(copy)
}

/// Opens the signed add-on in the browser, which asks the user to confirm the installation.
pub fn install_signed_addon(b: Browser) -> Result<(), String> {
    let xpi = signed_package(b).ok_or_else(|| crate::i18n::t("The signed add-on is not bundled with this EDM."))?;
    let exe = b.exe_path().ok_or_else(|| format!("{} not found", b.name()))?;
    std::process::Command::new(exe).arg(addon_for_browser(&xpi)?).spawn().map(|_| ()).map_err(|e| e.to_string())
}

fn manifest_version(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("manifest.json")).ok()?;
    serde_json::from_str::<Value>(&text).ok()?["version"].as_str().map(str::to_string)
}

/// After an app update: extension folders prepared by an earlier version get the bundled extension. A browser
/// loads an unpacked extension from its folder again when it restarts (or on "Reload"), so the new version arrives
/// without going through the setup again. Returns the browsers whose folders were updated.
pub fn refresh_prepared() -> Vec<Browser> {
    let Some(bundled) = manifest_version(&paths::bundled_extension_dir()) else { return vec![] };
    Browser::ALL
        .into_iter()
        .filter(|b| b.files_prepared() && manifest_version(&b.plugin_folder()).as_deref() != Some(bundled.as_str()))
        .filter(|b| prepare_files(*b).is_ok())
        .collect()
}

/// Copies the unpacked extension into the browser's plugin folder. Returns the folder.
pub fn prepare_files(b: Browser) -> Result<PathBuf, String> {
    let src = paths::bundled_extension_dir();
    if !src.join("manifest.json").is_file() {
        return Err(format!("{} ({})", crate::i18n::t("The bundled extension files are missing."), src.display()));
    }
    let dest = b.plugin_folder();
    std::fs::create_dir_all(plugins_root()).map_err(|e| e.to_string())?;
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|e| e.to_string())?;
    }
    crate::util::copy_dir(&src, &dest).map_err(|e| e.to_string())?;
    let steps = if b.firefox_family() {
        firefox_flavor_file(&dest)?;
        format!(
            "1. Open about:debugging#/runtime/this-firefox in {name}.\r\n\
             2. Click \"Load Temporary Add-on...\" and select manifest.json in this folder.\r\n\
             {name} removes temporary add-ons when it closes; load it again after a restart\r\n\
             (a signed EDM add-on stays installed).\r\n",
            name = b.name()
        )
    } else {
        format!(
            "1. Open {page} in {name}.\r\n\
             2. Turn on \"Developer mode\".\r\n\
             3. Click \"Load unpacked\" and select this folder.\r\n",
            name = b.name(),
            page = b.extensions_page()
        )
    };
    let readme = format!(
        "EDM — {name} extension\r\n\r\n{steps}\r\nDo not move or delete this folder while the extension is installed.\r\n",
        name = b.name()
    );
    let _ = std::fs::write(dest.join("README.txt"), readme);
    Ok(dest)
}

/// Add-on ID on addons.mozilla.org; it must not change once the add-on is signed. ("edm@w1ndmarkk" belonged to a
/// deleted submission: AMO never reuses the ID of a deleted add-on.)
pub const FIREFOX_ADDON_ID: &str = "edm-extension@w1ndmarkk";

/// Turns the Chrome manifest into Firefox's (keep scripts/pack-extension.ps1 in step):
/// a background script instead of a service worker, the add-on ID, no Chrome-only keys, and blocking webRequest
/// (Firefox still allows it: downloads are stopped at the response headers, before any of the file arrives).
pub fn firefox_flavor(m: &mut Value) {
    m["background"] = json!({ "scripts": ["hls.js", "rules.js", "background.js"] });
    if let Some(perms) = m["permissions"].as_array_mut() {
        if !perms.iter().any(|p| p == "webRequestBlocking") {
            perms.push(json!("webRequestBlocking"));
        }
    }
    m["browser_specific_settings"] = json!({
        "gecko": {
            "id": FIREFOX_ADDON_ID,
            // data_collection_permissions: Firefox 140, Firefox for Android 142 (content_scripts "world": "MAIN" needs 128)
            "strict_min_version": "142.0",
            "data_collection_permissions": { "required": ["none"] }
        }
    });
    if let Some(o) = m.as_object_mut() {
        o.remove("minimum_chrome_version");
    }
    if let Some(scripts) = m["content_scripts"].as_array_mut() {
        for cs in scripts.iter_mut().filter_map(Value::as_object_mut) {
            cs.remove("match_origin_as_fallback");
            cs.insert("match_about_blank".into(), Value::Bool(true));
        }
    }
}

fn firefox_flavor_file(dir: &Path) -> Result<(), String> {
    let path = dir.join("manifest.json");
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mut m: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    firefox_flavor(&mut m);
    std::fs::write(&path, serde_json::to_string_pretty(&m).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

/// Opens the browser's extensions page (chrome:// URLs cannot be opened through the shell, only as an argument).
/// Edge ignores edge:// addresses from the command line and shows a new tab instead: it gets a new window, and the
/// user pastes the address. Returns true in that case. Firefox opens about:debugging from the command line.
pub fn open_extensions_page(b: Browser) -> Result<bool, String> {
    let exe = b.exe_path().ok_or_else(|| format!("{} not found", b.name()))?;
    let mut cmd = std::process::Command::new(exe);
    let paste = b == Browser::Edge;
    if paste {
        cmd.arg("--new-window");
    } else {
        cmd.arg(b.extensions_page());
    }
    cmd.spawn().map(|_| paste).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firefox_manifest_from_the_chrome_one() {
        let mut m: Value = serde_json::from_str(include_str!("../../Extension/manifest.json")).unwrap();
        firefox_flavor(&mut m);
        assert_eq!(m["background"], json!({ "scripts": ["hls.js", "rules.js", "background.js"] }));
        assert!(m["permissions"].as_array().unwrap().iter().any(|p| p == "webRequestBlocking"));
        assert_eq!(m["browser_specific_settings"]["gecko"]["id"], FIREFOX_ADDON_ID);
        assert!(m.get("minimum_chrome_version").is_none());
        for cs in m["content_scripts"].as_array().unwrap() {
            assert!(cs.get("match_origin_as_fallback").is_none());
            assert_eq!(cs["match_about_blank"], true);
        }
        // Everything else stays as it is.
        assert_eq!(m["manifest_version"], 3);
        assert_eq!(m["content_scripts"][0]["world"], "MAIN");
    }
}
