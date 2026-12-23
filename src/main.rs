mod app;
mod config;
mod covers;
mod kitty_art;
mod setup;
mod store;
mod sync;
mod theme;
mod thumb;
mod ui;
mod update;
mod util;
mod yt;

use anyhow::{bail, Context, Result};
use app::{App, Effect, Msg, PlayerCommand, PlayerUpdate};
use clap::{Parser, Subcommand};
use config::Config;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event};
use crossterm::execute;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use store::Store;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const COVER_FETCH_CONCURRENCY: usize = 3;
const MAX_CONCURRENT_DOWNLOADS: usize = 4;
const MPV_IPC_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
static PLAYER_SOCKET_ID: AtomicU64 = AtomicU64::new(0);

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(signal: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
    }
}

fn install_signal_handlers() {
    let handler: extern "C" fn(libc::c_int) = on_signal;
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        unsafe {
            libc::signal(signal, handler as libc::sighandler_t);
        }
    }
}

fn panic_cleanup() {
    let mut out = io::stdout();
    let _ = out.write_all(&kitty_art::emergency_cleanup());
    let _ = out.flush();
    ratatui::restore();
}

fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        panic_cleanup();
        default(info);
    }));
}

#[derive(Parser, Debug)]
#[command(
    name = "utui",
    version,
    about = "An elegant, minimalist YouTube experience for the terminal",
    long_about = "Browse YouTube and anything yt-dlp supports from a native Rust TUI.\n\
                  Playback uses mpv, downloads use yt-dlp, and cookie-backed feeds are opt-in.\n\
                  Run `utui setup` to configure YouTube sign-in."
)]
struct Cli {
    #[arg(short, long, conflicts_with = "url")]
    search: Option<String>,

    #[arg(short, long)]
    url: Option<String>,

    #[arg(long)]
    json: bool,

    #[arg(short = 'n', long)]
    limit: Option<usize>,

    #[arg(long)]
    cookies_from_browser: Option<String>,

    #[arg(long)]
    no_cache: bool,

    #[arg(long)]
    clear_cache: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    Setup {
        #[arg(long)]
        browser: Option<String>,

        #[arg(long, conflicts_with_all = ["browser", "account_sync"])]
        status: bool,

        #[arg(long)]
        no_probe: bool,

        #[arg(long, value_name = "BOOL")]
        account_sync: Option<bool>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = config::Paths::discover()?;
    let first_run = !paths.config_file().exists();
    let mut config = Config::load(&paths)?;

    if let Some(browser) = cli.cookies_from_browser.as_deref() {
        let browser = browser.trim();
        config.cookies_browser = (!browser.is_empty()).then(|| browser.to_string());
    }
    if let Some(limit) = cli.limit {
        config.results = limit.clamp(1, 500);
    }

    if let Some(Commands::Setup {
        browser,
        status,
        no_probe,
        account_sync,
    }) = &cli.command
    {
        let options = setup::Options {
            browser: browser.clone(),
            status: *status,
            no_probe: *no_probe,
            account_sync: *account_sync,
        };
        return setup::run(&paths, config, options).await;
    }

    if cli.clear_cache {
        yt::clear_cache(&paths.cache_dir)?;
        if cli.search.is_none() && cli.url.is_none() {
            println!("Feed cache cleared.");
            return Ok(());
        }
    }

    if cli.json {
        return run_json(&cli, &config, &paths).await;
    }

    if !std::io::stdout().is_terminal() {
        bail!(
            "Utui needs a terminal for the TUI. Use --json for scriptable output, \
             or run it from an interactive shell."
        );
    }

    let store = Store::load(&paths.state_file())?;
    let mut app = App::new(paths, config, store);
    if first_run {
        app.welcome_hint();
    }

    if let Some(query) = cli.search.as_deref() {
        if let Err(error) = app.start_search(query) {
            app.toast_error(error.to_string());
        }
    } else if let Some(url) = cli.url.as_deref() {
        if let Err(error) = app.start_url(url) {
            app.toast_error(error.to_string());
        }
    }

    run_tui(&mut app).await
}

async fn run_json(cli: &Cli, config: &Config, paths: &config::Paths) -> Result<()> {
    let (url, label) = if let Some(query) = cli.search.as_deref() {
        let plan = yt::parse_search(query);
        if plan.term.trim().is_empty() {
            bail!("Add a search term after the filter");
        }
        (
            yt::build_search_url(&plan.term, &plan.sp),
            format!("Search · {}", plan.term),
        )
    } else if let Some(url) = cli.url.as_deref() {
        (url.to_string(), "URL".to_string())
    } else {
        bail!("--json requires --search or --url");
    };

    let mut spec = yt::FetchSpec::new(0, url, label);
    spec.limit = config.results;
    spec.cookies_browser = config.cookies_browser.clone();
    spec.cache_dir = Some(paths.feed_cache_dir());
    spec.cache_ttl_secs = config.cache_ttl_secs;
    spec.bypass_cache = cli.no_cache;
    let feed = yt::fetch(&spec).await?;

    #[derive(Serialize)]
    struct JsonFeed<'a> {
        title: &'a str,
        source: &'a str,
        count: usize,
        items: &'a [yt::Video],
    }

    let output = JsonFeed {
        title: &feed.title,
        source: &feed.source,
        count: feed.items.len(),
        items: &feed.items,
    };
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

struct SyncJob {
    video: yt::Video,
    action: sync::SyncAction,
    browser: String,
}

struct DownloadJob {
    job_id: u64,
    video: yt::Video,
    audio: bool,
    height: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayEnd {
    Finished,
    Stopped,
}

fn spawn_download_job(
    config: Config,
    job: DownloadJob,
    tx: mpsc::UnboundedSender<Msg>,
) -> (u64, JoinHandle<()>) {
    let id = job.job_id;
    let _ = tx.send(Msg::DownloadStarted { id });
    let handle = tokio::spawn(async move {
        let outcome = download_media(&config, &job.video, job.audio, job.height, &tx, id).await;
        let (ok, message) = match outcome {
            Ok(message) => (true, message),
            Err(error) => (false, error.to_string()),
        };
        let _ = tx.send(Msg::DownloadDone { id, ok, message });
    });
    (id, handle)
}

async fn run_tui(app: &mut App) -> Result<()> {
    cleanup_player_sockets();
    let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
    let mut terminal = ratatui::init();
    if app.config.mouse {
        let _ = execute!(io::stdout(), EnableMouseCapture);
    }
    app.enable_kitty_cards();
    install_signal_handlers();
    install_panic_hook();
    if let Some(browser) = app.config.cookies_browser.clone() {
        let tx = tx.clone();
        tokio::spawn(async move {
            let name = sync::account_name(&browser).await;
            let _ = tx.send(Msg::AccountName(name));
        });
    }
    let sync_browser = app.config.cookies_browser.clone().unwrap_or_default();
    let (sync_tx, mut sync_rx) = mpsc::unbounded_channel::<SyncJob>();
    {
        let tx = tx.clone();
        tokio::spawn(async move {
            while let Some(job) = sync_rx.recv().await {
                let outcome = sync::run(&job.action, &job.browser)
                    .await
                    .map_err(|error| error.to_string());
                let (ok, message) = match outcome {
                    Ok(summary) => (true, summary),
                    Err(message) => (false, message),
                };
                let context = util::truncate(&job.video.title, 40);
                let _ = tx.send(Msg::SyncDone {
                    video: Box::new(job.video),
                    action: job.action,
                    ok,
                    message: format!("{context}: {message}"),
                });
            }
        });
    }
    let mut active_fetch: Option<JoinHandle<()>> = None;
    let mut active_covers: Vec<JoinHandle<()>> = Vec::new();
    let mut active_update: Option<JoinHandle<()>> = None;
    let mut active_player: Option<mpsc::UnboundedSender<PlayerCommand>> = None;
    let mut active_playback: Option<JoinHandle<()>> = None;
    let playback_generation = Arc::new(AtomicU64::new(0));
    let mut download_queue: VecDeque<DownloadJob> = VecDeque::new();
    let mut active_downloads: HashMap<u64, JoinHandle<()>> = HashMap::new();

    let mut dirty = true;
    let mut last_draw = Instant::now();

    let result: Result<()> = async {
        loop {
            if INTERRUPTED.load(Ordering::SeqCst) {
                break;
            }
            let animating = app.loading
                || app
                    .toast
                    .as_ref()
                    .is_some_and(|t| t.is_visible(Instant::now()))
                || app.now_playing.is_some();
            let cover_work = app.has_cover_work() || !active_covers.is_empty();
            let poll = if animating || cover_work {
                Duration::from_millis(35)
            } else {
                Duration::from_millis(50)
            };
            if event::poll(poll)? {
                match event::read()? {
                    Event::Key(key) => {
                        app.handle_key(key);
                        dirty = true;
                    }
                    Event::Paste(text) => {
                        handle_paste(app, &text);
                        dirty = true;
                    }
                    Event::Mouse(mouse) => {
                        app.handle_mouse(mouse);
                        dirty = true;
                    }
                    _ => {}
                }
            }

            while let Ok(message) = rx.try_recv() {
                match &message {
                    Msg::DownloadDone { id, .. } => {
                        active_downloads.remove(id);
                    }
                    Msg::PlaybackDone { generation, .. } => {
                        if *generation != playback_generation.load(Ordering::SeqCst) {
                            continue;
                        }
                        active_player = None;
                        active_playback = None;
                    }
                    _ => {}
                }
                app.handle_msg(message);
                dirty = true;
            }

            if let Some(spec) = app.take_fetch() {
                if let Some(handle) = active_fetch.take() {
                    handle.abort();
                }
                let tx = tx.clone();
                active_fetch = Some(tokio::spawn(async move {
                    let id = spec.id;
                    let outcome = yt::fetch_quick(&spec).await;
                    let pending = match &outcome {
                        Ok(data) if spec.wants_view_counts() => yt::missing_view_ids(&data.items),
                        _ => Vec::new(),
                    };
                    let result = outcome.map_err(|error| error.to_string());
                    let _ = tx.send(Msg::Feed { id, result });
                    if !pending.is_empty() {
                        let updates = yt::fetch_view_counts(pending).await;
                        if !updates.is_empty() {
                            yt::update_cached_views(&spec, &updates);
                            let _ = tx.send(Msg::Views(updates));
                        }
                    }
                }));
            }

            if let Some(effect) = app.take_effect() {
                match effect {
                    Effect::Play { videos, audio } => {
                        if let Some(handle) = active_playback.take() {
                            handle.abort();
                        }
                        let config = app.config.clone();
                        let tx = tx.clone();
                        let title = if videos.len() == 1 {
                            videos[0].title.clone()
                        } else {
                            format!("{} queued videos", videos.len())
                        };
                        // The player runs in the background so the feed stays
                        // browsable. Its output is captured instead of being
                        // written over the TUI.
                        app.toast_info(format!("Playing · {title}"));
                        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
                        active_player = Some(commands_tx);
                        let generation = playback_generation.fetch_add(1, Ordering::SeqCst) + 1;
                        let generation_counter = playback_generation.clone();
                        active_playback = Some(tokio::spawn(async move {
                            let outcome =
                                play_media_controlled(&config, &videos, audio, &tx, commands_rx)
                                    .await;
                            if generation_counter.load(Ordering::SeqCst) != generation {
                                return;
                            }
                            let (ok, message) = match outcome {
                                Ok(PlayEnd::Finished) => (true, format!("Finished · {title}")),
                                Ok(PlayEnd::Stopped) => (true, format!("Stopped · {title}")),
                                Err(error) => (false, format!("{title}: {error}")),
                            };
                            let _ = tx.send(Msg::PlaybackDone {
                                generation,
                                ok,
                                message,
                            });
                        }));
                    }
                    Effect::Player(command) => {
                        if let Some(player) = active_player.as_ref() {
                            let _ = player.send(command);
                        }
                    }
                    Effect::Download {
                        job_id,
                        video,
                        audio,
                        height,
                    } => {
                        download_queue.push_back(DownloadJob {
                            job_id,
                            video,
                            audio,
                            height,
                        });
                    }
                    Effect::CancelDownload { job_id } => {
                        download_queue.retain(|job| job.job_id != job_id);
                        if let Some(handle) = active_downloads.remove(&job_id) {
                            handle.abort();
                        }
                    }
                    Effect::Copy(value) => app.copy_url(&value),
                    Effect::OpenUrl(url) => match util::open_external(&url) {
                        Ok(()) => app.toast_success("Opened in your browser"),
                        Err(error) => app.toast_error(error.to_string()),
                    },
                    Effect::Sync { video, action } => {
                        let _ = sync_tx.send(SyncJob {
                            video,
                            action,
                            browser: sync_browser.clone(),
                        });
                    }
                }
                dirty = true;
            }

            while active_downloads.len() < MAX_CONCURRENT_DOWNLOADS {
                let Some(job) = download_queue.pop_front() else {
                    break;
                };
                let (id, handle) = spawn_download_job(app.config.clone(), job, tx.clone());
                active_downloads.insert(id, handle);
            }

            if app.poll_theme() {
                dirty = true;
            }
            active_update = active_update.filter(|handle| !handle.is_finished());
            if active_update.is_none() && app.update_check_due(util::now_unix()) {
                let tx = tx.clone();
                active_update = Some(tokio::spawn(async move {
                    let found = update::check().await;
                    let _ = tx.send(Msg::UpdateCheck(found));
                }));
            }
            active_covers.retain(|handle| !handle.is_finished());
            while active_covers.len() < COVER_FETCH_CONCURRENCY {
                let Some(request) = app.take_cover_request() else {
                    break;
                };
                let tx = tx.clone();
                active_covers.push(tokio::spawn(async move {
                    let result = thumb::load_card(
                        &request.url,
                        &request.path,
                        &request.kitty_path,
                        request.kitty,
                    )
                    .await
                    .map_err(|error| error.to_string());
                    let _ = tx.send(Msg::Cover {
                        id: request.id,
                        result,
                    });
                }));
            }

            let animating = app.loading
                || app
                    .toast
                    .as_ref()
                    .is_some_and(|t| t.is_visible(Instant::now()))
                || app.now_playing.is_some();
            let tick = if animating {
                Duration::from_millis(100)
            } else {
                Duration::from_secs(1)
            };
            if dirty || last_draw.elapsed() >= tick {
                terminal.draw(|frame| ui::draw(frame, app, Instant::now()))?;
                if !app.kitty_covers.output().is_empty() {
                    let mut out = io::stdout();
                    out.write_all(app.kitty_covers.output())?;
                    out.flush()?;
                    let queued = app.kitty_covers.output();
                    queued.clear();
                    queued.shrink_to(16 * 1024);
                }
                dirty = false;
                last_draw = Instant::now();
            }

            if app.quit {
                break;
            }
        }
        Ok(())
    }
    .await;

    if let Some(handle) = active_playback.take() {
        handle.abort();
    }
    cleanup_player_sockets();
    for (_, handle) in active_downloads.drain() {
        handle.abort();
    }
    if app.config.mouse {
        let _ = execute!(io::stdout(), DisableMouseCapture);
    }
    if app.kitty_covers.ever_sent() {
        let covers = app.kitty_covers.cleanup();
        if !covers.is_empty() {
            let mut out = io::stdout();
            let _ = out.write_all(&covers);
            let _ = out.flush();
        }
    }
    ratatui::restore();
    if let Err(error) = app.persist() {
        eprintln!("utui: could not save library: {error}");
    }
    result
}

fn handle_paste(app: &mut App, text: &str) {
    match app.overlay.as_mut() {
        Some(app::Overlay::Search(input)) | Some(app::Overlay::Palette(input)) => {
            input.insert_str(text);
        }
        _ => {}
    }
}

/// Append one `key=value` pair to a comma-separated mpv option, creating the
/// option when it is absent and leaving an existing pair alone. mpv accepts
/// both `--name=value` and a separate value argument; extend whichever the
/// user configured.
fn add_comma_option(args: &mut Vec<String>, name: &str, key: &str, value: &str) {
    let pair = format!("{key}={value}");
    let prefix = format!("{name}=");
    let has_key = |existing: &str| existing.contains(&format!("{key}="));
    if let Some(existing) = args.iter_mut().find(|arg| arg.starts_with(&prefix)) {
        if !has_key(existing) {
            existing.push(',');
            existing.push_str(&pair);
        }
        return;
    }
    if let Some(index) = args.iter().position(|arg| arg == name) {
        if let Some(existing) = args.get_mut(index + 1) {
            if !has_key(existing) {
                existing.push(',');
                existing.push_str(&pair);
            }
            return;
        }
    }
    args.push(format!("{prefix}{pair}"));
}

/// Remove IPC sockets left behind by aborted playback tasks.
fn cleanup_player_sockets() {
    let prefix = format!("utui-mpv-{}-", std::process::id());
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    for entry in entries.filter_map(|entry| entry.ok()) {
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Hand mpv's yt-dlp hook the same browser cookies the rest of utui uses.
/// Without them, mpv extracts anonymously and YouTube answers with "Sign in
/// to confirm you're not a bot", so a configured browser would still fail to
/// play.
fn forward_cookies(args: &mut Vec<String>, browser: &str) {
    add_comma_option(args, "--ytdl-raw-options", "cookies-from-browser", browser);
}

/// mpv resolves `yt-dlp` from PATH, which can be a stale distro build even
/// when a newer user install exists. Prefer an explicit override, then the
/// conventional per-user bin directory, then PATH.
fn find_ytdlp() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("UTUI_YTDLP") {
        let path = PathBuf::from(path);
        if is_executable(&path) {
            return Some(path);
        }
    }
    if let Some(home) = std::env::var_os("HOME") {
        let path = PathBuf::from(home).join(".local/bin/yt-dlp");
        if is_executable(&path) {
            return Some(path);
        }
    }
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join("yt-dlp"))
        .find(|path| is_executable(path))
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

fn player_is_mpv(player: &str) -> bool {
    Path::new(player)
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "mpv")
}

/// Point mpv's ytdl hook at the binary utui would use, so playback does not
/// depend on how the launcher ordered PATH.
fn pin_ytdlp(args: &mut Vec<String>, path: &Path) {
    add_comma_option(
        args,
        "--script-opts",
        "ytdl_hook-ytdl_path",
        &path.display().to_string(),
    );
}

/// Force the player's video selector to the configured height cap by
/// replacing any `--ytdl-format` already in the arguments. `0` means the
/// user's own format choice is left alone.
fn cap_video_height(args: &mut Vec<String>, height: u32) {
    if height == 0 {
        return;
    }
    let format = video_format(Some(height));
    let prefix = "--ytdl-format=";
    if let Some(existing) = args.iter_mut().find(|arg| arg.starts_with(prefix)) {
        *existing = format!("{prefix}{format}");
        return;
    }
    if let Some(index) = args.iter().position(|arg| arg == "--ytdl-format") {
        if let Some(value) = args.get_mut(index + 1) {
            *value = format;
            return;
        }
    }
    args.push(format!("{prefix}{format}"));
}

fn player_args(config: &Config, videos: &[yt::Video], audio: bool) -> Vec<String> {
    let base = if audio {
        &config.audio_args
    } else {
        &config.video_args
    };
    let mut args: Vec<String> = base.to_vec();
    if !audio {
        cap_video_height(&mut args, config.playback_height);
    }
    if let Some(browser) = config
        .cookies_browser
        .as_deref()
        .map(str::trim)
        .filter(|browser| !browser.is_empty())
    {
        forward_cookies(&mut args, browser);
    }
    if player_is_mpv(&config.player) {
        if let Some(ytdlp) = find_ytdlp() {
            pin_ytdlp(&mut args, &ytdlp);
        }
    }
    match videos {
        [] => {}
        [single] => {
            args.push(format!("--force-media-title={}", single.title));
            args.push("--".to_string());
            args.push(single.url.clone());
        }
        many => {
            args.push("--".to_string());
            args.extend(many.iter().map(|video| video.url.clone()));
        }
    }
    args
}

fn player_socket_path() -> PathBuf {
    let id = PLAYER_SOCKET_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("utui-mpv-{}-{id}.sock", std::process::id()))
}

#[cfg(unix)]
fn set_input_ipc(args: &mut Vec<String>, path: &Path) {
    let Some(path) = path.to_str() else {
        return;
    };
    let option = format!("--input-ipc-server={path}");
    if let Some(existing) = args
        .iter_mut()
        .find(|arg| arg.starts_with("--input-ipc-server="))
    {
        *existing = option;
        return;
    }
    if let Some(index) = args.iter().position(|arg| arg == "--input-ipc-server") {
        if let Some(value) = args.get_mut(index + 1) {
            *value = path.to_string();
        } else {
            args.push(path.to_string());
        }
        return;
    }
    // Media URLs follow `--`; options appended after it would be treated as
    // playlist entries, so the socket option has to go before the separator.
    if let Some(index) = args.iter().position(|arg| arg == "--") {
        args.insert(index, option);
    } else {
        args.push(option);
    }
}

fn mpv_command(command: PlayerCommand) -> String {
    let value = match command {
        PlayerCommand::TogglePause => serde_json::json!({"command": ["cycle", "pause"]}),
        PlayerCommand::SeekRelative(seconds) => {
            serde_json::json!({"command": ["seek", seconds, "relative"]})
        }
        PlayerCommand::PreviousTrack => serde_json::json!({"command": ["playlist-prev"]}),
        PlayerCommand::NextTrack => serde_json::json!({"command": ["playlist-next"]}),
        PlayerCommand::Stop => serde_json::json!({"command": ["quit"]}),
        PlayerCommand::VolumeDelta(delta) => {
            serde_json::json!({"command": ["add", "volume", delta]})
        }
    };
    value.to_string()
}

fn parse_mpv_event(line: &str) -> Option<PlayerUpdate> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    if value.get("event").and_then(|event| event.as_str()) != Some("property-change") {
        return None;
    }
    let name = value.get("name").and_then(|name| name.as_str())?;
    let data = value.get("data")?;
    let mut update = PlayerUpdate::default();
    match name {
        "time-pos" => update.position = data.as_f64(),
        "duration" => update.duration = data.as_f64(),
        "pause" => update.paused = data.as_bool(),
        "playlist-pos" => update.index = data.as_u64().map(|value| value as usize),
        "playlist-count" => update.total = data.as_u64().map(|value| value as usize),
        "volume" => update.volume = data.as_f64(),
        "media-title" => update.title = data.as_str().map(str::to_string),
        _ => return None,
    }
    Some(update)
}

async fn wait_with_commands(
    child: &mut Child,
    commands: &mut mpsc::UnboundedReceiver<PlayerCommand>,
) -> Result<(std::process::ExitStatus, PlayEnd)> {
    loop {
        tokio::select! {
            status = child.wait() => {
                return Ok((status.context("could not wait for player")?, PlayEnd::Finished));
            }
            command = commands.recv() => {
                match command {
                    Some(PlayerCommand::Stop) => {
                        let _ = child.kill().await;
                        let status = child.wait().await.context("could not wait for player")?;
                        return Ok((status, PlayEnd::Stopped));
                    }
                    Some(_) => {}
                    None => {
                        let status = child.wait().await.context("could not wait for player")?;
                        return Ok((status, PlayEnd::Finished));
                    }
                }
            }
        }
    }
}

#[cfg(unix)]
async fn monitor_mpv(
    child: &mut Child,
    path: &Path,
    tx: &mpsc::UnboundedSender<Msg>,
    commands: &mut mpsc::UnboundedReceiver<PlayerCommand>,
) -> Result<(std::process::ExitStatus, PlayEnd)> {
    let deadline = Instant::now() + MPV_IPC_CONNECT_TIMEOUT;
    let stream = loop {
        match tokio::net::UnixStream::connect(path).await {
            Ok(stream) => break Some(stream),
            Err(_) => {
                if let Some(status) = child.try_wait().context("could not poll player")? {
                    return Ok((status, PlayEnd::Finished));
                }
                if Instant::now() >= deadline {
                    break None;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    };
    let Some(stream) = stream else {
        return wait_with_commands(child, commands).await;
    };
    let (reader, mut writer) = stream.into_split();
    let mut lines = BufReader::new(reader).lines();
    for property in [
        (1, "time-pos"),
        (2, "duration"),
        (3, "pause"),
        (4, "playlist-pos"),
        (5, "playlist-count"),
        (6, "volume"),
        (7, "media-title"),
    ] {
        let payload = serde_json::json!({
            "command": ["observe_property", property.0, property.1]
        });
        let _ = writer.write_all(payload.to_string().as_bytes()).await;
        let _ = writer.write_all(b"\n").await;
    }
    let _ = writer.flush().await;
    let mut stopped = false;

    'monitor: loop {
        tokio::select! {
            line = lines.next_line() => {
                match line {
                    Ok(Some(line)) => {
                        if let Some(update) = parse_mpv_event(&line) {
                            let _ = tx.send(Msg::PlayerUpdate(update));
                        }
                    }
                    _ => break 'monitor,
                }
            }
            command = commands.recv() => {
                match command {
                    Some(PlayerCommand::Stop) => {
                        stopped = true;
                        let payload = mpv_command(PlayerCommand::Stop);
                        let _ = writer.write_all(payload.as_bytes()).await;
                        let _ = writer.write_all(b"\n").await;
                        let _ = writer.flush().await;
                    }
                    Some(command) => {
                        let payload = mpv_command(command);
                        let _ = writer.write_all(payload.as_bytes()).await;
                        let _ = writer.write_all(b"\n").await;
                        let _ = writer.flush().await;
                    }
                    None => break 'monitor,
                }
            }
            status = child.wait() => {
                let status = status.context("could not wait for player")?;
                return Ok((status, if stopped { PlayEnd::Stopped } else { PlayEnd::Finished }));
            }
        }
    }
    let (status, end) = wait_with_commands(child, commands).await?;
    Ok((status, if stopped { PlayEnd::Stopped } else { end }))
}

async fn play_media_controlled(
    config: &Config,
    videos: &[yt::Video],
    audio: bool,
    tx: &mpsc::UnboundedSender<Msg>,
    mut commands: mpsc::UnboundedReceiver<PlayerCommand>,
) -> Result<PlayEnd> {
    if videos.is_empty() {
        bail!("nothing to play");
    }
    let mut args = player_args(config, videos, audio);
    #[cfg(unix)]
    let ipc_path = player_is_mpv(&config.player).then(player_socket_path);
    #[cfg(unix)]
    if let Some(path) = &ipc_path {
        let _ = std::fs::remove_file(path);
        set_input_ipc(&mut args, path);
    }
    #[cfg(not(unix))]
    let ipc_path: Option<PathBuf> = None;

    let mut command = Command::new(&config.player);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .with_context(|| format!("could not launch player {}", config.player))?;

    let stderr = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let Some(stderr) = stderr else {
            return String::new();
        };
        let mut lines = BufReader::new(stderr).lines();
        let mut last = String::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                last = trimmed.to_string();
            }
        }
        last
    });

    #[cfg(unix)]
    let outcome = if let Some(path) = &ipc_path {
        monitor_mpv(&mut child, path, tx, &mut commands).await
    } else {
        wait_with_commands(&mut child, &mut commands).await
    };
    #[cfg(not(unix))]
    let outcome = {
        let _ = ipc_path;
        wait_with_commands(&mut child, &mut commands).await
    };

    #[cfg(unix)]
    if let Some(path) = &ipc_path {
        let _ = std::fs::remove_file(path);
    }

    let (status, end) = outcome?;
    let last_error = stderr_task.await.unwrap_or_default();
    if !status.success() && end != PlayEnd::Stopped {
        if last_error.is_empty() {
            bail!("{} exited with {}", config.player, status);
        }
        bail!("{} exited with {}: {last_error}", config.player, status);
    }
    Ok(end)
}

fn video_format(height: Option<u32>) -> String {
    match height {
        Some(height) => format!("bv*[height<={height}]+ba/b[height<={height}]"),
        None => "bestvideo*+bestaudio/best".to_string(),
    }
}

async fn download_media(
    config: &Config,
    video: &yt::Video,
    audio: bool,
    height: Option<u32>,
    tx: &mpsc::UnboundedSender<Msg>,
    job_id: u64,
) -> Result<String> {
    let cookies = config.cookies_browser.as_deref();
    match run_download(config, video, audio, height, tx, job_id, None).await {
        Ok(message) => Ok(message),
        Err(first) if cookies.is_some() => {
            run_download(config, video, audio, height, tx, job_id, cookies)
                .await
                .map_err(|second| anyhow::anyhow!("{first}; with browser cookies: {second}"))
        }
        Err(error) => Err(error),
    }
}

async fn run_download(
    config: &Config,
    video: &yt::Video,
    audio: bool,
    height: Option<u32>,
    tx: &mpsc::UnboundedSender<Msg>,
    job_id: u64,
    cookies: Option<&str>,
) -> Result<String> {
    let directory = if audio {
        config.download_audio_dir()
    } else {
        config.download_video_dir()
    };
    config::ensure_dir(&directory)?;

    let output_template = directory
        .join("%(uploader,channel,creator|Unknown)s")
        .join("%(title).180B [%(id)s].%(ext)s");

    let mut command = Command::new("yt-dlp");
    command
        .arg("--newline")
        .arg("--no-colors")
        .arg("--no-warnings")
        .arg("--ignore-errors")
        .arg("--no-playlist")
        .arg("--embed-metadata")
        .arg("--output")
        .arg(output_template);
    if audio {
        command
            .arg("--format")
            .arg("bestaudio/best")
            .arg("--extract-audio")
            .arg("--audio-format")
            .arg("mp3")
            .arg("--audio-quality")
            .arg("0")
            .arg("--embed-thumbnail");
    } else {
        command
            .arg("--format")
            .arg(video_format(height))
            .arg("--merge-output-format")
            .arg("mp4");
    }
    if let Some(browser) = cookies {
        command.arg("--cookies-from-browser").arg(browser);
    }
    command
        .arg("--")
        .arg(&video.url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = command
        .spawn()
        .context("could not launch yt-dlp (is it installed and on PATH?)")?;
    let stdout = child
        .stdout
        .take()
        .context("could not capture yt-dlp output")?;
    let stderr = child
        .stderr
        .take()
        .context("could not capture yt-dlp errors")?;

    let stderr_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        let mut last = String::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let line = line.trim().to_string();
            if !line.is_empty() {
                last = line;
            }
        }
        last
    });

    let mut lines = BufReader::new(stdout).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if let Some(percent) = util::parse_percent(&line) {
            let _ = tx.send(Msg::DownloadProgress {
                id: job_id,
                percent,
            });
        }
    }

    let status = child.wait().await.context("could not wait for yt-dlp")?;
    let last_error = stderr_task.await.unwrap_or_default();
    if status.success() {
        Ok(format!("Downloaded to {}", directory.display()))
    } else {
        bail!(
            "Download failed{}",
            if last_error.is_empty() {
                format!(" ({status})")
            } else {
                format!(": {last_error}")
            }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        cap_video_height, forward_cookies, panic_cleanup, pin_ytdlp, player_args, player_is_mpv,
        video_format,
    };
    use crate::config::{Config, Paths};
    use crate::yt::Video;
    use std::path::Path;

    #[test]
    fn panic_cleanup_keeps_the_cover_cache() {
        let root = std::env::temp_dir().join(format!("utui-panic-clean-{}", std::process::id()));
        let paths = Paths {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            cache_dir: root.join("cache"),
        };
        std::fs::create_dir_all(paths.thumb_cache_dir()).unwrap();
        std::fs::create_dir_all(paths.thumbnail_hd_dir()).unwrap();
        std::fs::write(paths.thumbnail_file("a"), b"block").unwrap();
        std::fs::write(paths.kitty_thumbnail_file("a"), b"hd").unwrap();

        panic_cleanup();

        assert!(paths.thumbnail_file("a").exists());
        assert!(paths.kitty_thumbnail_file("a").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn quality_cap_builds_selector() {
        assert_eq!(
            video_format(Some(720)),
            "bv*[height<=720]+ba/b[height<=720]"
        );
        assert_eq!(
            video_format(Some(144)),
            "bv*[height<=144]+ba/b[height<=144]"
        );
        assert_eq!(video_format(None), "bestvideo*+bestaudio/best");
    }

    fn video(id: &str) -> Video {
        Video {
            id: id.to_string(),
            title: format!("Title {id}"),
            url: format!("https://youtu.be/{id}"),
            ..Video::default()
        }
    }

    #[test]
    fn a_single_video_pins_its_title() {
        let config = Config::default();
        let args = player_args(&config, &[video("a")], false);
        let separator = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(args[separator - 1], "--force-media-title=Title a");
        assert_eq!(&args[separator..], ["--", "https://youtu.be/a"]);
    }

    #[test]
    fn a_queue_hands_mpv_every_url_in_order() {
        let config = Config::default();
        let args = player_args(&config, &[video("a"), video("b"), video("c")], false);
        assert!(!args
            .iter()
            .any(|arg| arg.starts_with("--force-media-title")));
        let separator = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(
            &args[separator..],
            [
                "--",
                "https://youtu.be/a",
                "https://youtu.be/b",
                "https://youtu.be/c"
            ]
        );
    }

    #[test]
    fn audio_mode_uses_the_audio_args() {
        let config = Config::default();
        let args = player_args(&config, &[video("a"), video("b")], true);
        assert_eq!(&args[..config.audio_args.len()], &config.audio_args);
    }

    #[test]
    fn configured_cookies_reach_mpv() {
        let mut config = Config::default();
        assert!(!player_args(&config, &[video("a")], false)
            .iter()
            .any(|arg| arg.contains("cookies-from-browser")));

        config.cookies_browser = Some("firefox".into());
        let args = player_args(&config, &[video("a")], false);
        assert!(args
            .iter()
            .any(|arg| arg == "--ytdl-raw-options=cookies-from-browser=firefox"));

        // Audio playback needs the cookies just as much as video.
        let args = player_args(&config, &[video("a")], true);
        assert!(args
            .iter()
            .any(|arg| arg == "--ytdl-raw-options=cookies-from-browser=firefox"));
    }

    #[test]
    fn cookies_merge_into_existing_ytdl_options() {
        let mut args = vec![
            "--ytdl-raw-options=write-subs=yes".to_string(),
            "--no-terminal".to_string(),
        ];
        forward_cookies(&mut args, "chrome");
        assert_eq!(
            args,
            [
                "--ytdl-raw-options=write-subs=yes,cookies-from-browser=chrome",
                "--no-terminal"
            ]
        );

        // A separate-value `--ytdl-raw-options` gets the same treatment.
        let mut args = vec![
            "--ytdl-raw-options".to_string(),
            "write-subs=yes".to_string(),
        ];
        forward_cookies(&mut args, "firefox");
        assert_eq!(
            args,
            [
                "--ytdl-raw-options",
                "write-subs=yes,cookies-from-browser=firefox"
            ]
        );
    }

    #[test]
    fn cookies_are_never_added_twice() {
        let mut args =
            vec!["--ytdl-raw-options=cookies-from-browser=brave,write-subs=yes".to_string()];
        forward_cookies(&mut args, "firefox");
        assert_eq!(
            args,
            ["--ytdl-raw-options=cookies-from-browser=brave,write-subs=yes"]
        );
    }

    #[test]
    fn mpv_is_pinned_to_a_resolved_ytdlp() {
        let mut args = vec!["--no-terminal".to_string()];
        pin_ytdlp(&mut args, Path::new("/home/me/.local/bin/yt-dlp"));
        assert_eq!(
            args,
            [
                "--no-terminal",
                "--script-opts=ytdl_hook-ytdl_path=/home/me/.local/bin/yt-dlp"
            ]
        );

        // Existing script options are extended in place, and a second pin is
        // a no-op.
        let mut args = vec!["--script-opts=osc-visibility=always".to_string()];
        pin_ytdlp(&mut args, Path::new("/opt/yt-dlp"));
        pin_ytdlp(&mut args, Path::new("/opt/yt-dlp"));
        assert_eq!(
            args,
            ["--script-opts=osc-visibility=always,ytdl_hook-ytdl_path=/opt/yt-dlp"]
        );
    }

    #[test]
    fn only_mpv_gets_mpv_script_options() {
        assert!(player_is_mpv("mpv"));
        assert!(player_is_mpv("/usr/bin/mpv"));
        assert!(!player_is_mpv("vlc"));
        assert!(!player_is_mpv("mpvpaper"));
    }

    #[test]
    fn video_playback_is_capped_at_the_configured_height() {
        let config = Config::default();
        let args = player_args(&config, &[video("a")], false);
        let formats: Vec<&str> = args
            .iter()
            .filter(|arg| arg.starts_with("--ytdl-format"))
            .map(String::as_str)
            .collect();
        // The default `--ytdl-format` in video_args is replaced, not kept
        // alongside the cap.
        assert_eq!(
            formats,
            ["--ytdl-format=bv*[height<=480]+ba/b[height<=480]"]
        );
    }

    #[test]
    fn height_zero_keeps_the_users_format() {
        let config = Config {
            playback_height: 0,
            ..Config::default()
        };
        let args = player_args(&config, &[video("a")], false);
        assert!(args
            .iter()
            .any(|arg| arg == "--ytdl-format=bestvideo*+bestaudio/best"));
    }

    #[test]
    fn a_separate_format_argument_is_replaced_in_place() {
        let mut args = vec!["--ytdl-format".to_string(), "best".to_string()];
        cap_video_height(&mut args, 480);
        assert_eq!(
            args,
            ["--ytdl-format", "bv*[height<=480]+ba/b[height<=480]"]
        );

        let mut args = vec!["--ytdl-format=best".to_string()];
        cap_video_height(&mut args, 360);
        assert_eq!(args, ["--ytdl-format=bv*[height<=360]+ba/b[height<=360]"]);
    }
}
