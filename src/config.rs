use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self> {
        let dirs = ProjectDirs::from("io", "utui", "utui")
            .context("could not determine XDG config/data directories")?;
        let paths = Self {
            config_dir: dirs.config_dir().to_path_buf(),
            data_dir: dirs.data_dir().to_path_buf(),
            cache_dir: dirs.cache_dir().to_path_buf(),
        };
        paths.ensure()?;
        Ok(paths)
    }

    pub fn ensure(&self) -> Result<()> {
        for dir in [
            &self.config_dir,
            &self.data_dir,
            &self.cache_dir,
            &self.thumb_cache_dir(),
            &self.thumbnail_hd_dir(),
        ] {
            fs::create_dir_all(dir)
                .with_context(|| format!("could not create directory {}", dir.display()))?;
        }
        Ok(())
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn state_file(&self) -> PathBuf {
        self.data_dir.join("state.json")
    }

    pub fn feed_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("feeds")
    }

    pub fn thumb_cache_dir(&self) -> PathBuf {
        self.cache_dir.join("thumbs")
    }

    pub fn thumbnail_hd_dir(&self) -> PathBuf {
        self.cache_dir.join("thumbs_hd")
    }

    pub fn thumbnail_file(&self, id: &str) -> PathBuf {
        self.thumb_cache_dir().join(format!("{}.img", safe_id(id)))
    }

    pub fn kitty_thumbnail_file(&self, id: &str) -> PathBuf {
        self.thumbnail_hd_dir().join(format!("{}.png", safe_id(id)))
    }
}

fn safe_id(id: &str) -> String {
    id.chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub player: String,
    pub video_args: Vec<String>,
    pub audio_args: Vec<String>,
    /// Cap video playback at this height in pixels; `0` means best available.
    pub playback_height: u32,
    pub results: usize,
    pub download_dir: PathBuf,
    pub cookies_browser: Option<String>,
    pub account_sync: bool,
    pub update_check: bool,
    /// Seconds a fetched feed stays fresh in the cache; 0 disables reading it.
    pub cache_ttl_secs: u64,
    /// Start in the compact list instead of the cover grid.
    pub list_view: bool,
    /// Fixed number of grid columns (0 = fit the terminal width).
    pub grid_columns: usize,
    /// Capture mouse clicks and wheel scrolling in the terminal.
    pub mouse: bool,
    /// Theme name (`auto`, `default`, presets) or path to a theme TOML file.
    pub theme: String,
    /// Draw ASCII-only rules and markers instead of the decorative glyphs.
    pub plain_glyphs: bool,
    /// Render without colour (also implied by the NO_COLOR environment variable).
    pub no_color: bool,
}

impl Default for Config {
    fn default() -> Self {
        let download_dir = directories::UserDirs::new()
            .map(|dirs| dirs.home_dir().join("Videos").join("utui"))
            .unwrap_or_else(|| PathBuf::from("downloads"));

        Self {
            player: "mpv".to_string(),
            video_args: vec![
                "--no-terminal".to_string(),
                "--force-window=yes".to_string(),
                "--ytdl-format=bestvideo*+bestaudio/best".to_string(),
            ],
            audio_args: vec![
                "--no-terminal".to_string(),
                "--no-video".to_string(),
                "--ytdl-format=bestaudio/best".to_string(),
            ],
            playback_height: 480,
            results: 80,
            download_dir,
            cookies_browser: None,
            account_sync: true,
            update_check: true,
            cache_ttl_secs: 600,
            list_view: false,
            grid_columns: 0,
            mouse: false,
            theme: "auto".to_string(),
            plain_glyphs: false,
            no_color: false,
        }
    }
}

impl Config {
    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.config_file();
        if !path.exists() {
            let config = Self::default();
            config.save(paths)?;
            return Ok(config);
        }

        let text = fs::read_to_string(&path)
            .with_context(|| format!("could not read config {}", path.display()))?;
        let mut config: Self =
            toml::from_str(&text).with_context(|| format!("invalid TOML in {}", path.display()))?;
        config.normalize();
        Ok(config)
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        paths.ensure()?;
        let body = toml::to_string_pretty(self).context("could not serialize config")?;
        let text = format!(
            "# Utui configuration\n\
             # Edit and restart Utui to apply. Run `utui setup` to configure YouTube sign-in.\n\
             # See README.md for details.\n\n{}",
            annotate(&body)
        );
        fs::write(paths.config_file(), text)
            .with_context(|| format!("could not write {}", paths.config_file().display()))
    }

    pub fn normalize(&mut self) {
        self.results = self.results.clamp(1, 500);
        if self.playback_height > 0 {
            self.playback_height = self.playback_height.clamp(144, 4320);
        }
        if self.player.trim().is_empty() {
            self.player = "mpv".to_string();
        }
        self.cookies_browser = self
            .cookies_browser
            .take()
            .map(|browser| browser.trim().to_string())
            .filter(|browser| !browser.is_empty());
        if self.download_dir.as_os_str().is_empty() {
            self.download_dir = Self::default().download_dir;
        }
        self.cache_ttl_secs = self.cache_ttl_secs.min(86_400);
        self.grid_columns = self.grid_columns.min(8);
        self.theme = self.theme.trim().to_string();
        if self.theme.is_empty() {
            self.theme = "auto".to_string();
        }
    }
    pub fn download_video_dir(&self) -> PathBuf {
        self.download_dir.join("video")
    }

    pub fn download_audio_dir(&self) -> PathBuf {
        self.download_dir.join("audio")
    }
}

fn annotate(body: &str) -> String {
    const COMMENTS: &[(&str, &str)] = &[
        (
            "player =",
            "# Player executable used for both video and audio playback.",
        ),
        (
            "video_args =",
            "# Extra arguments passed to the player for video (before the URL).",
        ),
        (
            "audio_args =",
            "# Extra arguments passed to the player for audio-only playback.",
        ),
        (
            "playback_height =",
            "# Cap video playback at this height in pixels (0 = best available).",
        ),
        ("results =", "# Entries to request from yt-dlp (1-500)."),
        (
            "download_dir =",
            "# Root for downloads: `video/` and `audio/` subdirectories.",
        ),
        (
            "cookies_browser =",
            "# Browser yt-dlp reads YouTube cookies from (run `utui setup`).",
        ),
        (
            "account_sync =",
            "# Write likes / Watch Later to the real account (needs cookies_browser).",
        ),
        (
            "update_check =",
            "# Check GitHub for a newer release once a day (never auto-downloads).",
        ),
        (
            "cache_ttl_secs =",
            "# Seconds a cached feed stays fresh; 0 disables the feed cache.",
        ),
        (
            "list_view =",
            "# Start in the compact list view instead of the cover grid.",
        ),
        (
            "grid_columns =",
            "# Fixed grid columns (0 = fit the terminal width, max 8).",
        ),
        (
            "mouse =",
            "# Capture mouse clicks and wheel scrolling inside the terminal.",
        ),
        (
            "theme =",
            "# `auto`, `default`, a built-in theme name, or a theme TOML path.",
        ),
        (
            "plain_glyphs =",
            "# Use ASCII rules and markers for terminals with limited glyphs.",
        ),
        (
            "no_color =",
            "# Disable colour output (also implied by NO_COLOR).",
        ),
    ];
    let mut out = String::with_capacity(body.len() + 640);
    for line in body.lines() {
        if let Some((_, comment)) = COMMENTS.iter().find(|(key, _)| line.starts_with(key)) {
            out.push_str(comment);
            out.push('\n');
        }
        out.push_str(line);
        out.push('\n');
    }
    if !body.contains("cookies_browser =") {
        out.push_str("# Optional: uncomment to read cookies from this browser.\n");
        out.push_str("# cookies_browser = \"firefox\"\n");
    }
    out
}

pub fn ensure_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path)
        .with_context(|| format!("could not create directory {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_results_are_80_cards() {
        assert_eq!(Config::default().results, 80);
    }

    #[test]
    fn normalizes_empty_values() {
        let mut config = Config {
            player: "  ".into(),
            results: 900,
            cookies_browser: Some("  ".into()),
            ..Config::default()
        };
        config.normalize();
        assert_eq!(config.player, "mpv");
        assert_eq!(config.results, 500);
        assert!(config.cookies_browser.is_none());
    }

    #[test]
    fn playback_height_keeps_zero_or_clamps_to_a_sane_range() {
        let mut config = Config {
            playback_height: 10,
            ..Config::default()
        };
        config.normalize();
        assert_eq!(config.playback_height, 144);

        let mut config = Config {
            playback_height: 0,
            ..Config::default()
        };
        config.normalize();
        assert_eq!(config.playback_height, 0);
    }

    #[test]
    fn cache_ttl_columns_and_theme_normalize() {
        let mut config = Config {
            cache_ttl_secs: 99_999,
            grid_columns: 99,
            theme: "  ".into(),
            list_view: true,
            ..Config::default()
        };
        config.normalize();
        assert_eq!(config.cache_ttl_secs, 86_400);
        assert_eq!(config.grid_columns, 8);
        assert_eq!(config.theme, "auto");
        assert!(config.list_view);
    }

    #[test]
    fn saved_config_explains_every_field_and_reloads() {
        let root = std::env::temp_dir().join(format!("utui-config-test-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
        };
        let config = Config::default();
        config.save(&paths).unwrap();
        let text = std::fs::read_to_string(paths.config_file()).unwrap();
        assert!(text.contains("# Player executable"));
        assert!(text.contains("update_check = true"));
        assert!(text.contains("# Check GitHub for a newer release once a day"));
        assert!(
            text.contains("# cookies_browser = \"firefox\""),
            "an unset optional value still shows how to set it"
        );

        let reloaded = Config::load(&paths).unwrap();
        assert_eq!(reloaded.update_check, config.update_check);
        assert_eq!(reloaded.results, config.results);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hd_thumbnails_live_beside_but_apart_from_block_canvases() {
        let paths = Paths {
            config_dir: PathBuf::from("/c"),
            data_dir: PathBuf::from("/d"),
            cache_dir: PathBuf::from("/cache"),
        };
        assert_eq!(
            paths.thumbnail_file("a/b"),
            PathBuf::from("/cache/thumbs/a_b.img")
        );
        assert_eq!(
            paths.kitty_thumbnail_file("a/b"),
            PathBuf::from("/cache/thumbs_hd/a_b.png")
        );
    }
}
