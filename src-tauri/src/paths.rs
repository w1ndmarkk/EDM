use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static RESOURCE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Called once at startup with Tauri's resource directory (bundled tools and the browser extension live there).
pub fn set_resource_dir(dir: PathBuf) {
    let _ = RESOURCE_DIR.set(strip_verbatim(dir));
}

/// `\\?\C:\…` → `C:\…` (the resource path arrives canonicalized; child processes and the UI want the plain form).
fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => p,
    }
}

pub fn resource_dir() -> PathBuf {
    RESOURCE_DIR.get().cloned().unwrap_or_else(|| {
        std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default()
    })
}

/// %LOCALAPPDATA%\com.edm.downloadmanager — settings, download list, cookies, user-installed tools.
/// Not %LOCALAPPDATA%\EDM: that is where the per-user installer puts the program itself.
/// The uninstaller's "delete app data" option removes this folder. `EDM_DATA_DIR` points it elsewhere (development, tests).
pub fn data_dir() -> PathBuf {
    let dir = match std::env::var_os("EDM_DATA_DIR") {
        Some(d) => PathBuf::from(d),
        None => dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("com.edm.downloadmanager"),
    };
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Short tag of this copy of the app (from its data folder): put in the names of its part files, so a copy with
/// another data folder that downloads into the same folder never takes them for its own leftovers.
pub fn instance_tag() -> &'static str {
    static TAG: OnceLock<String> = OnceLock::new();
    TAG.get_or_init(|| {
        // FNV-1a: the same value on every run and Rust version (std's hasher promises neither).
        let path = data_dir().to_string_lossy().to_lowercase();
        let hash = path.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
        format!("{:08x}", hash as u32)
    })
}

pub fn bin_dir() -> PathBuf {
    data_dir().join("bin")
}

pub fn cookies_dir() -> PathBuf {
    data_dir().join("cookies")
}

/// Stream playlists the page built itself (blob: URLs): saved here for yt-dlp.
pub fn manifests_dir() -> PathBuf {
    data_dir().join("manifests")
}

/// Bundled helper binaries (yt-dlp, ffmpeg, deno; with ".exe" on Windows).
pub fn bundled_tools_dir() -> PathBuf {
    resource_dir().join("tools")
}

/// The Firefox add-on signed by Mozilla (Extension-signed\edm-firefox.xpi in the repository), shipped with the app.
pub fn bundled_firefox_addon() -> PathBuf {
    resource_dir().join("extension-signed").join("edm-firefox.xpi")
}

/// Unpacked copy of the browser extension shipped with the app.
pub fn bundled_extension_dir() -> PathBuf {
    if let Ok(p) = std::env::var("EDM_EXTENSION_DIR") {
        return PathBuf::from(p);
    }
    resource_dir().join("extension")
}

/// The user's Downloads folder (like IDM: category subfolders are created inside it, other files land in it directly).
pub fn default_download_dir() -> PathBuf {
    dirs::download_dir().or_else(|| dirs::home_dir().map(|h| h.join("Downloads"))).unwrap_or_else(std::env::temp_dir)
}

/// Finds `name` (e.g. "yt-dlp.exe") in the directories of %PATH%.
pub fn search_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(name)).find(|p| p.is_file())
}
