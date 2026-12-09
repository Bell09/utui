//! Account sync: real likes and Watch Later writes against YouTube.
//!
//! Utui signs YouTube's logged-in web API (innertube) requests the way the
//! web client does — SAPISIDHASH over the browser's session cookies — and
//! sends them with `reqwest`. The one thing borrowed from yt-dlp is the
//! cookie jar: yt-dlp already understands every browser, profile and keyring
//! (the same `--cookies-from-browser` spec the feeds use), so each action asks
//! `yt-dlp` to export the jar into a private temporary directory, keeps the
//! YouTube cookies in memory, and deletes the export right away.

use anyhow::{anyhow, bail, Result};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fmt::{self, Write as _};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::process::Command;

const ORIGIN: &str = "https://www.youtube.com";
const CLIENT_FALLBACK_KEY: &str = "AIzaSyAO_FJ2SlqU8Q4STEHLGCilw_Y9_11qcW8";
const CLIENT_FALLBACK_VERSION: &str = "2.20260101.00.00";
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:140.0) Gecko/20100101 Firefox/140.0";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Keyrings can sit on an unlock prompt, so the export gets real runway.
const COOKIE_EXPORT_TIMEOUT: Duration = Duration::from_secs(60);
/// The web client version barely moves; one front-page fetch serves a session.
const WEB_CLIENT_TTL: Duration = Duration::from_secs(60 * 60);
/// What yt-dlp is asked to "download" for the export. No extractor claims it
/// and the generic one rejects the scheme locally, so nothing touches the
/// network; yt-dlp still loads the browser cookies and saves the jar on exit.
const EXPORT_URL: &str = "utui-cookie-export:";
const NOT_SIGNED_IN: &str = "not signed in: no SAPISID cookie found in the browser jar";

#[derive(Debug, Clone, PartialEq)]
pub enum SyncAction {
    Like { video_id: String, on: bool },
    WatchLater { video_id: String, add: bool },
}

impl SyncAction {
    fn video_id(&self) -> &str {
        match self {
            Self::Like { video_id, .. } | Self::WatchLater { video_id, .. } => video_id,
        }
    }

    /// The innertube endpoint and request body (minus the client context).
    fn request(&self) -> (&'static str, Value) {
        match self {
            Self::Like { video_id, on } => (
                if *on { "like/like" } else { "like/removelike" },
                json!({ "target": { "videoId": video_id } }),
            ),
            Self::WatchLater { video_id, add } => {
                let edit = if *add {
                    json!({
                        "action": "ACTION_ADD_VIDEO",
                        "addedVideoId": video_id,
                        "actionSource": "ACTION_SOURCE_WATCH_LATER",
                    })
                } else {
                    json!({
                        "action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID",
                        "removedVideoId": video_id,
                    })
                };
                (
                    "browse/edit_playlist",
                    json!({ "playlistId": "WL", "actions": [edit] }),
                )
            }
        }
    }

    /// Decide whether YouTube accepted the action from its response body.
    fn check(&self, response: &Value) -> Result<()> {
        let status = response.get("status").and_then(Value::as_str);
        match self {
            Self::Like { .. } => {
                if status.unwrap_or("").starts_with("STATUS_FAIL") {
                    bail!(
                        "YouTube rejected the like action: {}",
                        prefix(&response.to_string(), 200)
                    );
                }
            }
            Self::WatchLater { .. } => {
                if status != Some("STATUS_SUCCEEDED") {
                    bail!(
                        "unexpected edit_playlist response: {}",
                        prefix(&response.to_string(), 200)
                    );
                }
            }
        }
        Ok(())
    }

    fn summary(&self) -> String {
        match self {
            Self::Like { on, .. } => format!("like {}", if *on { "on" } else { "off" }),
            Self::WatchLater { add, .. } => {
                format!("watchlater {}", if *add { "add" } else { "remove" })
            }
        }
    }
}

/// Outcome of the offline session check: whether the browser's cookie jar
/// carries a signed-in YouTube session.
#[derive(Debug, Clone, PartialEq)]
pub enum Session {
    /// A YouTube session (SAPISID cookie) was found in the jar.
    SignedIn,
    /// Cookies read fine, but there is no YouTube session in them.
    SignedOut(String),
    /// The jar could not be read (locked profile, yt-dlp missing, …).
    Unknown(String),
}

/// Read the cookie jar offline (no network) and classify the session.
///
/// A failure to *read* is deliberately not the same as being signed out:
/// a locked Chrome database or a missing `yt-dlp` says nothing about the
/// account state.
pub async fn session_check(browser: &str) -> Session {
    match read_credentials(browser).await {
        Ok(_) => Session::SignedIn,
        Err(Access::SignedOut) => Session::SignedOut(NOT_SIGNED_IN.to_string()),
        Err(error) => Session::Unknown(error.to_string()),
    }
}

/// The signed-in account's display name for the header, or `None` when it
/// cannot be read (signed out, offline, unreadable jar). Never fails the
/// caller: the name is decoration, the app works without it.
pub async fn account_name(browser: &str) -> Option<String> {
    let credentials = read_credentials(browser).await.ok()?;
    let body = Api::youtube()
        .post(&credentials, "account/account_menu", json!({}))
        .await
        .ok()?;
    let document: Doc = serde_json::from_str(&body).ok()?;
    find_account_name(&document)
}

/// Run one sync action and return the success summary.
pub async fn run(action: &SyncAction, browser: &str) -> Result<String> {
    if !is_video_id(action.video_id()) {
        bail!("not a video id: {:?}", action.video_id());
    }
    let credentials = read_credentials(browser).await?;
    perform(Api::youtube(), &credentials, action).await
}

async fn perform(api: &Api, credentials: &Credentials, action: &SyncAction) -> Result<String> {
    let (path, body) = action.request();
    let text = api.post(credentials, path, body).await?;
    let response: Value = if text.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&text)
            .map_err(|error| anyhow!("YouTube returned invalid JSON: {error}"))?
    };
    action.check(&response)?;
    Ok(action.summary())
}

fn is_video_id(id: &str) -> bool {
    (5..=20).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// First `max` characters of `text` (never splits a UTF-8 sequence).
fn prefix(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

// ── cookies ────────────────────────────────────────────────────────────────

/// Why no usable session was obtained from the browser.
#[derive(Debug)]
enum Access {
    SignedOut,
    Unreadable(String),
}

impl fmt::Display for Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SignedOut => f.write_str(NOT_SIGNED_IN),
            Self::Unreadable(reason) => write!(f, "could not read browser cookies: {reason}"),
        }
    }
}

impl std::error::Error for Access {}

/// One line of a Netscape cookie file. `Debug` hides the value on purpose:
/// these are session credentials and must never reach a log or a toast.
struct Cookie {
    domain: String,
    include_subdomains: bool,
    path: String,
    /// Unix seconds; `0` marks a session cookie.
    expires: u64,
    name: String,
    value: String,
}

impl fmt::Debug for Cookie {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cookie")
            .field("domain", &self.domain)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Cookie {
    /// Would a cookie jar send this cookie to `host` for a request to `path`?
    fn applies_to(&self, host: &str, path: &str, now: u64) -> bool {
        if self.expires != 0 && self.expires <= now {
            return false;
        }
        let domain = self.domain.trim_start_matches('.').to_ascii_lowercase();
        let host = host.to_ascii_lowercase();
        let subdomains = self.include_subdomains || self.domain.starts_with('.');
        let domain_ok = host == domain
            || (subdomains
                && host
                    .strip_suffix(&domain)
                    .is_some_and(|rest| rest.ends_with('.')));
        let cookie_path = if self.path.is_empty() {
            "/"
        } else {
            &self.path
        };
        let path_ok = path == cookie_path
            || (path.starts_with(cookie_path)
                && (cookie_path.ends_with('/') || path[cookie_path.len()..].starts_with('/')));
        domain_ok && path_ok
    }
}

fn parse_cookie_line(line: &str) -> Option<Cookie> {
    // yt-dlp marks HttpOnly cookies with a comment-looking prefix.
    let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let mut fields = line.splitn(7, '\t');
    let domain = fields.next()?;
    let include_subdomains = fields.next()?.eq_ignore_ascii_case("TRUE");
    let path = fields.next()?;
    let _secure = fields.next()?;
    let expires = fields.next()?.trim().parse().unwrap_or(0);
    let name = fields.next()?;
    let value = fields.next().unwrap_or("");
    if name.is_empty() {
        return None;
    }
    Some(Cookie {
        domain: domain.to_string(),
        include_subdomains,
        path: path.to_string(),
        expires,
        name: name.to_string(),
        value: value.to_string(),
    })
}

/// The three cookies a SAPISIDHASH is derived from; the first of each wins.
#[derive(Default)]
struct Sids {
    sapisid: Option<String>,
    one_p: Option<String>,
    three_p: Option<String>,
}

impl Sids {
    fn from_cookies(cookies: &[Cookie]) -> Self {
        let mut sids = Self::default();
        for cookie in cookies.iter().filter(|cookie| !cookie.value.is_empty()) {
            let slot = match cookie.name.as_str() {
                "SAPISID" => &mut sids.sapisid,
                "__Secure-1PAPISID" => &mut sids.one_p,
                "__Secure-3PAPISID" => &mut sids.three_p,
                _ => continue,
            };
            slot.get_or_insert_with(|| cookie.value.clone());
        }
        sids
    }

    fn is_empty(&self) -> bool {
        self.sapisid.is_none() && self.one_p.is_none() && self.three_p.is_none()
    }
}

/// The YouTube cookies of a signed-in browser session, held in memory only.
struct Credentials {
    cookies: Vec<Cookie>,
    sids: Sids,
}

impl Credentials {
    /// `None` when the jar has no YouTube session. Cookies of every other
    /// site are dropped here: nothing else in the jar is ever needed.
    fn from_jar(cookies: Vec<Cookie>) -> Option<Self> {
        let cookies: Vec<Cookie> = cookies
            .into_iter()
            .filter(|cookie| cookie.domain.contains("youtube.com"))
            .collect();
        let sids = Sids::from_cookies(&cookies);
        (!sids.is_empty()).then_some(Self { cookies, sids })
    }

    /// The `Cookie` header a browser would send to `host` for `path`.
    fn cookie_header(&self, host: &str, path: &str, now: u64) -> String {
        let mut pairs: Vec<String> = Vec::new();
        for cookie in &self.cookies {
            if cookie.applies_to(host, path, now) {
                let pair = format!("{}={}", cookie.name, cookie.value);
                if !pairs.contains(&pair) {
                    pairs.push(pair);
                }
            }
        }
        pairs.join("; ")
    }
}

fn sha1_hex(input: &str) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, input.as_bytes());
    digest
        .as_ref()
        .iter()
        .fold(String::with_capacity(40), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Mirror yt-dlp's YouTube SAPISIDHASH construction.
fn authorization(sids: &Sids, now: u64, origin: &str) -> String {
    let primary = sids.sapisid.as_ref().or(sids.three_p.as_ref());
    let mut entries: Vec<(&str, &String)> = Vec::new();
    if let Some(sid) = primary {
        entries.push(("SAPISIDHASH", sid));
    }
    if let Some(sid) = &sids.one_p {
        entries.push(("SAPISID1PHASH", sid));
    }
    if let Some(sid) = &sids.three_p {
        entries.push(("SAPISID3PHASH", sid));
    }
    entries
        .iter()
        .map(|(scheme, sid)| {
            format!(
                "{scheme} {now}_{}",
                sha1_hex(&format!("{now} {sid} {origin}"))
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// A fresh directory only this user can enter, removed when dropped (also
/// when the owning task is aborted mid-export).
struct PrivateDir(PathBuf);

impl PrivateDir {
    fn create() -> io::Result<Self> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        // $XDG_RUNTIME_DIR is a per-user tmpfs on most Linux desktops, so the
        // export normally never reaches persistent storage.
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute() && dir.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.subsec_nanos());
        for _ in 0..16 {
            let serial = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!(
                "utui-cookies-{}-{nanos}-{serial}",
                std::process::id()
            ));
            // Exclusive creation: an existing path (or a planted symlink)
            // makes this fail instead of being adopted.
            match create_private_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no unused temporary directory name",
        ))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::DirBuilder::new().create(path)
}

async fn read_credentials(browser: &str) -> Result<Credentials, Access> {
    read_credentials_with(OsStr::new("yt-dlp"), browser, COOKIE_EXPORT_TIMEOUT).await
}

/// Have `program` (yt-dlp) export the browser's cookies and keep the YouTube
/// ones. The export "download" always fails by design, so the exit status says
/// nothing: the saved jar is the result, and its absence is the failure.
async fn read_credentials_with(
    program: &OsStr,
    browser: &str,
    limit: Duration,
) -> Result<Credentials, Access> {
    let dir = PrivateDir::create().map_err(|error| {
        Access::Unreadable(format!(
            "could not create a private temp directory: {error}"
        ))
    })?;
    let jar = dir.path().join("cookies.txt");

    let mut command = Command::new(program);
    command
        .arg("--ignore-config")
        .arg("--cookies-from-browser")
        .arg(browser)
        .arg("--cookies")
        .arg(&jar)
        .arg("--")
        .arg(EXPORT_URL)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    // A freshly written yt-dlp (a package upgrade, or a test helper) can be
    // momentarily busy: the kernel refuses to exec a file another process
    // still has open for writing. That clears in milliseconds, so try again
    // instead of claiming yt-dlp is missing.
    let mut attempts = 0u32;
    let output = loop {
        match tokio::time::timeout(limit, command.output()).await {
            Err(_) => {
                return Err(Access::Unreadable(format!(
                    "yt-dlp took longer than {} seconds (is a keyring waiting to be unlocked?)",
                    limit.as_secs()
                )))
            }
            Ok(Err(error)) if text_file_busy(&error) && attempts < 4 => {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(25 * u64::from(attempts))).await;
            }
            Ok(Err(error)) => {
                return Err(Access::Unreadable(format!(
                    "could not run yt-dlp (is it installed and on PATH?): {error}"
                )))
            }
            Ok(Ok(output)) => break output,
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    let Ok(bytes) = tokio::fs::read(&jar).await else {
        return Err(Access::Unreadable(failure_reason(&stderr)));
    };
    match Credentials::from_jar(parse_cookie_jar(&String::from_utf8_lossy(&bytes))) {
        Some(credentials) => Ok(credentials),
        // A jar without a session only means "signed out" if yt-dlp really
        // read the browser (it says "Extracted N cookies"); an untouched jar
        // would otherwise be misread as a signed-out account.
        None if stdout.contains("Extracted") => Err(Access::SignedOut),
        None => Err(Access::Unreadable(
            "yt-dlp finished without reading the browser's cookies".to_string(),
        )),
    }
}

/// `ETXTBSY`: the program is open for writing somewhere (package upgrades
/// swap binaries like this). Only Unix has the error; elsewhere it is never
/// the reason a spawn failed.
#[cfg(unix)]
fn text_file_busy(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ETXTBSY)
}

#[cfg(not(unix))]
fn text_file_busy(_: &io::Error) -> bool {
    false
}

fn parse_cookie_jar(text: &str) -> Vec<Cookie> {
    text.lines().filter_map(parse_cookie_line).collect()
}

/// The reason yt-dlp gave for not producing a jar, from its stderr.
fn failure_reason(stderr: &str) -> String {
    let lines = || {
        stderr
            .lines()
            .rev()
            .map(str::trim)
            .filter(|line| !line.is_empty())
    };
    lines()
        .find_map(|line| line.strip_prefix("ERROR:"))
        .or_else(|| {
            lines().find_map(|line| line.split_once("yt-dlp: error:").map(|(_, rest)| rest))
        })
        .or_else(|| lines().next())
        .map_or_else(
            || "yt-dlp reported no reason".to_string(),
            |reason| reason.trim().to_string(),
        )
}

// ── innertube ──────────────────────────────────────────────────────────────

#[derive(Clone)]
struct WebClient {
    key: String,
    version: String,
}

/// An innertube endpoint root plus its cached web-client identity.
struct Api {
    origin: String,
    host: String,
    web_client: Mutex<Option<(Instant, WebClient)>>,
}

impl Api {
    fn new(origin: &str) -> Self {
        let host = reqwest::Url::parse(origin)
            .ok()
            .and_then(|url| url.host_str().map(str::to_string))
            .unwrap_or_default();
        Self {
            origin: origin.to_string(),
            host,
            web_client: Mutex::new(None),
        }
    }

    fn youtube() -> &'static Self {
        static API: OnceLock<Api> = OnceLock::new();
        API.get_or_init(|| Api::new(ORIGIN))
    }

    /// Live clientVersion / INNERTUBE key from the web front page, falling
    /// back to baked-in values when the page cannot be read.
    async fn web_client(&self, credentials: &Credentials) -> WebClient {
        let cached = {
            let slot = self
                .web_client
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            slot.as_ref()
                .filter(|(fetched, _)| fetched.elapsed() < WEB_CLIENT_TTL)
                .map(|(_, client)| client.clone())
        };
        if let Some(client) = cached {
            return client;
        }
        match self.fetch_web_client(credentials).await {
            Some(client) => {
                let mut slot = self
                    .web_client
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                *slot = Some((Instant::now(), client.clone()));
                client
            }
            None => WebClient {
                key: CLIENT_FALLBACK_KEY.to_string(),
                version: CLIENT_FALLBACK_VERSION.to_string(),
            },
        }
    }

    async fn fetch_web_client(&self, credentials: &Credentials) -> Option<WebClient> {
        let mut request = http().ok()?.get(format!("{}/", self.origin));
        let cookies = credentials.cookie_header(&self.host, "/", unix_now());
        if !cookies.is_empty() {
            request = request.header(reqwest::header::COOKIE, cookies);
        }
        let response = request.send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let body = response.bytes().await.ok()?;
        parse_web_client(&String::from_utf8_lossy(&body))
    }

    /// POST one innertube call with the WEB client's request context.
    ///
    /// Every call needs the context, and playlist edits in particular are
    /// refused with FAILED_PRECONDITION without it — the failure that made
    /// Watch Later removals bounce before.
    async fn post(&self, credentials: &Credentials, path: &str, body: Value) -> Result<String> {
        let client = http()?;
        let web = self.web_client(credentials).await;
        let now = unix_now();
        let request_path = format!("/youtubei/v1/{path}");
        let url = format!(
            "{}{request_path}?prettyPrint=false&key={}",
            self.origin,
            urlencoding::encode(&web.key)
        );

        let mut payload = json!({
            "context": {
                "client": { "clientName": "WEB", "clientVersion": web.version, "hl": "en" },
                "user": { "lockedSafetyMode": false },
                "request": { "useSsl": true },
            }
        });
        if let (Some(map), Value::Object(extra)) = (payload.as_object_mut(), body) {
            map.extend(extra);
        }

        let mut request = client
            .post(url)
            .header("Content-Type", "application/json")
            .header("X-Goog-Api-Format-Version", "2")
            .header("X-Youtube-Client-Name", "1")
            .header("X-Youtube-Client-Version", &web.version)
            .header("X-Origin", &self.origin)
            .header("X-Goog-AuthUser", "0")
            .header("Origin", &self.origin)
            .header("Referer", format!("{}/", self.origin))
            .header(
                "Authorization",
                authorization(&credentials.sids, now, &self.origin),
            );
        let cookies = credentials.cookie_header(&self.host, &request_path, now);
        if !cookies.is_empty() {
            request = request.header(reqwest::header::COOKIE, cookies);
        }

        let response = request
            .body(payload.to_string())
            .send()
            .await
            .map_err(|error| anyhow!(describe(error)))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| anyhow!(describe(error)))?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if !status.is_success() {
            bail!(
                "HTTP Error {}: {}: {}",
                status.as_u16(),
                status.canonical_reason().unwrap_or_default(),
                prefix(&text, 200)
            );
        }
        Ok(text)
    }
}

/// One HTTP client for every sync call, so later actions reuse its pool.
fn http() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::ACCEPT_LANGUAGE,
        reqwest::header::HeaderValue::from_static("en-US,en;q=0.5"),
    );
    let built = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .default_headers(headers)
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| anyhow!("could not build HTTP client: {}", describe(error)))?;
    Ok(CLIENT.get_or_init(|| built))
}

/// Flatten a reqwest error and its causes into one line, without the request
/// URL (which carries the API key as a query parameter).
fn describe(error: reqwest::Error) -> String {
    let error = error.without_url();
    let mut text = error.to_string();
    let mut source = std::error::Error::source(&error);
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text
}

fn parse_web_client(body: &str) -> Option<WebClient> {
    let key = quoted_value(body, "INNERTUBE_API_KEY", |value| !value.is_empty())?;
    let version = quoted_value(body, "clientVersion", |value| {
        !value.is_empty()
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
    })?;
    Some(WebClient {
        key: key.to_string(),
        version: version.to_string(),
    })
}

/// First `"name" : "value"` pair in `body` whose value passes `valid`.
fn quoted_value<'a>(body: &'a str, name: &str, valid: impl Fn(&str) -> bool) -> Option<&'a str> {
    let needle = format!("\"{name}\"");
    let mut from = 0;
    while let Some(found) = body[from..].find(&needle) {
        from += found + needle.len();
        let Some(rest) = body[from..].trim_start().strip_prefix(':') else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('"') else {
            continue;
        };
        let Some(end) = rest.find('"') else {
            continue;
        };
        if valid(&rest[..end]) {
            return Some(&rest[..end]);
        }
    }
    None
}

// ── account name ───────────────────────────────────────────────────────────

/// JSON that keeps object fields in document order. `serde_json::Value`
/// sorts them, which would change which `accountName` is "first".
enum Doc {
    Object(Vec<(String, Doc)>),
    Array(Vec<Doc>),
    Text(String),
    Other,
}

impl<'de> Deserialize<'de> for Doc {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct DocVisitor;

        impl<'de> Visitor<'de> for DocVisitor {
            type Value = Doc;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("any JSON value")
            }

            fn visit_str<E>(self, value: &str) -> Result<Doc, E> {
                Ok(Doc::Text(value.to_string()))
            }

            fn visit_bool<E>(self, _: bool) -> Result<Doc, E> {
                Ok(Doc::Other)
            }

            fn visit_i64<E>(self, _: i64) -> Result<Doc, E> {
                Ok(Doc::Other)
            }

            fn visit_u64<E>(self, _: u64) -> Result<Doc, E> {
                Ok(Doc::Other)
            }

            fn visit_f64<E>(self, _: f64) -> Result<Doc, E> {
                Ok(Doc::Other)
            }

            fn visit_unit<E>(self) -> Result<Doc, E> {
                Ok(Doc::Other)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Doc, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Doc::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Doc, A::Error> {
                let mut fields = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    fields.push(entry);
                }
                Ok(Doc::Object(fields))
            }
        }

        deserializer.deserialize_any(DocVisitor)
    }
}

fn field<'a>(fields: &'a [(String, Doc)], name: &str) -> Option<&'a Doc> {
    fields
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value)
}

/// Recursive search for the signed-in account's display name.
///
/// account_menu nests it in a few shapes across client versions: a plain
/// string, or a `runs` list. Mirror ytmtui and take the first hit.
fn find_account_name(document: &Doc) -> Option<String> {
    match document {
        Doc::Object(fields) => {
            match field(fields, "accountName") {
                Some(Doc::Text(name)) if !name.is_empty() => return Some(name.clone()),
                Some(Doc::Object(name)) => {
                    if let Some(Doc::Array(runs)) = field(name, "runs") {
                        if let Some(Doc::Object(first)) = runs.first() {
                            if let Some(Doc::Text(text)) = field(first, "text") {
                                if !text.is_empty() {
                                    return Some(text.clone());
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
            fields
                .iter()
                .find_map(|(_, child)| find_account_name(child))
        }
        Doc::Array(items) => items.iter().find_map(find_account_name),
        Doc::Text(_) | Doc::Other => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn cookie(domain: &str, name: &str, value: &str) -> Cookie {
        Cookie {
            domain: domain.to_string(),
            include_subdomains: true,
            path: "/".to_string(),
            expires: 0,
            name: name.to_string(),
            value: value.to_string(),
        }
    }

    fn sids(sapisid: Option<&str>, one_p: Option<&str>, three_p: Option<&str>) -> Sids {
        Sids {
            sapisid: sapisid.map(str::to_string),
            one_p: one_p.map(str::to_string),
            three_p: three_p.map(str::to_string),
        }
    }

    #[test]
    fn sha1_matches_the_known_vector() {
        assert_eq!(sha1_hex("abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    /// Expected strings come from running the original sync.py helper's
    /// `authorization()` with now = 1700000000.
    #[test]
    fn authorization_matches_the_python_helper() {
        let now = 1_700_000_000;
        assert_eq!(
            authorization(
                &sids(Some("sap"), Some("onep"), Some("threep")),
                now,
                ORIGIN
            ),
            "SAPISIDHASH 1700000000_296453377efedeefa95e96dccae831344ae92830 \
             SAPISID1PHASH 1700000000_adb2dc6abc0b80875a698fd1aabb97220c1d9e51 \
             SAPISID3PHASH 1700000000_0541f92aea9ddd16d02d9ed86e62c1b39af40ebb"
        );
        // Without SAPISID the 3P value stands in for the primary scheme.
        assert_eq!(
            authorization(&sids(None, None, Some("threep")), now, ORIGIN),
            "SAPISIDHASH 1700000000_0541f92aea9ddd16d02d9ed86e62c1b39af40ebb \
             SAPISID3PHASH 1700000000_0541f92aea9ddd16d02d9ed86e62c1b39af40ebb"
        );
        assert_eq!(
            authorization(&sids(None, Some("onep"), None), now, ORIGIN),
            "SAPISID1PHASH 1700000000_adb2dc6abc0b80875a698fd1aabb97220c1d9e51"
        );
        assert_eq!(authorization(&sids(None, None, None), now, ORIGIN), "");
    }

    #[test]
    fn video_ids_are_validated() {
        assert!(is_video_id("dQw4w9WgXcQ"));
        assert!(is_video_id("a-b_c"));
        assert!(!is_video_id("abcd"));
        assert!(!is_video_id(&"a".repeat(21)));
        assert!(!is_video_id("has space1"));
        assert!(!is_video_id("../../etc"));
        assert!(!is_video_id("éééééé"));
    }

    #[test]
    fn actions_build_the_requests_the_python_helper_sent() {
        let like = |on| SyncAction::Like {
            video_id: "abcde12345".into(),
            on,
        };
        assert_eq!(
            like(true).request(),
            ("like/like", json!({"target": {"videoId": "abcde12345"}}))
        );
        assert_eq!(like(false).request().0, "like/removelike");

        let later = |add| SyncAction::WatchLater {
            video_id: "abcde12345".into(),
            add,
        };
        assert_eq!(
            later(true).request(),
            (
                "browse/edit_playlist",
                json!({"playlistId": "WL", "actions": [{
                    "action": "ACTION_ADD_VIDEO",
                    "addedVideoId": "abcde12345",
                    "actionSource": "ACTION_SOURCE_WATCH_LATER",
                }]})
            )
        );
        assert_eq!(
            later(false).request().1,
            json!({"playlistId": "WL", "actions": [{
                "action": "ACTION_REMOVE_VIDEO_BY_VIDEO_ID",
                "removedVideoId": "abcde12345",
            }]})
        );
        assert_eq!(like(true).summary(), "like on");
        assert_eq!(like(false).summary(), "like off");
        assert_eq!(later(true).summary(), "watchlater add");
        assert_eq!(later(false).summary(), "watchlater remove");
    }

    #[test]
    fn responses_are_judged_per_action() {
        let like = SyncAction::Like {
            video_id: "abcde12345".into(),
            on: true,
        };
        assert!(like.check(&json!({"responseContext": {}})).is_ok());
        let err = like.check(&json!({"status": "STATUS_FAILED"})).unwrap_err();
        assert!(err
            .to_string()
            .starts_with("YouTube rejected the like action"));

        let later = SyncAction::WatchLater {
            video_id: "abcde12345".into(),
            add: false,
        };
        assert!(later.check(&json!({"status": "STATUS_SUCCEEDED"})).is_ok());
        let err = later
            .check(&json!({"status": "STATUS_FAILED"}))
            .unwrap_err();
        assert!(err
            .to_string()
            .starts_with("unexpected edit_playlist response"));
        assert!(later.check(&json!({})).is_err());
    }

    #[test]
    fn cookie_jar_lines_are_parsed() {
        let jar = "# Netscape HTTP Cookie File\n\
                   # This file is generated by yt-dlp.  Do not edit.\n\
                   \n\
                   #HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t4102444800\tSAPISID\tsap\n\
                   .youtube.com\tTRUE\t/\tFALSE\t0\tPREF\tf6=40000000\n\
                   .youtube.com\tTRUE\t/\tFALSE\t0\tEMPTY\t\n\
                   .youtube.com\tTRUE\t/\tFALSE\t0\tNOVALUE\n\
                   broken line without tabs\n";
        let cookies = parse_cookie_jar(jar);
        let names: Vec<&str> = cookies.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["SAPISID", "PREF", "EMPTY", "NOVALUE"]);
        assert_eq!(cookies[0].domain, ".youtube.com");
        assert_eq!(cookies[0].value, "sap");
        assert_eq!(cookies[0].expires, 4_102_444_800);
        assert_eq!(cookies[1].expires, 0);
        assert_eq!(cookies[2].value, "");
    }

    #[test]
    fn cookies_apply_by_domain_path_and_expiry() {
        let now = 1_700_000_000;
        let wide = cookie(".youtube.com", "A", "1");
        assert!(wide.applies_to("www.youtube.com", "/youtubei/v1/like/like", now));
        assert!(wide.applies_to("youtube.com", "/", now));
        assert!(!wide.applies_to("notyoutube.com", "/", now));
        assert!(!wide.applies_to("youtube.com.evil.test", "/", now));

        let host_only = Cookie {
            include_subdomains: false,
            domain: "www.youtube.com".into(),
            ..cookie("", "B", "1")
        };
        assert!(host_only.applies_to("www.youtube.com", "/", now));
        assert!(!host_only.applies_to("m.youtube.com", "/", now));

        let scoped = Cookie {
            path: "/youtubei".into(),
            ..cookie(".youtube.com", "C", "1")
        };
        assert!(scoped.applies_to("www.youtube.com", "/youtubei/v1/x", now));
        assert!(!scoped.applies_to("www.youtube.com", "/", now));
        assert!(!scoped.applies_to("www.youtube.com", "/youtubeiX", now));

        let expired = Cookie {
            expires: now - 1,
            ..cookie(".youtube.com", "D", "1")
        };
        assert!(!expired.applies_to("www.youtube.com", "/", now));
        let live = Cookie {
            expires: now + 1,
            ..cookie(".youtube.com", "E", "1")
        };
        assert!(live.applies_to("www.youtube.com", "/", now));
    }

    #[test]
    fn credentials_keep_only_youtube_cookies_and_need_a_session() {
        let credentials = Credentials::from_jar(vec![
            cookie(".example.org", "session", "other-site"),
            cookie(".youtube.com", "PREF", "x"),
            cookie(".youtube.com", "SAPISID", "first"),
            cookie(".youtube.com", "SAPISID", "second"),
            cookie(".youtube.com", "__Secure-3PAPISID", ""),
        ])
        .expect("signed in");
        assert_eq!(credentials.sids.sapisid.as_deref(), Some("first"));
        assert_eq!(credentials.sids.three_p, None, "empty values never count");
        assert_eq!(
            credentials.cookie_header("www.youtube.com", "/", 1),
            "PREF=x; SAPISID=first; SAPISID=second; __Secure-3PAPISID="
        );
        assert!(!format!("{:?}", credentials.cookies[2]).contains("first"));

        assert!(Credentials::from_jar(vec![cookie(".youtube.com", "PREF", "x")]).is_none());
        assert!(Credentials::from_jar(vec![cookie(".example.org", "SAPISID", "x")]).is_none());
    }

    #[test]
    fn web_client_is_read_from_the_front_page() {
        let page = r#"<script>ytcfg.set({"INNERTUBE_API_KEY" : "AIzaLiveKey-1",
            "clientVersion":"not-numeric","INNERTUBE_CONTEXT":{"client":{"clientVersion": "2.20261120.01.00"}}})"#;
        let client = parse_web_client(page).expect("client");
        assert_eq!(client.key, "AIzaLiveKey-1");
        assert_eq!(client.version, "2.20261120.01.00");
        assert!(parse_web_client("<html>consent</html>").is_none());
        assert!(parse_web_client(r#""INNERTUBE_API_KEY":"k""#).is_none());
    }

    #[test]
    fn account_name_comes_from_the_first_hit() {
        let find = |json: &str| find_account_name(&serde_json::from_str::<Doc>(json).unwrap());
        assert_eq!(
            find(r#"{"accountName":{"runs":[{"text":"Run Name"}]}}"#).as_deref(),
            Some("Run Name")
        );
        // A name on the object itself beats one nested deeper (python parity).
        assert_eq!(
            find(r#"{"a":{"accountName":{"runs":[{"text":"Run Name"}]}},"accountName":"Plain"}"#)
                .as_deref(),
            Some("Plain")
        );
        // Document order, not alphabetical order, decides: "z" comes first.
        assert_eq!(
            find(r#"{"z":{"accountName":"Zed"},"a":{"accountName":"Ay"}}"#).as_deref(),
            Some("Zed")
        );
        assert_eq!(
            find(r#"{"k":[{"accountName":""},{"accountName":"Second"}]}"#).as_deref(),
            Some("Second")
        );
        assert_eq!(
            find(r#"{"accountName":{"simpleText":"x"},"n":[1,null,true,2.5]}"#),
            None
        );
        assert_eq!(find("[]"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_busy_binary_is_recognised_for_a_retry() {
        assert!(text_file_busy(&io::Error::from_raw_os_error(libc::ETXTBSY)));
        assert!(!text_file_busy(&io::Error::from_raw_os_error(libc::ENOENT)));
    }

    #[test]
    fn yt_dlp_failures_are_summarised_from_stderr() {
        assert_eq!(
            failure_reason(
                "ERROR: could not find firefox cookies database in '/x'\n\
                 ERROR: could not find firefox cookies database in '/x'\n"
            ),
            "could not find firefox cookies database in '/x'"
        );
        assert_eq!(
            failure_reason(
                "\nUsage: yt-dlp [OPTIONS] URL [URL...]\n\n\
                 yt-dlp: error: unsupported browser specified for cookies: \"nope\"\n"
            ),
            "unsupported browser specified for cookies: \"nope\""
        );
        assert_eq!(failure_reason("something odd\n"), "something odd");
        assert_eq!(failure_reason(" \n"), "yt-dlp reported no reason");
    }

    #[cfg(unix)]
    #[test]
    fn private_dir_is_exclusive_owner_only_and_removed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = PrivateDir::create().expect("create");
        let path = dir.path().to_path_buf();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(
            create_private_dir(&path).is_err(),
            "an existing path must not be adopted"
        );
        std::fs::write(path.join("cookies.txt"), "x").unwrap();
        drop(dir);
        assert!(!path.exists());
    }

    // ── fake yt-dlp ────────────────────────────────────────────────────────

    /// A shell script standing in for yt-dlp. `body` runs after `$jar` (the
    /// path given to --cookies) is set; the jar's directory is also written to
    /// `seen` so a test can check it was cleaned up.
    #[cfg(unix)]
    fn fake_yt_dlp(root: &Path, body: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let seen = root.join("seen");
        let script = root.join("yt-dlp");
        let text = format!(
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in --cookies) jar=\"$2\"; shift;; esac; shift; done\n\
             dirname \"$jar\" > '{}'\n{body}\n",
            seen.display()
        );
        std::fs::write(&script, text).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        (script, seen)
    }

    #[cfg(unix)]
    async fn export_with(body: &str, limit: Duration) -> (Result<Credentials, Access>, PathBuf) {
        let root = PrivateDir::create().unwrap();
        let (script, seen) = fake_yt_dlp(root.path(), body);
        let result = read_credentials_with(script.as_os_str(), "firefox", limit).await;
        let jar_dir = PathBuf::from(std::fs::read_to_string(seen).unwrap_or_default().trim());
        (result, jar_dir)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cookie_export_keeps_youtube_cookies_and_cleans_up() {
        let (result, jar_dir) = export_with(
            "printf '# Netscape HTTP Cookie File\\n.youtube.com\\tTRUE\\t/\\tTRUE\\t4102444800\\tSAPISID\\tsap\\n.example.org\\tTRUE\\t/\\tTRUE\\t0\\ts\\tv\\n' > \"$jar\"\n\
             echo 'Extracted 2 cookies from firefox'\necho 'ERROR: Unable to handle request' >&2\nexit 1",
            Duration::from_secs(20),
        )
        .await;
        let credentials = result.expect("session");
        assert_eq!(credentials.sids.sapisid.as_deref(), Some("sap"));
        assert_eq!(credentials.cookies.len(), 1);
        assert!(!jar_dir.exists(), "the export must be deleted");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cookie_export_failures_are_classified() {
        let limit = Duration::from_secs(20);

        let (result, jar_dir) = export_with(
            "echo \"ERROR: could not find firefox cookies database in '/x'\" >&2\nexit 1",
            limit,
        )
        .await;
        let error = result.err().expect("unreadable");
        assert_eq!(
            error.to_string(),
            "could not read browser cookies: could not find firefox cookies database in '/x'"
        );
        assert!(!jar_dir.exists());

        // Read fine, no YouTube session in it: signed out.
        let (result, _) = export_with(
            "printf '# Netscape HTTP Cookie File\\n' > \"$jar\"\necho 'Extracted 0 cookies from firefox'\nexit 1",
            limit,
        )
        .await;
        assert!(matches!(result.err(), Some(Access::SignedOut)));

        // A jar yt-dlp never filled is not evidence of a signed-out account.
        let (result, _) = export_with(
            "printf '# Netscape HTTP Cookie File\\n' > \"$jar\"\nexit 1",
            limit,
        )
        .await;
        assert!(matches!(result.err(), Some(Access::Unreadable(_))));

        let missing =
            read_credentials_with(OsStr::new("/nonexistent/yt-dlp"), "firefox", limit).await;
        assert!(missing
            .err()
            .unwrap()
            .to_string()
            .contains("could not run yt-dlp"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cookie_export_gives_up_and_stops_the_child() {
        let started = Instant::now();
        let (result, jar_dir) = export_with("exec sleep 30", Duration::from_millis(300)).await;
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(result
            .err()
            .unwrap()
            .to_string()
            .contains("took longer than"));
        assert!(!jar_dir.exists());
    }

    // ── mock YouTube ───────────────────────────────────────────────────────

    /// Answer each connection on `listener` with the next canned
    /// `(status line, body)`, returning every raw request that was received.
    fn serve(
        listener: TcpListener,
        replies: Vec<(&'static str, String)>,
    ) -> std::thread::JoinHandle<Vec<String>> {
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            for (status, body) in replies {
                let (mut stream, _) = listener.accept().unwrap();
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                let wanted = loop {
                    let n = stream.read(&mut chunk).unwrap();
                    raw.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    if let Some(end) = text.find("\r\n\r\n") {
                        let length = text[..end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        break end + 4 + length;
                    }
                    assert!(n > 0, "connection closed early");
                };
                while raw.len() < wanted {
                    let n = stream.read(&mut chunk).unwrap();
                    raw.extend_from_slice(&chunk[..n]);
                }
                seen.push(String::from_utf8_lossy(&raw).into_owned());
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(reply.as_bytes()).unwrap();
            }
            seen
        })
    }

    fn local_credentials() -> Credentials {
        Credentials {
            cookies: vec![
                cookie("127.0.0.1", "SAPISID", "sap"),
                cookie("127.0.0.1", "PREF", "p"),
            ],
            sids: sids(Some("sap"), None, None),
        }
    }

    #[tokio::test]
    async fn actions_are_sent_as_signed_web_client_requests() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = serve(
            listener,
            vec![
                ("200 OK", r#"<html>{"INNERTUBE_API_KEY":"LiveKey","clientVersion":"2.20990101.00.00"}</html>"#.to_string()),
                ("200 OK", r#"{"status":"STATUS_SUCCEEDED"}"#.to_string()),
                ("200 OK", r#"{"status":"STATUS_SUCCEEDED"}"#.to_string()),
            ],
        );
        let api = Api::new(&origin);
        let credentials = local_credentials();
        let action = SyncAction::WatchLater {
            video_id: "abcde12345".into(),
            add: true,
        };

        let summary = perform(&api, &credentials, &action).await.expect("sync");
        assert_eq!(summary, "watchlater add");
        // The second call reuses the cached client identity: no extra front-page fetch.
        perform(&api, &credentials, &action)
            .await
            .expect("sync again");

        let seen = server.join().unwrap();
        assert!(seen[0].starts_with("GET / HTTP/1.1"), "{}", seen[0]);
        let post = &seen[1];
        assert!(
            post.starts_with(
                "POST /youtubei/v1/browse/edit_playlist?prettyPrint=false&key=LiveKey HTTP/1.1"
            ),
            "{post}"
        );
        let lower = post.to_ascii_lowercase();
        for expected in [
            "content-type: application/json".to_string(),
            "x-goog-api-format-version: 2".to_string(),
            "x-youtube-client-name: 1".to_string(),
            "x-youtube-client-version: 2.20990101.00.00".to_string(),
            format!("x-origin: {origin}"),
            format!("origin: {origin}"),
            format!("referer: {origin}/"),
            "x-goog-authuser: 0".to_string(),
            "cookie: sapisid=sap; pref=p".to_string(),
        ] {
            assert!(lower.contains(&expected), "missing {expected:?} in {post}");
        }
        assert!(
            post.contains("authorization: SAPISIDHASH ")
                || post.contains("Authorization: SAPISIDHASH "),
            "{post}"
        );
        let body: Value = serde_json::from_str(post.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["context"]["client"]["clientName"], "WEB");
        assert_eq!(
            body["context"]["client"]["clientVersion"],
            "2.20990101.00.00"
        );
        assert_eq!(body["context"]["user"]["lockedSafetyMode"], false);
        assert_eq!(body["context"]["request"]["useSsl"], true);
        assert_eq!(body["playlistId"], "WL");
        assert_eq!(body["actions"][0]["addedVideoId"], "abcde12345");
        assert_eq!(seen.len(), 3);
    }

    #[tokio::test]
    async fn http_errors_and_rejections_are_reported() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = serve(
            listener,
            vec![
                ("500 Internal Server Error", "no client here".to_string()),
                ("403 Forbidden", r#"{"error":"nope"}"#.to_string()),
                // A fallback identity is not cached, so the page is retried.
                ("500 Internal Server Error", "no client here".to_string()),
                ("200 OK", r#"{"status":"STATUS_FAILED"}"#.to_string()),
            ],
        );
        let api = Api::new(&origin);
        let credentials = local_credentials();
        let like = SyncAction::Like {
            video_id: "abcde12345".into(),
            on: true,
        };

        // The front page failing falls back to the baked-in client, and the
        // call goes ahead: the 403 below is the API's answer, not the page's.
        let error = perform(&api, &credentials, &like).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            r#"HTTP Error 403: Forbidden: {"error":"nope"}"#
        );

        let error = perform(&api, &credentials, &like).await.unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("YouTube rejected the like action"),
            "{error}"
        );

        let seen = server.join().unwrap();
        assert!(
            seen[1].contains(&format!("key={CLIENT_FALLBACK_KEY}")),
            "{}",
            seen[1]
        );
        assert!(seen[1].contains(CLIENT_FALLBACK_VERSION));
    }
}
