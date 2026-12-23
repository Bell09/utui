use ratatui::style::{Color, Modifier, Style};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

pub const DEFAULT_TEXT: Color = Color::Reset;
pub const DEFAULT_MUTED: Color = Color::DarkGray;
pub const DEFAULT_ACCENT: Color = Color::Cyan;
pub const DEFAULT_SUCCESS: Color = Color::Green;
pub const DEFAULT_WARN: Color = Color::Yellow;
pub const DEFAULT_ERROR: Color = Color::Red;
pub const DEFAULT_SELECTION_FG: Color = Color::Black;
pub const DEFAULT_SELECTION_BG: Color = DEFAULT_ACCENT;
pub const DEFAULT_BAR_KEYS: [Color; 5] = [
    DEFAULT_ERROR,
    DEFAULT_SUCCESS,
    DEFAULT_WARN,
    DEFAULT_ACCENT,
    Color::Magenta,
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub text: Color,
    pub muted: Color,
    pub accent: Color,
    pub accent2: Color,
    pub brand: Color,
    pub success: Color,
    pub warn: Color,
    pub error: Color,
    pub selection_fg: Color,
    pub selection_bg: Color,
    pub bar_keys: [Color; 5],
    /// Selection is drawn with REVERSED instead of colours (NO_COLOR / mono).
    pub mono: bool,
}

impl Default for Theme {
    fn default() -> Self {
        Self {
            text: DEFAULT_TEXT,
            muted: DEFAULT_MUTED,
            accent: DEFAULT_ACCENT,
            accent2: DEFAULT_ACCENT,
            brand: DEFAULT_ACCENT,
            success: DEFAULT_SUCCESS,
            warn: DEFAULT_WARN,
            error: DEFAULT_ERROR,
            selection_fg: DEFAULT_SELECTION_FG,
            selection_bg: DEFAULT_SELECTION_BG,
            bar_keys: DEFAULT_BAR_KEYS,
            mono: false,
        }
    }
}

impl Theme {
    pub fn load_with_source() -> Option<(Self, PathBuf)> {
        for (path, _) in palette_files_by_mtime() {
            if let Some(theme) = Self::reload_from(&path) {
                return Some((theme, path));
            }
        }
        None
    }

    pub fn source_file() -> Option<PathBuf> {
        palette_files_by_mtime()
            .into_iter()
            .find(|(path, mtime)| is_valid_palette(path, *mtime))
            .map(|(path, _)| path)
    }

    pub fn latest_file() -> Option<PathBuf> {
        palette_files_by_mtime()
            .into_iter()
            .next()
            .map(|(path, _)| path)
    }

    pub fn reload_from(path: &Path) -> Option<Self> {
        load_file(path).map(Self::from_palette)
    }

    fn from_palette(p: [Color; 16]) -> Self {
        Self {
            text: p[7],
            muted: p[8],
            accent: p[4],
            accent2: p[6],
            brand: p[13],
            success: p[2],
            warn: p[3],
            error: p[1],
            selection_fg: p[0],
            selection_bg: p[4],
            bar_keys: [p[1], p[2], p[3], p[4], p[5]],
            mono: false,
        }
    }

    /// The style used for the highlighted row/card. Mono themes swap colour
    /// for reverse video so NO_COLOR terminals still show a selection.
    pub fn selection_style(&self) -> Style {
        let base = Style::default()
            .fg(self.selection_fg)
            .bg(self.selection_bg)
            .add_modifier(Modifier::BOLD);
        if self.mono {
            base.add_modifier(Modifier::REVERSED)
        } else {
            base
        }
    }

    pub fn monochrome() -> Self {
        Self {
            text: Color::Reset,
            muted: Color::Reset,
            accent: Color::Reset,
            accent2: Color::Reset,
            brand: Color::Reset,
            success: Color::Reset,
            warn: Color::Reset,
            error: Color::Reset,
            selection_fg: Color::Reset,
            selection_bg: Color::Reset,
            bar_keys: [Color::Reset; 5],
            mono: true,
        }
    }

    pub fn no_color() -> Self {
        Self::monochrome()
    }

    /// Resolve a configured theme name or path.
    pub fn resolve(choice: &str, config_dir: &Path) -> Self {
        let choice = choice.trim();
        if choice.is_empty() || choice.eq_ignore_ascii_case("auto") {
            return Self::load_with_source()
                .map(|(theme, _)| theme)
                .unwrap_or_default();
        }
        if let Some(theme) = Self::preset(choice) {
            return theme;
        }
        let path = custom_theme_path(choice, config_dir);
        load_custom_theme(&path).unwrap_or_default()
    }

    pub fn preset(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        if name == "default" {
            return Some(Self::default());
        }
        if name == "mono" {
            return Some(Self::monochrome());
        }
        let preset = THEME_PRESETS.iter().find(|(key, _, _)| *key == name)?;
        Some(preset.2())
    }
}

/// Built-in themes offered by the picker and `:theme <name>`.
type ThemePreset = fn() -> Theme;

pub const THEME_PRESETS: &[(&str, &str, ThemePreset)] = &[
    ("default", "terminal palette + cyan accent", default_theme),
    (
        "mono",
        "monochrome, reverse-video selection",
        Theme::monochrome,
    ),
    ("gruvbox", "warm retro palette", gruvbox_theme),
    ("nord", "north-bluetooth palette", nord_theme),
    ("tokyo", "tokyo-night palette", tokyo_theme),
    ("catppuccin", "catppuccin mocha", catppuccin_theme),
    ("dracula", "dracula palette", dracula_theme),
];

fn default_theme() -> Theme {
    Theme::default()
}

fn gruvbox_theme() -> Theme {
    Theme {
        text: Color::Rgb(0xeb, 0xdb, 0xb2),
        muted: Color::Rgb(0x92, 0x83, 0x74),
        accent: Color::Rgb(0xfe, 0x80, 0x19),
        accent2: Color::Rgb(0x83, 0xa5, 0x98),
        brand: Color::Rgb(0xb8, 0xbb, 0x26),
        success: Color::Rgb(0xb8, 0xbb, 0x26),
        warn: Color::Rgb(0xfa, 0xbd, 0x2f),
        error: Color::Rgb(0xfb, 0x49, 0x34),
        selection_fg: Color::Rgb(0x28, 0x28, 0x28),
        selection_bg: Color::Rgb(0xfe, 0x80, 0x19),
        bar_keys: [
            Color::Rgb(0xfb, 0x49, 0x34),
            Color::Rgb(0xb8, 0xbb, 0x26),
            Color::Rgb(0xfa, 0xbd, 0x2f),
            Color::Rgb(0xfe, 0x80, 0x19),
            Color::Rgb(0xd3, 0x86, 0x9b),
        ],
        mono: false,
    }
}

fn nord_theme() -> Theme {
    Theme {
        text: Color::Rgb(0xec, 0xef, 0xf4),
        muted: Color::Rgb(0x4c, 0x56, 0x6a),
        accent: Color::Rgb(0x88, 0xc0, 0xd0),
        accent2: Color::Rgb(0x81, 0xa1, 0xc1),
        brand: Color::Rgb(0xa3, 0xbe, 0x8c),
        success: Color::Rgb(0xa3, 0xbe, 0x8c),
        warn: Color::Rgb(0xeb, 0xcb, 0x8b),
        error: Color::Rgb(0xbf, 0x61, 0x6a),
        selection_fg: Color::Rgb(0x2e, 0x34, 0x40),
        selection_bg: Color::Rgb(0x88, 0xc0, 0xd0),
        bar_keys: [
            Color::Rgb(0xbf, 0x61, 0x6a),
            Color::Rgb(0xa3, 0xbe, 0x8c),
            Color::Rgb(0xeb, 0xcb, 0x8b),
            Color::Rgb(0x88, 0xc0, 0xd0),
            Color::Rgb(0xb4, 0x8e, 0xad),
        ],
        mono: false,
    }
}

fn tokyo_theme() -> Theme {
    Theme {
        text: Color::Rgb(0xc0, 0xca, 0xf5),
        muted: Color::Rgb(0x56, 0x5f, 0x89),
        accent: Color::Rgb(0x7a, 0xa2, 0xf7),
        accent2: Color::Rgb(0x7d, 0xcf, 0xff),
        brand: Color::Rgb(0x9e, 0xce, 0x6a),
        success: Color::Rgb(0x9e, 0xce, 0x6a),
        warn: Color::Rgb(0xe0, 0xaf, 0x68),
        error: Color::Rgb(0xf7, 0x76, 0x8e),
        selection_fg: Color::Rgb(0x1a, 0x1b, 0x26),
        selection_bg: Color::Rgb(0x7a, 0xa2, 0xf7),
        bar_keys: [
            Color::Rgb(0xf7, 0x76, 0x8e),
            Color::Rgb(0x9e, 0xce, 0x6a),
            Color::Rgb(0xe0, 0xaf, 0x68),
            Color::Rgb(0x7a, 0xa2, 0xf7),
            Color::Rgb(0xbb, 0x9a, 0xf7),
        ],
        mono: false,
    }
}

fn catppuccin_theme() -> Theme {
    Theme {
        text: Color::Rgb(0xcd, 0xd6, 0xf4),
        muted: Color::Rgb(0x6c, 0x70, 0x86),
        accent: Color::Rgb(0x89, 0xb4, 0xfa),
        accent2: Color::Rgb(0x94, 0xe2, 0xd5),
        brand: Color::Rgb(0xa6, 0xe3, 0xa1),
        success: Color::Rgb(0xa6, 0xe3, 0xa1),
        warn: Color::Rgb(0xf9, 0xe2, 0xaf),
        error: Color::Rgb(0xf3, 0x8b, 0xa8),
        selection_fg: Color::Rgb(0x1e, 0x1e, 0x2e),
        selection_bg: Color::Rgb(0x89, 0xb4, 0xfa),
        bar_keys: [
            Color::Rgb(0xf3, 0x8b, 0xa8),
            Color::Rgb(0xa6, 0xe3, 0xa1),
            Color::Rgb(0xf9, 0xe2, 0xaf),
            Color::Rgb(0x89, 0xb4, 0xfa),
            Color::Rgb(0xcb, 0xa6, 0xf7),
        ],
        mono: false,
    }
}

fn dracula_theme() -> Theme {
    Theme {
        text: Color::Rgb(0xf8, 0xf8, 0xf2),
        muted: Color::Rgb(0x62, 0x72, 0xa4),
        accent: Color::Rgb(0xbd, 0x93, 0xf9),
        accent2: Color::Rgb(0x8b, 0xe9, 0xfd),
        brand: Color::Rgb(0x50, 0xfa, 0x7b),
        success: Color::Rgb(0x50, 0xfa, 0x7b),
        warn: Color::Rgb(0xf1, 0xfa, 0x8c),
        error: Color::Rgb(0xff, 0x55, 0x55),
        selection_fg: Color::Rgb(0x28, 0x2a, 0x36),
        selection_bg: Color::Rgb(0xbd, 0x93, 0xf9),
        bar_keys: [
            Color::Rgb(0xff, 0x55, 0x55),
            Color::Rgb(0x50, 0xfa, 0x7b),
            Color::Rgb(0xf1, 0xfa, 0x8c),
            Color::Rgb(0xbd, 0x93, 0xf9),
            Color::Rgb(0xff, 0x79, 0xc6),
        ],
        mono: false,
    }
}

/// Theme names shown in the picker. `auto` follows pywal/wallust/matugen and
/// `custom` reads `<config>/theme.toml` when that file exists.
pub fn picker_names(config_dir: &Path) -> Vec<String> {
    let mut names = vec!["auto".to_string()];
    if config_dir.join("theme.toml").is_file() {
        names.push("custom".to_string());
    }
    names.extend(THEME_PRESETS.iter().map(|(name, _, _)| (*name).to_string()));
    names
}

pub fn picker_description(name: &str) -> &'static str {
    match name {
        "auto" => "follow pywal / wallust / matugen",
        "custom" => "theme.toml in the utui config directory",
        _ => THEME_PRESETS
            .iter()
            .find(|(key, _, _)| *key == name)
            .map(|(_, description, _)| *description)
            .unwrap_or("theme"),
    }
}

pub fn custom_theme_path(choice: &str, config_dir: &Path) -> PathBuf {
    if choice.eq_ignore_ascii_case("custom") {
        return config_dir.join("theme.toml");
    }
    let path = PathBuf::from(choice);
    if let Some(rest) = choice.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    if path.is_absolute() {
        path
    } else {
        config_dir.join(path)
    }
}

pub fn theme_source_for(choice: &str, config_dir: &Path) -> Option<PathBuf> {
    let choice = choice.trim();
    if choice.is_empty() || choice.eq_ignore_ascii_case("auto") {
        return Theme::source_file();
    }
    if Theme::preset(choice).is_some() {
        return None;
    }
    let path = custom_theme_path(choice, config_dir);
    path.is_file().then_some(path)
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct PartialTheme {
    text: Option<String>,
    muted: Option<String>,
    accent: Option<String>,
    accent2: Option<String>,
    brand: Option<String>,
    success: Option<String>,
    warn: Option<String>,
    error: Option<String>,
    selection_fg: Option<String>,
    selection_bg: Option<String>,
    bar_keys: Option<Vec<String>>,
}

fn load_custom_theme(path: &Path) -> Option<Theme> {
    let text = std::fs::read_to_string(path).ok()?;
    let raw: PartialTheme = toml::from_str(&text).ok()?;
    let mut theme = Theme::default();
    if let Some(value) = raw.text.as_deref() {
        theme.text = parse_color(value)?;
    }
    if let Some(value) = raw.muted.as_deref() {
        theme.muted = parse_color(value)?;
    }
    if let Some(value) = raw.accent.as_deref() {
        theme.accent = parse_color(value)?;
    }
    if let Some(value) = raw.accent2.as_deref() {
        theme.accent2 = parse_color(value)?;
    }
    if let Some(value) = raw.brand.as_deref() {
        theme.brand = parse_color(value)?;
    }
    if let Some(value) = raw.success.as_deref() {
        theme.success = parse_color(value)?;
    }
    if let Some(value) = raw.warn.as_deref() {
        theme.warn = parse_color(value)?;
    }
    if let Some(value) = raw.error.as_deref() {
        theme.error = parse_color(value)?;
    }
    if let Some(value) = raw.selection_fg.as_deref() {
        theme.selection_fg = parse_color(value)?;
    }
    if let Some(value) = raw.selection_bg.as_deref() {
        theme.selection_bg = parse_color(value)?;
    }
    if let Some(keys) = raw.bar_keys {
        if keys.len() != 5 {
            return None;
        }
        for (slot, value) in theme.bar_keys.iter_mut().zip(keys) {
            *slot = parse_color(&value)?;
        }
    }
    Some(theme)
}

pub fn parse_color(value: &str) -> Option<Color> {
    let trimmed = value.trim();
    if trimmed.starts_with('#') {
        return parse_hex(trimmed);
    }
    if let Ok(index) = trimmed.parse::<u8>() {
        return Some(Color::Indexed(index));
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "reset" | "default" => Some(Color::Reset),
        "black" => Some(Color::Black),
        "red" => Some(Color::Red),
        "green" => Some(Color::Green),
        "yellow" => Some(Color::Yellow),
        "blue" => Some(Color::Blue),
        "magenta" => Some(Color::Magenta),
        "cyan" => Some(Color::Cyan),
        "white" => Some(Color::White),
        "gray" | "grey" => Some(Color::Gray),
        "darkgray" | "darkgrey" => Some(Color::DarkGray),
        _ => None,
    }
}

fn palette_files() -> &'static [PathBuf] {
    static CACHE: OnceLock<Vec<PathBuf>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut files = Vec::new();

            for base in xdg_dirs("XDG_CACHE_HOME", ".cache") {
                for tool in ["wal", "wallust", "matugen"] {
                    let dir = base.join(tool);
                    files.push(dir.join("colors.json"));
                    files.push(dir.join("colors"));
                }
            }
            for base in xdg_dirs("XDG_CONFIG_HOME", ".config") {
                files.push(base.join("matugen").join("colors.json"));
                files.push(base.join("wallust").join("colors.json"));
            }
            for base in xdg_dirs("XDG_DATA_HOME", ".local/share") {
                files.push(base.join("matugen").join("colors.json"));
            }

            files.extend(tool_config_outputs());
            dedup(files)
        })
        .as_slice()
}

fn palette_files_by_mtime() -> Vec<(PathBuf, SystemTime)> {
    let mut found = Vec::new();
    for path in palette_files() {
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(mtime) = meta.modified() else {
            continue;
        };
        found.push((path.clone(), mtime));
    }
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    found
}

fn tool_config_outputs() -> Vec<PathBuf> {
    static CACHE: OnceLock<Vec<PathBuf>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut outputs = Vec::new();
            for base in xdg_dirs("XDG_CONFIG_HOME", ".config") {
                outputs.extend(config_outputs(
                    &base.join("matugen").join("config.toml"),
                    &["output_path"],
                ));
                outputs.extend(config_outputs(
                    &base.join("wallust").join("wallust.toml"),
                    &["target", "dst"],
                ));
            }
            dedup(outputs)
        })
        .clone()
}

fn config_outputs(path: &Path, keys: &[&str]) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Some(config_dir) = path.parent() else {
        return Vec::new();
    };

    let mut outputs = Vec::new();
    let mut section = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            let header = line.trim_start_matches('[');
            section = header
                .split(']')
                .next()
                .unwrap_or(header)
                .trim()
                .to_ascii_lowercase();
            continue;
        }

        let in_templates =
            section == "templates" || section.starts_with("templates.") || section == "entry";
        if !in_templates {
            continue;
        }

        for key in keys {
            let Some(value) = find_assignment(line, key) else {
                continue;
            };
            let Some(raw_path) = toml_string(value) else {
                continue;
            };
            if let Some(output) = resolve_output_path(&raw_path, config_dir) {
                outputs.push(output);
            }
        }
    }
    outputs
}

fn find_assignment<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let mut from = 0;
    while let Some(offset) = line[from..].find(key) {
        let index = from + offset;
        let boundary = match line[..index].chars().next_back() {
            None => true,
            Some(ch) => ch.is_whitespace() || matches!(ch, '{' | ',' | '.'),
        };
        if boundary {
            let rest = line[index + key.len()..].trim_start();
            if let Some(value) = rest.strip_prefix('=') {
                return Some(value.trim_start());
            }
        }
        from = index + key.len();
    }
    None
}

fn toml_string(value: &str) -> Option<String> {
    let value = value.trim_start();
    let quote = value.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }

    let rest = &value[1..];
    let mut escaped = false;
    for (index, ch) in rest.char_indices() {
        if quote == '"' && ch == '\\' && !escaped {
            escaped = true;
            continue;
        }
        if ch == quote && !escaped {
            return Some(rest[..index].to_string());
        }
        escaped = false;
    }
    None
}

fn resolve_output_path(raw: &str, config_dir: &Path) -> Option<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }

    let home = || std::env::var_os("HOME").map(PathBuf::from);
    let path = if raw == "~" {
        home()?
    } else if let Some(rest) = raw.strip_prefix("~/") {
        home()?.join(rest)
    } else if let Some(rest) = raw.strip_prefix("$HOME/") {
        home()?.join(rest)
    } else if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        config_dir.join(raw)
    };

    let is_json = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    let is_colors = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "colors");
    (is_json || is_colors).then_some(path)
}

fn xdg_dirs(variable: &str, fallback: &str) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(value) = std::env::var(variable) {
        if !value.is_empty() {
            dirs.push(PathBuf::from(value));
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let default = PathBuf::from(home).join(fallback);
        if !dirs.contains(&default) {
            dirs.push(default);
        }
    }
    dirs
}

fn dedup(mut paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut unique = Vec::with_capacity(paths.len());
    for path in paths.drain(..) {
        if !unique.contains(&path) {
            unique.push(path);
        }
    }
    unique
}

fn is_valid_palette(path: &Path, mtime: SystemTime) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, SystemTime>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if cache.get(path) == Some(&mtime) {
        return true;
    }

    let valid = load_file(path).is_some();
    if valid {
        cache.insert(path.to_path_buf(), mtime);
    } else {
        cache.remove(path);
    }
    valid
}

fn load_file(path: &Path) -> Option<[Color; 16]> {
    load_json(path).or_else(|| load_plain(path))
}

fn load_json(path: &Path) -> Option<[Color; 16]> {
    let text = std::fs::read_to_string(path).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;

    ansi_palette(&value)
        .or_else(|| base16_palette(&value))
        .or_else(|| matugen_palette(&value))
}

fn ansi_palette(value: &Value) -> Option<[Color; 16]> {
    let colors = value.get("colors").unwrap_or(value);
    let special = value.get("special").and_then(Value::as_object);

    let mut palette = [Color::Indexed(0); 16];
    let mut found = false;

    if let Some(object) = colors.as_object() {
        for (i, slot) in palette.iter_mut().enumerate() {
            let key = format!("color{i}");
            let from_colors = object.get(&key).and_then(json_color);
            let from_special = match i {
                0 | 7 => special
                    .and_then(|s| s.get(if i == 0 { "background" } else { "foreground" }))
                    .and_then(json_color),
                _ => None,
            };
            if let Some(color) = from_colors.or(from_special) {
                *slot = color;
                found = true;
            }
        }
    } else if let Some(array) = colors.as_array() {
        for (i, item) in array.iter().take(16).enumerate() {
            if let Some(color) = json_color(item) {
                palette[i] = color;
                found = true;
            }
        }
    }

    found.then_some(palette)
}

fn base16_palette(value: &Value) -> Option<[Color; 16]> {
    let root = value.get("base16").unwrap_or(value);
    let slots = base16_slots(root.as_object()?)
        .or_else(|| value.get("colors")?.as_object().and_then(base16_slots))?;

    const MAP: [usize; 16] = [0, 8, 11, 10, 13, 14, 12, 5, 3, 8, 11, 10, 13, 14, 12, 7];
    let mut palette = [Color::Indexed(0); 16];
    for (ansi, base) in MAP.iter().enumerate() {
        palette[ansi] = slots[*base].unwrap_or(Color::Indexed(ansi as u8));
    }
    Some(palette)
}

fn base16_slots(object: &Map<String, Value>) -> Option<[Option<Color>; 16]> {
    if !object.keys().any(|key| key.eq_ignore_ascii_case("base00")) {
        return None;
    }

    let mut slots = [None; 16];
    for (i, slot) in slots.iter_mut().enumerate() {
        let key = format!("base{i:02X}");
        *slot = object
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(&key))
            .and_then(|(_, value)| json_color(value));
    }

    if slots.iter().filter(|slot| slot.is_some()).count() < 8 {
        return None;
    }
    Some(slots)
}

fn matugen_palette(value: &Value) -> Option<[Color; 16]> {
    role_candidates(value)
        .into_iter()
        .find_map(roles_to_palette)
}

fn role_candidates(value: &Value) -> Vec<&Map<String, Value>> {
    fn walk<'a>(value: &'a Value, depth: usize, out: &mut Vec<&'a Map<String, Value>>) {
        let Some(object) = value.as_object() else {
            return;
        };
        out.push(object);
        if depth == 0 {
            return;
        }
        for key in ["colors", "schemes", "palettes", "dark", "light", "default"] {
            if let Some(child) = object.get(key) {
                walk(child, depth - 1, out);
            }
        }
    }

    let mut out = Vec::new();
    walk(value, 3, &mut out);
    out
}

fn roles_to_palette(object: &Map<String, Value>) -> Option<[Color; 16]> {
    let background = role(object, &["background", "surface", "surface_dim"])?;
    let foreground = role(object, &["on_background", "on_surface", "foreground"])?;
    let primary = role(object, &["primary"])?;

    let secondary = role(object, &["secondary"]).unwrap_or(primary);
    let tertiary = role(object, &["tertiary"]).unwrap_or(secondary);
    let error = role(object, &["error"]).unwrap_or(primary);
    let outline =
        role(object, &["outline", "outline_variant", "surface_variant"]).unwrap_or(foreground);
    let bright = role(object, &["on_surface", "on_background"]).unwrap_or(foreground);

    let mut palette = [Color::Indexed(0); 16];
    palette[0] = background;
    palette[1] = error;
    palette[2] = tertiary;
    palette[3] = secondary;
    palette[4] = primary;
    palette[5] = tertiary;
    palette[6] = secondary;
    palette[7] = foreground;
    palette[8] = outline;
    palette[9] = error;
    palette[10] = primary;
    palette[11] = secondary;
    palette[12] = primary;
    palette[13] = tertiary;
    palette[14] = secondary;
    palette[15] = bright;
    Some(palette)
}

fn role(object: &Map<String, Value>, keys: &[&str]) -> Option<Color> {
    keys.iter()
        .find_map(|key| object.get(*key).and_then(json_color))
}

fn json_color(value: &Value) -> Option<Color> {
    match value {
        Value::String(text) => parse_hex(text),
        Value::Object(object) => {
            for key in ["hex", "default", "dark", "light", "value", "color"] {
                if let Some(child) = object.get(key) {
                    if let Some(color) = json_color(child) {
                        return Some(color);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn load_plain(path: &Path) -> Option<[Color; 16]> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut palette = [Color::Indexed(0); 16];
    let mut found = false;
    for (i, hex) in text.lines().enumerate().take(16) {
        if let Some(color) = parse_hex(hex.trim()) {
            palette[i] = color;
            found = true;
        }
    }
    found.then_some(palette)
}

fn parse_hex(s: &str) -> Option<Color> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 && s.len() != 3 {
        return None;
    }
    let expand = |c: char| -> u8 {
        let v = c.to_digit(16).unwrap_or(0) as u8;
        (v << 4) | v
    };
    let (r, g, b) = if s.len() == 6 {
        (
            u8::from_str_radix(&s[0..2], 16).ok()?,
            u8::from_str_radix(&s[2..4], 16).ok()?,
            u8::from_str_radix(&s[4..6], 16).ok()?,
        )
    } else {
        (
            expand(s.chars().next()?),
            expand(s.chars().nth(1)?),
            expand(s.chars().nth(2)?),
        )
    };
    Some(Color::Rgb(r, g, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        serde_json::json!({
            "special": {"background": "#1b1d1e", "foreground": "#f8f8f8"},
            "colors": {
                "color1": "#d64d4d", "color2": "#52a452", "color3": "#c8a03c",
                "color4": "#4b8bc9", "color5": "#b45cc8", "color6": "#d0ccb4",
                "color7": "#a9a9a9",
                "color8": "#555555", "color13": "#7ec8a0", "color0": "#202124"
            }
        })
    }

    #[test]
    fn pywal_palette_maps_to_theme() {
        let palette = ansi_palette(&sample()).expect("pywal palette parses");
        let theme = Theme::from_palette(palette);
        assert_eq!(theme.accent, Color::Rgb(0x4b, 0x8b, 0xc9));
        assert_eq!(theme.accent2, Color::Rgb(0xd0, 0xcc, 0xb4));
        assert_eq!(theme.brand, Color::Rgb(0x7e, 0xc8, 0xa0));
        assert_eq!(theme.error, Color::Rgb(0xd6, 0x4d, 0x4d));
        assert_eq!(theme.warn, Color::Rgb(0xc8, 0xa0, 0x3c));
        assert_eq!(theme.success, Color::Rgb(0x52, 0xa4, 0x52));
        assert_eq!(theme.muted, Color::Rgb(0x55, 0x55, 0x55));
        assert_eq!(theme.text, Color::Rgb(0xa9, 0xa9, 0xa9));
        assert_eq!(theme.selection_bg, theme.accent);
        assert_eq!(theme.selection_fg, Color::Rgb(0x20, 0x21, 0x24));
        assert_eq!(
            theme.bar_keys,
            [
                Color::Rgb(0xd6, 0x4d, 0x4d),
                Color::Rgb(0x52, 0xa4, 0x52),
                Color::Rgb(0xc8, 0xa0, 0x3c),
                Color::Rgb(0x4b, 0x8b, 0xc9),
                Color::Rgb(0xb4, 0x5c, 0xc8),
            ],
            "home bar letters use palette colors 1 through 5"
        );
    }

    #[test]
    fn matugen_role_json_maps_to_theme() {
        let value = serde_json::json!({
            "colors": {
                "background": "#101214",
                "on_background": "#e7e2d6",
                "primary": "#c7a6ff",
                "secondary": "#8fd3c4",
                "tertiary": "#ffc09f",
                "error": "#ff6b6b",
                "outline": "#5c5a54"
            }
        });
        let palette = matugen_palette(&value).expect("matugen roles parse");
        let theme = Theme::from_palette(palette);
        assert_eq!(theme.text, Color::Rgb(0xe7, 0xe2, 0xd6));
        assert_eq!(theme.accent, Color::Rgb(0xc7, 0xa6, 0xff));
        assert_eq!(theme.accent2, Color::Rgb(0x8f, 0xd3, 0xc4));
        assert_eq!(theme.error, Color::Rgb(0xff, 0x6b, 0x6b));
    }

    #[test]
    fn matugen_base16_json_maps_to_theme() {
        let hexes: Vec<String> = (0..16)
            .map(|i| format!("#{:02x}{:02x}{:02x}", i * 15, 100, 200))
            .collect();
        let value = serde_json::json!({
            "base16": {
                "base00": hexes[0], "base01": hexes[1], "base02": hexes[2],
                "base03": hexes[3], "base04": hexes[4], "base05": hexes[5],
                "base06": hexes[6], "base07": hexes[7], "base08": hexes[8],
                "base09": hexes[9], "base0A": hexes[10], "base0B": hexes[11],
                "base0C": hexes[12], "base0D": hexes[13], "base0E": hexes[14],
                "base0F": hexes[15]
            }
        });
        let palette = base16_palette(&value).expect("base16 parses");
        let theme = Theme::from_palette(palette);
        assert_eq!(theme.text, Color::Rgb(5 * 15, 100, 200));
        assert_eq!(theme.accent, Color::Rgb(13 * 15, 100, 200));
        assert_eq!(theme.accent2, Color::Rgb(12 * 15, 100, 200));
        assert_eq!(theme.error, Color::Rgb(8 * 15, 100, 200));
    }

    #[test]
    fn empty_json_is_not_a_palette() {
        assert!(ansi_palette(&Value::default()).is_none());
        assert!(matugen_palette(&Value::default()).is_none());
        assert!(base16_palette(&Value::default()).is_none());
    }

    #[test]
    fn fallback_uses_terminal_defaults() {
        let theme = Theme::default();
        assert_eq!(theme.accent, DEFAULT_ACCENT);
        assert_eq!(theme.accent2, DEFAULT_ACCENT);
        assert_eq!(theme.text, DEFAULT_TEXT);
        assert_eq!(theme.selection_bg, DEFAULT_ACCENT);
        assert_eq!(theme.selection_fg, DEFAULT_SELECTION_FG);
        assert_eq!(theme.bar_keys, DEFAULT_BAR_KEYS);
    }

    #[test]
    fn tool_config_outputs_scan_declared_templates() {
        let root = std::env::temp_dir().join(format!("utui-theme-{}", std::process::id()));
        std::fs::create_dir_all(root.join("matugen")).unwrap();
        std::fs::write(
            root.join("matugen/config.toml"),
            "[templates]\nmy_tmpl = {\n  output_path = '~/out/colors.json'\n}\n",
        )
        .unwrap();
        let outputs = config_outputs(&root.join("matugen/config.toml"), &["output_path"]);
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        assert_eq!(outputs, vec![home.join("out/colors.json")]);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn theme_presets_are_selectable_and_monochrome_reverses() {
        assert!(THEME_PRESETS.len() >= 6);
        for (name, _, _) in THEME_PRESETS {
            assert!(Theme::preset(name).is_some(), "missing preset {name}");
        }
        let mono = Theme::preset("mono").unwrap();
        assert!(mono.mono);
        assert!(mono
            .selection_style()
            .add_modifier
            .contains(Modifier::REVERSED));
    }

    #[test]
    fn resolve_accepts_preset_names() {
        let dir = std::env::temp_dir().join(format!("utui-theme-resolve-{}", std::process::id()));
        let theme = Theme::resolve("nord", &dir);
        assert_eq!(theme.accent, Color::Rgb(0x88, 0xc0, 0xd0));
        let unknown = Theme::resolve("definitely-not-a-theme", &dir);
        assert_eq!(unknown.accent, DEFAULT_ACCENT);
    }

    #[test]
    fn custom_theme_toml_loads() {
        let dir = std::env::temp_dir().join(format!("utui-theme-custom-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("theme.toml"),
            "accent = \"#7ec8a0\"\nselection_bg = \"#101010\"\n",
        )
        .unwrap();
        let theme = Theme::resolve("custom", &dir);
        assert_eq!(theme.accent, Color::Rgb(0x7e, 0xc8, 0xa0));
        assert_eq!(theme.selection_bg, Color::Rgb(0x10, 0x10, 0x10));
        assert!(picker_names(&dir).contains(&"custom".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_color_accepts_names_hex_and_indexes() {
        assert_eq!(parse_color("#123456"), Some(Color::Rgb(0x12, 0x34, 0x56)));
        assert_eq!(parse_color("rgb(1,2,3)"), None);
        assert_eq!(parse_color("red"), Some(Color::Red));
        assert_eq!(parse_color("0"), Some(Color::Indexed(0)));
        assert_eq!(parse_color("nope"), None);
    }
}
