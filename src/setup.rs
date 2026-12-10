use anyhow::{bail, Context, Result};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use crate::config::{Config, Paths};
use crate::sync::{self, Session};
use crate::util;
use crate::yt;

pub struct Options {
    pub browser: Option<String>,
    pub status: bool,
    pub no_probe: bool,
    pub account_sync: Option<bool>,
}

const SIGNIN_URL: &str = "https://www.youtube.com/signin";

struct Candidate {
    spec: &'static str,
    display: &'static str,
    bins: &'static [&'static str],
    dirs: &'static [&'static str],
}

const CANDIDATES: &[Candidate] = &[
    Candidate {
        spec: "firefox",
        display: "Firefox",
        bins: &["firefox", "firefox-esr"],
        dirs: &[".mozilla/firefox", ".config/mozilla/firefox"],
    },
    Candidate {
        spec: "chrome",
        display: "Google Chrome",
        bins: &["google-chrome", "google-chrome-stable", "chrome"],
        dirs: &[".config/google-chrome"],
    },
    Candidate {
        spec: "chromium",
        display: "Chromium",
        bins: &["chromium", "chromium-browser"],
        dirs: &[".config/chromium"],
    },
    Candidate {
        spec: "brave",
        display: "Brave",
        bins: &["brave-browser", "brave"],
        dirs: &[".config/BraveSoftware/Brave-Browser"],
    },
    Candidate {
        spec: "edge",
        display: "Microsoft Edge",
        bins: &["microsoft-edge", "microsoft-edge-stable"],
        dirs: &[".config/microsoft-edge"],
    },
    Candidate {
        spec: "opera",
        display: "Opera",
        bins: &["opera"],
        dirs: &[".config/opera"],
    },
    Candidate {
        spec: "vivaldi",
        display: "Vivaldi",
        bins: &["vivaldi-stable", "vivaldi"],
        dirs: &[".config/vivaldi"],
    },
    Candidate {
        spec: "whale",
        display: "Whale",
        bins: &["whale"],
        dirs: &[".config/whale"],
    },
    Candidate {
        spec: "safari",
        display: "Safari",
        bins: &[],
        dirs: &["Library/Application Support/com.apple.Safari"],
    },
];

struct Found {
    spec: &'static str,
    display: &'static str,
    found: bool,
    has_profile: bool,
    note: String,
    session: Option<Session>,
}

pub async fn run(paths: &Paths, mut config: Config, options: Options) -> Result<()> {
    if options.status {
        return print_status(paths, &config).await;
    }

    let interactive = io::stdin().is_terminal();
    println!("utui setup — YouTube sign-in");
    println!();

    let (browser, mut session) = match options.browser.as_deref() {
        Some(raw) => {
            let spec = normalize_spec(raw);
            validate_spec(&spec)?;
            let session = check_session(&spec).await;
            (spec, session)
        }
        None => {
            if !interactive {
                bail!(
                    "`utui setup` prompts for a browser when run interactively; pass \
                     `--browser <name>` to configure directly, or `--status` to check."
                );
            }
            prompt_browser(&config).await?
        }
    };
    println!("  browser   {browser}");
    loop {
        match &session {
            Session::SignedIn => {
                println!("  session   ✓ signed in to YouTube ({browser})");
                break;
            }
            Session::Unknown(detail) => {
                println!("  session   ? {detail}");
                break;
            }
            Session::SignedOut(detail) => {
                println!("  session   ✗ {detail}");
                if !interactive {
                    break;
                }
                if !ask_yes_no("Open the YouTube sign-in page in your browser?", true)? {
                    break;
                }
                open_signin();
                read_line("Press Enter once you are signed in to re-check ")?;
                session = check_session(&browser).await;
            }
        }
    }

    let signed_out_detail: Option<String> = match &session {
        Session::SignedOut(detail) => Some(detail.clone()),
        _ => None,
    };
    if signed_out_detail.is_some()
        && interactive
        && !ask_yes_no(
            &format!("Save cookies_browser = \"{browser}\" anyway?"),
            false,
        )?
    {
        println!("Nothing saved.");
        return Ok(());
    }

    let mut probe_error = None;
    if !options.no_probe && signed_out_detail.is_none() {
        match probe(&browser).await {
            Ok(count) => println!("  probe     ✓ Watch Later returned {count} videos (live)"),
            Err(error) => {
                println!("  probe     ✗ {error}");
                probe_error = Some(error);
            }
        }
    }

    let account_sync = match options.account_sync {
        Some(value) => value,
        None if interactive => ask_yes_no(
            "Sync likes and Watch Later to your account (l / w keys)?",
            config.account_sync,
        )?,
        None => config.account_sync,
    };

    config.cookies_browser = Some(browser.clone());
    config.account_sync = account_sync;
    config.normalize();
    config.save(paths)?;
    println!();
    println!("Saved {}", paths.config_file().display());
    println!("  cookies_browser = \"{browser}\"");
    println!(
        "  account_sync    = {}",
        if account_sync { "true" } else { "false" }
    );

    if !interactive {
        if let Some(error) = probe_error {
            bail!("saved, but the live check failed: {error}");
        }
        if let Some(detail) = signed_out_detail {
            bail!("saved, but {browser} has no signed-in YouTube session: {detail}");
        }
    }

    println!();
    println!("Restart Utui to pick it up. Cookie feeds unlock right away:");
    println!("  f Feeds · w Watch Later · l Liked videos · s Saved videos · h History");
    if account_sync {
        println!("  L / W like or queue any video straight to your account");
    }
    Ok(())
}

async fn print_status(paths: &Paths, config: &Config) -> Result<()> {
    println!("utui — YouTube sign-in status");
    println!("  config file     {}", paths.config_file().display());
    match &config.cookies_browser {
        Some(browser) => println!("  cookies_browser {browser}"),
        None => println!("  cookies_browser not set  →  run: utui setup"),
    }
    println!(
        "  account_sync    {}",
        if config.account_sync { "on" } else { "off" }
    );
    if let Some(browser) = &config.cookies_browser {
        match check_session(browser).await {
            Session::SignedIn => println!("  session         ✓ signed in to YouTube via {browser}"),
            Session::SignedOut(detail) => {
                println!("  session         ✗ {detail}");
                println!(
                    "                  sign in to YouTube in {browser}, then rerun utui setup"
                );
            }
            Session::Unknown(detail) => println!("  session         ? {detail}"),
        }
    }
    Ok(())
}

async fn probe(browser: &str) -> Result<usize> {
    let mut spec = yt::FetchSpec::new(0, "https://www.youtube.com/playlist?list=WL", "Watch Later");
    spec.limit = 3;
    spec.cookies_browser = Some(browser.to_string());
    spec.requires_auth = true;
    spec.bypass_cache = true;
    Ok(yt::fetch(&spec).await?.items.len())
}

async fn check_session(browser: &str) -> Session {
    sync::session_check(browser).await
}

async fn prompt_browser(config: &Config) -> Result<(String, Session)> {
    println!("Utui signs in through your browser's cookie jar — yt-dlp reads it,");
    println!("Utui never stores cookies itself.");
    println!();

    let all = detect(&home_dir(), &env_path());
    let missing: Vec<&str> = all.iter().filter(|f| !f.found).map(|f| f.spec).collect();
    let mut present: Vec<Found> = all.into_iter().filter(|f| f.found).collect();

    if present.iter().any(|f| f.has_profile) {
        println!("Scanning browsers for a YouTube session…");
        println!();
    }
    for candidate in present.iter_mut().filter(|f| f.has_profile) {
        candidate.session = Some(check_session(candidate.spec).await);
    }

    let default = default_choice(&present, config.cookies_browser.as_deref());
    if let Some(current) = &config.cookies_browser {
        println!("  current setting: {current}");
    }
    for (index, candidate) in present.iter().enumerate() {
        println!(
            "  {}) {:<20} {}",
            index + 1,
            candidate.display,
            scan_state(candidate)
        );
    }
    if !missing.is_empty() {
        println!("  not found: {}", missing.join(", "));
    }
    if present.is_empty() {
        println!("  no supported browser detected — type what yt-dlp should read,");
        println!("  e.g. firefox, chrome, or firefox::/path/to/profile");
    } else {
        println!("  (or type any spec yt-dlp accepts, e.g. firefox::/path/to/profile)");
    }

    loop {
        let prompt = match default {
            Some(number) => format!("Browser [{number}]: "),
            None => "Browser: ".to_string(),
        };
        let answer = read_line(&prompt)?;
        match resolve_choice(&answer, &present, default) {
            Ok(spec) => {
                let scanned = present
                    .iter()
                    .find(|candidate| candidate.spec == spec)
                    .and_then(|candidate| candidate.session.clone());
                let session = match scanned {
                    Some(session) => session,
                    None => check_session(&spec).await,
                };
                return Ok((spec, session));
            }
            Err(error) => println!("  {error}"),
        }
    }
}

fn scan_state(candidate: &Found) -> String {
    if !candidate.has_profile {
        return candidate.note.clone();
    }
    let state = match &candidate.session {
        Some(Session::SignedIn) => "✓ YouTube session found".to_string(),
        Some(Session::SignedOut(_)) => "✗ no YouTube session".to_string(),
        Some(Session::Unknown(_)) => "? couldn't read cookies".to_string(),
        None => String::new(),
    };
    format!("{} · {state}", candidate.note)
}

fn default_choice(found: &[Found], current: Option<&str>) -> Option<usize> {
    if found.is_empty() {
        return None;
    }
    found
        .iter()
        .position(|candidate| matches!(candidate.session, Some(Session::SignedIn)))
        .or_else(|| current.and_then(|current| found.iter().position(|f| f.spec == current)))
        .map(|index| index + 1)
        .or(Some(1))
}

fn resolve_choice(input: &str, present: &[Found], default: Option<usize>) -> Result<String> {
    let input = input.trim();
    if input.is_empty() {
        if let Some(found) = default.and_then(|number| present.get(number - 1)) {
            return Ok(found.spec.to_string());
        }
        bail!("type a browser name, or pick a listed number");
    }
    if let Ok(index) = input.parse::<usize>() {
        let found = index.checked_sub(1).and_then(|i| present.get(i));
        let Some(found) = found else {
            bail!("pick a number 1..={} or type a browser name", present.len());
        };
        return Ok(found.spec.to_string());
    }
    let spec = normalize_spec(input);
    validate_spec(&spec)?;
    Ok(spec)
}

fn normalize_spec(raw: &str) -> String {
    let spec = raw.trim();
    match spec.split_once("::") {
        Some((head, rest)) => format!("{}::{rest}", head.to_ascii_lowercase()),
        None => spec.to_ascii_lowercase(),
    }
}

fn validate_spec(spec: &str) -> Result<()> {
    let name = spec
        .split("::")
        .next()
        .unwrap_or_default()
        .split('+')
        .next()
        .unwrap_or_default();
    if name.is_empty() {
        bail!("empty browser name — expected something like `firefox` or `chrome`");
    }
    if CANDIDATES.iter().any(|candidate| candidate.spec == name) {
        return Ok(());
    }
    bail!(
        "yt-dlp cannot read cookies from {name:?}; supported: {}",
        CANDIDATES
            .iter()
            .map(|candidate| candidate.spec)
            .collect::<Vec<_>>()
            .join(", ")
    )
}

fn detect(home: &Path, path_var: &str) -> Vec<Found> {
    let binary_dirs: Vec<&Path> = path_var
        .split(':')
        .filter(|dir| !dir.is_empty())
        .map(Path::new)
        .collect();
    CANDIDATES
        .iter()
        .filter(|candidate| candidate.spec != "safari" || cfg!(target_os = "macos"))
        .map(|candidate| {
            let bin = candidate
                .bins
                .iter()
                .find(|name| binary_dirs.iter().any(|dir| dir.join(name).is_file()));
            let has_profile = candidate.dirs.iter().any(|rel| home.join(rel).exists());
            let note = match (bin, has_profile) {
                (Some(bin), true) => format!("{bin} + profile"),
                (Some(bin), false) => format!("{bin} (no profile yet)"),
                (None, true) => "profile".to_string(),
                (None, false) => "not found".to_string(),
            };
            Found {
                spec: candidate.spec,
                display: candidate.display,
                found: bin.is_some() || has_profile,
                has_profile,
                note,
                session: None,
            }
        })
        .collect()
}

fn home_dir() -> PathBuf {
    directories::UserDirs::new()
        .map(|dirs| dirs.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn env_path() -> String {
    std::env::var("PATH").unwrap_or_default()
}

fn open_signin() {
    if let Err(error) = util::open_external(SIGNIN_URL) {
        println!("  (could not open a browser: {error} — open {SIGNIN_URL} yourself)");
    }
}

fn read_line(prompt: &str) -> Result<String> {
    print!("{prompt}");
    let _ = io::stdout().flush();
    let mut line = String::new();
    let read = io::stdin()
        .read_line(&mut line)
        .context("could not read input")?;
    if read == 0 {
        bail!("aborted (end of input)");
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

fn ask_yes_no(question: &str, default: bool) -> Result<bool> {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    loop {
        let answer = read_line(&format!("{question} {hint} "))?;
        match answer.trim().to_ascii_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" => return Ok(true),
            "n" | "no" => return Ok(false),
            _ => println!("  please answer y or n"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn choice_accepts_numbers_defaults_and_typed_specs() {
        let present = vec![
            Found {
                spec: "firefox",
                display: "Firefox",
                found: true,
                has_profile: true,
                note: String::new(),
                session: None,
            },
            Found {
                spec: "chrome",
                display: "Google Chrome",
                found: true,
                has_profile: true,
                note: String::new(),
                session: None,
            },
        ];
        assert_eq!(resolve_choice("2", &present, None).unwrap(), "chrome");
        assert_eq!(resolve_choice("", &present, Some(1)).unwrap(), "firefox");
        assert_eq!(
            resolve_choice("Firefox", &present, None).unwrap(),
            "firefox"
        );
        assert_eq!(
            resolve_choice("chromium", &present, None).unwrap(),
            "chromium"
        );
        assert!(resolve_choice("0", &present, None).is_err());
        assert!(resolve_choice("9", &present, None).is_err());
        assert!(resolve_choice("", &present, None).is_err());
        assert!(resolve_choice("netscape", &present, None).is_err());
    }

    #[test]
    fn default_prefers_signed_in_over_configured() {
        let scanned = |spec: &'static str, session| Found {
            spec,
            display: spec,
            found: true,
            has_profile: true,
            note: String::new(),
            session,
        };
        let signed_out = Session::SignedOut("no session".to_string());
        let found = vec![
            scanned("firefox", Some(signed_out.clone())),
            scanned("chrome", Some(Session::SignedIn)),
            scanned("opera", None),
        ];
        assert_eq!(default_choice(&found, Some("firefox")), Some(2));
        assert_eq!(default_choice(&found[..1], Some("firefox")), Some(1));
        assert_eq!(default_choice(&found[..2], None), Some(2));
        assert_eq!(default_choice(&[], None), None);
    }

    #[test]
    fn spec_validation_matches_yt_dlp() {
        assert!(validate_spec("brave").is_ok());
        assert!(validate_spec("firefox::/home/u/.librewolf/abc").is_ok());
        assert!(validate_spec("brave+yand2fz:").is_ok());
        assert!(validate_spec("").is_err());
        assert!(validate_spec("::").is_err());
        assert!(validate_spec("netscape").is_err());
        assert_eq!(normalize_spec("  Chrome::/tmp/Prof "), "chrome::/tmp/Prof");
    }

    #[test]
    fn detects_browsers_from_binaries_and_profiles() {
        let root = std::env::temp_dir().join(format!("utui-setup-{}", std::process::id()));
        let home = root.join("home");
        let bin = root.join("bin");
        fs::create_dir_all(home.join(".config/chromium")).unwrap();
        fs::create_dir_all(home.join(".config/mozilla/firefox")).unwrap();
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("brave-browser"), b"").unwrap();

        let found = detect(&home, bin.to_str().unwrap());
        let spec = |name: &str| {
            found
                .iter()
                .find(|candidate| candidate.spec == name)
                .unwrap_or_else(|| panic!("{name} missing from detection"))
        };
        assert!(spec("chromium").found, "profile-only browsers count");
        assert!(spec("brave").found, "PATH binaries count");
        assert!(
            spec("firefox").found && spec("firefox").has_profile,
            "XDG-style Firefox profile counts"
        );
        assert!(cfg!(target_os = "macos") || !found.iter().any(|c| c.spec == "safari"));

        fs::remove_dir_all(&root).ok();
    }
}
