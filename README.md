<div align="center">

# Utui

**Utui — An elegant, minimalist YouTube experience on your terminal. Lightweight and fast, written in Rust.

![Utui showing a feed as a grid of cover cards](assets/screenshot.png)

</div>

## Project status

Utui is an independently maintained solo project. Bug reports, ideas, and contributions are welcome. Please open an issue first to discuss larger changes; I review suggestions individually and keep the final direction of the project focused.

---

## Features

| Feature | Description |
|---------|-------------|
| **Native TUI** | Clean terminal palette + one accent color |
| **Fast search** | Single `yt-dlp` call, 10-minute cache |
| **Thumbnail cards** | Cover art + title grid: real high-resolution images in Kitty, WezTerm, Ghostty and Konsole, unicode blocks everywhere else |
| **Filters** | `:today` `:4k` `:live` `:newest` and more |
| **Feeds** | My Feeds, Subscriptions, Watch Later, Liked (cookie-backed) |
| **Playback** | Video or audio-only via `mpv` |
| **Downloads** | Quality picker or MP3, non-blocking |
| **Queue** | Build a playlist on the fly (`X` / `Z` / `z`) |
| **Library** | Saved videos + history |
| **Update notice** | Daily GitHub release check with a one-key link (no auto-update) |
| **Theming** | Live pywal / wallust / matugen (background stays transparent) |
| **Scriptable** | `--json` mode |


---

## Supported Terminals

Utui works in terminal emulators that support a modern terminal graphics protocol.

| Terminal | Thumbnail rendering |
|----------|--------------------|
| **Kitty** | Native image covers |
| **WezTerm** | Native image covers |
| **Ghostty** | Native image covers |
| **Konsole** | Native image covers |
| Other terminals | Unicode-block thumbnail fallback |

Inside tmux, GNU Screen, or another terminal multiplexer, image covers may fall back to Unicode blocks unless graphics passthrough is configured. You can force the block-art fallback in any terminal with:

```bash
UTUI_BLOCK_ART=1 utui
```


---

## Requirements

| Tool | Purpose |
|------|---------|
| `yt-dlp` | Search, feeds, media |
| `mpv` | Playback |
| `ffmpeg` | Downloads |
| clipboard tool | Optional (`y` to copy URL) |

Rust 1.86+ and Cargo to build. The installer checks the compiler version and builds with the committed `Cargo.lock`.

---

## Install

### Recommended: inspect, then install

The installer downloads the source archive for the latest published GitHub release and builds Utui locally with Cargo. It checks the Rust version, uses the committed lockfile, and does not upgrade your system. Review it before running it:

```bash
curl -fsSLO https://raw.githubusercontent.com/Bell09/utui/master/install.sh
less install.sh
sh install.sh
```

Make sure Rust 1.86+ and Cargo are installed first. If runtime tools are missing, the installer can offer to install them on an interactive run. It will not change system packages during a non-interactive run.

### Quick install

If you have reviewed and trust the installer, you can run it directly. It installs the latest published release, not the moving `master` branch:

```bash
curl -fsSL https://raw.githubusercontent.com/Bell09/utui/master/install.sh | sh
```

Piping a remote script directly to a shell executes it immediately. Inspecting the script first is the safer option.

Optional install locations:

```bash
# Install to ~/.local/bin (default)
curl -fsSL https://raw.githubusercontent.com/Bell09/utui/master/install.sh | sh

# Install to /usr/local/bin
curl -fsSL https://raw.githubusercontent.com/Bell09/utui/master/install.sh | sh -s -- --system

# Install to ~/bin
curl -fsSL https://raw.githubusercontent.com/Bell09/utui/master/install.sh | sh -s -- --prefix "$HOME"

# Uninstall the binary
curl -fsSL https://raw.githubusercontent.com/Bell09/utui/master/install.sh | sh -s -- --uninstall
```


## Usage

```bash
utui                          # home screen
utui setup                    # configure cookies / account
utui --search "rust"          # search immediately
utui --url "https://..."      # open any URL
utui --search "lofi" --json   # headless / scripting
```

### Common flags

| Flag | Description |
|------|-------------|
| `-s, --search <QUERY>` | Start with search |
| `-u, --url <URL>` | Open URL |
| `--json` | Machine-readable output |
| `-n, --limit <N>` | Result count |
| `--clear-cache` | Wipe feed cache |

---

## Keybindings

### Global

| Key | Action |
|-----|--------|
| `/` | Search |
| `?` | Help |
| `q` | Quit |

### Feeds

| Key | Action |
|-----|--------|
| `f` | Feeds (My Feeds) |
| `w` | Watch Later |
| `l` | Liked videos |
| `s` | Saved videos |
| `h` | History |
| `u` | Subscriptions |

On the home view the lowercase letters jump to feeds.  
Uppercase `W` / `L` / `S` always toggle the highlighted video.

### Navigation & Playback

| Key | Action |
|-----|--------|
| `j` / `k` · `↓` / `↑` | Move |
| `n` / `p` | Next / previous page |
| `Enter` / `Space` | Play video |
| `A` | Play audio only |
| `d` | Download (quality picker) |
| `D` | Download MP3 |
| `c` | Open channel |
| `y` | Copy URL |
| `o` | Open in browser |
| `S` / `s` / `a` | Save / unsave |
| `L` / `l` | Like / unlike |
| `W` / `w` | Watch Later toggle |
| `r` | Remove from Saved |
| `X` / `Z` | Queue next / end |
| `z` | Open queue |
| `R` | Refresh |
| `b` / `Esc` | Back |

### Queue page (`z`)

| Key | Action |
|-----|--------|
| `J` / `K` | Reorder |
| `d` | Remove |
| `Enter` | Play from here |

### Update notice

| Key | Action |
|-----|--------|
| `U` | Open the release page |
| `Esc` | Dismiss |

---

## Configuration

Created on first run at `~/.config/utui/config.toml`:

```toml
player = "mpv"
results = 50
download_dir = "~/Videos/utui"
update_check = true

# cookies_browser = "firefox"   # for personalized feeds
# account_sync = true           # real likes / Watch Later
```

State: `~/.local/share/utui/state.json`  
Cache: `~/.cache/utui/`

Run `utui setup` for interactive cookie configuration.

---

## Updates

Utui asks GitHub Releases for the latest version at most once a day
(`update_check = true`). When a newer release exists, a small popup shows the
running and latest version: `U` opens the release page, `Esc` dismisses it.
Network errors are silent and the check never blocks the UI. Utui never
downloads or replaces its own binary; `install.sh` does that when you choose.

---

## Theme

Detects pywal, wallust, or matugen automatically.  
Live reloads when you change wallpaper.  
Background is never painted — terminal transparency is preserved.

Without a theme tool → terminal defaults + cyan accent.

---

## License

MIT

Not affiliated with YouTube, yt-dlp, or mpv.
