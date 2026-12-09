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
use app::{App, Effect, Msg};
use clap::{Parser, Subcommand};
use config::Config;
use crossterm::event::{self, Event};
use serde::Serialize;
use std::io::{self, IsTerminal, Write};
use std::process::{Command as StdCommand, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use store::Store;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Visible card covers download and decode a few at a time. More would spike
/// memory while a whole page of JPEGs is being decoded; fewer would leave the
/// grid visibly filling in.
const COVER_FETCH_CONCURRENCY: usize = 3;

/// Set by the signal handler; the event loop turns it into the normal
/// shutdown so images, caches and the terminal are still cleaned up.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(signal: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
    // Keep the default action for a second signal, so a stuck cleanup can
    // still be killed.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
    }
}

/// Turn SIGINT/SIGTERM/SIGHUP into a flag the event loop polls. Without this,
/// a `kill` would leave the alternate screen and its inline images behind.
fn install_signal_handlers() {
    let handler: extern "C" fn(libc::c_int) = on_signal;
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        unsafe {
            libc::signal(signal, handler as libc::sighandler_t);
        }
    }
}

/// The work a panic does before the process aborts: free the terminal's
/// inline images and leave the alternate screen. The on-disk cover cache is
/// deliberately kept: it is pruned on write and makes the next launch fast.
fn panic_cleanup() {
    let mut out = io::stdout();
    let _ = out.write_all(&kitty_art::emergency_cleanup());
    let _ = out.flush();
    ratatui::restore();
}

/// Restore the terminal when a panic escapes. With `panic = "abort"` no
/// destructor runs, so the hook is the only place that can put it back.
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
    about = "A blazing-fast terminal YouTube browser",
    long_about = "Browse YouTube and anything yt-dlp supports from a native Rust TUI.\n\
                  Playback uses mpv, downloads use yt-dlp, and cookie-backed feeds are opt-in.\n\
                  Run `utui setup` to configure YouTube sign-in."
)]
struct Cli {
    /// Search YouTube and open the results in the TUI.
    #[arg(short, long, conflicts_with = "url")]
    search: Option<String>,

    /// Open a video, playlist, channel, or any yt-dlp URL in the TUI.
    #[arg(short, long)]
    url: Option<String>,

    /// Print JSON instead of launching the TUI. Requires --search or --url.
    #[arg(long)]
    json: bool,

    /// Number of entries to request. Overrides config.toml.
    #[arg(short = 'n', long)]
    limit: Option<usize>,

    /// Browser to read YouTube cookies from, e.g. firefox or chrome.
    #[arg(long)]
    cookies_from_browser: Option<String>,

    /// Ignore the on-disk feed cache for this run.
    #[arg(long)]
    no_cache: bool,

    /// Clear the feed cache before starting.
    #[arg(long)]
    clear_cache: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// Configure YouTube sign-in: scans browsers for sessions, then verifies.
    Setup {
        /// Configure without prompting, e.g. `utui setup --browser firefox`.
        #[arg(long)]
        browser: Option<String>,

        /// Print the current sign-in status and exit.
        #[arg(long, conflicts_with_all = ["browser", "account_sync"])]
        status: bool,

        /// Skip the live Watch Later verification fetch.
        #[arg(long)]
        no_probe: bool,

        /// Turn account sync on or off (default: keep the current value,
        /// or ask when running interactively).
        #[arg(long, value_name = "BOOL")]
        account_sync: Option<bool>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let paths = config::Paths::discover()?;
    // Detect a brand-new install before `Config::load` writes the file.
    let first_run = !paths.config_file().exists();
    let mut config = Config::load(&paths)?;

    if let Some(browser) = cli.cookies_from_browser.as_deref() {
        let browser = browser.trim();
        config.cookies_browser = (!browser.is_empty()).then(|| browser.to_string());
    }
    if let Some(limit) = cli.limit {
        config.results = limit.clamp(1, 500);
    }

    // `utui setup` configures sign-in in place: no TUI, no feed, and it
    // takes precedence over the launching flags above.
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

async fn run_tui(app: &mut App) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel::<Msg>();
    let mut terminal = ratatui::init();
    // Kitty, WezTerm, Ghostty and Konsole show feed covers as real pictures;
    // everywhere else the cards keep their quadrant-block art.
    app.enable_kitty_cards();
    install_signal_handlers();
    install_panic_hook();
    // Fetch the signed-in account name in the background for the header.
    if let Some(browser) = app.config.cookies_browser.clone() {
        let tx = tx.clone();
        tokio::spawn(async move {
            let name = sync::account_name(&browser).await;
            let _ = tx.send(Msg::AccountName(name));
        });
    }
    let mut active_fetch: Option<JoinHandle<()>> = None;
    let mut active_covers: Vec<JoinHandle<()>> = Vec::new();
    let mut active_sync: Option<JoinHandle<()>> = None;
    // The release check runs at most once a day, including during a long
    // session; the handle keeps a second request from starting meanwhile.
    let mut active_update: Option<JoinHandle<()>> = None;

    // The loop redraws only when something happened (input, a message, a
    // state change) or when animated chrome needs a tick. Previously it
    // repainted unconditionally ~28 times a second, recomputing the whole
    // feed view for a screen that had not changed.
    let mut dirty = true;
    let mut last_draw = Instant::now();

    let result: Result<()> = async {
        loop {
            // A signal only records the request; breaking here runs the
            // normal shutdown, which frees the images and the caches.
            if INTERRUPTED.load(Ordering::SeqCst) {
                break;
            }
            // While a spinner or toast is on screen, poll briskly so the
            // animation stays smooth; when nothing moves, sleep between
            // polls. Key latency is unaffected: a keypress wakes the poll
            // immediately and is drawn on the very next pass.
            let animating = app.loading
                || app
                    .toast
                    .as_ref()
                    .is_some_and(|t| t.is_visible(Instant::now()));
            // Cover fetches should start as soon as a card scrolls in, so poll
            // briskly while any are queued or in flight.
            let cover_work = app.has_cover_work() || !active_covers.is_empty();
            let poll = if animating || cover_work {
                Duration::from_millis(35)
            } else {
                // Short enough that a quit signal is noticed almost at once:
                // the handler only sets a flag, checked between polls.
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
                    _ => {}
                }
            }

            while let Ok(message) = rx.try_recv() {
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
                    // The grid paints as soon as yt-dlp returns. View counts
                    // cost one round trip per video, so they are looked up
                    // afterwards and sent as a second message.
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
                        suspend_tui();
                        let outcome = play_media(&app.config, &videos, audio);
                        terminal = ratatui::init();
                        terminal.clear()?;
                        // The old alternate screen took its inline images
                        // with it, so the placer must send them afresh.
                        app.kitty_covers.reset();
                        match outcome {
                            Ok(()) => {
                                let message = if videos.len() == 1 {
                                    format!("Finished · {}", videos[0].title)
                                } else {
                                    format!("Finished · {} queued videos", videos.len())
                                };
                                app.toast_info(message);
                            }
                            Err(error) => app.toast_error(error.to_string()),
                        }
                    }
                    Effect::Download {
                        job_id,
                        video,
                        audio,
                        height,
                    } => {
                        let config = app.config.clone();
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            let outcome =
                                download_media(&config, &video, audio, height, &tx, job_id).await;
                            let (ok, message) = match outcome {
                                Ok(message) => (true, message),
                                Err(error) => (false, error.to_string()),
                            };
                            let _ = tx.send(Msg::DownloadDone {
                                id: job_id,
                                ok,
                                message,
                            });
                        });
                    }
                    Effect::Copy(value) => app.copy_url(&value),
                    Effect::OpenUrl(url) => match util::open_external(&url) {
                        Ok(()) => app.toast_success("Opened in your browser"),
                        Err(error) => app.toast_error(error.to_string()),
                    },
                    Effect::Sync { video, action } => {
                        if let Some(handle) = active_sync.take() {
                            handle.abort();
                        }
                        let browser = app.config.cookies_browser.clone().unwrap_or_default();
                        let tx = tx.clone();
                        active_sync = Some(tokio::spawn(async move {
                            let outcome = sync::run(&action, &browser)
                                .await
                                .map_err(|error| error.to_string());
                            let (ok, message) = match outcome {
                                Ok(summary) => (true, summary),
                                Err(message) => (false, message),
                            };
                            let context = util::truncate(&video.title, 40);
                            let _ = tx.send(Msg::SyncDone {
                                video_id: video.id.clone(),
                                action,
                                ok,
                                message: format!("{context}: {message}"),
                            });
                        }));
                    }
                }
                // Effects may have torn down and rebuilt the terminal
                // (playing media), so the next frame must be painted.
                dirty = true;
            }

            if app.poll_theme() {
                dirty = true;
            }
            // A long-running session still checks for a release once a day.
            // The handle keeps the short request from being started twice
            // while it is in flight; the timestamp is recorded when the
            // result arrives, so failures still wait a full day.
            active_update = active_update.filter(|handle| !handle.is_finished());
            if active_update.is_none() && app.update_check_due(util::now_unix()) {
                let tx = tx.clone();
                active_update = Some(tokio::spawn(async move {
                    let found = update::check().await;
                    let _ = tx.send(Msg::UpdateCheck(found));
                }));
            }
            // Fill the feed's cards a few at a time. Old handles are dropped
            // as they finish, so a scroll never accumulates tasks.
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

            // Redraw when something changed; while idle, at most once a
            // second so relative timestamps in the status line stay fresh.
            let animating = app.loading
                || app
                    .toast
                    .as_ref()
                    .is_some_and(|t| t.is_visible(Instant::now()));
            let tick = if animating {
                Duration::from_millis(100)
            } else {
                Duration::from_secs(1)
            };
            if dirty || last_draw.elapsed() >= tick {
                terminal.draw(|frame| ui::draw(frame, app, Instant::now()))?;
                // Feed covers travel as escape bytes after the frame: the
                // picture floats above the cells ratatui keeps drawing. A
                // steady screen queues nothing at all.
                if !app.kitty_covers.output().is_empty() {
                    let mut out = io::stdout();
                    out.write_all(app.kitty_covers.output())?;
                    out.flush()?;
                    let queued = app.kitty_covers.output();
                    queued.clear();
                    // A new cover is a few hundred KB; do not keep that much
                    // buffer around between frames.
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

    // Delete the inline images this run sent before leaving the alternate
    // screen, where they live. Other programs' images are left alone.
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
    if let Some(app::Overlay::Search(input)) = app.overlay.as_mut() {
        input.insert_str(text);
    }
}

fn suspend_tui() {
    ratatui::restore();
}

/// The full argument list for one player run. A single video pins its title
/// with `--force-media-title`; a queue hands mpv every URL after `--` so it
/// plays them back to back in order.
fn player_args(config: &Config, videos: &[yt::Video], audio: bool) -> Vec<String> {
    let base = if audio {
        &config.audio_args
    } else {
        &config.video_args
    };
    let mut args: Vec<String> = base.to_vec();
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

fn play_media(config: &Config, videos: &[yt::Video], audio: bool) -> Result<()> {
    if videos.is_empty() {
        bail!("nothing to play");
    }
    let mut command = StdCommand::new(&config.player);
    command.args(player_args(config, videos, audio));
    let status = command
        .status()
        .with_context(|| format!("could not launch player {}", config.player))?;
    if !status.success() {
        bail!("{} exited with {status}", config.player);
    }
    Ok(())
}

/// The yt-dlp selector for a video download: the quality picker's
/// `height<=` cap (closest stream at or below it), or the default best
/// when no height was picked.
fn video_format(height: Option<u32>) -> String {
    match height {
        Some(height) => format!("bv*[height<={height}]+ba/b[height<={height}]"),
        None => "bestvideo*+bestaudio/best".to_string(),
    }
}

/// Download one video, preferring no browser cookies.
///
/// A signed-in YouTube session can make yt-dlp receive SABR-only streams it
/// cannot download ("Requested format is not available"), while the
/// anonymous client still exposes every format. Cookies are only retried
/// when the anonymous attempt fails, which is when they can actually help
/// (age-gated or members-only videos).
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
    use super::{panic_cleanup, player_args, video_format};
    use crate::config::{Config, Paths};
    use crate::yt::Video;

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

        // A crash must not throw away the next launch's covers.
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
        // The config's own args come first, untouched, then the pinned
        // title, then everything after `--` is a URL for mpv.
        let separator = args.iter().position(|arg| arg == "--").unwrap();
        assert_eq!(args[separator - 1], "--force-media-title=Title a");
        assert_eq!(&args[separator..], ["--", "https://youtu.be/a"]);
    }

    #[test]
    fn a_queue_hands_mpv_every_url_in_order() {
        let config = Config::default();
        let args = player_args(&config, &[video("a"), video("b"), video("c")], false);
        // No forced title when several videos are queued: mpv titles each
        // entry itself.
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
}
