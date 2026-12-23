use crate::config::{Config, Paths};
use crate::covers::{Cover, CoverCache, CoverRequest, KittyCover};
use crate::store::{RememberedFeed, Store};
use crate::sync::SyncAction;
use crate::theme::{self, Theme};
use crate::update::{self, Update};
use crate::util::{copy_to_clipboard, now_unix};
use crate::yt::{self, FeedData, FetchSpec, Video};
use anyhow::{bail, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::widgets::TableState;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

const TOAST_LIFETIME: Duration = Duration::from_secs(5);

const MAX_FEED_STACK: usize = 16;

const MAX_COVERS: usize = 180;
const MAX_COVER_BYTES: usize = 24 * 1024 * 1024;

const MAX_PENDING_COVERS: usize = 64;

const MAX_DOWNLOAD_HISTORY: usize = 40;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Home,
    Browse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedKind {
    Search,
    Remote,
    Channel,
    Playlist,
    Saved,
    History,
    Queue,
}

impl FeedKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Search => "SEARCH",
            Self::Remote => "REMOTE",
            Self::Channel => "CHANNEL",
            Self::Playlist => "PLAYLIST",
            Self::Saved => "LOCAL COLLECTION",
            Self::History => "WATCHED LOCALLY",
            Self::Queue => "PLAY QUEUE",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Feed {
    pub title: String,
    pub source: String,
    pub kind: FeedKind,
    pub subtitle: String,
    pub items: Vec<Video>,
    pub notice: Option<String>,
    pub auth: bool,
    pub fetched_at: i64,
}

impl Feed {
    pub fn empty() -> Self {
        Self {
            title: String::new(),
            source: String::new(),
            kind: FeedKind::Remote,
            subtitle: String::new(),
            items: Vec::new(),
            notice: None,
            auth: false,
            fetched_at: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Error,
}

impl ToastKind {
    fn lifetime(self) -> Duration {
        match self {
            Self::Error => TOAST_LIFETIME * 2,
            Self::Info | Self::Success => TOAST_LIFETIME,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub text: String,
    pub kind: ToastKind,
    created: Instant,
}

impl Toast {
    pub fn is_visible(&self, now: Instant) -> bool {
        now.duration_since(self.created) < self.kind.lifetime()
    }
}

#[derive(Debug, Clone, Default)]
pub struct TextInput {
    pub value: String,
    pub cursor: usize,
}

impl TextInput {
    pub fn handle_key(&mut self, key: &KeyEvent) -> bool {
        match key.code {
            KeyCode::Char(character) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    match character.to_ascii_lowercase() {
                        'u' => {
                            self.value.clear();
                            self.cursor = 0;
                            true
                        }
                        'w' => {
                            self.delete_word();
                            true
                        }
                        'a' => {
                            self.cursor = 0;
                            true
                        }
                        'e' => {
                            self.cursor = self.char_count();
                            true
                        }
                        _ => false,
                    }
                } else {
                    self.insert(character);
                    true
                }
            }
            KeyCode::Backspace => {
                self.backspace();
                true
            }
            KeyCode::Delete => {
                self.delete();
                true
            }
            KeyCode::Left => {
                self.cursor = self.cursor.saturating_sub(1);
                true
            }
            KeyCode::Right => {
                self.cursor = (self.cursor + 1).min(self.char_count());
                true
            }
            KeyCode::Home => {
                self.cursor = 0;
                true
            }
            KeyCode::End => {
                self.cursor = self.char_count();
                true
            }
            _ => false,
        }
    }

    pub fn insert_str(&mut self, value: &str) {
        for character in value.chars() {
            self.insert(character);
        }
    }

    pub fn char_count(&self) -> usize {
        self.value.chars().count()
    }

    pub fn cursor_byte(&self) -> usize {
        self.value
            .char_indices()
            .nth(self.cursor)
            .map(|(byte, _)| byte)
            .unwrap_or(self.value.len())
    }

    pub fn cursor_width(&self) -> usize {
        crate::util::display_width(&self.value[..self.cursor_byte()])
    }

    fn insert(&mut self, character: char) {
        let byte = self.cursor_byte();
        self.value.insert(byte, character);
        self.cursor += 1;
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let previous = self.cursor - 1;
        let start = self
            .value
            .char_indices()
            .nth(previous)
            .map(|(byte, _)| byte)
            .unwrap_or(0);
        let end = self.cursor_byte();
        self.value.replace_range(start..end, "");
        self.cursor = previous;
    }

    fn delete(&mut self) {
        if self.cursor >= self.char_count() {
            return;
        }
        let start = self.cursor_byte();
        let end = self
            .value
            .char_indices()
            .nth(self.cursor + 1)
            .map(|(byte, _)| byte)
            .unwrap_or(self.value.len());
        self.value.replace_range(start..end, "");
    }

    fn delete_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let chars: Vec<char> = self.value.chars().collect();
        let mut start = self.cursor;
        while start > 0 && chars[start - 1].is_whitespace() {
            start -= 1;
        }
        while start > 0 && !chars[start - 1].is_whitespace() {
            start -= 1;
        }
        let start_byte = self
            .value
            .char_indices()
            .nth(start)
            .map(|(byte, _)| byte)
            .unwrap_or(0);
        let end_byte = self.cursor_byte();
        self.value.replace_range(start_byte..end_byte, "");
        self.cursor = start;
    }
}

#[derive(Debug)]
pub enum Overlay {
    Search(TextInput),
    Palette(TextInput),
    Quality {
        index: usize,
    },
    Help,
    Update(Update),
    Downloads {
        index: usize,
    },
    Theme {
        index: usize,
        original_choice: String,
    },
}

pub const QUALITIES: &[(&str, u32)] = &[
    ("best", 0),
    ("2160p", 2160),
    ("1440p", 1440),
    ("1080p", 1080),
    ("720p", 720),
    ("480p", 480),
    ("360p", 360),
    ("240p", 240),
    ("144p", 144),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerCommand {
    TogglePause,
    SeekRelative(i64),
    PreviousTrack,
    NextTrack,
    Stop,
    VolumeDelta(i64),
}

#[derive(Debug, Clone, Default)]
pub struct PlayerUpdate {
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub paused: Option<bool>,
    pub index: Option<usize>,
    pub total: Option<usize>,
    pub volume: Option<f64>,
    pub title: Option<String>,
}

#[derive(Debug)]
pub enum Effect {
    Play {
        videos: Vec<Video>,
        audio: bool,
    },
    Player(PlayerCommand),
    Download {
        job_id: u64,
        video: Video,
        audio: bool,
        height: Option<u32>,
    },
    CancelDownload {
        job_id: u64,
    },
    Copy(String),
    OpenUrl(String),
    Sync {
        video: Video,
        action: SyncAction,
    },
}

#[derive(Debug)]
pub enum Msg {
    Feed {
        id: u64,
        result: Result<FeedData, String>,
    },
    Views(Vec<(String, u64)>),
    DownloadStarted {
        id: u64,
    },
    DownloadProgress {
        id: u64,
        percent: u8,
    },
    DownloadDone {
        id: u64,
        ok: bool,
        message: String,
    },
    PlaybackDone {
        generation: u64,
        ok: bool,
        message: String,
    },
    PlayerUpdate(PlayerUpdate),
    Cover {
        id: String,
        result: Result<crate::thumb::CardImage, String>,
    },
    SyncDone {
        video: Box<Video>,
        action: SyncAction,
        ok: bool,
        message: String,
    },
    AccountName(Option<String>),
    UpdateCheck(Option<Update>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadStatus {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct DownloadView {
    pub job_id: u64,
    pub title: String,
    pub percent: u8,
    pub status: DownloadStatus,
    pub message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NowPlaying {
    pub title: String,
    pub index: usize,
    pub total: usize,
    pub paused: bool,
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub volume: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CardHit {
    pub rect: Rect,
    pub index: usize,
}

#[derive(Debug, Clone)]
struct UndoRemoval {
    video: Video,
    like: bool,
    index: usize,
    source: String,
    limit: usize,
    page: usize,
    cookies_browser: Option<String>,
    expires: Instant,
}

/// Where a card was removed from so a failed sync can put it back in place,
/// plus the cache identity of the page it came from.
#[derive(Debug, Clone)]
struct PendingCardRemoval {
    video_id: String,
    like: bool,
    index: usize,
    source: String,
    limit: usize,
    page: usize,
    cookies_browser: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub enum HomeAction {
    Remote {
        title: &'static str,
        url: &'static str,
        auth: bool,
    },
    Saved,
    History,
}

pub struct HomeItem {
    pub key: &'static str,
    pub title: &'static str,
    pub action: HomeAction,
    pub hidden: bool,
}

pub fn visible_home_items() -> impl Iterator<Item = &'static HomeItem> {
    HOME_ITEMS.iter().filter(|item| !item.hidden)
}

pub const HOME_ITEMS: &[HomeItem] = &[
    HomeItem {
        key: "f",
        title: "Feeds",
        action: HomeAction::Remote {
            title: "Feeds",
            url: "https://www.youtube.com/",
            auth: true,
        },
        hidden: false,
    },
    HomeItem {
        key: "w",
        title: "Watch Later",
        action: HomeAction::Remote {
            title: "Watch Later",
            url: "https://www.youtube.com/playlist?list=WL",
            auth: true,
        },
        hidden: false,
    },
    HomeItem {
        key: "l",
        title: "Liked videos",
        action: HomeAction::Remote {
            title: "Liked videos",
            url: "https://www.youtube.com/playlist?list=LL",
            auth: true,
        },
        hidden: false,
    },
    HomeItem {
        key: "s",
        title: "Saved videos",
        action: HomeAction::Saved,
        hidden: false,
    },
    HomeItem {
        key: "h",
        title: "History",
        action: HomeAction::History,
        hidden: false,
    },
    HomeItem {
        key: "u",
        title: "Subscriptions",
        action: HomeAction::Remote {
            title: "Subscriptions",
            url: "https://www.youtube.com/feed/subscriptions",
            auth: true,
        },
        hidden: true,
    },
];

pub struct App {
    pub paths: Paths,
    pub config: Config,
    pub store: Store,
    pub view: View,
    pub feed: Feed,
    pub stack: Vec<Feed>,
    pub overlay: Option<Overlay>,
    pub table_state: TableState,
    pub home_index: usize,
    pub loading: bool,
    pub loading_label: String,
    pub downloads: Vec<DownloadView>,
    pub stale_notice: Option<String>,
    pub list_view: bool,
    pub now_playing: Option<NowPlaying>,
    pub card_rects: Vec<CardHit>,
    pub toast: Option<Toast>,
    pub quit: bool,
    pub last_search: Option<String>,
    home_origin: Option<&'static str>,
    pub covers: CoverCache,
    pub kitty_art: bool,
    pub kitty_covers: crate::kitty_art::CoverPlacer,
    pub grid_columns: usize,
    fetch_id: u64,
    download_id: u64,
    pending_fetch: Option<FetchSpec>,
    pending_effect: Option<Effect>,
    pending_removals: Vec<PendingCardRemoval>,
    undo: Option<UndoRemoval>,
    pending_covers: VecDeque<CoverRequest>,
    started: Instant,
    pub theme: Theme,
    pub theme_choice: String,
    theme_src: Option<PathBuf>,
    theme_mtime: Option<SystemTime>,
    theme_poll_at: Instant,
    pub account_name: Option<String>,
    available_update: Option<Update>,
    theme_scan_at: Instant,
    pub feed_page: usize,
    pub feed_last_page: bool,
}

fn no_color_env() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty())
}

fn no_color_forced(config: &Config) -> bool {
    config.no_color || no_color_env()
}

fn resolve_theme(choice: &str, config: &Config, config_dir: &std::path::Path) -> Theme {
    if no_color_forced(config) {
        Theme::no_color()
    } else {
        Theme::resolve(choice, config_dir)
    }
}

impl App {
    pub fn new(paths: Paths, config: Config, store: Store) -> Self {
        let configured = config.theme.trim().to_string();
        let theme_choice = if !configured.is_empty() && !configured.eq_ignore_ascii_case("auto") {
            configured
        } else if let Some(stored) = store
            .theme
            .clone()
            .filter(|choice| !choice.trim().is_empty())
        {
            stored
        } else {
            "auto".to_string()
        };
        let theme = resolve_theme(&theme_choice, &config, &paths.config_dir);
        let theme_src = if no_color_forced(&config) {
            None
        } else {
            theme::theme_source_for(&theme_choice, &paths.config_dir)
        };
        let theme_mtime = theme_src
            .as_ref()
            .and_then(|p| std::fs::metadata(p).ok())
            .and_then(|m| m.modified().ok());
        let list_view = config.list_view;
        let mut app = Self {
            paths,
            config,
            store,
            view: View::Home,
            feed: Feed::empty(),
            stack: Vec::new(),
            overlay: None,
            table_state: TableState::default(),
            home_index: 0,
            loading: false,
            loading_label: String::new(),
            downloads: Vec::new(),
            stale_notice: None,
            list_view,
            now_playing: None,
            card_rects: Vec::new(),
            toast: None,
            quit: false,
            last_search: None,
            home_origin: None,
            covers: CoverCache::new(MAX_COVERS, MAX_COVER_BYTES),
            kitty_art: false,
            kitty_covers: crate::kitty_art::CoverPlacer::new(),
            grid_columns: 1,
            fetch_id: 0,
            download_id: 0,
            pending_fetch: None,
            pending_effect: None,
            pending_removals: Vec::new(),
            undo: None,
            pending_covers: VecDeque::new(),
            started: Instant::now(),
            theme,
            theme_choice,
            theme_src,
            theme_mtime,
            theme_poll_at: Instant::now(),
            account_name: None,
            available_update: None,
            theme_scan_at: Instant::now(),
            feed_page: 1,
            feed_last_page: false,
        };
        app.restore_last_feed();
        app
    }

    pub fn take_fetch(&mut self) -> Option<FetchSpec> {
        self.pending_fetch.take()
    }

    pub fn restore_last_feed(&mut self) {
        let Some(last) = self.store.last_feed.clone() else {
            return;
        };
        if let Some(key) = last.home_key {
            self.open_home_item_by_key(&key);
        } else if let Some(source) = last.source {
            let title = last.title.clone().unwrap_or_else(|| "Feed".to_string());
            self.request_feed(
                source,
                title,
                String::new(),
                FeedKind::Remote,
                last.auth,
                false,
                false,
                View::Home,
            );
        }
    }

    fn remember_last_feed(&mut self) {
        let remembered = if let Some(key) = self.home_origin {
            RememberedFeed {
                home_key: Some(key.to_string()),
                source: None,
                title: None,
                auth: self.feed.auth,
            }
        } else if self.feed.items.is_empty() {
            return;
        } else {
            RememberedFeed {
                home_key: None,
                source: if self.feed.source.starts_with("utui://") {
                    None
                } else {
                    Some(self.feed.source.clone())
                },
                title: Some(self.feed.title.clone()),
                auth: self.feed.auth,
            }
        };
        self.home_origin = None;
        self.store.last_feed = Some(remembered);
        let _ = self.persist();
    }

    pub fn take_effect(&mut self) -> Option<Effect> {
        self.pending_effect.take()
    }

    pub fn enable_kitty_cards(&mut self) {
        self.kitty_art = crate::kitty_art::cards_enabled();
    }

    pub fn ensure_cover(&mut self, index: usize) {
        let Some(video) = self.feed.items.get(index) else {
            return;
        };
        let id = video.id.clone();
        if self.covers.is_known(&id) {
            return;
        }
        if video.is_unavailable() {
            self.covers.mark_failed(id);
            return;
        }
        let Some(url) = video.thumbnail.clone() else {
            self.covers.mark_failed(id);
            return;
        };
        if self.pending_covers.len() >= MAX_PENDING_COVERS {
            return;
        }
        self.covers.mark_loading(id.clone());
        self.pending_covers.push_back(CoverRequest {
            id: id.clone(),
            url,
            path: self.paths.thumbnail_file(&id),
            kitty_path: self.paths.kitty_thumbnail_file(&id),
            kitty: self.kitty_art,
        });
    }

    pub fn take_cover_request(&mut self) -> Option<CoverRequest> {
        self.pending_covers.pop_front()
    }

    pub fn has_cover_work(&self) -> bool {
        !self.pending_covers.is_empty()
    }

    pub fn spinner_frame(&self, now: Instant) -> &'static str {
        const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
        const PLAIN: &[&str] = &["|", "/", "-", "\\"];
        let frames = if self.config.plain_glyphs {
            PLAIN
        } else {
            FRAMES
        };
        let index = (now.duration_since(self.started).as_millis() / 80) as usize % frames.len();
        frames[index]
    }

    pub fn active_download(&self) -> Option<&DownloadView> {
        self.downloads
            .iter()
            .find(|download| download.status == DownloadStatus::Running)
            .or_else(|| {
                self.downloads
                    .iter()
                    .find(|download| download.status == DownloadStatus::Queued)
            })
    }

    pub fn can_undo(&self, now: Instant) -> bool {
        self.undo.as_ref().is_some_and(|undo| now < undo.expires)
    }

    pub fn active_toast(&self, now: Instant) -> Option<&Toast> {
        self.toast.as_ref().filter(|toast| toast.is_visible(now))
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.table_state
            .selected()
            .filter(|index| *index < self.feed.items.len())
    }

    pub fn selected_video(&self) -> Option<&Video> {
        self.selected_index()
            .and_then(|index| self.feed.items.get(index))
    }

    pub fn can_go_back(&self) -> bool {
        !self.stack.is_empty()
    }

    pub fn start_search(&mut self, query: &str) -> Result<()> {
        let resolved = self.store.recall_search(query);
        let plan = yt::parse_search(&resolved);
        if plan.term.trim().is_empty() {
            bail!("Add a search term after the filter");
        }

        self.store.add_search(&resolved);
        self.last_search = Some(resolved);
        self.stack.clear();
        let subtitle = plan
            .filter
            .as_ref()
            .map(|filter| format!("FILTER  :{filter}  ·  {} requested", self.config.results))
            .unwrap_or_else(|| format!("{} requested", self.config.results));
        let title = format!("Search · {}", plan.term);
        let url = yt::build_search_url(&plan.term, &plan.sp);
        let _ = self.persist();
        self.home_origin = None;
        self.request_feed(
            url,
            title,
            subtitle,
            FeedKind::Search,
            false,
            false,
            false,
            self.view,
        );
        Ok(())
    }

    pub fn start_url(&mut self, input: &str) -> Result<()> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            bail!("Paste a URL first");
        }
        if trimmed.chars().any(char::is_whitespace) && !trimmed.starts_with("ytsearch:") {
            bail!("That looks like a search query. Press / to search instead");
        }
        let url = if trimmed.starts_with("http://")
            || trimmed.starts_with("https://")
            || trimmed.starts_with("ytsearch:")
        {
            trimmed.to_string()
        } else {
            format!("https://{trimmed}")
        };

        let push = self.view == View::Browse && !self.feed.items.is_empty();
        let kind = if url.contains("list=") {
            FeedKind::Playlist
        } else if url.contains("/channel/") || url.contains("/@") {
            FeedKind::Channel
        } else {
            FeedKind::Remote
        };
        self.home_origin = None;
        self.request_feed(
            url,
            "Opening URL".to_string(),
            kind.label().to_string(),
            kind,
            false,
            push,
            false,
            self.view,
        );
        Ok(())
    }

    pub fn looks_like_url(input: &str) -> bool {
        let lower = input.to_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("ytsearch:")
        {
            return true;
        }
        !input.chars().any(char::is_whitespace) && input.contains('.')
    }

    pub fn open_visible_home_item(&mut self, index: usize) {
        let Some(item) = visible_home_items().nth(index) else {
            return;
        };
        self.open_home_entry(item);
    }

    fn open_home_entry(&mut self, item: &'static HomeItem) {
        if let Some(index) = visible_home_items().position(|other| other.key == item.key) {
            self.home_index = index;
        }
        if self.view == View::Browse {
            self.push_feed();
        }
        self.view = View::Home;
        match item.action {
            HomeAction::Remote { title, url, auth } => {
                self.home_origin = Some(item.key);
                self.request_feed(
                    url.to_string(),
                    title.to_string(),
                    "YOUTUBE · COOKIES".to_string(),
                    FeedKind::Remote,
                    auth,
                    false,
                    false,
                    View::Home,
                );
            }
            HomeAction::Saved => {
                self.home_origin = Some(item.key);
                self.show_saved(false);
            }
            HomeAction::History => {
                self.home_origin = Some(item.key);
                self.show_history(false);
            }
        }
    }

    fn open_home_item_by_key(&mut self, key: &str) {
        if let Some(item) = HOME_ITEMS.iter().find(|item| item.key == key) {
            self.open_home_entry(item);
        }
    }

    pub fn show_saved(&mut self, push: bool) {
        if push {
            self.push_feed();
        }
        let items = self.store.saved.clone();
        self.feed = Feed {
            title: "Saved videos".to_string(),
            source: "utui://saved".to_string(),
            kind: FeedKind::Saved,
            subtitle: format!("{} VIDEOS", items.len()),
            notice: if items.is_empty() {
                Some("Nothing saved yet. Press `a` on a result to keep it here.".to_string())
            } else {
                None
            },
            items,
            auth: false,
            fetched_at: now_unix(),
        };
        self.finish_local_feed();
    }

    pub fn show_history(&mut self, push: bool) {
        if push {
            self.push_feed();
        }
        let items: Vec<Video> = self
            .store
            .history
            .iter()
            .map(|entry| entry.video.clone())
            .collect();
        self.feed = Feed {
            title: "History".to_string(),
            source: "utui://history".to_string(),
            kind: FeedKind::History,
            subtitle: format!("{} VIDEOS", items.len()),
            notice: if items.is_empty() {
                Some("Nothing watched yet. Play something and it will appear here.".to_string())
            } else {
                None
            },
            items,
            auth: false,
            fetched_at: now_unix(),
        };
        self.finish_local_feed();
    }

    pub fn show_queue(&mut self, push: bool) {
        if push && self.feed.kind != FeedKind::Queue {
            self.push_feed();
        }
        let items = self.store.queue.clone();
        self.feed = Feed {
            title: "Queue".to_string(),
            source: "utui://queue".to_string(),
            kind: FeedKind::Queue,
            subtitle: format!("{} QUEUED", items.len()),
            notice: if items.is_empty() {
                Some("Nothing queued. Press `X` on a result to play it next, `Z` to add it at the end.".to_string())
            } else {
                None
            },
            items,
            auth: false,
            fetched_at: now_unix(),
        };
        self.finish_local_feed();
    }

    pub fn open_queue(&mut self) {
        if self.feed.kind == FeedKind::Queue {
            return;
        }
        self.show_queue(true);
    }

    fn sync_queue_feed(&mut self) {
        if self.feed.kind != FeedKind::Queue {
            return;
        }
        self.feed.items = self.store.queue.clone();
        self.feed.subtitle = format!("{} QUEUED", self.feed.items.len());
        if self.feed.items.is_empty() {
            self.feed.notice = Some(
                "Nothing queued. Press `X` on a result to play it next, `Z` to add it at the end."
                    .to_string(),
            );
            self.table_state.select(None);
        } else {
            self.feed.notice = None;
            let last = self.feed.items.len() - 1;
            let selected = self.table_state.selected().unwrap_or(0).min(last);
            self.table_state.select(Some(selected));
        }
    }

    pub fn queue_selected_next(&mut self) {
        if self.feed.kind == FeedKind::Queue {
            self.queue_promote_selected();
            return;
        }
        let Some(video) = self.selected_video().cloned() else {
            return;
        };
        if video.is_unavailable() {
            self.toast_info("This video is unavailable — it is private or deleted");
            return;
        }
        self.store.queue_insert_next(&video);
        let _ = self.persist();
        self.sync_queue_feed();
        self.toast_success(format!("Playing next: {}", video.title));
    }

    pub fn queue_selected_append(&mut self) {
        if self.feed.kind == FeedKind::Queue {
            self.queue_demote_selected();
            return;
        }
        let Some(video) = self.selected_video().cloned() else {
            return;
        };
        if video.is_unavailable() {
            self.toast_info("This video is unavailable — it is private or deleted");
            return;
        }
        self.store.queue_append(&video);
        let _ = self.persist();
        self.sync_queue_feed();
        self.toast_success(format!("Added to the end of the queue: {}", video.title));
    }

    fn queue_promote_selected(&mut self) {
        let Some(index) = self.table_state.selected() else {
            return;
        };
        if index == 0 || index >= self.store.queue.len() {
            return;
        }
        let video = self.store.queue.remove(index);
        self.store.queue.insert(0, video);
        let _ = self.persist();
        self.sync_queue_feed();
        self.table_state.select(Some(0));
        self.toast_info("Moved to the front of the queue");
    }

    fn queue_demote_selected(&mut self) {
        let Some(index) = self.table_state.selected() else {
            return;
        };
        let len = self.store.queue.len();
        if len < 2 || index + 1 >= len {
            return;
        }
        let video = self.store.queue.remove(index);
        self.store.queue.push(video);
        let _ = self.persist();
        self.sync_queue_feed();
        self.table_state.select(Some(len - 1));
        self.toast_info("Moved to the end of the queue");
    }

    pub fn queue_move_selected(&mut self, down: bool) {
        let Some(index) = self.table_state.selected() else {
            return;
        };
        let len = self.store.queue.len();
        if len < 2 {
            return;
        }
        let swap = if down { index + 1 < len } else { index > 0 };
        if !swap {
            return;
        }
        let other = if down { index + 1 } else { index - 1 };
        self.store.queue.swap(index, other);
        let _ = self.persist();
        self.sync_queue_feed();
        self.table_state.select(Some(other));
    }

    pub fn queue_remove_selected(&mut self) {
        let Some(index) = self.table_state.selected() else {
            return;
        };
        if index >= self.store.queue.len() {
            return;
        }
        let removed = self.store.queue.remove(index);
        let _ = self.persist();
        self.sync_queue_feed();
        self.toast_info(format!("Removed from the queue: {}", removed.title));
    }

    fn play_selected_queue(&mut self, audio: bool) {
        let Some(start) = self.table_state.selected() else {
            return;
        };
        let videos: Vec<Video> = self
            .store
            .queue
            .iter()
            .skip(start)
            .filter(|video| !video.is_unavailable())
            .cloned()
            .collect();
        if videos.is_empty() {
            self.toast_info("Nothing playable in this part of the queue");
            return;
        }
        if let Some(first) = videos.first() {
            self.record_watch(first);
        }
        self.start_playback(videos, audio);
    }

    fn start_playback(&mut self, videos: Vec<Video>, audio: bool) {
        if let Some(first) = videos.first() {
            self.now_playing = Some(NowPlaying {
                title: first.title.clone(),
                index: 0,
                total: videos.len(),
                paused: false,
                position: Some(0.0),
                duration: first.duration.map(|duration| duration as f64),
                volume: None,
            });
        }
        self.pending_effect = Some(Effect::Play { videos, audio });
    }

    fn finish_local_feed(&mut self) {
        self.fetch_id = self.fetch_id.wrapping_add(1);
        self.pending_fetch = None;
        self.loading = false;
        self.feed_page = 1;
        self.feed_last_page = false;
        self.stale_notice = None;
        self.overlay = None;
        self.reset_selection();
        match self.feed.kind {
            FeedKind::Saved => self.remember_home_feed("S"),
            FeedKind::History => self.remember_home_feed("H"),
            FeedKind::Queue => {}
            _ => self.remember_last_feed(),
        }
    }

    fn remember_home_feed(&mut self, key: &'static str) {
        self.store.last_feed = Some(RememberedFeed {
            home_key: Some(key.to_string()),
            source: None,
            title: Some(self.feed.title.clone()),
            auth: false,
        });
        self.home_origin = None;
        let _ = self.persist();
    }

    #[allow(clippy::too_many_arguments)]
    fn request_feed(
        &mut self,
        url: String,
        title: String,
        subtitle: String,
        kind: FeedKind,
        requires_auth: bool,
        push: bool,
        bypass_cache: bool,
        view: View,
    ) {
        if requires_auth && self.config.cookies_browser.is_none() {
            self.feed_page = 1;
            self.feed_last_page = false;
            self.feed = Feed {
                title,
                source: url,
                kind,
                subtitle,
                items: Vec::new(),
                notice: Some(
                    "This feed needs YouTube cookies. Set `cookies_browser = \"firefox\"` \
                     (or another browser) in config.toml, then press `R`."
                        .to_string(),
                ),
                auth: true,
                fetched_at: 0,
            };
            self.view = view;
            self.overlay = None;
            self.loading = false;
            self.stale_notice = None;
            self.fetch_id = self.fetch_id.wrapping_add(1);
            self.pending_fetch = None;
            self.reset_selection();
            self.toast_info("Cookie-backed feed: configure cookies_browser first");
            return;
        }

        if push {
            self.push_feed();
        }

        self.fetch_id = self.fetch_id.wrapping_add(1);
        let id = self.fetch_id;
        self.loading = true;
        self.feed_page = 1;
        self.feed_last_page = false;
        self.loading_label = match kind {
            FeedKind::Search => "Searching YouTube".to_string(),
            FeedKind::Channel => "Loading channel".to_string(),
            FeedKind::Playlist => "Loading playlist".to_string(),
            _ => "Fetching with yt-dlp".to_string(),
        };
        self.feed = Feed {
            title,
            source: url.clone(),
            kind,
            subtitle,
            items: Vec::new(),
            notice: None,
            auth: requires_auth,
            fetched_at: 0,
        };
        self.view = view;
        self.overlay = None;
        self.stale_notice = None;
        self.reset_selection();

        let mut spec = FetchSpec::new(id, url, self.feed.title.clone());
        spec.limit = self.config.results;
        spec.cookies_browser = self.config.cookies_browser.clone();
        spec.requires_auth = requires_auth;
        spec.cache_dir = Some(self.paths.feed_cache_dir());
        spec.cache_ttl_secs = self.config.cache_ttl_secs;
        spec.bypass_cache = bypass_cache;
        self.pending_fetch = Some(spec);
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == crossterm::event::KeyEventKind::Release {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
            self.quit = true;
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('d')) {
            if matches!(self.overlay, Some(Overlay::Downloads { .. })) {
                self.overlay = None;
            } else {
                self.overlay = Some(Overlay::Downloads { index: 0 });
            }
            return;
        }

        if self.overlay.is_some() {
            self.handle_overlay_key(key);
            self.show_pending_update();
            return;
        }

        match key.code {
            KeyCode::Char('?') => {
                self.overlay = Some(Overlay::Help);
                return;
            }
            KeyCode::Char('/') => {
                self.open_search_overlay();
                return;
            }
            KeyCode::Char(':') => {
                self.overlay = Some(Overlay::Palette(TextInput::default()));
                return;
            }
            KeyCode::Char('q') => {
                self.quit = true;
                return;
            }
            _ => {}
        }

        self.handle_list_key(key);
    }

    fn handle_list_key(&mut self, key: KeyEvent) {
        if self.now_playing.is_some() {
            match key.code {
                KeyCode::Char(' ') => return self.player_toggle_pause(),
                KeyCode::Char(',') => return self.player_seek(-5),
                KeyCode::Char('.') => return self.player_seek(5),
                KeyCode::Char('[') => return self.player_step_track(false),
                KeyCode::Char(']') => return self.player_step_track(true),
                KeyCode::Char('x') => return self.player_stop(),
                KeyCode::Char('-') => return self.player_volume(-5),
                KeyCode::Char('+') | KeyCode::Char('=') => return self.player_volume(5),
                _ => {}
            }
        }
        if key.code == KeyCode::Char('U') && self.can_undo(Instant::now()) {
            self.undo_removal();
            return;
        }
        if self.view == View::Home {
            if let KeyCode::Char(letter) = key.code {
                match letter {
                    'f' | 'w' | 'l' | 's' | 'h' | 'u' => {
                        let key = letter.to_string();
                        return self.open_home_item_by_key(&key);
                    }
                    _ => {}
                }
            }
        }
        match key.code {
            KeyCode::Char('n' | 'N') => {
                self.page_feed(true);
                return;
            }
            KeyCode::Char('p' | 'P') => {
                self.page_feed(false);
                return;
            }
            _ => {}
        }
        if self.feed.kind == FeedKind::Queue {
            match key.code {
                KeyCode::Char('J') => return self.queue_move_selected(true),
                KeyCode::Char('K') => return self.queue_move_selected(false),
                KeyCode::Char('d') => return self.queue_remove_selected(),
                KeyCode::Enter | KeyCode::Char(' ') => return self.play_selected_queue(false),
                KeyCode::Char('A') => return self.play_selected_queue(true),
                _ => {}
            }
        }
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.move_selection_grid(0, -1),
            KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => self.move_selection_grid(0, 1),
            KeyCode::Left | KeyCode::Char('h') => self.move_selection_grid(-1, 0),
            KeyCode::Right => self.move_selection_grid(1, 0),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::Home | KeyCode::Char('g') => self.select_first(),
            KeyCode::End | KeyCode::Char('G') => self.select_last(),

            KeyCode::Enter => {
                let is_last = self
                    .table_state
                    .selected()
                    .is_some_and(|i| i == self.feed.items.len().saturating_sub(1));
                if is_last && !self.feed_last_page {
                    self.page_feed(true);
                } else if !self.feed.items.is_empty() {
                    self.play_selected(false);
                } else if self.view == View::Home {
                    self.open_visible_home_item(self.home_index);
                }
            }
            KeyCode::Char(' ') => self.play_selected(false),

            KeyCode::Char(letter @ ('f' | 'F' | 'H' | 'u' | 'U')) => {
                let key = letter.to_ascii_lowercase().to_string();
                self.open_home_item_by_key(&key)
            }

            KeyCode::Char('w' | 'W') => self.toggle_watch_later_selected(),
            KeyCode::Char('l' | 'L') => self.toggle_like_selected(),
            KeyCode::Char('a' | 's' | 'S') => self.toggle_selected_saved(),
            KeyCode::Char('r') => self.remove_selected_saved(),

            KeyCode::Char('A') => self.play_selected(true),
            KeyCode::Char('d') => self.open_quality(),
            KeyCode::Char('D') => self.download_selected(true, None),
            KeyCode::Char('R') => self.refresh(),
            KeyCode::Char('v') => self.toggle_list_view(),
            KeyCode::Char('T') => self.open_theme_picker(),

            KeyCode::Char('z') => self.open_queue(),
            KeyCode::Char('X') => self.queue_selected_next(),
            KeyCode::Char('Z') => self.queue_selected_append(),

            KeyCode::Char('c') => self.open_selected_channel(),
            KeyCode::Char('y') => self.copy_selected_url(),
            KeyCode::Char('o') => self.open_selected_browser(),

            KeyCode::Char('b') if self.can_go_back() => self.back(),
            KeyCode::Esc => {
                if self.loading {
                    self.cancel_pending_fetch();
                } else if self.can_go_back() || self.view == View::Browse {
                    self.back();
                }
            }
            _ => {}
        }
    }

    fn handle_overlay_key(&mut self, key: KeyEvent) {
        let Some(overlay) = self.overlay.take() else {
            return;
        };
        match overlay {
            Overlay::Search(mut input) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let query = input.value.trim().to_string();
                    if query.is_empty() {
                        self.overlay = Some(Overlay::Search(input));
                        return;
                    }
                    let outcome = if Self::looks_like_url(&query) {
                        self.start_url(&query)
                    } else {
                        self.start_search(&query)
                    };
                    if let Err(error) = outcome {
                        self.toast_error(error.to_string());
                        self.overlay = Some(Overlay::Search(input));
                    }
                }
                _ => {
                    input.handle_key(&key);
                    self.overlay = Some(Overlay::Search(input));
                }
            },
            Overlay::Quality { mut index } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Up | KeyCode::Char('k') => {
                    index = index.saturating_sub(1);
                    self.overlay = Some(Overlay::Quality { index });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    index = (index + 1).min(QUALITIES.len().saturating_sub(1));
                    self.overlay = Some(Overlay::Quality { index });
                }
                KeyCode::Enter => {
                    let height = QUALITIES
                        .get(index)
                        .map(|&(_, height)| height)
                        .filter(|&height| height > 0);
                    self.download_selected(false, height);
                }
                _ => {
                    self.overlay = Some(Overlay::Quality { index });
                }
            },
            Overlay::Help => match key.code {
                KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') | KeyCode::Enter => {}
                _ => self.overlay = Some(Overlay::Help),
            },
            Overlay::Update(update) => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Char('U') | KeyCode::Enter => {
                    self.pending_effect = Some(Effect::OpenUrl(update.url));
                }
                _ => self.overlay = Some(Overlay::Update(update)),
            },
            Overlay::Palette(mut input) => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let command = input.value.trim().to_string();
                    if command.is_empty() {
                        self.overlay = Some(Overlay::Palette(input));
                        return;
                    }
                    if let Err(error) = self.run_palette(&command) {
                        self.toast_error(error.to_string());
                        self.overlay = Some(Overlay::Palette(input));
                    }
                }
                _ => {
                    input.handle_key(&key);
                    self.overlay = Some(Overlay::Palette(input));
                }
            },
            Overlay::Downloads { mut index } => match key.code {
                KeyCode::Esc | KeyCode::Char('q') => {}
                KeyCode::Up | KeyCode::Char('k') => {
                    index = index.saturating_sub(1);
                    self.overlay = Some(Overlay::Downloads { index });
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    index = (index + 1).min(self.downloads.len().saturating_sub(1));
                    self.overlay = Some(Overlay::Downloads { index });
                }
                KeyCode::Char('c') | KeyCode::Delete => {
                    if let Some(download) = self.downloads.get(index).cloned() {
                        self.cancel_download(download.job_id);
                    }
                    let index = index.min(self.downloads.len().saturating_sub(1));
                    self.overlay = Some(Overlay::Downloads { index });
                }
                KeyCode::Char('C') => {
                    self.downloads.retain(|download| {
                        matches!(
                            download.status,
                            DownloadStatus::Queued | DownloadStatus::Running
                        )
                    });
                    self.overlay = Some(Overlay::Downloads { index: 0 });
                }
                _ => self.overlay = Some(Overlay::Downloads { index }),
            },
            Overlay::Theme {
                mut index,
                original_choice,
            } => {
                let names = theme::picker_names(&self.paths.config_dir);
                match key.code {
                    KeyCode::Esc => {
                        self.apply_theme_choice(&original_choice);
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        index = index.saturating_sub(1);
                        if let Some(name) = names.get(index) {
                            self.apply_theme_choice(name);
                        }
                        self.overlay = Some(Overlay::Theme {
                            index,
                            original_choice,
                        });
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        index = (index + 1).min(names.len().saturating_sub(1));
                        if let Some(name) = names.get(index) {
                            self.apply_theme_choice(name);
                        }
                        self.overlay = Some(Overlay::Theme {
                            index,
                            original_choice,
                        });
                    }
                    KeyCode::Enter => {
                        if let Some(name) = names.get(index).cloned() {
                            self.apply_theme_choice(&name);
                            self.store.theme = if name == "auto" {
                                None
                            } else {
                                Some(name.clone())
                            };
                            let _ = self.persist();
                            self.toast_success(format!("Theme · {name}"));
                        }
                    }
                    _ => {
                        self.overlay = Some(Overlay::Theme {
                            index,
                            original_choice,
                        });
                    }
                }
            }
        }
    }

    fn play_selected(&mut self, audio: bool) {
        let Some(video) = self.selected_video().cloned() else {
            return;
        };
        if video.is_unavailable() {
            self.toast_info("This video is unavailable — it is private or deleted");
            return;
        }
        self.record_watch(&video);
        self.start_playback(vec![video], audio);
    }

    fn open_quality(&mut self) {
        let Some(video) = self.selected_video() else {
            self.toast_info("Nothing selected");
            return;
        };
        if video.is_unavailable() {
            self.toast_info("This video is unavailable — it is private or deleted");
            return;
        }
        self.overlay = Some(Overlay::Quality { index: 0 });
    }

    fn download_selected(&mut self, audio: bool, height: Option<u32>) {
        let Some(video) = self.selected_video().cloned() else {
            return;
        };
        if video.is_unavailable() {
            self.toast_info("This video is unavailable — it is private or deleted");
            return;
        }
        self.record_watch(&video);
        let job_id = self.begin_download(&video);
        self.pending_effect = Some(Effect::Download {
            job_id,
            video,
            audio,
            height,
        });
        let message = if audio {
            "Queued audio download…".to_string()
        } else {
            match height {
                Some(height) => format!("Queued {height}p download…"),
                None => "Queued video download…".to_string(),
            }
        };
        self.toast_info(message);
    }

    fn toggle_selected_saved(&mut self) {
        let Some(video) = self.selected_video().cloned() else {
            return;
        };
        let saved = self.store.toggle_saved(&video);
        let _ = self.persist();
        self.prune_saved_feed(&video.id);
        if saved {
            self.toast_success("Saved to your collection");
        } else {
            self.toast_info("Removed from saved videos");
        }
    }

    fn remove_selected_saved(&mut self) {
        let Some(video) = self.selected_video().cloned() else {
            return;
        };
        if !self.store.is_saved(&video.id) {
            self.toast_info("Not in saved videos");
            return;
        }
        self.store.toggle_saved(&video);
        let _ = self.persist();
        self.prune_saved_feed(&video.id);
        self.toast_info("Removed from saved videos");
    }

    fn prune_saved_feed(&mut self, video_id: &str) {
        if self.feed.kind != FeedKind::Saved || self.store.is_saved(video_id) {
            return;
        }
        if let Some(position) = self.feed.items.iter().position(|item| item.id == video_id) {
            self.feed.items.remove(position);
            self.feed.subtitle = format!("{} VIDEOS", self.feed.items.len());
            if self.feed.items.is_empty() {
                self.feed.notice =
                    Some("Nothing saved yet. Press `a` on a result to keep it here.".to_string());
            }
            self.fix_selection_after_removal();
        }
    }

    fn toggle_like_selected(&mut self) {
        let Some(video) = self.selected_video().cloned() else {
            return;
        };
        let on = !self.feed_is_liked_page() && !self.store.is_liked(&video.id);
        self.store.set_like(&video, on);
        let _ = self.persist();
        if on {
            self.clear_pending_removal(&video.id, true);
        } else {
            self.remove_card_from_feed(&video, true);
        }
        self.dispatch_sync(
            &video,
            SyncAction::Like {
                video_id: video.id.clone(),
                on,
            },
            on,
            "Liked",
            "Removed like",
        );
    }

    fn toggle_watch_later_selected(&mut self) {
        let Some(video) = self.selected_video().cloned() else {
            return;
        };
        let on = !self.feed_is_watch_later_page() && !self.store.is_watch_later(&video.id);
        self.store.set_watch_later(&video, on);
        let _ = self.persist();
        if on {
            self.clear_pending_removal(&video.id, false);
        } else {
            self.remove_card_from_feed(&video, false);
        }
        self.dispatch_sync(
            &video,
            SyncAction::WatchLater {
                video_id: video.id.clone(),
                add: on,
            },
            on,
            "Added to Watch Later",
            "Removed from Watch Later",
        );
    }

    /// Drop a card from the Watch Later or Liked page as soon as it is
    /// removed, and update the cached page so revisiting it does not bring
    /// the card back.
    fn remove_card_from_feed(&mut self, video: &Video, like: bool) {
        let on_target_page = if like {
            self.feed_is_liked_page()
        } else {
            self.feed_is_watch_later_page()
        };
        if !on_target_page {
            return;
        }
        let Some(index) = self.feed.items.iter().position(|item| item.id == video.id) else {
            return;
        };
        self.feed.items.remove(index);
        self.refresh_removed_feed_meta(like);
        self.fix_selection_after_removal();

        let source = self.feed.source.clone();
        let limit = self.config.results;
        let page = self.feed_page;
        let cookies_browser = self.config.cookies_browser.clone();
        crate::yt::remove_cached_item(
            &self.paths.feed_cache_dir(),
            &source,
            limit,
            page,
            cookies_browser.as_deref(),
            &video.id,
        );
        self.undo = Some(UndoRemoval {
            video: video.clone(),
            like,
            index,
            source: source.clone(),
            limit,
            page,
            cookies_browser: cookies_browser.clone(),
            expires: Instant::now() + TOAST_LIFETIME,
        });
        if self.sync_enabled() {
            self.pending_removals.push(PendingCardRemoval {
                video_id: video.id.clone(),
                like,
                index,
                source,
                limit,
                page,
                cookies_browser,
            });
        }
    }

    fn refresh_removed_feed_meta(&mut self, like: bool) {
        self.feed.subtitle = format!(
            "{}  ·  {} RESULTS{}",
            self.feed.kind.label(),
            self.feed.items.len(),
            if self.feed_page > 1 {
                format!("  ·  PAGE {}", self.feed_page)
            } else {
                String::new()
            }
        );
        self.feed.notice = if self.feed.items.is_empty() {
            Some(if self.feed_page > 1 {
                format!(
                    "Page {} is empty — press `P` for the previous page.",
                    self.feed_page
                )
            } else if like {
                "No liked videos.".to_string()
            } else {
                "No videos in Watch Later.".to_string()
            })
        } else {
            None
        };
    }

    fn clear_pending_removal(&mut self, video_id: &str, like: bool) {
        self.pending_removals
            .retain(|pending| !(pending.video_id == video_id && pending.like == like));
    }

    /// Put a card back if YouTube rejected its removal. Returns true when a
    /// pending removal was consumed and the card is handled here.
    fn restore_removed_card(&mut self, video: &Video, like: bool) -> bool {
        let Some(position) = self
            .pending_removals
            .iter()
            .position(|pending| pending.video_id == video.id && pending.like == like)
        else {
            return false;
        };
        let pending = self.pending_removals.remove(position);
        if self
            .undo
            .as_ref()
            .is_some_and(|undo| undo.video.id == video.id && undo.like == like)
        {
            self.undo = None;
        }
        crate::yt::invalidate_cached_feed(
            &self.paths.feed_cache_dir(),
            &pending.source,
            pending.limit,
            pending.page,
            pending.cookies_browser.as_deref(),
        );
        let on_target_page = if like {
            self.feed_is_liked_page()
        } else {
            self.feed_is_watch_later_page()
        };
        if !on_target_page || self.feed.items.iter().any(|item| item.id == video.id) {
            return true;
        }
        let index = pending.index.min(self.feed.items.len());
        self.feed.items.insert(index, video.clone());
        self.refresh_removed_feed_meta(like);
        self.fix_selection_after_removal();
        true
    }

    fn queue_locally(&mut self, on: bool, added: &str, removed: &str) {
        let reason = if self.config.account_sync {
            "set cookies_browser for account sync"
        } else {
            "account_sync is off in config.toml"
        };
        let mut text = if on {
            format!("{added} (local · {reason})")
        } else {
            format!("{removed} (local · {reason})")
        };
        if !on && self.can_undo(Instant::now()) {
            text.push_str(" · U undo");
        }
        self.toast_info(text);
    }

    fn dispatch_sync(
        &mut self,
        video: &Video,
        action: SyncAction,
        on: bool,
        added: &str,
        removed: &str,
    ) {
        if !self.sync_enabled() {
            self.queue_locally(on, added, removed);
            return;
        }
        if !on && self.can_undo(Instant::now()) {
            self.toast_info("Removed · U undo · syncing with YouTube…");
        } else {
            self.toast_info("Syncing with your YouTube account…");
        }
        self.pending_effect = Some(Effect::Sync {
            video: video.clone(),
            action,
        });
    }

    fn sync_enabled(&self) -> bool {
        self.config.account_sync && self.config.cookies_browser.is_some()
    }

    pub fn feed_is_watch_later_page(&self) -> bool {
        self.feed.source.contains("list=WL")
    }

    pub fn feed_is_liked_page(&self) -> bool {
        self.feed.source.contains("list=LL")
    }

    pub fn feed_hides_view_counts(&self) -> bool {
        self.feed_is_watch_later_page() || self.feed_is_liked_page()
    }

    fn open_selected_channel(&mut self) {
        let Some(video) = self.selected_video().cloned() else {
            return;
        };
        let Some(channel_url) = video.channel_url else {
            self.toast_error("No channel URL attached to this video");
            return;
        };
        let mut url = channel_url.trim_end_matches('/').to_string();
        if !url.ends_with("/videos") {
            url.push_str("/videos");
        }
        self.home_origin = None;
        self.request_feed(
            url,
            format!("Channel · {}", video.channel),
            "CHANNEL VIDEOS".to_string(),
            FeedKind::Channel,
            false,
            true,
            false,
            self.view,
        );
    }

    fn copy_selected_url(&mut self) {
        let Some(video) = self.selected_video() else {
            return;
        };
        self.pending_effect = Some(Effect::Copy(video.url.clone()));
    }

    fn open_selected_browser(&mut self) {
        let Some(video) = self.selected_video() else {
            return;
        };
        self.pending_effect = Some(Effect::OpenUrl(video.url.clone()));
    }

    fn move_selection(&mut self, delta: isize) {
        if self.feed.items.is_empty() {
            self.table_state.select(None);
            return;
        }
        let len = self.feed.items.len();
        let current = self.table_state.selected().unwrap_or(0);
        let steps = delta.unsigned_abs() % len;
        let next = if delta < 0 {
            (current + len - steps) % len
        } else {
            (current + steps) % len
        };
        self.table_state.select(Some(next));
    }

    fn move_selection_grid(&mut self, dx: isize, dy: isize) {
        let len = self.feed.items.len();
        if len == 0 {
            self.table_state.select(None);
            return;
        }
        let columns = self.grid_columns.max(1);
        if columns == 1 || dy == 0 {
            self.move_selection(dx + dy);
            return;
        }
        let current = self.table_state.selected().unwrap_or(0).min(len - 1);
        let row = current / columns;
        let column = current % columns;
        let target_row = (row as isize + dy).max(0) as usize;
        let next = (target_row * columns + column).min(len - 1);
        self.table_state.select(Some(next));
    }

    fn select_first(&mut self) {
        if !self.feed.items.is_empty() {
            self.table_state.select(Some(0));
        }
    }

    fn select_last(&mut self) {
        if !self.feed.items.is_empty() {
            self.table_state.select(Some(self.feed.items.len() - 1));
        }
    }

    fn reset_selection(&mut self) {
        if self.feed.items.is_empty() {
            self.table_state.select(None);
        } else {
            self.table_state.select(Some(0));
        }
    }

    fn fix_selection_after_removal(&mut self) {
        if self.feed.items.is_empty() {
            self.table_state.select(None);
            return;
        }
        let last = self.feed.items.len() - 1;
        let selected = self.table_state.selected().unwrap_or(0).min(last);
        self.table_state.select(Some(selected));
    }

    fn refetch_page(&mut self, page: usize, bypass_cache: bool) {
        let url = self.feed.source.clone();
        let title = self.feed.title.clone();
        let subtitle = self.feed.subtitle.clone();
        let kind = self.feed.kind;
        let auth = self.feed.auth;
        let keep_items =
            page == self.feed_page && self.feed.source == url && !self.feed.items.is_empty();

        self.fetch_id = self.fetch_id.wrapping_add(1);
        let id = self.fetch_id;
        self.loading = true;
        self.loading_label = if page > 1 {
            format!("Loading page {page}")
        } else {
            match kind {
                FeedKind::Search => "Searching YouTube".to_string(),
                FeedKind::Channel => "Loading channel".to_string(),
                FeedKind::Playlist => "Loading playlist".to_string(),
                _ => "Fetching with yt-dlp".to_string(),
            }
        };
        self.feed_page = page;
        self.feed_last_page = false;
        if !keep_items {
            self.stale_notice = None;
            self.feed = Feed {
                title,
                source: url.clone(),
                kind,
                subtitle,
                items: Vec::new(),
                notice: None,
                auth,
                fetched_at: 0,
            };
            self.reset_selection();
        }
        self.overlay = None;

        let mut spec = FetchSpec::new(id, url, self.feed.title.clone());
        spec.limit = self.config.results;
        spec.page = page;
        spec.cookies_browser = self.config.cookies_browser.clone();
        spec.requires_auth = auth;
        spec.cache_dir = Some(self.paths.feed_cache_dir());
        spec.cache_ttl_secs = self.config.cache_ttl_secs;
        spec.bypass_cache = bypass_cache;
        self.pending_fetch = Some(spec);
    }

    pub fn page_feed(&mut self, forward: bool) {
        if self.loading || self.feed.source.is_empty() {
            return;
        }
        if matches!(
            self.feed.kind,
            FeedKind::Saved | FeedKind::History | FeedKind::Queue
        ) {
            self.toast_info("This list holds all its items — no pages");
            return;
        }
        if self.feed.auth && self.config.cookies_browser.is_none() {
            return;
        }
        if forward && self.feed_last_page {
            self.toast_info("Last page");
            return;
        }
        let page = if forward {
            self.feed_page + 1
        } else if self.feed_page > 1 {
            self.feed_page - 1
        } else {
            return;
        };
        self.refetch_page(page, false);
    }

    fn refresh(&mut self) {
        match self.feed.kind {
            FeedKind::Saved => {
                self.show_saved(false);
                self.toast_info("Library refreshed");
            }
            FeedKind::History => {
                self.show_history(false);
                self.toast_info("History refreshed");
            }
            FeedKind::Queue => {
                self.show_queue(false);
                self.toast_info("Queue refreshed");
            }
            _ => {
                if self.feed.source.is_empty() {
                    return;
                }
                self.refetch_page(self.feed_page, true);
            }
        }
    }

    fn push_feed(&mut self) {
        if self.feed.items.is_empty() {
            return;
        }
        if self.stack.len() >= MAX_FEED_STACK {
            self.stack.remove(0);
        }
        self.stack.push(self.feed.clone());
    }

    fn back(&mut self) {
        self.cancel_pending_fetch();
        self.stale_notice = None;
        if let Some(feed) = self.stack.pop() {
            self.feed = feed;
            self.overlay = None;
            self.reset_selection();
        } else {
            self.view = View::Home;
            self.feed = Feed::empty();
            self.overlay = None;
            self.table_state.select(None);
        }
    }

    fn cancel_pending_fetch(&mut self) {
        self.fetch_id = self.fetch_id.wrapping_add(1);
        self.pending_fetch = None;
        self.loading = false;
    }

    pub fn handle_msg(&mut self, message: Msg) {
        match message {
            Msg::Feed { id, result } => {
                if id != self.fetch_id {
                    return;
                }
                self.loading = false;
                let previous_selection = self.table_state.selected();
                let had_items = !self.feed.items.is_empty();
                match result {
                    Ok(data) => {
                        self.feed.title = if matches!(self.feed.kind, FeedKind::Search) {
                            self.feed.title.clone()
                        } else {
                            data.title.clone()
                        };
                        self.feed.subtitle = format!(
                            "{}  ·  {} RESULTS{}",
                            self.feed.kind.label(),
                            data.items.len(),
                            if self.feed_page > 1 {
                                format!("  ·  PAGE {}", self.feed_page)
                            } else {
                                String::new()
                            }
                        );
                        self.feed_last_page =
                            self.feed_page > 1 && data.items.len() < self.config.results;
                        self.feed.notice = if data.items.is_empty() {
                            if self.feed_page > 1 {
                                Some(format!(
                                    "Page {} is empty — press `P` for the previous page.",
                                    self.feed_page
                                ))
                            } else {
                                Some(
                                    "No items returned. Try a different query or refresh with `r`."
                                        .to_string(),
                                )
                            }
                        } else {
                            None
                        };
                        self.feed.items = data.items;
                        self.feed.fetched_at = data.fetched_at;
                        self.stale_notice = None;
                        if self.feed_is_liked_page() {
                            self.store.hydrate_liked(&self.feed.items);
                            let _ = self.persist();
                        } else if self.feed_is_watch_later_page() {
                            self.store.hydrate_watch_later(&self.feed.items);
                            let _ = self.persist();
                        }
                        if had_items && !self.feed.items.is_empty() {
                            let last = self.feed.items.len() - 1;
                            self.table_state
                                .select(Some(previous_selection.unwrap_or(0).min(last)));
                        } else {
                            self.reset_selection();
                        }
                        self.remember_last_feed();
                    }
                    Err(error) => {
                        if self.feed.items.is_empty() {
                            self.feed.notice = Some(error.clone());
                        } else {
                            self.stale_notice = Some(format!("Stale — refresh failed: {error}"));
                        }
                        self.toast_error(error);
                    }
                }
            }
            Msg::DownloadStarted { id } => self.mark_download_started(id),
            Msg::DownloadProgress { id, percent } => self.update_download_percent(id, percent),
            Msg::DownloadDone { id, ok, message } => self.finish_download(id, ok, message),
            Msg::PlaybackDone { ok, message, .. } => {
                self.now_playing = None;
                if ok {
                    self.toast_info(message);
                } else {
                    self.toast_error(message);
                }
            }
            Msg::PlayerUpdate(update) => {
                if let Some(player) = self.now_playing.as_mut() {
                    if let Some(title) = update.title {
                        player.title = title;
                    }
                    if let Some(index) = update.index {
                        player.index = index;
                    }
                    if let Some(total) = update.total {
                        player.total = total.max(1);
                    }
                    if let Some(position) = update.position {
                        player.position = Some(position.max(0.0));
                    }
                    if let Some(duration) = update.duration {
                        player.duration = Some(duration.max(0.0));
                    }
                    if let Some(paused) = update.paused {
                        player.paused = paused;
                    }
                    if let Some(volume) = update.volume {
                        player.volume = Some(volume.round() as i64);
                    }
                }
            }
            Msg::Cover { id, result } => match result {
                Ok(card) => {
                    let dropped = match card {
                        crate::thumb::CardImage::Blocks(image) => {
                            self.covers.insert_ready(id, image)
                        }
                        crate::thumb::CardImage::Kitty(png) => {
                            let cover_id = self.kitty_covers.alloc_id();
                            self.covers
                                .insert_cover(id, Cover::Kitty(KittyCover { png, id: cover_id }))
                        }
                    };
                    for cover in dropped {
                        self.kitty_covers.forget(cover.id);
                    }
                }
                Err(_) => self.covers.mark_failed(id),
            },
            Msg::SyncDone {
                video,
                action,
                ok,
                message,
            } => match action {
                SyncAction::Like { on, .. } => self.finish_sync(&video, true, on, ok, &message),
                SyncAction::WatchLater { add, .. } => {
                    self.finish_sync(&video, false, add, ok, &message)
                }
            },
            Msg::AccountName(name) => self.account_name = name,
            Msg::Views(updates) => {
                for (id, views) in updates {
                    if let Some(video) = self
                        .feed
                        .items
                        .iter_mut()
                        .find(|video| video.id == id && video.view_count.is_none())
                    {
                        video.view_count = Some(views);
                    }
                }
            }
            Msg::UpdateCheck(update) => {
                self.note_update_check(now_unix());
                self.offer_update(update);
            }
        }
    }

    pub fn poll_theme(&mut self) -> bool {
        const POLL_INTERVAL: Duration = Duration::from_secs(1);
        const SCAN_INTERVAL: Duration = Duration::from_secs(10);
        if no_color_forced(&self.config) {
            return false;
        }
        if self.theme_poll_at.elapsed() < POLL_INTERVAL {
            return false;
        }
        self.theme_poll_at = Instant::now();

        if self.theme_choice != "auto" {
            let source = theme::theme_source_for(&self.theme_choice, &self.paths.config_dir);
            match source {
                Some(path) => {
                    let Ok(meta) = std::fs::metadata(&path) else {
                        return false;
                    };
                    let mtime = meta.modified().ok();
                    if self.theme_src.as_ref() == Some(&path) && self.theme_mtime == mtime {
                        return false;
                    }
                    let theme =
                        resolve_theme(&self.theme_choice, &self.config, &self.paths.config_dir);
                    let changed = self.theme != theme;
                    self.theme = theme;
                    self.theme_src = Some(path);
                    self.theme_mtime = mtime;
                    return changed;
                }
                None => {
                    if self.theme_src.is_none() && Theme::preset(&self.theme_choice).is_some() {
                        return false;
                    }
                    let theme =
                        resolve_theme(&self.theme_choice, &self.config, &self.paths.config_dir);
                    let changed = self.theme != theme || self.theme_src.is_some();
                    self.theme = theme;
                    self.theme_src = None;
                    self.theme_mtime = None;
                    return changed;
                }
            }
        }

        if let Some(src) = &self.theme_src {
            if let Ok(meta) = std::fs::metadata(src) {
                let mtime = meta.modified().ok();
                if self.theme_mtime == mtime && self.theme_scan_at.elapsed() < SCAN_INTERVAL {
                    return false;
                }
            }
        } else if self.theme_scan_at.elapsed() < SCAN_INTERVAL {
            return false;
        }
        self.theme_scan_at = Instant::now();

        let Some(latest) = Theme::latest_file() else {
            if self.theme_src.is_some() {
                self.theme_src = None;
                self.theme_mtime = None;
                let changed = self.theme != Theme::default();
                self.theme = Theme::default();
                return changed;
            }
            return false;
        };

        if self.theme_src.as_ref() == Some(&latest) {
            let Ok(meta) = std::fs::metadata(&latest) else {
                return false;
            };
            let mtime = meta.modified().ok();
            if self.theme_mtime == mtime {
                return false;
            }
            if let Some(theme) = Theme::reload_from(&latest) {
                let changed = self.theme != theme;
                self.theme = theme;
                self.theme_mtime = mtime;
                return changed;
            }
            return false;
        }

        let Some(path) = Theme::source_file() else {
            if self.theme_src.as_ref().is_some_and(|src| !src.exists()) {
                self.theme_src = None;
                self.theme_mtime = None;
                let changed = self.theme != Theme::default();
                self.theme = Theme::default();
                return changed;
            }
            return false;
        };

        let Ok(meta) = std::fs::metadata(&path) else {
            return false;
        };
        let mtime = meta.modified().ok();
        if self.theme_src.as_ref() == Some(&path) && self.theme_mtime == mtime {
            return false;
        }
        let mut changed = false;
        if let Some(theme) = Theme::reload_from(&path) {
            changed = self.theme != theme;
            self.theme = theme;
            self.theme_src = Some(path);
            self.theme_mtime = mtime;
        }
        changed
    }

    fn finish_sync(&mut self, video: &Video, like: bool, on: bool, ok: bool, message: &str) {
        let desired = if like {
            self.store.is_liked(&video.id)
        } else {
            self.store.is_watch_later(&video.id)
        };
        if desired != on {
            return;
        }
        match ok {
            true => {
                if like {
                    self.store.set_like(video, on);
                } else {
                    self.store.set_watch_later(video, on);
                }
                self.clear_pending_removal(&video.id, like);
                let _ = self.persist();
                let done = match (like, on) {
                    (true, true) => "Liked on YouTube",
                    (true, false) => "Like removed on YouTube",
                    (false, true) => "Added to Watch Later on YouTube",
                    (false, false) => "Removed from Watch Later on YouTube",
                };
                self.toast_success(done);
                self.refresh_after_sync(&video.id);
            }
            false => {
                if like {
                    self.store.set_like(video, !on);
                } else {
                    self.store.set_watch_later(video, !on);
                }
                if on {
                    self.clear_pending_removal(&video.id, like);
                }
                let _ = self.persist();
                let restored = !on && self.restore_removed_card(video, like);
                if !restored && (self.feed_is_liked_page() || self.feed_is_watch_later_page()) {
                    self.refresh_after_sync(&video.id);
                }
                self.toast_error(message.to_string());
            }
        }
    }

    fn refresh_after_sync(&mut self, video_id: &str) {
        let page_changed = (self.feed_is_watch_later_page() || self.feed_is_liked_page())
            && self.feed.items.iter().any(|item| item.id == video_id);
        if page_changed {
            self.refresh();
        }
    }

    pub fn begin_download(&mut self, video: &Video) -> u64 {
        self.download_id = self.download_id.wrapping_add(1);
        let job_id = self.download_id;
        while self.downloads.len() >= MAX_DOWNLOAD_HISTORY {
            let removable = self
                .downloads
                .iter()
                .position(|download| {
                    !matches!(
                        download.status,
                        DownloadStatus::Queued | DownloadStatus::Running
                    )
                })
                .unwrap_or(0);
            self.downloads.remove(removable);
        }
        self.downloads.push(DownloadView {
            job_id,
            title: video.title.clone(),
            percent: 0,
            status: DownloadStatus::Queued,
            message: None,
        });
        job_id
    }

    fn mark_download_started(&mut self, job_id: u64) {
        if let Some(download) = self
            .downloads
            .iter_mut()
            .find(|download| download.job_id == job_id)
        {
            if download.status == DownloadStatus::Queued {
                download.status = DownloadStatus::Running;
            }
        }
    }

    pub fn cancel_download(&mut self, job_id: u64) {
        let Some(download) = self
            .downloads
            .iter_mut()
            .find(|download| download.job_id == job_id)
        else {
            return;
        };
        if !matches!(
            download.status,
            DownloadStatus::Queued | DownloadStatus::Running
        ) {
            return;
        }
        download.status = DownloadStatus::Cancelled;
        download.message = Some("Cancelled".to_string());
        self.pending_effect = Some(Effect::CancelDownload { job_id });
        self.toast_info("Download cancelled");
    }

    pub fn record_watch(&mut self, video: &Video) {
        self.store.record_watch(video);
        let _ = self.persist();
    }

    pub fn persist(&self) -> Result<()> {
        self.store.save(&self.paths.state_file())
    }

    pub fn toast_info(&mut self, message: impl Into<String>) {
        self.set_toast(message, ToastKind::Info);
    }

    pub fn welcome_hint(&mut self) {
        let message = "Welcome to Utui — press ? for keys · run `utui setup` for YouTube sign-in";
        if self.feed.items.is_empty() && self.overlay.is_none() {
            self.feed.notice = Some(message.to_string());
        } else {
            self.toast_info(message);
        }
    }

    pub fn toast_success(&mut self, message: impl Into<String>) {
        self.set_toast(message, ToastKind::Success);
    }

    pub fn toast_error(&mut self, message: impl Into<String>) {
        self.set_toast(message, ToastKind::Error);
    }

    fn set_toast(&mut self, message: impl Into<String>, kind: ToastKind) {
        self.toast = Some(Toast {
            text: message.into(),
            kind,
            created: Instant::now(),
        });
    }

    pub fn open_search_overlay(&mut self) {
        self.overlay = Some(Overlay::Search(TextInput::default()));
    }

    pub fn update_check_due(&self, now: i64) -> bool {
        self.config.update_check
            && self
                .store
                .last_update_check
                .is_none_or(|last| now.saturating_sub(last) >= update::CHECK_INTERVAL_SECS)
    }

    pub fn note_update_check(&mut self, now: i64) {
        self.store.last_update_check = Some(now);
        let _ = self.persist();
    }

    pub fn offer_update(&mut self, update: Option<Update>) {
        if let Some(update) = update {
            self.available_update = Some(update);
            self.show_pending_update();
        }
    }

    fn show_pending_update(&mut self) {
        if self.overlay.is_some() {
            return;
        }
        if let Some(update) = self.available_update.take() {
            self.overlay = Some(Overlay::Update(update));
        }
    }

    pub fn copy_url(&mut self, url: &str) {
        match copy_to_clipboard(url) {
            Ok(()) => self.toast_success("URL copied to clipboard"),
            Err(error) => self.toast_error(error.to_string()),
        }
    }

    pub fn update_download_percent(&mut self, job_id: u64, percent: u8) {
        if let Some(download) = self
            .downloads
            .iter_mut()
            .find(|download| download.job_id == job_id)
        {
            if matches!(
                download.status,
                DownloadStatus::Queued | DownloadStatus::Running
            ) {
                download.status = DownloadStatus::Running;
                download.percent = percent;
            }
        }
    }

    pub fn finish_download(&mut self, job_id: u64, ok: bool, message: String) {
        if let Some(download) = self
            .downloads
            .iter_mut()
            .find(|download| download.job_id == job_id)
        {
            if download.status == DownloadStatus::Cancelled {
                return;
            }
            download.status = if ok {
                DownloadStatus::Done
            } else {
                DownloadStatus::Failed
            };
            if ok {
                download.percent = 100;
            }
            download.message = Some(message.clone());
        }
        if ok {
            self.toast_success(message);
        } else {
            self.toast_error(message);
        }
    }

    fn player_command(&mut self, command: PlayerCommand) {
        self.pending_effect = Some(Effect::Player(command));
    }

    fn player_toggle_pause(&mut self) {
        if let Some(player) = self.now_playing.as_mut() {
            player.paused = !player.paused;
        }
        self.player_command(PlayerCommand::TogglePause);
    }

    fn player_seek(&mut self, seconds: i64) {
        if let Some(player) = self.now_playing.as_mut() {
            if let Some(position) = player.position {
                let upper = player.duration.unwrap_or(f64::MAX);
                player.position = Some((position + seconds as f64).clamp(0.0, upper));
            }
        }
        self.player_command(PlayerCommand::SeekRelative(seconds));
    }

    fn player_step_track(&mut self, forward: bool) {
        let Some(player) = self.now_playing.as_mut() else {
            return;
        };
        if player.total <= 1 {
            self.toast_info("Only one track in this playback");
            return;
        }
        if forward {
            if player.index + 1 >= player.total {
                self.toast_info("Last track");
                return;
            }
            player.index += 1;
            self.player_command(PlayerCommand::NextTrack);
        } else {
            if player.index == 0 {
                self.toast_info("First track");
                return;
            }
            player.index -= 1;
            self.player_command(PlayerCommand::PreviousTrack);
        }
    }

    fn player_stop(&mut self) {
        self.now_playing = None;
        self.player_command(PlayerCommand::Stop);
        self.toast_info("Stopped playback");
    }

    fn player_volume(&mut self, delta: i64) {
        if let Some(player) = self.now_playing.as_mut() {
            let next = (player.volume.unwrap_or(100) + delta).clamp(0, 130);
            player.volume = Some(next);
        }
        self.player_command(PlayerCommand::VolumeDelta(delta));
    }

    fn undo_removal(&mut self) {
        let Some(undo) = self.undo.take() else {
            self.toast_info("Nothing to undo");
            return;
        };
        if Instant::now() >= undo.expires {
            self.toast_info("Nothing to undo");
            return;
        }
        if undo.like {
            self.store.set_like(&undo.video, true);
        } else {
            self.store.set_watch_later(&undo.video, true);
        }
        let _ = self.persist();
        self.clear_pending_removal(&undo.video.id, undo.like);
        crate::yt::invalidate_cached_feed(
            &self.paths.feed_cache_dir(),
            &undo.source,
            undo.limit,
            undo.page,
            undo.cookies_browser.as_deref(),
        );
        let on_target_page = if undo.like {
            self.feed_is_liked_page()
        } else {
            self.feed_is_watch_later_page()
        };
        if on_target_page
            && self.feed.source == undo.source
            && self.feed_page == undo.page
            && !self.feed.items.iter().any(|item| item.id == undo.video.id)
        {
            let index = undo.index.min(self.feed.items.len());
            self.feed.items.insert(index, undo.video.clone());
            self.refresh_removed_feed_meta(undo.like);
            self.table_state.select(Some(index));
        }
        if self.sync_enabled() {
            let action = if undo.like {
                SyncAction::Like {
                    video_id: undo.video.id.clone(),
                    on: true,
                }
            } else {
                SyncAction::WatchLater {
                    video_id: undo.video.id.clone(),
                    add: true,
                }
            };
            self.dispatch_sync(&undo.video, action, true, "Restored", "Restored");
            self.toast_info("Restored · syncing with YouTube…");
        } else {
            self.toast_success("Restored the removed card");
        }
    }

    fn toggle_list_view(&mut self) {
        self.list_view = !self.list_view;
        let message = if self.list_view {
            "List view"
        } else {
            "Card grid"
        };
        self.toast_info(message);
    }

    fn open_theme_picker(&mut self) {
        let names = theme::picker_names(&self.paths.config_dir);
        let index = names
            .iter()
            .position(|name| name == &self.theme_choice)
            .unwrap_or(0);
        self.overlay = Some(Overlay::Theme {
            index,
            original_choice: self.theme_choice.clone(),
        });
    }

    fn apply_theme_choice(&mut self, choice: &str) {
        let choice = choice.trim();
        let choice = if choice.is_empty() { "auto" } else { choice };
        self.theme_choice = choice.to_string();
        self.theme = resolve_theme(choice, &self.config, &self.paths.config_dir);
        if no_color_forced(&self.config) {
            self.theme_src = None;
            self.theme_mtime = None;
        } else {
            let source = theme::theme_source_for(choice, &self.paths.config_dir);
            self.theme_mtime = source
                .as_ref()
                .and_then(|path| std::fs::metadata(path).ok())
                .and_then(|meta| meta.modified().ok());
            self.theme_src = source;
        }
        self.theme_scan_at = Instant::now();
    }

    fn theme_choice_exists(&self, choice: &str) -> bool {
        let choice = choice.trim();
        if choice.eq_ignore_ascii_case("auto") || Theme::preset(choice).is_some() {
            return true;
        }
        let path = theme::custom_theme_path(choice, &self.paths.config_dir);
        path.is_file()
    }

    fn run_palette(&mut self, input: &str) -> Result<()> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            bail!("Type a command, e.g. theme nord, list, downloads");
        }
        let mut parts = trimmed.split_whitespace();
        let command = parts.next().unwrap_or("").to_ascii_lowercase();
        let rest = parts.collect::<Vec<_>>().join(" ");
        match command.as_str() {
            "theme" => {
                if rest.is_empty() {
                    bail!("Usage: theme <auto|preset|custom|path>");
                }
                if !self.theme_choice_exists(&rest) {
                    bail!("Unknown theme: {rest}");
                }
                self.apply_theme_choice(&rest);
                self.store.theme = if rest.eq_ignore_ascii_case("auto") {
                    None
                } else {
                    Some(rest.clone())
                };
                let _ = self.persist();
                self.toast_success(format!("Theme · {rest}"));
            }
            "theme-picker" | "themes" => self.open_theme_picker(),
            "list" | "list-view" => {
                self.list_view = true;
                self.toast_info("List view");
            }
            "grid" | "cards" => {
                self.list_view = false;
                self.toast_info("Card grid");
            }
            "columns" => {
                let columns: usize = rest
                    .parse()
                    .map_err(|_| anyhow::anyhow!("Usage: columns <0-8> (0 fits the terminal)"))?;
                self.config.grid_columns = columns.min(8);
                self.toast_info(format!(
                    "Grid columns: {}",
                    if self.config.grid_columns == 0 {
                        "auto".to_string()
                    } else {
                        self.config.grid_columns.to_string()
                    }
                ));
            }
            "downloads" | "dl" => self.overlay = Some(Overlay::Downloads { index: 0 }),
            "search" | "s" => {
                let mut field = TextInput::default();
                if !rest.is_empty() {
                    field.value = rest;
                    field.cursor = field.char_count();
                }
                self.overlay = Some(Overlay::Search(field));
            }
            "url" | "open" => self.start_url(&rest)?,
            "saved" => self.show_saved(false),
            "history" => self.show_history(false),
            "queue" => self.open_queue(),
            "watchlater" | "watch-later" | "wl" => self.open_home_item_by_key("w"),
            "liked" => self.open_home_item_by_key("l"),
            "subscriptions" | "subs" => self.open_home_item_by_key("u"),
            "feeds" | "home" => {
                self.view = View::Home;
            }
            "refresh" | "r" => self.refresh(),
            "undo" => self.undo_removal(),
            "help" | "?" => self.overlay = Some(Overlay::Help),
            "quality" => self.open_quality(),
            "quit" | "q" => self.quit = true,
            _ => bail!("Unknown command: {command}"),
        }
        Ok(())
    }

    pub fn handle_mouse(&mut self, mouse: MouseEvent) {
        if !self.config.mouse {
            return;
        }
        match mouse.kind {
            MouseEventKind::ScrollDown if self.overlay.is_none() => {
                self.move_selection_grid(0, 1);
            }
            MouseEventKind::ScrollUp if self.overlay.is_none() => {
                self.move_selection_grid(0, -1);
            }
            MouseEventKind::Down(MouseButton::Left) if self.overlay.is_none() => {
                if let Some(hit) = self.card_rects.iter().find(|hit| {
                    mouse.column >= hit.rect.x
                        && mouse.column < hit.rect.right()
                        && mouse.row >= hit.rect.y
                        && mouse.row < hit.rect.bottom()
                }) {
                    self.table_state.select(Some(hit.index));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn text_input_handles_wide_characters() {
        let mut input = TextInput::default();
        for character in "aé日".chars() {
            input.handle_key(&key(KeyCode::Char(character)));
        }
        assert_eq!(input.value, "aé日");
        assert_eq!(input.cursor, 3);
        input.handle_key(&key(KeyCode::Backspace));
        assert_eq!(input.value, "aé");
        input.handle_key(&key(KeyCode::Home));
        input.handle_key(&key(KeyCode::Delete));
        assert_eq!(input.value, "é");
    }

    #[test]
    fn text_input_deletes_word() {
        let mut input = TextInput {
            value: "rust programming".to_string(),
            cursor: 16,
        };
        input.handle_key(&KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(input.value, "rust ");
    }

    fn app() -> App {
        let root = std::env::temp_dir().join(format!("utui-app-test-{}", std::process::id()));
        App::new(
            crate::config::Paths {
                config_dir: root.join("config"),
                data_dir: root.join("data"),
                cache_dir: root.join("cache"),
            },
            crate::config::Config::default(),
            crate::store::Store::default(),
        )
    }

    fn watch_later_feed() -> Feed {
        Feed {
            title: "Watch later videos".into(),
            source: "https://www.youtube.com/playlist?list=WL".into(),
            kind: FeedKind::Playlist,
            subtitle: "WATCH LATER  ·  50 RESULTS".into(),
            items: Vec::new(),
            notice: None,
            auth: true,
            fetched_at: 0,
        }
    }

    fn videos(count: usize) -> Vec<Video> {
        (0..count)
            .map(|i| Video {
                id: format!("v{i}"),
                title: format!("Video {i}"),
                ..Video::default()
            })
            .collect()
    }

    #[test]
    fn playback_done_reports_success_and_failure_as_toasts() {
        let mut app = app();
        app.handle_msg(Msg::PlaybackDone {
            generation: 0,
            ok: true,
            message: "Finished · Video 0".into(),
        });
        let toast = app.toast.as_ref().expect("a toast is shown");
        assert_eq!(toast.kind, ToastKind::Info);
        assert_eq!(toast.text, "Finished · Video 0");

        app.handle_msg(Msg::PlaybackDone {
            generation: 0,
            ok: false,
            message: "Video 0: player exited".into(),
        });
        let toast = app.toast.as_ref().expect("a toast is shown");
        assert_eq!(toast.kind, ToastKind::Error);
        assert_eq!(toast.text, "Video 0: player exited");
    }

    #[test]
    fn paging_walks_windows_like_yt_x() {
        let mut app = app();
        app.config.cookies_browser = Some("firefox".into());
        app.feed = watch_later_feed();

        app.page_feed(true);
        assert_eq!(app.feed_page, 2);
        let spec = app.pending_fetch.take().expect("page-2 fetch queued");
        assert_eq!(spec.page, 2);
        assert_eq!(spec.limit, 80);
        assert!(!spec.bypass_cache);
        assert!(app.stack.is_empty(), "paging must not push history");

        app.fetch_id = spec.id;
        app.handle_msg(Msg::Feed {
            id: spec.id,
            result: Ok(FeedData {
                title: "Watch later videos".into(),
                source: "https://www.youtube.com/playlist?list=WL".into(),
                items: videos(80),
                fetched_at: 0,
            }),
        });
        assert_eq!(app.feed_page, 2);
        assert!(!app.feed_last_page, "a full page is not the last");
        assert!(
            app.feed.subtitle.contains("PAGE 2"),
            "{}",
            app.feed.subtitle
        );
        assert_eq!(app.feed.items.len(), 80);

        app.page_feed(true);
        let spec = app.pending_fetch.take().expect("page-3 fetch queued");
        app.fetch_id = spec.id;
        app.handle_msg(Msg::Feed {
            id: spec.id,
            result: Ok(FeedData {
                title: "Watch later videos".into(),
                source: "https://www.youtube.com/playlist?list=WL".into(),
                items: videos(12),
                fetched_at: 0,
            }),
        });
        assert!(app.feed_last_page);
        app.page_feed(true);
        assert!(app.pending_fetch.is_none(), "no fetch past the last page");
        assert_eq!(app.feed_page, 3);

        app.page_feed(false);
        assert_eq!(app.feed_page, 2);
        let spec = app.pending_fetch.take().expect("back-page fetch queued");
        assert_eq!(spec.page, 2);
    }

    #[test]
    fn n_key_pages_forward_and_p_key_back() {
        for view in [View::Home, View::Browse] {
            let mut app = app();
            app.config.cookies_browser = Some("firefox".into());
            app.feed = watch_later_feed();
            app.view = view;

            app.handle_key(key(KeyCode::Char('n')));
            assert_eq!(app.feed_page, 2, "n must page on {view:?}");
            let spec = app.pending_fetch.take().expect("n queued a page-2 fetch");
            assert_eq!(spec.page, 2);
            assert_eq!(spec.limit, 80);

            app.loading = false;
            app.handle_key(key(KeyCode::Char('p')));
            assert_eq!(app.feed_page, 1);
            let spec = app.pending_fetch.take().expect("p queued a page-1 fetch");
            assert_eq!(spec.page, 1);
        }
    }

    #[test]
    fn local_lists_and_first_page_never_page() {
        let mut app = app();
        app.feed = Feed {
            title: "Saved videos".into(),
            source: "local:saved".into(),
            kind: FeedKind::Saved,
            subtitle: "SAVED  ·  3 RESULTS".into(),
            items: videos(3),
            notice: None,
            auth: false,
            fetched_at: 0,
        };
        app.page_feed(true);
        assert_eq!(app.feed_page, 1, "Saved holds everything at once");
        assert!(app.pending_fetch.is_none());

        app.feed = watch_later_feed();
        app.page_feed(false);
        assert_eq!(app.feed_page, 1);
        assert!(app.pending_fetch.is_none());

        app.feed_page = 3;
        app.refresh();
        let spec = app.pending_fetch.take().expect("refresh queues a fetch");
        assert_eq!(spec.page, 3);
        assert!(spec.bypass_cache);
    }

    #[test]
    fn back_stack_keeps_only_the_recent_feeds() {
        let mut app = app();
        for index in 0..(MAX_FEED_STACK + 5) {
            app.feed.title = format!("feed {index}");
            app.feed.items = videos(1);
            app.push_feed();
        }
        assert_eq!(app.stack.len(), MAX_FEED_STACK, "stack is capped");
        assert_eq!(app.stack.first().unwrap().title, "feed 5", "oldest dropped");
        assert_eq!(
            app.stack.last().unwrap().title,
            format!("feed {}", MAX_FEED_STACK + 4)
        );

        app.stack.clear();
        app.feed.items.clear();
        app.push_feed();
        assert!(app.stack.is_empty());
    }

    fn search_feed() -> Feed {
        Feed {
            title: "Search · rust".into(),
            source: "https://example.com".into(),
            kind: FeedKind::Search,
            subtitle: "SEARCH  ·  3 RESULTS".into(),
            items: videos(3),
            notice: None,
            auth: false,
            fetched_at: 0,
        }
    }

    #[test]
    fn x_queues_next_and_z_appends() {
        let mut app = app();
        app.feed = search_feed();
        app.table_state.select(Some(0));
        app.handle_key(key(KeyCode::Char('X')));
        assert_eq!(
            app.store
                .queue
                .iter()
                .map(|video| video.id.as_str())
                .collect::<Vec<_>>(),
            vec!["v0"],
            "X queues the video to play next"
        );

        app.table_state.select(Some(2));
        app.handle_key(key(KeyCode::Char('Z')));
        assert_eq!(
            app.store
                .queue
                .iter()
                .map(|video| video.id.as_str())
                .collect::<Vec<_>>(),
            vec!["v0", "v2"],
            "Z appends at the end"
        );

        app.handle_key(key(KeyCode::Char('X')));
        assert_eq!(app.store.queue.len(), 3, "duplicates are allowed");
        assert_eq!(app.store.queue[0].id, "v2");
    }

    #[test]
    fn z_opens_the_queue_page_and_b_comes_back() {
        let mut app = app();
        app.feed = search_feed();
        app.table_state.select(Some(1));

        app.handle_key(key(KeyCode::Char('z')));
        assert_eq!(app.feed.kind, FeedKind::Queue);
        assert_eq!(app.feed.source, "utui://queue");
        assert!(app.feed.items.is_empty(), "nothing queued yet");
        assert_eq!(
            app.stack.len(),
            1,
            "the feed you came from stays on the back stack"
        );

        app.handle_key(key(KeyCode::Char('b')));
        assert_eq!(app.feed.kind, FeedKind::Search);
        assert!(app.stack.is_empty());
    }

    #[test]
    fn home_bar_letters_jump_to_their_feeds() {
        let mut app = app();
        assert_eq!(app.view, View::Home);

        app.handle_key(key(KeyCode::Char('w')));
        assert_eq!(app.feed.source, "https://www.youtube.com/playlist?list=WL");

        app.handle_key(key(KeyCode::Char('l')));
        assert_eq!(app.feed.source, "https://www.youtube.com/playlist?list=LL");

        app.handle_key(key(KeyCode::Char('s')));
        assert_eq!(app.feed.source, "utui://saved");

        app.handle_key(key(KeyCode::Char('h')));
        assert_eq!(app.feed.source, "utui://history");

        app.handle_key(key(KeyCode::Char('f')));
        assert_eq!(app.feed.source, "https://www.youtube.com/");
    }

    #[test]
    fn browse_keeps_the_letter_toggles_and_drops_the_digits() {
        let mut app = app();
        app.view = View::Browse;
        app.feed = search_feed();
        app.table_state.select(Some(0));

        app.handle_key(key(KeyCode::Char('w')));
        assert!(app.store.is_watch_later("v0"));

        app.handle_key(key(KeyCode::Char('S')));
        assert!(app.store.saved.iter().any(|video| video.id == "v0"));
        assert_eq!(app.feed.kind, FeedKind::Search, "S must not navigate away");

        app.handle_key(key(KeyCode::Char('W')));
        assert!(!app.store.is_watch_later("v0"));

        let source = app.feed.source.clone();
        app.handle_key(key(KeyCode::Char('3')));
        assert_eq!(app.feed.source, source);

        app.handle_key(key(KeyCode::Char('H')));
        assert_eq!(app.feed.source, "utui://history");
    }

    fn watch_later_page(count: usize) -> App {
        let mut app = app();
        app.view = View::Browse;
        app.config.cookies_browser = Some("firefox".into());
        app.feed = watch_later_feed();
        app.feed.items = videos(count);
        app.feed.subtitle = format!("PLAYLIST  ·  {count} RESULTS");
        app
    }

    fn feed_ids(app: &App) -> Vec<&str> {
        app.feed
            .items
            .iter()
            .map(|video| video.id.as_str())
            .collect()
    }

    #[test]
    fn removing_a_watch_later_card_is_instant_and_survives_sync() {
        let mut app = watch_later_page(3);
        app.table_state.select(Some(1));
        app.handle_key(key(KeyCode::Char('w')));

        assert_eq!(feed_ids(&app), ["v0", "v2"], "card is gone immediately");
        assert_eq!(app.table_state.selected(), Some(1));
        assert_eq!(app.feed.subtitle, "PLAYLIST  ·  2 RESULTS");
        assert!(!app.store.is_watch_later("v1"));
        assert!(
            app.pending_fetch.is_none(),
            "removal must not wait for or trigger a refetch"
        );
        let Some(Effect::Sync { video, action }) = app.take_effect() else {
            panic!("sync effect queued");
        };
        assert_eq!(video.id, "v1");
        assert_eq!(
            action,
            SyncAction::WatchLater {
                video_id: "v1".into(),
                add: false
            }
        );

        app.handle_msg(Msg::SyncDone {
            video: Box::new(video),
            action,
            ok: true,
            message: "watchlater remove".into(),
        });
        assert_eq!(feed_ids(&app), ["v0", "v2"]);
        assert!(app.pending_fetch.is_none(), "success does not refetch");
        let toast = app.toast.as_ref().expect("success toast");
        assert_eq!(toast.kind, ToastKind::Success);
        assert_eq!(toast.text, "Removed from Watch Later on YouTube");
    }

    #[test]
    fn failed_watch_later_removal_puts_the_card_back() {
        let mut app = watch_later_page(3);
        app.table_state.select(Some(1));
        app.handle_key(key(KeyCode::Char('w')));
        assert_eq!(feed_ids(&app), ["v0", "v2"]);

        let Some(Effect::Sync { video, action }) = app.take_effect() else {
            panic!("sync effect queued");
        };
        app.handle_msg(Msg::SyncDone {
            video: Box::new(video),
            action,
            ok: false,
            message: "Video 1: YouTube rejected the edit".into(),
        });

        assert_eq!(
            feed_ids(&app),
            ["v0", "v1", "v2"],
            "the card returns in its original slot"
        );
        assert_eq!(app.feed.subtitle, "PLAYLIST  ·  3 RESULTS");
        assert!(app.store.is_watch_later("v1"));
        assert!(
            app.pending_fetch.is_none(),
            "rollback is local, not a refetch"
        );
        let toast = app.toast.as_ref().expect("error toast");
        assert_eq!(toast.kind, ToastKind::Error);
        assert!(toast.text.contains("YouTube rejected"));
    }

    #[test]
    fn local_only_watch_later_removal_also_removes_the_card() {
        let mut app = watch_later_page(3);
        app.config.cookies_browser = None;
        app.table_state.select(Some(1));
        app.handle_key(key(KeyCode::Char('w')));

        assert_eq!(feed_ids(&app), ["v0", "v2"]);
        assert!(app.take_effect().is_none(), "nothing to sync");
        assert!(!app.store.is_watch_later("v1"));
    }

    fn liked_feed() -> Feed {
        Feed {
            title: "Liked videos".into(),
            source: "https://www.youtube.com/playlist?list=LL".into(),
            kind: FeedKind::Playlist,
            subtitle: "PLAYLIST  ·  50 RESULTS".into(),
            items: Vec::new(),
            notice: None,
            auth: true,
            fetched_at: 0,
        }
    }

    fn liked_page(count: usize) -> App {
        let mut app = app();
        app.view = View::Browse;
        app.config.cookies_browser = Some("firefox".into());
        app.feed = liked_feed();
        app.feed.items = videos(count);
        app.feed.subtitle = format!("PLAYLIST  ·  {count} RESULTS");
        app.store.liked = videos(count);
        app
    }

    #[test]
    fn removing_a_liked_card_is_instant_and_survives_sync() {
        let mut app = liked_page(3);
        app.table_state.select(Some(1));
        app.handle_key(key(KeyCode::Char('l')));

        assert_eq!(feed_ids(&app), ["v0", "v2"], "card is gone immediately");
        assert_eq!(app.table_state.selected(), Some(1));
        assert_eq!(app.feed.subtitle, "PLAYLIST  ·  2 RESULTS");
        assert!(!app.store.is_liked("v1"));
        assert!(
            app.pending_fetch.is_none(),
            "removal must not wait for or trigger a refetch"
        );
        let Some(Effect::Sync { video, action }) = app.take_effect() else {
            panic!("sync effect queued");
        };
        assert_eq!(video.id, "v1");
        assert_eq!(
            action,
            SyncAction::Like {
                video_id: "v1".into(),
                on: false
            }
        );

        app.handle_msg(Msg::SyncDone {
            video: Box::new(video),
            action,
            ok: true,
            message: "like off".into(),
        });
        assert_eq!(feed_ids(&app), ["v0", "v2"]);
        assert!(app.pending_fetch.is_none(), "success does not refetch");
        let toast = app.toast.as_ref().expect("success toast");
        assert_eq!(toast.kind, ToastKind::Success);
        assert_eq!(toast.text, "Like removed on YouTube");
    }

    #[test]
    fn failed_liked_removal_puts_the_card_back() {
        let mut app = liked_page(3);
        app.table_state.select(Some(1));
        app.handle_key(key(KeyCode::Char('l')));
        assert_eq!(feed_ids(&app), ["v0", "v2"]);

        let Some(Effect::Sync { video, action }) = app.take_effect() else {
            panic!("sync effect queued");
        };
        app.handle_msg(Msg::SyncDone {
            video: Box::new(video),
            action,
            ok: false,
            message: "Video 1: YouTube rejected the like".into(),
        });

        assert_eq!(
            feed_ids(&app),
            ["v0", "v1", "v2"],
            "the card returns in its original slot"
        );
        assert_eq!(app.feed.subtitle, "PLAYLIST  ·  3 RESULTS");
        assert!(app.store.is_liked("v1"));
        assert!(
            app.pending_fetch.is_none(),
            "rollback is local, not a refetch"
        );
        let toast = app.toast.as_ref().expect("error toast");
        assert_eq!(toast.kind, ToastKind::Error);
        assert!(toast.text.contains("YouTube rejected"));
    }

    #[test]
    fn local_only_liked_removal_also_removes_the_card() {
        let mut app = liked_page(3);
        app.config.cookies_browser = None;
        app.table_state.select(Some(1));
        app.handle_key(key(KeyCode::Char('l')));

        assert_eq!(feed_ids(&app), ["v0", "v2"]);
        assert!(app.take_effect().is_none(), "nothing to sync");
        assert!(!app.store.is_liked("v1"));
    }

    #[test]
    fn home_uppercase_letters_save_the_highlighted_video() {
        let mut app = app();
        app.feed = search_feed();
        app.table_state.select(Some(0));

        app.handle_key(key(KeyCode::Char('W')));
        assert!(app.store.is_watch_later("v0"));

        app.handle_key(key(KeyCode::Char('S')));
        assert!(app.store.saved.iter().any(|video| video.id == "v0"));

        app.handle_key(key(KeyCode::Char('s')));
        assert_eq!(app.feed.source, "utui://saved");
    }

    #[test]
    fn queue_page_edits_reorder_remove_and_play_the_tail() {
        let mut app = app();
        app.store.queue = videos(3);
        app.open_queue();
        app.table_state.select(Some(0));

        app.handle_key(key(KeyCode::Char('J')));
        assert_eq!(
            app.store
                .queue
                .iter()
                .map(|video| video.id.as_str())
                .collect::<Vec<_>>(),
            vec!["v1", "v0", "v2"]
        );
        assert_eq!(
            app.table_state.selected(),
            Some(1),
            "the row travels with J"
        );
        app.handle_key(key(KeyCode::Char('K')));
        assert_eq!(app.store.queue[0].id, "v0");

        app.handle_key(key(KeyCode::Char('d')));
        assert_eq!(
            app.store
                .queue
                .iter()
                .map(|video| video.id.as_str())
                .collect::<Vec<_>>(),
            vec!["v1", "v2"],
            "d drops the row from the queue"
        );
        assert_eq!(app.table_state.selected(), Some(0));

        app.handle_key(key(KeyCode::Char('J')));
        assert_eq!(app.table_state.selected(), Some(1));
        app.handle_key(key(KeyCode::Enter));
        match app.take_effect() {
            Some(Effect::Play { videos, audio }) => {
                assert!(!audio);
                assert_eq!(
                    videos
                        .iter()
                        .map(|video| video.id.as_str())
                        .collect::<Vec<_>>(),
                    vec!["v1"],
                    "Enter plays from here on, not just one video"
                );
            }
            other => panic!("expected a play effect, got {other:?}"),
        }

        app.table_state.select(Some(0));
        app.handle_key(key(KeyCode::Char('A')));
        match app.take_effect() {
            Some(Effect::Play { videos, audio }) => {
                assert!(audio);
                assert_eq!(videos.len(), 2, "v1 and v2 play audio-only");
            }
            other => panic!("expected a play effect, got {other:?}"),
        }
    }

    #[test]
    fn queue_page_reset_the_window_and_never_pages() {
        let mut app = app();
        app.feed = watch_later_feed();
        app.feed_page = 3;
        app.feed_last_page = true;
        app.store.queue = videos(2);

        app.open_queue();
        assert_eq!(app.feed_page, 1, "the queue never inherits a page window");
        assert!(!app.feed_last_page);

        app.page_feed(true);
        assert_eq!(app.feed_page, 1);
        assert!(app.pending_fetch.is_none());

        app.handle_key(key(KeyCode::Char('b')));
        app.store.last_feed = None;
        app.open_queue();
        assert!(
            app.store.last_feed.is_none(),
            "the queue is not a launch feed"
        );
    }

    #[test]
    fn moving_selection_wraps_around_both_ends() {
        let mut app = app();
        app.feed = search_feed();
        app.table_state.select(Some(0));

        app.table_state.select(Some(2));
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.table_state.selected(), Some(0), "j past the end wraps");

        app.table_state.select(Some(0));
        app.handle_key(key(KeyCode::Char('k')));
        assert_eq!(app.table_state.selected(), Some(2), "k past the top wraps");

        app.table_state.select(Some(1));
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.table_state.selected(), Some(2), "j steps down in range");
        app.handle_key(key(KeyCode::Char('k')));
        assert_eq!(app.table_state.selected(), Some(1), "k steps up in range");

        app.table_state.select(Some(2));
        app.handle_key(key(KeyCode::PageUp));
        assert_eq!(app.table_state.selected(), Some(1), "PageUp wraps the page");

        app.feed.items.clear();
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.table_state.selected(), None);
    }

    #[test]
    fn grid_movement_steps_rows_and_stops_at_the_bottom() {
        let mut app = app();
        app.feed = search_feed();
        app.grid_columns = 2;
        app.table_state.select(Some(0));

        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.table_state.selected(), Some(2));

        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.table_state.selected(), Some(2));

        app.handle_key(key(KeyCode::Char('k')));
        assert_eq!(app.table_state.selected(), Some(0));
        app.handle_key(key(KeyCode::Right));
        assert_eq!(app.table_state.selected(), Some(1));
        app.handle_key(key(KeyCode::Left));
        assert_eq!(app.table_state.selected(), Some(0));
    }

    fn update() -> Update {
        Update {
            current: "0.1.0".into(),
            latest: "0.2.0".into(),
            url: "https://github.com/Bell09/utui/releases/tag/v0.2.0".into(),
        }
    }

    #[test]
    fn update_checks_wait_a_day_unless_disabled() {
        let mut app = app();
        let start = 1_000;
        assert!(app.update_check_due(start), "never checked yet");

        app.note_update_check(start);
        assert!(!app.update_check_due(start + 60 * 60), "not another check");
        assert!(app.update_check_due(start + crate::update::CHECK_INTERVAL_SECS));

        app.config.update_check = false;
        assert!(
            !app.update_check_due(start + crate::update::CHECK_INTERVAL_SECS * 2),
            "the config toggle disables the check"
        );
    }

    #[test]
    fn a_failed_check_is_recorded_but_shows_nothing() {
        let mut app = app();
        app.handle_msg(Msg::UpdateCheck(None));
        assert!(app.store.last_update_check.is_some());
        assert!(app.overlay.is_none());
    }

    #[test]
    fn update_notice_waits_for_search_and_u_opens_the_release() {
        let mut app = app();
        app.overlay = Some(Overlay::Search(TextInput::default()));
        app.offer_update(Some(update()));
        assert!(
            matches!(app.overlay, Some(Overlay::Search(_))),
            "an open search prompt is not stolen"
        );

        app.handle_key(key(KeyCode::Esc));
        assert!(matches!(app.overlay, Some(Overlay::Update(_))));

        app.handle_key(key(KeyCode::Char('U')));
        assert!(app.overlay.is_none(), "opening closes the notice");
        match app.take_effect() {
            Some(Effect::OpenUrl(url)) => {
                assert_eq!(url, "https://github.com/Bell09/utui/releases/tag/v0.2.0")
            }
            other => panic!("expected an open-url effect, got {other:?}"),
        }
    }

    #[test]
    fn esc_dismisses_the_update_notice_without_a_side_effect() {
        let mut app = app();
        app.offer_update(Some(update()));
        assert!(matches!(app.overlay, Some(Overlay::Update(_))));

        app.handle_key(key(KeyCode::Esc));
        assert!(app.overlay.is_none());
        assert!(app.take_effect().is_none());
    }

    #[test]
    fn refresh_failure_keeps_items_and_shows_stale_notice() {
        let mut app = app();
        app.feed = watch_later_feed();
        app.feed.items = videos(2);
        app.refetch_page(1, true);
        assert_eq!(app.feed.items.len(), 2, "same-page refresh keeps the feed");
        let spec = app.pending_fetch.take().expect("refresh queued a fetch");
        assert!(spec.bypass_cache);

        app.fetch_id = spec.id;
        app.handle_msg(Msg::Feed {
            id: spec.id,
            result: Err("yt-dlp is missing".into()),
        });
        assert_eq!(app.feed.items.len(), 2, "items survive the failure");
        assert!(app.stale_notice.as_deref().unwrap_or("").contains("Stale"));

        let data = FeedData {
            title: "Watch later videos".into(),
            source: "https://www.youtube.com/playlist?list=WL".into(),
            items: videos(2),
            fetched_at: 0,
        };
        app.fetch_id = spec.id;
        app.handle_msg(Msg::Feed {
            id: spec.id,
            result: Ok(data),
        });
        assert_eq!(app.feed.items.len(), 2);
        assert!(
            app.stale_notice.is_none(),
            "success clears the stale notice"
        );
    }

    #[test]
    fn undo_restores_a_removed_watch_later_card() {
        let mut app = watch_later_page(3);
        app.config.cookies_browser = None;
        app.table_state.select(Some(1));
        app.handle_key(key(KeyCode::Char('w')));

        assert_eq!(feed_ids(&app), ["v0", "v2"]);
        assert!(app.undo.is_some());
        app.undo_removal();

        assert_eq!(feed_ids(&app), ["v0", "v1", "v2"]);
        assert!(app.store.is_watch_later("v1"));
        assert!(app.undo.is_none());
    }

    #[test]
    fn unavailable_videos_block_play_and_queue_actions() {
        let mut app = app();
        app.feed = search_feed();
        app.feed.items[0].title = "[Private video]".into();
        app.table_state.select(Some(0));

        app.handle_key(key(KeyCode::Enter));
        assert!(app.take_effect().is_none(), "private videos cannot play");
        assert!(app.now_playing.is_none());

        app.handle_key(key(KeyCode::Char('X')));
        assert_eq!(
            app.store
                .queue
                .iter()
                .map(|video| video.id.as_str())
                .collect::<Vec<_>>(),
            Vec::<&str>::new()
        );
    }

    #[test]
    fn list_view_toggles_with_v() {
        let mut app = app();
        assert!(!app.list_view);
        app.handle_key(key(KeyCode::Char('v')));
        assert!(app.list_view);
        app.handle_key(key(KeyCode::Char('v')));
        assert!(!app.list_view);
    }

    #[test]
    fn palette_list_command_enables_list_view() {
        let mut app = app();
        app.handle_key(key(KeyCode::Char(':')));
        match app.overlay.as_mut() {
            Some(Overlay::Palette(input)) => {
                input.insert_str("list");
            }
            other => panic!("expected palette, got {other:?}"),
        }
        app.handle_key(key(KeyCode::Enter));
        assert!(app.list_view, "the :list command must toggle list view");
    }

    #[test]
    fn no_color_config_forces_the_monochrome_theme() {
        let root = std::env::temp_dir().join(format!("utui-no-color-{}", std::process::id()));
        let paths = crate::config::Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
        };
        let config = crate::config::Config {
            no_color: true,
            ..crate::config::Config::default()
        };
        let app = App::new(paths, config, crate::store::Store::default());
        assert!(app.theme.mono);
    }

    #[test]
    fn stored_theme_choice_is_used() {
        let root = std::env::temp_dir().join(format!("utui-theme-choice-{}", std::process::id()));
        let paths = crate::config::Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
        };
        let store = Store {
            theme: Some("mono".into()),
            ..Store::default()
        };
        let app = App::new(paths, Config::default(), store);
        assert!(app.theme.mono);
        assert_eq!(app.theme_choice, "mono");
    }

    #[test]
    fn feed_results_hydrate_liked_membership() {
        let mut app = app();
        app.config.cookies_browser = Some("firefox".into());
        app.feed = watch_later_feed();
        app.feed.items = videos(2);
        app.fetch_id = 1;
        let data = FeedData {
            title: "Watch later videos".into(),
            source: "https://www.youtube.com/playlist?list=LL".into(),
            items: videos(2),
            fetched_at: 0,
        };
        app.feed.source = data.source.clone();
        app.handle_msg(Msg::Feed {
            id: 1,
            result: Ok(data),
        });
        assert_eq!(app.store.liked.len(), 2);
        assert!(app.store.is_liked("v0"));
    }

    #[test]
    fn downloads_queue_and_report_progress() {
        let mut app = app();
        let video = videos(1)[0].clone();
        let job_id = app.begin_download(&video);
        assert_eq!(app.downloads.len(), 1);
        assert_eq!(app.downloads[0].status, DownloadStatus::Queued);
        app.handle_msg(Msg::DownloadStarted { id: job_id });
        app.handle_msg(Msg::DownloadProgress {
            id: job_id,
            percent: 42,
        });
        assert_eq!(app.downloads[0].percent, 42);
        assert_eq!(app.downloads[0].status, DownloadStatus::Running);
        app.handle_msg(Msg::DownloadDone {
            id: job_id,
            ok: true,
            message: "Downloaded to /tmp".into(),
        });
        assert_eq!(app.downloads[0].status, DownloadStatus::Done);
        assert_eq!(
            app.downloads[0].message.as_deref(),
            Some("Downloaded to /tmp")
        );
    }

    #[test]
    fn player_commands_queue_effects_and_adjust_state() {
        let mut app = app();
        app.now_playing = Some(NowPlaying {
            title: "clip".into(),
            index: 0,
            total: 2,
            paused: false,
            position: Some(0.0),
            duration: Some(60.0),
            volume: Some(50),
        });
        app.player_toggle_pause();
        assert!(matches!(
            app.take_effect(),
            Some(Effect::Player(PlayerCommand::TogglePause))
        ));
        assert!(app.now_playing.as_ref().unwrap().paused);

        app.player_seek(5);
        assert!(matches!(
            app.take_effect(),
            Some(Effect::Player(PlayerCommand::SeekRelative(5)))
        ));
        assert_eq!(app.now_playing.as_ref().unwrap().position, Some(5.0));

        app.player_step_track(true);
        assert!(matches!(
            app.take_effect(),
            Some(Effect::Player(PlayerCommand::NextTrack))
        ));
        assert_eq!(app.now_playing.as_ref().unwrap().index, 1);

        app.player_volume(10);
        assert!(matches!(
            app.take_effect(),
            Some(Effect::Player(PlayerCommand::VolumeDelta(10)))
        ));
        assert_eq!(app.now_playing.as_ref().unwrap().volume, Some(60));

        app.player_stop();
        assert!(matches!(
            app.take_effect(),
            Some(Effect::Player(PlayerCommand::Stop))
        ));
        assert!(app.now_playing.is_none());
    }

    #[test]
    fn cancel_download_marks_the_job_cancelled() {
        let mut app = app();
        let video = videos(1)[0].clone();
        let job_id = app.begin_download(&video);
        app.handle_msg(Msg::DownloadStarted { id: job_id });
        app.cancel_download(job_id);
        assert_eq!(app.downloads[0].status, DownloadStatus::Cancelled);
        assert_eq!(app.downloads[0].message.as_deref(), Some("Cancelled"));
        assert!(matches!(
            app.take_effect(),
            Some(Effect::CancelDownload { job_id: id }) if id == job_id
        ));
    }
}
