use crate::util::{fnv1a64, now_unix, write_atomic};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

const VIEW_FILL_MAX: usize = 60;
const VIEW_FILL_CONCURRENCY: usize = 8;
const VIEW_FILL_BUDGET: Duration = Duration::from_secs(12);
const MAX_DESCRIPTION_WIDTH: usize = 600;
const INNERTUBE_CLIENT: &str = "2.20241126.01.00";

pub const DEFAULT_SEARCH_SP: &str = "EgIQAQ%253D%253D";
pub const FILTER_HELP: &[(&str, &str)] = &[
    (":hour", "last hour"),
    (":today", "today"),
    (":week", "this week"),
    (":month", "this month"),
    (":year", "this year"),
    (":video", "videos"),
    (":movie", "movies"),
    (":live", "live"),
    (":short", "shorts"),
    (":long", "long videos"),
    (":4k", "4K"),
    (":hd", "HD"),
    (":subtitles", "with subtitles"),
    (":360", "360°"),
    (":vr", "VR"),
    (":3d", "3D"),
    (":hdr", "HDR"),
    (":local", "local"),
    (":newest", "newest first"),
    (":views", "most viewed"),
    (":rating", "highest rated"),
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub url: String,
    pub channel: String,
    pub channel_url: Option<String>,
    pub duration: Option<u64>,
    pub view_count: Option<u64>,
    pub timestamp: Option<i64>,
    pub upload_date: Option<String>,
    pub thumbnail: Option<String>,
    pub description: Option<String>,
    pub live: bool,
}

impl Video {
    pub fn is_live(&self) -> bool {
        self.live
    }

    /// Entries YouTube lists without a playable video (private, deleted, or
    /// terminated uploads) come back with a placeholder title.
    pub fn is_unavailable(&self) -> bool {
        matches!(
            self.title.as_str(),
            "[Private video]" | "[Deleted video]" | "[Unavailable video]"
        )
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FeedData {
    pub title: String,
    pub source: String,
    pub items: Vec<Video>,
    pub fetched_at: i64,
}

#[derive(Debug)]
pub struct FetchSpec {
    pub id: u64,
    pub url: String,
    pub label: String,
    pub limit: usize,
    pub page: usize,
    pub cookies_browser: Option<String>,
    pub requires_auth: bool,
    pub cache_dir: Option<PathBuf>,
    pub cache_ttl_secs: u64,
    pub bypass_cache: bool,
}

impl FetchSpec {
    pub fn new(id: u64, url: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id,
            url: url.into(),
            label: label.into(),
            limit: 72,
            page: 1,
            cookies_browser: None,
            requires_auth: false,
            cache_dir: None,
            cache_ttl_secs: 600,
            bypass_cache: false,
        }
    }

    pub fn wants_view_counts(&self) -> bool {
        !self.url.contains("list=WL") && !self.url.contains("list=LL")
    }
}

fn playlist_window(page: usize, limit: usize) -> (usize, usize) {
    let limit = limit.max(1);
    let start = (page.max(1) - 1) * limit + 1;
    (start, start + limit - 1)
}

#[derive(Debug)]
pub struct SearchPlan {
    pub term: String,
    pub sp: String,
    pub filter: Option<String>,
}

pub fn parse_search(input: &str) -> SearchPlan {
    let tokens: Vec<&str> = input.split_whitespace().collect();
    let mut filter_index = None;
    let mut filter = None;

    if let Some(first) = tokens.first() {
        if let Some((name, sp)) = filter_for(first) {
            filter_index = Some(0);
            filter = Some((name.to_string(), sp));
        }
    }

    if filter.is_none() && tokens.len() > 1 {
        if let Some(last) = tokens.last() {
            if let Some((name, sp)) = filter_for(last) {
                filter_index = Some(tokens.len() - 1);
                filter = Some((name.to_string(), sp));
            }
        }
    }

    let term = tokens
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != filter_index)
        .map(|(_, token)| *token)
        .collect::<Vec<_>>()
        .join(" ");

    SearchPlan {
        term,
        sp: filter
            .as_ref()
            .map(|(_, sp)| (*sp).to_string())
            .unwrap_or_else(|| DEFAULT_SEARCH_SP.to_string()),
        filter: filter.map(|(name, _)| name),
    }
}

fn filter_for(token: &str) -> Option<(&'static str, &'static str)> {
    match token.strip_prefix(':')? {
        "hour" => Some(("hour", "EgIIAQ%253D%253D")),
        "today" => Some(("today", "EgIIAg%253D%253D")),
        "week" => Some(("week", "EgIIAw%253D%253D")),
        "month" => Some(("month", "EgIIBA%253D%253D")),
        "year" => Some(("year", "EgIIBQ%253D%253D")),
        "video" => Some(("video", "EgIQAQ%253D%253D")),
        "movie" => Some(("movie", "EgIQBA%253D%253D")),
        "live" => Some(("live", "EgJAAQ%253D%253D")),
        "short" => Some(("short", "EgQQARgB")),
        "long" => Some(("long", "EgQQARgC")),
        "4k" => Some(("4k", "EgJwAQ%253D%253D")),
        "hd" => Some(("hd", "EgIgAQ%253D%253D")),
        "subtitles" => Some(("subtitles", "EgIoAQ%253D%253D")),
        "360" => Some(("360", "EgJ4AQ%253D%253D")),
        "vr" => Some(("vr", "EgLIAQ%253D%253D")),
        "3d" => Some(("3d", "EgI4AQ%253D%253D")),
        "hdr" => Some(("hdr", "EgPIAQ%253D%253D")),
        "local" => Some(("local", "EgO4AQ%253D%253D")),
        "newest" => Some(("newest", "CAISAhAB")),
        "views" => Some(("views", "CAMSAhAB")),
        "rating" => Some(("rating", "CAESAhAB")),
        _ => None,
    }
}

pub fn build_search_url(term: &str, sp: &str) -> String {
    format!(
        "https://www.youtube.com/results?search_query={}&sp={}",
        urlencoding::encode(term.trim()),
        sp
    )
}

pub async fn fetch(spec: &FetchSpec) -> Result<FeedData> {
    fetch_with(spec, true).await
}

pub async fn fetch_quick(spec: &FetchSpec) -> Result<FeedData> {
    fetch_with(spec, false).await
}

async fn fetch_with(spec: &FetchSpec, fill_views: bool) -> Result<FeedData> {
    if !spec.bypass_cache {
        if let Some(cached) = read_cache(spec) {
            return Ok(cached);
        }
    }

    let data = fetch_uncached(spec, fill_views).await?;
    if !data.items.is_empty() {
        write_cache(spec, &data);
    }
    Ok(data)
}

async fn fetch_uncached(spec: &FetchSpec, fill_views: bool) -> Result<FeedData> {
    let mut command = Command::new("yt-dlp");
    command
        .arg("--dump-single-json")
        .arg("--flat-playlist")
        .arg("--no-warnings")
        .arg("--ignore-errors")
        .arg("--no-colors")
        .arg("--socket-timeout")
        .arg("15")
        .arg("--retries")
        .arg("1")
        .arg("--extractor-retries")
        .arg("1");

    if spec.page > 1 {
        let (start, end) = playlist_window(spec.page, spec.limit);
        command.arg("--playlist-start").arg(start.to_string());
        command.arg("--playlist-end").arg(end.to_string());
    } else {
        command
            .arg("--playlist-end")
            .arg(spec.limit.max(1).to_string());
    }

    if let Some(browser) = &spec.cookies_browser {
        command.arg("--cookies-from-browser").arg(browser);
    }

    command.arg("--").arg(&spec.url).kill_on_drop(true);

    let timeout_secs = if spec.page > 1 { 150 } else { 75 };
    let output = tokio::time::timeout(Duration::from_secs(timeout_secs), command.output())
        .await
        .map_err(|_| anyhow::anyhow!("yt-dlp timed out after {timeout_secs} seconds"))?
        .context("could not run yt-dlp (is it installed and on PATH?)")?;

    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    if output.stdout.iter().all(|byte| byte.is_ascii_whitespace()) {
        let detail = last_error_line(&stderr);
        if spec.requires_auth {
            if spec.cookies_browser.is_none() {
                bail!(
                    "This feed needs YouTube cookies. Set cookies_browser = \"firefox\" \
                     (or another browser) in the Utui config."
                );
            }
            bail!(
                "YouTube returned no items. Make sure you are signed in to that browser{}.",
                detail.map(|line| format!(" ({line})")).unwrap_or_default()
            );
        }
        if !output.status.success() {
            bail!(
                "yt-dlp failed{}",
                detail.map(|line| format!(": {line}")).unwrap_or_default()
            );
        }
        bail!("No results returned by yt-dlp");
    }

    let root: Value =
        serde_json::from_slice(&output.stdout).context("yt-dlp returned invalid JSON")?;
    drop(output);
    let mut items = extract_items(&root, spec.limit);
    if fill_views && spec.wants_view_counts() {
        fill_view_counts(&mut items).await;
    }
    let mut title = root
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(&spec.label)
        .to_string();

    if title == "NA" || title.is_empty() {
        title = spec.label.clone();
    }

    if items.is_empty() {
        if spec.requires_auth && spec.cookies_browser.is_none() {
            bail!(
                "This feed needs YouTube cookies. Set cookies_browser = \"firefox\" \
                 (or another browser) in the Utui config."
            );
        }
        let detail = last_error_line(&stderr);
        if spec.requires_auth {
            bail!(
                "No videos found. Check that the selected browser is signed in to YouTube{}.",
                detail.map(|line| format!(" ({line})")).unwrap_or_default()
            );
        }
    }

    Ok(FeedData {
        title,
        source: spec.url.clone(),
        items,
        fetched_at: now_unix(),
    })
}

fn extract_items(root: &Value, limit: usize) -> Vec<Video> {
    let root_channel = root
        .get("channel")
        .and_then(Value::as_str)
        .or_else(|| root.get("uploader").and_then(Value::as_str));
    let root_channel_url = root
        .get("channel_url")
        .and_then(Value::as_str)
        .or_else(|| root.get("uploader_url").and_then(Value::as_str));

    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    let mut take = |entry: &Value| -> bool {
        if entry.is_null() {
            return false;
        }
        if let Some(video) = parse_video(entry, root_channel, root_channel_url) {
            if seen.insert(video.id.clone()) {
                items.push(video);
            }
        }
        items.len() >= limit
    };

    match root.get("entries").and_then(Value::as_array) {
        Some(entries) => {
            for entry in entries {
                if take(entry) {
                    break;
                }
            }
        }
        None => {
            take(root);
        }
    }
    items
}

pub fn missing_view_ids(items: &[Video]) -> Vec<String> {
    items
        .iter()
        .filter(|video| video.view_count.is_none())
        .take(VIEW_FILL_MAX)
        .map(|video| video.id.clone())
        .collect()
}

fn player_client() -> Option<&'static reqwest::Client> {
    static CLIENT: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .user_agent("Mozilla/5.0 (X11; Linux x86_64)")
                .timeout(Duration::from_secs(6))
                .build()
                .ok()
        })
        .as_ref()
}

async fn player_views(client: &reqwest::Client, id: &str) -> Option<u64> {
    let body = serde_json::json!({
        "context": { "client": {
            "clientName": "WEB",
            "clientVersion": INNERTUBE_CLIENT,
            "hl": "en",
        }},
        "videoId": id,
    });
    let response = client
        .post("https://www.youtube.com/youtubei/v1/player")
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .ok()?;
    let text = response.text().await.ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    value
        .get("videoDetails")?
        .get("viewCount")?
        .as_str()?
        .parse()
        .ok()
}

async fn fill_view_counts(items: &mut [Video]) {
    let missing = missing_view_ids(items);
    if missing.is_empty() {
        return;
    }
    for (id, views) in fetch_view_counts(missing).await {
        if let Some(video) = items
            .iter_mut()
            .find(|video| video.id == id && video.view_count.is_none())
        {
            video.view_count = Some(views);
        }
    }
}

pub async fn fetch_view_counts(ids: Vec<String>) -> Vec<(String, u64)> {
    if ids.is_empty() {
        return Vec::new();
    }
    let Some(client) = player_client() else {
        return Vec::new();
    };

    let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(VIEW_FILL_CONCURRENCY));
    let mut tasks = tokio::task::JoinSet::new();
    for id in ids {
        let permits = permits.clone();
        tasks.spawn(async move {
            let _permit = permits.acquire_owned().await.ok()?;
            let views = player_views(client, &id).await?;
            Some((id, views))
        });
    }

    let mut found = Vec::new();
    let drain = async {
        while let Some(result) = tasks.join_next().await {
            if let Ok(Some(pair)) = result {
                found.push(pair);
            }
        }
    };
    let _ = tokio::time::timeout(VIEW_FILL_BUDGET, drain).await;
    found
}

pub fn update_cached_views(spec: &FetchSpec, updates: &[(String, u64)]) {
    if updates.is_empty() {
        return;
    }
    let Some(path) = existing_cache_path(spec) else {
        return;
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    let Ok(mut cached) = serde_json::from_slice::<CachedFeed>(&bytes) else {
        return;
    };

    let mut changed = false;
    for video in &mut cached.data.items {
        if video.view_count.is_some() {
            continue;
        }
        if let Some((_, views)) = updates.iter().find(|(id, _)| *id == video.id) {
            video.view_count = Some(*views);
            changed = true;
        }
    }
    if !changed {
        return;
    }
    if let Ok(body) = serde_json::to_vec(&CachedFeedRef {
        schema_version: CACHE_SCHEMA_VERSION,
        saved_at: cached.saved_at,
        data: &cached.data,
    }) {
        let _ = write_atomic(&path, body);
    }
}

fn parse_video(
    value: &Value,
    root_channel: Option<&str>,
    root_channel_url: Option<&str>,
) -> Option<Video> {
    let id = value
        .get("id")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| {
            value
                .get("url")
                .and_then(Value::as_str)
                .and_then(video_id_from_url)
        })?;

    // YouTube hides unavailable and private playlist entries by returning
    // them with no title. Keep the card with a readable placeholder instead
    // of dropping the video.
    let title = value
        .get("title")
        .and_then(Value::as_str)
        .or_else(|| value.get("fulltitle").and_then(Value::as_str))
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or("[Private video]")
        .to_string();

    let url = value
        .get("webpage_url")
        .and_then(Value::as_str)
        .or_else(|| value.get("url").and_then(Value::as_str))
        .filter(|url| url.starts_with("http"))
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("https://www.youtube.com/watch?v={id}"));

    let channel = value
        .get("channel")
        .and_then(Value::as_str)
        .or_else(|| value.get("uploader").and_then(Value::as_str))
        .or(root_channel)
        .unwrap_or("Unknown channel")
        .to_string();

    let channel_url = value
        .get("channel_url")
        .and_then(Value::as_str)
        .or_else(|| value.get("uploader_url").and_then(Value::as_str))
        .or(root_channel_url)
        .map(normalize_url);

    let duration = value.get("duration").and_then(|duration| {
        duration
            .as_u64()
            .or_else(|| duration.as_f64().map(|v| v as u64))
    });
    let view_count = value
        .get("view_count")
        .and_then(|views| views.as_u64().or_else(|| views.as_f64().map(|v| v as u64)));

    let upload_date = value
        .get("upload_date")
        .and_then(Value::as_str)
        .filter(|date| date.len() == 8)
        .map(ToString::to_string);
    let timestamp = value
        .get("timestamp")
        .or_else(|| value.get("release_timestamp"))
        .and_then(Value::as_i64)
        .filter(|timestamp| *timestamp > 0);

    let thumbnail = best_thumbnail(value);
    let description = value
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|description| !description.is_empty())
        .map(|description| crate::util::truncate(description, MAX_DESCRIPTION_WIDTH));

    let live_status = value
        .get("live_status")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let live = matches!(
        live_status,
        "is_live" | "is_upcoming" | "post_live" | "was_live"
    );

    Some(Video {
        id,
        title,
        url,
        channel,
        channel_url,
        duration,
        view_count,
        timestamp,
        upload_date,
        thumbnail,
        description,
        live,
    })
}

fn best_thumbnail(value: &Value) -> Option<String> {
    if let Some(thumbnail) = value.get("thumbnail").and_then(Value::as_str) {
        if thumbnail.starts_with("http") {
            return Some(thumbnail.to_string());
        }
    }

    value
        .get("thumbnails")
        .and_then(Value::as_array)
        .and_then(|thumbnails| {
            thumbnails
                .iter()
                .filter_map(|thumbnail| {
                    let url = thumbnail.get("url").and_then(Value::as_str)?;
                    if !url.starts_with("http") {
                        return None;
                    }
                    let width = thumbnail.get("width").and_then(Value::as_u64).unwrap_or(0);
                    let height = thumbnail.get("height").and_then(Value::as_u64).unwrap_or(0);
                    Some((width.saturating_mul(height), url.to_string()))
                })
                .max_by_key(|(area, _)| *area)
                .map(|(_, url)| url)
        })
}

fn video_id_from_url(url: &str) -> Option<String> {
    if let Some(query) = url.split('?').nth(1) {
        for pair in query.split('&') {
            if let Some(value) = pair.strip_prefix("v=") {
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
    }
    if let Some(rest) = url.split("youtu.be/").nth(1) {
        let id: String = rest
            .chars()
            .take_while(|character| {
                character.is_ascii_alphanumeric() || *character == '-' || *character == '_'
            })
            .collect();
        if !id.is_empty() {
            return Some(id);
        }
    }
    None
}

fn normalize_url(url: &str) -> String {
    if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else if url.starts_with("//") {
        format!("https:{url}")
    } else if url.starts_with('/') {
        format!("https://www.youtube.com{url}")
    } else {
        format!("https://{url}")
    }
}

fn last_error_line(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| {
            if line.chars().count() > 220 {
                format!("{}…", line.chars().take(220).collect::<String>())
            } else {
                line.to_string()
            }
        })
}

pub const CACHE_SCHEMA_VERSION: u32 = 1;

fn cache_file_name(spec: &FetchSpec) -> Option<String> {
    spec.cache_dir.as_ref()?;
    let key = format!(
        "{}|{}|{}|{}|v3",
        spec.url,
        spec.limit,
        spec.page,
        spec.cookies_browser.as_deref().unwrap_or("")
    );
    Some(format!("{:016x}.json", fnv1a64(key.as_bytes())))
}

/// Cache files live directly inside the feed cache directory. Older builds
/// nested a second `feeds/` folder; reads fall back to those files.
fn cache_path(spec: &FetchSpec) -> Option<PathBuf> {
    Some(spec.cache_dir.as_ref()?.join(cache_file_name(spec)?))
}

fn legacy_cache_path(spec: &FetchSpec) -> Option<PathBuf> {
    Some(
        spec.cache_dir
            .as_ref()?
            .join("feeds")
            .join(cache_file_name(spec)?),
    )
}

fn existing_cache_path(spec: &FetchSpec) -> Option<PathBuf> {
    let current = cache_path(spec)?;
    if current.is_file() {
        return Some(current);
    }
    let legacy = legacy_cache_path(spec)?;
    legacy.is_file().then_some(legacy)
}

#[derive(Serialize)]
struct CachedFeedRef<'a> {
    schema_version: u32,
    saved_at: i64,
    data: &'a FeedData,
}

#[derive(Serialize, Deserialize)]
struct CachedFeed {
    #[serde(default)]
    schema_version: u32,
    saved_at: i64,
    data: FeedData,
}

fn read_cache(spec: &FetchSpec) -> Option<FeedData> {
    if spec.cache_ttl_secs == 0 {
        return None;
    }
    let path = existing_cache_path(spec)?;
    let bytes = std::fs::read(path).ok()?;
    let cached: CachedFeed = serde_json::from_slice(&bytes).ok()?;
    if cached.schema_version > CACHE_SCHEMA_VERSION {
        return None;
    }
    if now_unix().saturating_sub(cached.saved_at) <= spec.cache_ttl_secs as i64 {
        Some(cached.data)
    } else {
        None
    }
}

const MAX_FEED_CACHE_FILES: usize = 64;

fn write_cache(spec: &FetchSpec, data: &FeedData) {
    let Some(path) = cache_path(spec) else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let mut body = Vec::with_capacity(1024 + data.items.len() * 256);
    if serde_json::to_writer(
        &mut body,
        &CachedFeedRef {
            schema_version: CACHE_SCHEMA_VERSION,
            saved_at: now_unix(),
            data,
        },
    )
    .is_ok()
    {
        let _ = write_atomic(&path, &body);
        // Reading an older cache entry migrates it to the flat layout.
        if let Some(legacy) = legacy_cache_path(spec) {
            if legacy != path && legacy.is_file() {
                let _ = std::fs::remove_file(legacy);
            }
        }
        crate::util::prune_cache_dir(parent, MAX_FEED_CACHE_FILES);
    }
}

pub fn clear_cache(cache_dir: &Path) -> Result<()> {
    let path = cache_dir.join("feeds");
    if path.exists() {
        std::fs::remove_dir_all(&path)
            .with_context(|| format!("could not clear {}", path.display()))?;
    }
    Ok(())
}

fn cache_spec_for_feed(
    cache_dir: &Path,
    url: &str,
    limit: usize,
    page: usize,
    cookies_browser: Option<&str>,
) -> FetchSpec {
    FetchSpec {
        id: 0,
        url: url.to_string(),
        label: String::new(),
        limit,
        page,
        cookies_browser: cookies_browser.map(str::to_string),
        requires_auth: false,
        cache_dir: Some(cache_dir.to_path_buf()),
        cache_ttl_secs: 600,
        bypass_cache: false,
    }
}

/// Drop a removed video from the cached copy of a feed so revisiting it
/// before the cache expires does not bring the card back.
pub fn remove_cached_item(
    cache_dir: &Path,
    url: &str,
    limit: usize,
    page: usize,
    cookies_browser: Option<&str>,
    video_id: &str,
) {
    let spec = cache_spec_for_feed(cache_dir, url, limit, page, cookies_browser);
    let Some(path) = existing_cache_path(&spec) else {
        return;
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    let Ok(mut cached) = serde_json::from_slice::<CachedFeed>(&bytes) else {
        return;
    };
    let before = cached.data.items.len();
    cached.data.items.retain(|item| item.id != video_id);
    if cached.data.items.len() == before {
        return;
    }
    cached.schema_version = CACHE_SCHEMA_VERSION;
    if let Ok(body) = serde_json::to_vec(&cached) {
        let _ = write_atomic(&path, body);
    }
}

/// Forget a cached feed so the next visit refetches it from the source.
pub fn invalidate_cached_feed(
    cache_dir: &Path,
    url: &str,
    limit: usize,
    page: usize,
    cookies_browser: Option<&str>,
) {
    let spec = cache_spec_for_feed(cache_dir, url, limit, page, cookies_browser);
    for path in [cache_path(&spec), legacy_cache_path(&spec)]
        .into_iter()
        .flatten()
    {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_search_filters() {
        let plan = parse_search("rust programming :today");
        assert_eq!(plan.term, "rust programming");
        assert_eq!(plan.filter.as_deref(), Some("today"));
        assert_eq!(plan.sp, "EgIIAg%253D%253D");

        let plan = parse_search(":4k synthwave");
        assert_eq!(plan.term, "synthwave");
        assert_eq!(plan.filter.as_deref(), Some("4k"));

        let plan = parse_search("no filter here");
        assert_eq!(plan.term, "no filter here");
        assert_eq!(plan.filter, None);
        assert_eq!(plan.sp, DEFAULT_SEARCH_SP);
    }

    #[test]
    fn leaves_only_filter_empty() {
        let plan = parse_search(":today");
        assert!(plan.term.is_empty());
        assert_eq!(plan.filter.as_deref(), Some("today"));
    }

    #[test]
    fn missing_view_ids_only_picks_videos_without_counts() {
        let items = vec![
            Video {
                id: "a".into(),
                view_count: Some(10),
                ..Video::default()
            },
            Video {
                id: "b".into(),
                view_count: None,
                ..Video::default()
            },
            Video {
                id: "c".into(),
                view_count: Some(20),
                ..Video::default()
            },
            Video {
                id: "d".into(),
                view_count: None,
                ..Video::default()
            },
        ];
        assert_eq!(
            missing_view_ids(&items),
            vec!["b".to_string(), "d".to_string()]
        );

        assert!(
            !FetchSpec::new(0, "https://www.youtube.com/playlist?list=WL", "later")
                .wants_view_counts()
        );
        assert!(
            !FetchSpec::new(0, "https://www.youtube.com/playlist?list=LL", "liked")
                .wants_view_counts()
        );
        assert!(FetchSpec::new(
            0,
            "https://www.youtube.com/results?search_query=x",
            "search"
        )
        .wants_view_counts());
    }

    #[test]
    fn late_view_counts_patch_the_feed_cache() {
        let root = std::env::temp_dir().join(format!("utui-views-cache-{}", std::process::id()));
        let mut spec = FetchSpec::new(1, "https://example.com/feed", "test");
        spec.cache_dir = Some(root.join("cache"));
        let data = FeedData {
            title: "Test feed".into(),
            source: spec.url.clone(),
            items: vec![
                Video {
                    id: "a".into(),
                    view_count: None,
                    ..Video::default()
                },
                Video {
                    id: "b".into(),
                    view_count: None,
                    ..Video::default()
                },
            ],
            fetched_at: now_unix(),
        };
        write_cache(&spec, &data);

        update_cached_views(&spec, &[("a".into(), 42)]);

        let cached = read_cache(&spec).expect("cache entry");
        assert_eq!(cached.items[0].view_count, Some(42));
        assert_eq!(cached.items[1].view_count, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn single_video_roots_become_one_entry() {
        let root = json!({"id": "solo", "title": "Only video"});
        let items = extract_items(&root, 50);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "solo");
        assert_eq!(items[0].title, "Only video");
    }

    #[test]
    fn descriptions_are_clipped_to_the_details_prefix() {
        let long = "x".repeat(4_000);
        let root = json!({
            "entries": [
                {"id": "long", "title": "Long", "description": long},
                {"id": "short", "title": "Short", "description": "tiny"}
            ]
        });
        let items = extract_items(&root, 10);
        let stored = items[0].description.as_deref().expect("description kept");
        assert!(
            stored.chars().count() <= MAX_DESCRIPTION_WIDTH + 1,
            "stored {} chars, cap is {}",
            stored.chars().count(),
            MAX_DESCRIPTION_WIDTH
        );
        assert_eq!(items[1].description.as_deref(), Some("tiny"));
    }

    #[test]
    fn builds_encoded_search_url() {
        let url = build_search_url("rust & lofi", DEFAULT_SEARCH_SP);
        assert!(url.contains("rust%20%26%20lofi"));
        assert!(url.contains(DEFAULT_SEARCH_SP));
    }

    #[test]
    fn extracts_flat_playlist() {
        let root = json!({
            "title": "Demo",
            "entries": [
                {
                    "id": "abc123",
                    "title": "A video",
                    "url": "https://www.youtube.com/watch?v=abc123",
                    "duration": 62.0,
                    "view_count": 1200,
                    "channel": "A channel",
                    "channel_url": "/channel/UC123",
                    "thumbnails": [
                        {"url": "https://example.com/small.jpg", "width": 120, "height": 90},
                        {"url": "https://example.com/large.jpg", "width": 1280, "height": 720}
                    ]
                },
                {"id": "abc123", "title": "duplicate"},
                {"id": "def456", "title": ""}
            ]
        });
        let items = extract_items(&root, 50);
        assert_eq!(items.len(), 2, "the untitled card is kept");
        assert_eq!(items[0].duration, Some(62));
        assert_eq!(items[0].view_count, Some(1200));
        assert_eq!(
            items[0].channel_url.as_deref(),
            Some("https://www.youtube.com/channel/UC123")
        );
        assert_eq!(
            items[0].thumbnail.as_deref(),
            Some("https://example.com/large.jpg")
        );
        assert_eq!(items[1].id, "def456");
        assert_eq!(items[1].title, "[Private video]");
    }

    #[test]
    fn keeps_private_playlist_videos_that_have_no_title() {
        let root = json!({
            "title": "BACKSTREET ROOKIE ALL EPISODES",
            "entries": [
                {"id": "priv0000001", "title": null, "url": "https://www.youtube.com/watch?v=priv0000001"},
                {"id": "priv0000002", "title": "   "},
                {"id": "public00001", "title": "Public video"}
            ]
        });
        let items = extract_items(&root, 10);
        assert_eq!(items.len(), 3, "private entries must not be dropped");
        assert_eq!(items[0].id, "priv0000001");
        assert_eq!(items[0].title, "[Private video]");
        assert_eq!(items[0].url, "https://www.youtube.com/watch?v=priv0000001");
        assert_eq!(items[1].id, "priv0000002");
        assert_eq!(items[1].title, "[Private video]");
        assert_eq!(items[2].title, "Public video");
    }

    #[test]
    fn fills_channel_from_playlist_root() {
        let root = json!({
            "title": "Channel",
            "channel": "Root Channel",
            "channel_url": "https://www.youtube.com/channel/UCROOT",
            "entries": [{"id": "x", "title": "Video"}]
        });
        let items = extract_items(&root, 10);
        assert_eq!(items[0].channel, "Root Channel");
        assert_eq!(
            items[0].channel_url.as_deref(),
            Some("https://www.youtube.com/channel/UCROOT")
        );
    }

    #[test]
    fn cache_files_live_flat_and_legacy_nested_files_still_load() {
        let root = std::env::temp_dir().join(format!("utui-yt-flat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut spec = FetchSpec::new(1, "https://example.com/feed", "test");
        spec.cache_dir = Some(root.clone());
        let path = cache_path(&spec).unwrap();
        assert_eq!(
            path.parent(),
            Some(root.as_path()),
            "no nested feeds/ folder"
        );

        let legacy = legacy_cache_path(&spec).unwrap();
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        let data = FeedData {
            title: "Old".into(),
            source: spec.url.clone(),
            items: vec![Video {
                id: "a".into(),
                ..Video::default()
            }],
            fetched_at: 1,
        };
        let bytes = serde_json::to_vec(&CachedFeedRef {
            schema_version: CACHE_SCHEMA_VERSION,
            saved_at: now_unix(),
            data: &data,
        })
        .unwrap();
        std::fs::write(&legacy, bytes).unwrap();

        let cached = read_cache(&spec).expect("legacy cache is read");
        assert_eq!(cached.items[0].id, "a");
        write_cache(&spec, &cached);
        assert!(path.is_file(), "rewrites use the flat path");
        assert!(!legacy.exists(), "legacy duplicate is cleaned up");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn placeholder_titles_are_marked_unavailable() {
        let private = Video {
            title: "[Private video]".into(),
            ..Video::default()
        };
        let deleted = Video {
            title: "[Deleted video]".into(),
            ..Video::default()
        };
        let normal = Video {
            title: "Normal".into(),
            ..Video::default()
        };
        assert!(private.is_unavailable());
        assert!(deleted.is_unavailable());
        assert!(!normal.is_unavailable());
    }

    #[test]
    fn page_windows_are_contiguous_yt_x_style() {
        assert_eq!(playlist_window(1, 30), (1, 30));
        assert_eq!(playlist_window(2, 30), (31, 60));
        assert_eq!(playlist_window(3, 30), (61, 90));
        assert_eq!(playlist_window(2, 0), (2, 2));
    }

    #[test]
    fn cache_key_differs_per_page() {
        let mut spec = FetchSpec::new(1, "https://www.youtube.com/playlist?list=WL", "Watch Later");
        spec.limit = 30;
        spec.cache_dir = Some(std::path::PathBuf::from("/tmp/utui-cache-test"));
        let page1 = cache_path(&spec);
        spec.page = 2;
        let page2 = cache_path(&spec);
        assert_ne!(page1, page2, "pages must not share a cache file");
        spec.page = 1;
        assert_eq!(page1, cache_path(&spec), "page 1 key is stable");
    }

    #[test]
    fn removes_an_item_from_a_cached_feed_and_can_invalidate_it() {
        let root = std::env::temp_dir().join(format!("utui-yt-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut spec = FetchSpec::new(1, "https://www.youtube.com/playlist?list=WL", "Watch Later");
        spec.limit = 72;
        spec.cache_dir = Some(root.clone());
        spec.cookies_browser = Some("firefox".into());
        let video = |id: &str| Video {
            id: id.to_string(),
            ..Video::default()
        };
        let data = FeedData {
            title: "Watch Later".into(),
            source: spec.url.clone(),
            items: vec![video("a"), video("b"), video("c")],
            fetched_at: 42,
        };
        write_cache(&spec, &data);

        remove_cached_item(
            &root,
            &spec.url,
            spec.limit,
            spec.page,
            Some("firefox"),
            "b",
        );
        let cached = read_cache(&spec).expect("feed is still cached");
        assert_eq!(
            cached
                .items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "c"]
        );
        assert_eq!(cached.fetched_at, 42, "removal keeps the feed timestamp");

        invalidate_cached_feed(&root, &spec.url, spec.limit, spec.page, Some("firefox"));
        assert!(read_cache(&spec).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
