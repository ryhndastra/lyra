<p align="center">
  <img src="packaging/icons/lyra_256.png" width="112" height="112" alt="Lyra app icon" />
</p>

<h1 align="center">Lyra</h1>

<p align="center">
  Lightweight cross-platform desktop YouTube Music client built with <strong>Rust</strong> and <strong>Slint</strong> (<code>renderer-software</code>).
</p>

<p align="center">
  Clean desktop GUI without Electron RAM overhead or heavy GPU shader bloat.<br />
  Measured Windows Task Manager footprint: ~16 MB playing open / ~3.5 MB playing in tray.
</p>

---

## Features

- **Cross-platform native GUI:** Runs on Linux, Windows, and macOS using Slint's software renderer with dark and light frosted-glass themes, dynamic album-art tinting, customizable navigation (`Left Sidebar`, `Slim Rail`, `Top Bar`), and selectable app icons (`IXO Kuro`, `IXO Ginger`, `Classic`).
- **Full YouTube Music catalog & Artist Pages:** Pure-Rust InnerTube (`WEB_REMIX`) client for Home mixes, Explore, Bento Search with live suggestions (flat `itemSectionRenderer` parsing + official-song prioritization), **Dedicated Artist Pages** (Latest Release spotlight, expandable numbered Top Songs, Albums, Singles & EPs, Videos, Featured On, circular Related Artists, inline About bio, and Subscribe/Radio actions), Liked Music, playlists, history, and Up Next radio autoplay without spawning `yt-dlp` for browsing.
- **Fast streaming playback:** Direct InnerTube `/player` fast-path (`VISIONOS` / `IOS_PRODUCER` with `visitorData`) plus HLS AAC streaming, bounded `<= 2 MB` streaming ring buffer, `symphonia` decoding, `cpal` output, drag-to-seek, and automatic `yt-dlp` fallback for restricted tracks.
- **Lyra Island & Game Overlay:** Always-on-top per-pixel transparent Dynamic Island (`zwlr_layer_shell_v1` on Linux Wayland, `UpdateLayeredWindow` on Windows) with **Docked Notch** (flush to the screen edge with curved shoulders) and **Floating Pill** modes, **resizable scale (`70%–130%`)**, smooth **edge-slide in/out** animation, **4 themes** (`Nyanko Cozy`, `Vinyl Turntable`, `Pulse Deck`, `Lyric Cinema`), live glass/transparency preview, Smart Auto-Hide, 3-mode game behavior (`Hide in games`, `Summon in games`, `Always on top`), **Quick Peek Hotkey** (`Alt + ~`, `Alt + X`, custom bind, or `lyra --toggle-island`), and automatic appearance on taskbar Minimize or Hide to Tray.
- **Standalone Nyanko Desktop Pet:** Optional full-body pure-vector cat companion (`Kuro`, `Ginger`, `Mochi`) that roams across the full screen edge, climbs onto and perches on top of a bottom-docked Lyra Island, lets you pick it up and drop it with gravity and landing physics, playfully climbs partway up screen edges, waves with click-to-open quick controls (2nd click or outside click hides the buttons cleanly), vibes to your music, and naps when paused (`0 KB` RAM and `0%` CPU when turned off).
- **Local Wi-Fi Phone Remote via QR:** Optional zero-dependency LAN remote (`Settings > Phone Remote`) with a built-in QR code scanner target for iPhone and Android browsers. Control Play/Pause, Next/Prev, seek, volume, queue, synced lyrics + Romaji tap-to-seek, live YouTube Music search, Lyra Island, and Desktop Pet actions with pairing-token security and automatic firewall guidance (`0 KB` RAM and `0` open ports when disabled).
- **Auto-Vibe, Seamless Crossfade & Auto-Duck Volume:** Optional **Auto-Vibe** game/app window trigger playlists (`0%` CPU when off), **Seamless Crossfade** (`Off / 3s / 4s / 5s` equal-power overlap with bounded temporary buffer), **One-Click Vibe Steering** (`More Chill` / `More Hype` inside a rolling 30-track scrollable Queue), and **Auto-Duck Volume** during voice calls, active microphones, or external video playback.
- **Spicy Lyrics & Romaji:** Full-stage synced lyrics with LRCLIB (`+/-3 s` duration match) and InnerTube fallback, click-to-seek, centered active line tracking, and optional Romanization / Romaji for Japanese, Korean, Chinese, Cyrillic, and Thai tracks.
- **Account Login, Library & Playlist Transfer:** Isolated `lyra-login` native OS WebView helper (exits immediately after saving `0600` cookies so the main `lyra` binary links zero GTK/WebKit), multi-channel switching, Like/Unlike sync, playlist rename/edit/cover upload, and a built-in Spotify / Apple Music / CSV Playlist Transfer Studio.
- **Offline Downloads:** Background `yt-dlp` + `ffmpeg` downloader saving `.m4a` files with embedded metadata and cover art for offline playback.
- **Desktop Integrations & Silent Auto-Updater:** Linux MPRIS / Windows SMTC / macOS Now Playing (`souvlaki`), Discord Rich Presence, native system tray (`zbus` SNI on Linux, `tray-icon` on Windows/macOS), single-instance window focus, and built-in GitHub Releases auto-updater (silent Inno Setup upgrades on Windows, atomic swap + live AUR `lyra-bin` awareness on Linux).

## Install

### Windows
Download **`lyra-setup-x86_64.exe`** (silent-update-ready installer) or the portable `.zip` from [GitHub Releases](https://github.com/ryhndastra/lyra/releases).

### Arch Linux (AUR)
```bash
paru -S lyra-bin
# or
yay -S lyra-bin
```

### Debian / Ubuntu, Fedora, AppImage & Tarball
Prebuilt `.deb`, `.rpm`, `.AppImage`, and `.tar.gz` packages are attached to each release on [GitHub Releases](https://github.com/ryhndastra/lyra/releases).

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Space` | Play / Pause |
| `Left` / `Right` | Seek `-5 s` / `+5 s` |
| `M` | Mute / Unmute |
| `Q` | Toggle Queue drawer |
| `L` | Toggle full-stage Spicy Lyrics |
| `Ctrl + ,` | Open / Close Settings |
| `Alt + ~` / `Alt + X` | Quick Peek Lyra Island over games/apps (customizable; on Hyprland bind `lyra --toggle-island`) |
| `Esc` | Close modal, menu, drawer, or exit Lyrics stage |

## Build from Source

### Prerequisites
- Rust toolchain (edition 2024)
- Optional runtime tools: `yt-dlp` (fallback stream resolver & offline downloads) and `ffmpeg` (offline download muxing & cover art)
- Linux build headers: `alsa-lib`, `dbus`, `fontconfig` (and `webkit2gtk-4.1` only if building the separate `crates/lyra-login` helper)

### Commands
```bash
cargo build --workspace --release
./target/release/lyra
```

For development checks and unit tests:
```bash
cargo clippy --all-targets -- -D warnings
cargo test
```

## Security & Privacy

Lyra never asks for your Google password directly. Optional account authentication runs either through the short-lived isolated `lyra-login` OS WebView process on Google's real sign-in page, user-provided `cookies.txt`, pasted `Cookie:` header, or local browser cookie import (`yt-dlp --cookies-from-browser`). On Unix, config and cookie files are stored with `0600` permissions.

## Documentation

- [`docs/PRD.md`](docs/PRD.md): Product requirements, RAM targets, and scope
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md): Tech stack, thread model, memory budget, and ADRs
- [`docs/SYSTEM_DESIGN.md`](docs/SYSTEM_DESIGN.md): Modules, data models, pipelines, and storage layout
- [`docs/ROADMAP.md`](docs/ROADMAP.md): Implementation milestones and progress
