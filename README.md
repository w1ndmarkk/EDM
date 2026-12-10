<p align="center"><img src="docs/icon.png" width="96" alt="EDM"></p>

<h1 align="center">EDM</h1>

<p align="center">Multi-connection download manager for Windows 10/11 and Linux (64-bit), with a browser extension and video downloads.</p>

## Features

- Up to 16 connections per file, pause and resume
- IDM-style categories (Compressed, Documents, Music, Programs, Video) and file-type capture rules
- Extension for Chrome, Chromium, Edge, Brave, Vivaldi, Firefox and Zen: takes over browser downloads and adds a "Download this video" panel (HLS, DASH, audio, subtitles)
- YouTube videos and playlists via yt-dlp (yt-dlp, ffmpeg and deno are bundled)
- English and Turkish interface

## Install

1. Download the installer from [Releases](../../releases) and run it:
   - **Windows:** `EDM_x.y.z_x64-setup.exe` or `.msi`.
   - **Ubuntu 22.04+, Debian 12+:** `sudo apt install ./EDM_x.y.z_amd64.deb`
   - **Fedora, RHEL 10 (with EPEL):** `sudo dnf install ./EDM-x.y.z-1.x86_64.rpm`

   RHEL 9 and its rebuilds are not supported: they have no WebKitGTK 4.1, which the app's window needs.
   On GNOME the tray icon needs the *AppIndicator* extension; without it EDM keeps running after its window is
   closed, and starting it again brings the window back.
2. On first start EDM offers a guided extension setup for each installed browser (later: *Settings ▸ Browser Extensions*):
   - **Firefox, Zen:** the add-on is signed by Mozilla; *Install* opens it and the browser asks to add it.
     It is also attached to each release as `edm-firefox.xpi`.
   - **Chrome, Chromium (ungoogled-chromium too), Edge, Brave, Vivaldi:** the browser stores do not offer EDM, so the extension is loaded from a folder
     (*Developer mode* ▸ *Load unpacked*); the setup prepares the folder and walks you through it.

## Build

Requires Rust (stable) and the Tauri CLI: `cargo install tauri-cli --version "^2"`.

Windows:

```powershell
./scripts/fetch-tools.ps1   # downloads yt-dlp, ffmpeg and deno into Tools/
./scripts/build.ps1         # runs the tests and puts the installers in build/
```

Linux (Ubuntu 22.04: `libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev rpm`):

```bash
bash scripts/fetch-tools.sh                 # downloads yt-dlp, ffmpeg and deno into Tools/linux/
cd src-tauri && cargo test && cargo tauri build   # .deb and .rpm in target/release/bundle/
```

The extension packages are made by `./scripts/pack-extension.ps1`. When the extension changes, sign
`build/edm-extension-firefox-<version>.zip` on [addons.mozilla.org](https://addons.mozilla.org/developers/)
and replace `Extension-signed/edm-firefox.xpi` (`build.ps1` warns while they differ).

## Türkçe

Windows 10/11 ve Linux için çok bağlantılı indirme yöneticisi. Tarayıcı indirmelerini devralır, sayfalardaki videoları ve YouTube oynatma listelerini indirir; arayüz Türkçe.

Kurulum dosyasını [Releases](../../releases) sayfasından indirip çalıştırın. İlk açılışta EDM, kurulu her tarayıcı için eklenti kurulumunda yol gösterir: Firefox ve Zen'de imzalı eklenti tek tıkla kurulur; Chrome, Chromium, Edge, Brave ve Vivaldi'de eklenti Geliştirici modunda bir klasörden yüklenir. Linux'ta Ubuntu 22.04+ için `.deb`, Fedora ve RHEL 10 (EPEL ile) için `.rpm` paketi vardır.

## License

[MIT](LICENSE). Based on [MC Download Manager](https://github.com/mstcvk/mc-download-manager) by Mesut Çevik.
