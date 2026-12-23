<p align="center">
  <img src="https://raw.githubusercontent.com/eltonfabricio10/bigtube/main/assets/banner.svg" alt="BigTube Banner" width="100%">
</p>

<p align="center">
  <b>English</b> · <a href="docs/README.pt-BR.md">Português (BR)</a> · <a href="docs/README.es.md">Español</a> · <a href="docs/README.fr.md">Français</a>
</p>

# 🎬 BigTube

> **The Multimedia Downloader for Linux**

**BigTube** is a modern, fast, and elegant desktop application built in **Rust** with **GTK4**, **Libadwaita**, and **GStreamer**. Designed for those who accept nothing less than perfection when downloading content from the internet, BigTube turns the complexity of `yt-dlp` into an intuitive and powerful tool — a fast, native binary.

---

## 📸 Screenshots

#### 🔍 Search Manager
<p align="center">
  <img src="docs/screenshots/01-main.png" alt="BigTube — Search Manager" width="80%">
</p>

#### 🎚️ Format Picker &nbsp;·&nbsp; ⚙️ Settings
<p align="center">
  <img src="docs/screenshots/04-formats.png" alt="Side-by-side video and audio quality picker" width="48%">
  &nbsp;
  <img src="docs/screenshots/02-settings.png" alt="Settings" width="48%">
</p>

#### 🔄 Media Converter &nbsp;·&nbsp; 💖 Donations
<p align="center">
  <img src="docs/screenshots/03-converter.png" alt="Built-in media converter" width="48%">
  &nbsp;
  <img src="docs/screenshots/05-donations.png" alt="Donations dialog" width="30%">
</p>

---

## ✨ Features

### 🔍 Search & Discovery
- **Built-in YouTube search** - Search without opening a browser, with a result-type filter: **Videos**, **Live**, **Channels**, or **Playlists**
- **Native YouTube Music search** - Music only (no podcasts), via YouTube Music's own API, filtered by **Songs**, **Albums**, **Artists**, or **Playlists**; songs come in as audio and music videos as video
- **Direct Links** - Support for 400+ sites via URL
- **Open containers** - Open a channel, album, artist, or playlist in a modal listing all its videos/tracks, with **Play all**, **Download all**, and a selection mode to download only the checked ones
- **Playlists by link** - Paste a YouTube playlist link (`playlist?list=` or `watch?v=...&list=`) and the search lists up to the first 500 videos (bounded to keep very large playlists responsive)
- **Search suggestions** - Local search history plus online autocomplete as you type, with full keyboard navigation (↑/↓ to move, Enter to pick, Esc to dismiss)

### ⬇️ Advanced Downloads
| Feature | Description |
|---------|-------------|
| **Video Quality** | 4K (2160p), 2K (1440p), 1080p, 720p, 480p, 360p, 240p, 144p |
| **Audio Formats** | MP3, M4A, Opus, FLAC, WAV, AAC with high-quality extraction |
| **Metadata** | Automatic embedding of tags, album, and artist |
| **Subtitles** | Embed and/or save as sidecar files, manual + auto-generated — pick mode and languages per video right in the format dialog (defaults follow Settings) |
| **Scheduling** | Queue downloads to run later, one-off or on a recurring schedule |
| **SponsorBlock** | Skip in-video sponsor segments — mark them as chapters or cut them out (uses the [SponsorBlock](https://sponsor.ajay.app/) database) |
| **Concurrency** | Multiple simultaneous downloads with configurable parallel fragments |
| **Resume** | Continue interrupted downloads |

### 🔄 Media Converter
- Video-to-video conversion (MP4, MKV, WebM)
- Audio extraction and conversion (MP3, M4A, Opus, FLAC, WAV, AAC)
- Multi-track subtitle merging: every sidecar next to the source (`video.srt`, `video.en.srt`, `video.pt-BR.vtt`…) is embedded as its own language-tagged track, with a per-track picker when there's more than one
- Batch conversion queue
- Real-time progress with ETA
- Safe writes: conversions go to a hidden temp file and only take the final name when they finish — a crash or cancel never leaves a half-written "result", and converting a file to its own format asks **Overwrite / Keep Both** (the original is only replaced after a successful conversion)

### 📺 Built-in Player
- **GStreamer** playback engine (native, integrated with GTK4)
- Lightweight 360p video preview before downloading — grab full quality with **Download**
- Playlist navigation (Prev / Play-Pause / **Stop** / Next), seek bar, and a volume slider that drives the app's own stream in the system mixer (PulseAudio/PipeWire) — the **volume level is remembered** between sessions
- The speaker button opens a popover with the **mute** toggle next to the slider (one icon in the bar, no duplicate speakers), and its glyph tracks the current level
- A **repeat** button cycling three modes: off (stop at the end of the queue), repeat all (loop the playlist), repeat one (replay the current track) — the mode is remembered too
- Detachable video window with its own on-video controls, including volume; **Space** toggles play/pause, **F11** toggles fullscreen, **Esc** exits fullscreen/closes
- **Favorites** — star any track with the heart on result and playlist rows; open the favorites list from the player bar to play, remove, or clear starred items

### ⌨️ Keyboard Shortcuts
| Shortcut | Action |
|----------|--------|
| **Ctrl+L** | Focus the search box |
| **Ctrl+1…4** | Switch between the main tabs |
| **Space** (video window) | Play / pause |
| **F11** (video window) | Toggle fullscreen |
| **Esc** (video window) | Exit fullscreen, then close |

### 🎨 Appearance Customization
| Mode | Description |
|------|-------------|
| **Theme** | Light / Dark / Follow System |
| **Colors** | 16 color schemes (Default Blue, Modern Violet, Emerald Green, Sunburst Orange, Vibrant Rose, Nordic Cyan, Nordic Snow, Gruvbox Retro, Catppuccin Mocha, Dracula Dark, Tokyo Night, Rosé Pine, Solarized Dark, Monokai Pro, Cyberpunk Neon, BigTube Brand) |
| **Style** | Modern glassmorphism interface |

### 📊 Management
- Download history
- Conversion history
- Search history
- Scheduled downloads
- Favorites
- Option to automatically clear data on exit

---

## 🛠️ Technologies

| Technology | Role |
|------------|------|
| **Rust 2021** | Application core (native binary) |
| **GTK4 + Libadwaita** | Native GNOME interface |
| **GStreamer** | Playback engine |
| **yt-dlp** | Download engine |
| **FFmpeg** | Media conversion |
| **Cargo** | Build and dependency management |

> The project is a Cargo workspace with two crates: **`bigtube-core`** (logic/engine) and **`bigtube-gui`** (the single `bigtube` binary: no arguments opens the GUI, `-d <url>` downloads headlessly).

---

## 🚀 Installation

### Arch Linux (AUR) — recommended
Precompiled binary package (`bigtube-bin`): installs fast, **without compiling anything** on your machine.
```bash
yay -S bigtube-bin
# or
paru -S bigtube-bin
```

### Debian / Ubuntu (.deb)
Download the `.deb` from the [latest release](https://github.com/eltonfabricio10/bigtube/releases/latest) and install it (pulls in dependencies automatically):
```bash
sudo apt install ./bigtube_*_amd64.deb
```
> Built on Ubuntu 24.04, so it needs **Ubuntu 24.04+** or **Debian 13+** (GTK ≥ 4.12, libadwaita ≥ 1.5).

### Fedora (.rpm)
Download the `.rpm` from the [latest release](https://github.com/eltonfabricio10/bigtube/releases/latest) and install it:
```bash
sudo dnf install ./bigtube-*.x86_64.rpm
```
> Built on Fedora 40 (needs **Fedora 40+**). `ffmpeg` (audio extraction/conversion) lives in [RPM Fusion](https://rpmfusion.org/) — enable it and `sudo dnf install ffmpeg` for those features.

### AppImage (portable, any distro)
Download `BigTube-*-x86_64.AppImage` from the [latest release](https://github.com/eltonfabricio10/bigtube/releases/latest), make it executable, and run it:
```bash
chmod +x BigTube-*-x86_64.AppImage
./BigTube-*-x86_64.AppImage
```
> Bundles GTK4/libadwaita and the GStreamer plugins (including the player's gtk4 sink), so it runs on any x86_64 system regardless of the distro's GTK version. `ffmpeg` and `yt-dlp` are still used at runtime if present; the app fetches `yt-dlp` into its own data dir on first run.
>
> **Note:** the AppImage needs **glibc ≥ 2.41** (Debian 13+, Ubuntu 25.10+, Fedora 42+, or a rolling distro like Arch/openSUSE Tumbleweed). On older systems use the `.deb`/`.rpm`/AUR packages instead.

### Building from source (Cargo)
Requires the Rust toolchain (`rustup`) and the system dependencies listed below.
```bash
# Clone the repository
git clone https://github.com/eltonfabricio10/bigtube.git
cd bigtube/rust

# Build in release mode
cargo build --release --locked

# The binaries end up in rust/target/release/
./target/release/bigtube          # graphical interface
./target/release/bigtube --help   # headless mode (CLI)
```

To install system-wide from a local build:
```bash
sudo install -Dm755 target/release/bigtube /usr/bin/bigtube
sudo install -Dm755 target/release/bigtube     /usr/bin/bigtube
sudo install -Dm644 ../assets/bigtube.svg /usr/share/icons/hicolor/scalable/apps/bigtube.svg
sudo install -d /usr/share/icons/hicolor/512x512/apps
sudo rsvg-convert -w 512 -h 512 ../assets/bigtube.svg -o /usr/share/icons/hicolor/512x512/apps/bigtube.png
sudo install -Dm644 packaging/io.github.eltonfabricio10.bigtube.desktop /usr/share/applications/io.github.eltonfabricio10.bigtube.desktop
```

---

## ⌨️ Command Line

BigTube ships **two binaries**:

| Binary | Role |
|--------|------|
| `bigtube` | Opens the graphical interface |
| `bigtube` | Headless mode (download directly from the terminal, no GUI) |

### Graphical interface
```bash
bigtube          # opens the BigTube window
```

### Headless mode (`bigtube`)
```bash
bigtube -d <URL> [options]
```

| Option | Description |
|--------|-------------|
| `-d, --download URL` | Downloads the URL directly from the terminal, without opening the window |
| `-o, --output DIR` | Destination folder for this `--download` only (default: configured folder; does not change the GUI setting) |
| `--audio-only` | With `--download`, extracts audio as MP3 (takes precedence over `--format`) |
| `--format FMT` | With `--download`, custom format selector for `yt-dlp -f` |
| `--ext EXT` | With `--format`, the output container/extension (default: `mp4`) — use e.g. `m4a`/`opus` for audio-only selectors |
| `--yt-dlp-version` | Shows the bundled `yt-dlp` version |
| `--version` | Shows the BigTube version |
| `--help` | Shows help |

### Examples
```bash
bigtube                                          # opens the GUI
bigtube -d https://youtube.com/watch?v=...       # headless download
bigtube -d <url> -o ~/Music --audio-only         # headless MP3 audio
bigtube -d <url> --format "bestvideo+bestaudio"  # custom format
bigtube -d <url> --format bestaudio --ext m4a    # audio-only selector, correct extension
```

---

## 📁 Directory Structure

| Location | Contents |
|----------|----------|
| `~/.config/bigtube/` | Settings and histories |
| `~/.config/bigtube/config.json` | Application settings |
| `~/.config/bigtube/history.json` | Download history |
| `~/.config/bigtube/search_history.json` | Search history |
| `~/.config/bigtube/converter_history.json` | Conversion history |
| `~/.config/bigtube/scheduled_downloads.json` | Scheduled downloads |
| `~/.config/bigtube/favorites.json` | Favorites |
| `~/.local/share/bigtube/bin/` | Bundled binaries (`yt-dlp`, `deno`) |
| `~/.cache/bigtube/thumbnails/` | Thumbnail cache |
| `~/Downloads/BigTube/` | Default downloads folder |
| `~/Downloads/BigTube/Converted/` | Default converter output folder |

---

## ⚙️ Available Settings

Preferences are saved in `~/.config/bigtube/config.json`. When the file doesn't exist or is corrupted, BigTube recreates the configuration with default values. Empty paths or disabled options simply make the app fall back to default behavior.

> The settings page is organized into groups in this order: **Appearance**, **Search**, **Downloads**, **Performance**, **Post-Processing**, **Subtitles**, **Media converter**, **Network & advanced**, **System** and **Storage**. Player preferences (volume, repeat mode) are adjusted directly in the player bar and persisted automatically.

### Appearance
| Setting | Default | Explanation |
|---------|---------|-------------|
| **Interface theme** | Follow system | Defines whether the interface uses the system theme, forces a light theme, or forces a dark theme. |
| **Color scheme** | Default Blue | Changes the visual palette/accent of the interface. Options: Default Blue, Modern Violet, Emerald Green, Sunburst Orange, Vibrant Rose, Nordic Cyan, Nordic Snow, Gruvbox Retro, Catppuccin Mocha, Dracula Dark, Tokyo Night, Rosé Pine, Solarized Dark, Monokai Pro, Cyberpunk Neon, and BigTube Brand. |

### Search
| Setting | Default | Explanation |
|---------|---------|-------------|
| **Save search history** | Enabled | Stores your searches locally in `search_history.json`, allowing you to reuse previous queries. |
| **Enable search suggestions** | Enabled | Shows suggestions as you type, using the local search history. Navigate them with ↑/↓, pick with Enter, dismiss with Esc. |
| **Online Suggestions** | Enabled | Also fetches online autocomplete completions as you type (in addition to the local history). |
| **Maximum suggestions** | 10 | Defines how many suggestions can appear at once. Accepts values from 1 to 50. |
| **Clear search history** | Manual action | Removes all saved search history entries. Does not delete downloaded files. |
| **Maximum search results** | 15 | Defines how many results BigTube requests from `yt-dlp` for text searches. Accepts values from 5 to 100. |

### Downloads
| Setting | Default | Explanation |
|---------|---------|-------------|
| **Download folder** | `~/Downloads/BigTube/` | Defines where downloaded files are saved. The app creates the folder when needed. |
| **Preferred quality** | Ask every time | Defines the default format for new downloads. It can ask on each download, download the best video, choose 4K, 2K, 1080p, 720p, 480p, 360p, 240p, 144p, or download audio only as MP3, M4A, Opus, FLAC, WAV, or AAC. |
| **Save download history** | Enabled | Keeps a local record of downloads in `history.json`, used by the history/list view. |
| **Maximum history entries** | 100 | How many download entries to keep in the list. Accepts values from 10 to 1000. |
| **Remove when complete** | Disabled | Automatically removes finished downloads from the list. |
| **Remove when cancelled** | Disabled | Automatically removes cancelled downloads from the list. |

#### Quality options
| Option | Explanation |
|--------|-------------|
| **Ask every time** | Shows the quality/format choice at download time. |
| **Best (MKV)** | Downloads the best available video and audio combination and merges the result. |
| **4K, 2K, 1080p, 720p, 480p, 360p, 240p, 144p** | Prioritizes MP4/AVC video at the chosen resolution with M4A audio; if that exact format doesn't exist, `yt-dlp` uses the best compatible alternative defined in the preset. |
| **Audio (MP3)** | Extracts audio only, converts to high-quality MP3, and tries to embed the thumbnail. |
| **Audio (M4A)** | Downloads audio only, prioritizing the M4A codec/container. |
| **Audio (Opus / FLAC / WAV / AAC)** | Extracts audio only and converts it to the chosen format at the highest quality. |

### Performance
| Setting | Default | Explanation |
|---------|---------|-------------|
| **Max simultaneous downloads** | 3 | Controls how many videos can download at the same time. Accepts values from 1 to 10. |
| **Concurrent fragments** | 16 | Defines how many parallel fragments `yt-dlp` uses per download. Accepts values from 1 to 16. Higher values can speed up segmented downloads but also increase network usage. |
| **Download speed limit** | 0 KB/s | Limits download speed in KB/s. `0` means no limit. Accepts values from 0 to 100000. |
| **Accelerate with aria2c** | Enabled | Uses `aria2c` as `yt-dlp`'s external downloader for faster multi-connection, resumable downloads. Only takes effect when `aria2c` is installed; otherwise the app downloads normally. |

### Post-Processing
| Setting | Default | Explanation |
|---------|---------|-------------|
| **Add metadata** | Disabled | Tries to embed artist, album, cover, and other metadata into downloaded files. Requires `ffmpeg`; if it isn't installed, the app skips this step. |
| **SponsorBlock** | Off | Skips in-video sponsor segments using the SponsorBlock database. `Mark chapters` adds chapter markers (non-destructive); `Remove segments` cuts them out. Requires `ffmpeg`. |
| **Post-processing command** | Empty | Runs a command after the download using `yt-dlp --exec`. Use `{}` in the command to represent the downloaded file. |

### Subtitles
| Setting | Default | Explanation |
|---------|---------|-------------|
| **Subtitles** | Off | Subtitle handling for downloads: `Off`, `Embed` into the file, save as a separate `File` (sidecar), or `Both`. Embedding requires `ffmpeg`. |
| **Languages** | `en,pt,es` | Comma-separated list of subtitle language codes to fetch (e.g. `en,pt,es`). |
| **Include auto-generated** | Enabled | Also fetches machine-generated (automatic) captions, not just manual ones. |

### Media converter
| Setting | Default | Explanation |
|---------|---------|-------------|
| **Save to source folder** | Disabled | When enabled, the converted file is saved next to the original file. |
| **Default output folder** | `~/Downloads/BigTube/Converted/` | Defines the folder used by the converter when "save to source folder" is disabled. |
| **Save conversion history** | Enabled | Keeps a local record of conversions in `converter_history.json`. |
| **Remove when complete** | Disabled | Automatically removes finished conversions from the list. |
| **Remove when cancelled** | Disabled | Automatically removes cancelled conversions from the list. |
| **Maximum history entries** | 50 | How many conversion entries to keep in the list. Accepts values from 10 to 500. |

### Network and advanced
| Setting | Default | Explanation |
|---------|---------|-------------|
| **Cookies file** | Empty | Uses a Netscape-format `cookies.txt` file with `yt-dlp --cookies`, useful for content that requires an authenticated session. |
| **Browser cookies** | None | Imports cookies directly from a detected browser, such as Firefox, Chrome, Chromium, Brave, Microsoft Edge, Vivaldi, or Opera, using `yt-dlp --cookies-from-browser`. |
| **User-Agent** | BigTube default | Overrides the User-Agent sent to `yt-dlp`. If left empty, the app uses a safe Chrome-based User-Agent. Includes presets for detected browsers. |
| **Proxy** | Empty | Routes searches, metadata, player, and downloads through the given proxy. Accepts `http`, `https`, `socks4`, `socks4a`, `socks5`, and `socks5h` URLs, e.g. `socks5://127.0.0.1:1080`. |

### System
| Setting | Default | Explanation |
|---------|---------|-------------|
| **Current version / update components** | Automatic | Shows the local `yt-dlp` version and lets you update the components downloaded by the app, such as `yt-dlp` and `deno`, in `~/.local/share/bigtube/bin/`. The update runs in a progress window showing a live download bar. |
| **Check for updates on startup** | Enabled | Checks for newer `yt-dlp`/`deno` components when the app starts. When an update is available, the notification carries an **Update** button that opens the progress window right away. |
| **Clipboard monitor** | Disabled | Automatically detects video links copied to the clipboard while the app is open. |
| **System notifications** | Enabled | Controls system notifications for download events and errors. |

### Storage and privacy
| Setting | Default | Explanation |
|---------|---------|-------------|
| **Clear data on exit** | Disabled | When closing the app, clears the download, search, and conversion histories. App settings are preserved. When enabled, the "save history" options are disabled in the interface. |
| **Save error log to file** | Disabled | Keeps warning/error diagnostics in `$XDG_CONFIG_HOME/bigtube/bigtube.log` (default: `~/.config/bigtube/bigtube.log`); credentials and URLs are redacted. The log is deleted after 24 hours and capped at 5 MiB. |
| **Export Backup** | Manual action | Saves a full backup — settings plus the download, search, and conversion histories, scheduled downloads, playlist cache, and favorites — to a single JSON file. |
| **Import Backup** | Manual action | Restores all settings and data from a valid backup file. |
| **Clear all app data** | Manual action | Permanently deletes every data file (settings, download/search/conversion histories, scheduled downloads, favorites, playlist cache, and the pending converter queue), recreates the default configuration, and restarts the application. |

### `config.json` keys
| Key | Default value | Used by |
|-----|---------------|---------|
| `download_path` | `~/Downloads/BigTube/` | Download folder |
| `theme_mode` | `system` | Interface theme |
| `theme_color` | `default` | Color scheme |
| `force_full_redraw` | `false` | Redraw the entire window every frame to work around scroll artifacts (requires restart; uses more CPU/battery) |
| `default_quality` | `ask` | Preferred quality |
| `max_concurrent_downloads` | `3` | Simultaneous downloads |
| `max_download_history` | `100` | Max entries kept in the downloads list |
| `max_converter_history` | `50` | Max entries kept in the converter list |
| `add_metadata` | `false` | Metadata on downloads |
| `embed_subtitles` | `false` | Legacy subtitle flag (migrated to `subtitle_mode`) |
| `subtitle_mode` | `off` | Subtitle handling: `off`, `embed`, `file`, `both` |
| `subtitle_langs` | `en,pt,es` | Subtitle languages to fetch |
| `subtitle_auto` | `false` | Include auto-generated captions |
| `save_history` | `true` | Download history |
| `save_search_history` | `true` | Search history |
| `enable_suggestions` | `true` | Search suggestions |
| `online_suggestions` | `true` | Online autocomplete suggestions |
| `max_suggestions` | `10` | Number of suggestions |
| `search_limit` | `15` | Number of search results |
| `save_converter_history` | `true` | Converter history |
| `save_error_log` | `false` | Save sanitized diagnostic logs to `bigtube.log` |
| `auto_clear_finished` | `false` | Clear histories on exit |
| `converter_path` | `~/Downloads/BigTube/Converted/` | Converter output folder |
| `use_source_folder` | `false` | Converter saves to source |
| `monitor_clipboard` | `false` | Clipboard monitor |
| `concurrent_fragments` | `16` | Parallel fragments per download |
| `rate_limit` | `0` | Speed limit in KB/s |
| `use_aria2c` | `false` | Use `aria2c` as the external downloader when installed |
| `system_notifications` | `true` | System notifications |
| `post_process_cmd` | `""` | Post-download command |
| `cookies_file` | `""` | Cookies file |
| `cookies_browser` | `""` | Browser cookies |
| `user_agent` | `""` | Custom User-Agent |
| `proxy` | `""` | Proxy |
| `sponsorblock_mode` | `off` | SponsorBlock: `off`, `mark`, `remove` |
| `sponsorblock_cats` | `sponsor,selfpromo,interaction` | SponsorBlock categories to act on |
| `remove_on_complete` | `false` | Remove finished downloads from the list |
| `remove_on_cancel` | `false` | Remove cancelled downloads from the list |
| `converter_remove_on_complete` | `false` | Remove finished conversions from the list |
| `converter_remove_on_cancel` | `false` | Remove cancelled conversions from the list |
| `check_updates_on_startup` | `true` | Check for `yt-dlp`/`deno` updates on startup |
| `player_volume` | `1.0` | Player volume (0.0–1.0), persisted from the player bar |
| `player_repeat` | `off` | Player repeat mode: `off`, `all`, `one` |

> Compatibility: older configurations with the `download_subtitles` key are automatically migrated to `embed_subtitles`.

YouTube search requests translated metadata using the system language (`LANGUAGE`, `LC_ALL`, `LC_MESSAGES`, or `LANG`). A translated title is shown only when YouTube provides one for that video.

### Environment variables
| Variable | Effect |
|----------|--------|
| `BIGTUBE_FULL_REDRAW=1` | Forces GSK to redraw the whole window every frame. This can also be enabled in Appearance settings; it may use more CPU/battery. |
| `GSK_RENDERER` | Standard GTK variable to pick the renderer (`gl`, `vulkan`, `cairo`, …); honored as-is. |

---

## 📋 System Dependencies

Runtime (required to run the binary):

```bash
# Arch Linux
sudo pacman -S gtk4 libadwaita gstreamer gst-plugins-base gst-plugins-good \
               gst-plugins-bad gst-plugin-gtk4 gst-plugin-va yt-dlp
# optional: ffmpeg (audio extraction and media conversion),
#           aria2 (faster multi-connection downloads)
sudo pacman -S ffmpeg aria2

# Ubuntu/Debian (22.04+)
sudo apt install libgtk-4-1 libadwaita-1-0 \
                 gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
                 gstreamer1.0-plugins-bad gstreamer1.0-gtk4 \
                 gstreamer1.0-vaapi va-driver-all yt-dlp ffmpeg aria2

# Fedora
sudo dnf install gtk4 libadwaita gstreamer1-plugins-base \
                 gstreamer1-plugins-good gstreamer1-plugins-bad-free \
                 gstreamer1-vaapi yt-dlp ffmpeg aria2
```

> The in-app player is a lightweight **360p preview** (a rock-solid progressive
> stream) to check a clip before downloading — for full quality (up to 4K), use
> **Download**, which fetches and merges the high-resolution streams into a clean
> file. **Hardware video decoding** (`gst-plugin-va` / `gstreamer1.0-vaapi` + a
> VA-API driver such as `intel-media-driver`) keeps playback light on the CPU;
> the distro packages above pull it in automatically.

To **build from source**, add the Rust toolchain and development headers:

```bash
# Arch Linux
sudo pacman -S rustup gtk4 libadwaita gstreamer base-devel
rustup default stable
```

---

## 🤝 Contributing

Contributions are welcome! Feel free to:

1. Open an **Issue** to report bugs or suggest features
2. Submit a **Pull Request** with improvements
3. Help with translations

---

## 💖 Support the Project

If **BigTube** is useful to you, consider supporting its development. Any help is very welcome! ❤️

[![GitHub Sponsors](https://img.shields.io/badge/GitHub-Sponsors-EA4AAA?logo=githubsponsors&logoColor=white)](https://github.com/sponsors/eltonfabricio10)

**PIX** (random key, for donations from Brazil):

```
a30c24f3-490f-424b-93d3-f1181380bc30
```

> Tip: you can also find these options inside the app, under **Menu → Donations** (with a PIX QR code and "Copy & Paste").

---

## ⚖️ Responsible use

BigTube is a graphical interface for `yt-dlp`, a general-purpose tool. It exists to download and organize content you have the right to keep: your own videos, public-domain material, openly licensed content (such as Creative Commons), or content whose author allows downloading.

BigTube does **not** break DRM, bypass paywalls or logins, or redistribute anyone's content. Downloading copyrighted material without permission may violate the source platform's terms of service and applicable law — that decision, and the responsibility for it, belongs to the user. Respect creators: when content is someone's work, the best way to support them is to watch it through official channels.

---

## 📄 License

This project is licensed under the **MIT** license. See the [LICENSE](LICENSE) file for more details.

---

<p align="center">
  Made with ❤️ by <a href="https://github.com/eltonfabricio10">eltonff</a>
</p>
