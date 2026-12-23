use anyhow::{Context, Result};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub fn format_duration(seconds: Option<u64>) -> String {
    let Some(seconds) = seconds else {
        return "—".to_string();
    };
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

pub fn format_views(views: Option<u64>) -> String {
    let Some(views) = views else {
        return "—".to_string();
    };
    if views >= 1_000_000_000 {
        format!("{:.1}B", views as f64 / 1_000_000_000.0)
    } else if views >= 1_000_000 {
        format!("{:.1}M", views as f64 / 1_000_000.0)
    } else if views >= 1_000 {
        format!("{:.1}K", views as f64 / 1_000.0)
    } else {
        views.to_string()
    }
}

pub fn truncate(value: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if value.width() <= max_width {
        return value.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let mut output = String::new();
    let mut width = 0;
    for character in value.chars() {
        let character_width = UnicodeWidthChar::width(character).unwrap_or(0);
        if width + character_width >= max_width {
            break;
        }
        output.push(character);
        width += character_width;
    }
    output.push('…');
    output
}

pub fn display_width(value: &str) -> usize {
    UnicodeWidthStr::width(value)
}

pub fn parse_percent(line: &str) -> Option<u8> {
    let percent_position = line.rfind('%')?;
    let before = &line[..percent_position];
    let token = before.split_whitespace().last()?;
    let value: f64 = token.parse().ok()?;
    Some(value.clamp(0.0, 100.0).round() as u8)
}

pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn write_atomic(path: &Path, contents: impl AsRef<[u8]>) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create directory {}", parent.display()))?;
    }
    let temporary = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&temporary, contents.as_ref())
        .with_context(|| format!("could not write {}", temporary.display()))?;
    fs::rename(&temporary, path)
        .with_context(|| format!("could not replace {}", path.display()))?;
    Ok(())
}

/// Cache files older than this are pruned even if the directory is small.
pub const CACHE_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Keep at most `keep` files and drop anything older than [`CACHE_MAX_AGE`].
pub fn prune_cache_dir(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut files: Vec<(SystemTime, std::path::PathBuf)> = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if let Ok(modified) = meta.modified() {
            if now
                .duration_since(modified)
                .is_ok_and(|age| age > CACHE_MAX_AGE)
            {
                let _ = fs::remove_file(&path);
                continue;
            }
            files.push((modified, path));
        }
    }
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|(modified, _)| *modified);
    let excess = files.len() - keep;
    for (_, path) in files.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
}

pub fn copy_to_clipboard(value: &str) -> Result<()> {
    let candidates: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];

    for (program, args) in candidates {
        let Ok(mut child) = Command::new(program)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            if stdin.write_all(value.as_bytes()).is_err() {
                continue;
            }
        }
        if child.wait().map(|status| status.success()).unwrap_or(false) {
            return Ok(());
        }
    }

    anyhow::bail!("no clipboard tool found (install wl-clipboard, xclip, or xsel)")
}

pub fn open_external(target: &str) -> Result<()> {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(program)
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("could not launch {program}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations() {
        assert_eq!(format_duration(Some(9)), "0:09");
        assert_eq!(format_duration(Some(65)), "1:05");
        assert_eq!(format_duration(Some(3_661)), "1:01:01");
        assert_eq!(format_duration(None), "—");
    }

    #[test]
    fn formats_views() {
        assert_eq!(format_views(Some(999)), "999");
        assert_eq!(format_views(Some(1_500)), "1.5K");
        assert_eq!(format_views(Some(2_300_000)), "2.3M");
        assert_eq!(format_views(None), "—");
    }

    #[test]
    fn parses_progress() {
        assert_eq!(
            parse_percent("[download]  42.7% of 10.00MiB at 1.00MiB/s ETA 00:05"),
            Some(43)
        );
        assert_eq!(parse_percent("[download] Destination: file.mp4"), None);
    }

    #[test]
    fn truncates_wide_text() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate("日本語", 4), "日…");
    }

    #[test]
    fn prune_cache_dir_keeps_the_newest_files() {
        let dir = std::env::temp_dir().join(format!("utui-prune-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..8 {
            std::fs::write(dir.join(format!("f{i}.json")), "{}").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        prune_cache_dir(&dir, 5);

        for i in 0..3 {
            assert!(
                !dir.join(format!("f{i}.json")).exists(),
                "oldest f{i} should be pruned"
            );
        }
        for i in 3..8 {
            assert!(
                dir.join(format!("f{i}.json")).exists(),
                "newest f{i} should survive"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_cache_dir_drops_expired_files_even_when_under_the_count() {
        let dir = std::env::temp_dir().join(format!("utui-prune-age-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = dir.join("old.json");
        let fresh = dir.join("fresh.json");
        std::fs::write(&old, "{}").unwrap();
        std::fs::write(&fresh, "{}").unwrap();
        let stale = SystemTime::now() - Duration::from_secs(9 * 24 * 60 * 60);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(stale)
            .unwrap();

        prune_cache_dir(&dir, 10);

        assert!(!old.exists(), "files past the TTL are removed");
        assert!(fresh.exists(), "fresh files survive");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
