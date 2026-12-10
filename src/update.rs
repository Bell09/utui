
use serde::Deserialize;
use std::time::Duration;

pub const RELEASES_PAGE: &str = "https://github.com/Bell09/utui/releases";

const LATEST_RELEASE_API: &str = "https://api.github.com/repos/Bell09/utui/releases/latest";

pub const CHECK_INTERVAL_SECS: i64 = 24 * 60 * 60;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {

    pub current: String,

    pub latest: String,

    pub url: String,
}

#[derive(Debug, Deserialize)]
struct LatestRelease {
    tag_name: String,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

pub async fn check() -> Option<Update> {
    let client = reqwest::Client::builder()
        .user_agent(concat!("utui/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    let response = client
        .get(LATEST_RELEASE_API)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }

    let body = response.text().await.ok()?;
    parse_release(&body)
}

fn parse_release(body: &str) -> Option<Update> {
    let release: LatestRelease = serde_json::from_str(body).ok()?;
    if release.draft || release.prerelease {
        return None;
    }
    let latest = display_version(&release.tag_name)?;
    let current = display_version(current_version())?;
    if !is_newer(&latest, &current) {
        return None;
    }
    let url = release
        .html_url
        .filter(|url| !url.trim().is_empty())
        .unwrap_or_else(|| RELEASES_PAGE.to_string());
    Some(Update {
        current,
        latest,
        url,
    })
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn display_version(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next().unwrap_or(trimmed);
    (!core.is_empty()).then(|| core.to_string())
}

fn parse_version(value: &str) -> Option<Vec<u64>> {
    let core = display_version(value)?;
    let parts: Vec<u64> = core
        .split('.')
        .map(|part| part.parse().ok())
        .collect::<Option<_>>()?;
    (!parts.is_empty()).then_some(parts)
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    let (Some(latest), Some(current)) = (parse_version(latest), parse_version(current)) else {
        return false;
    };
    let components = latest.len().max(current.len());
    for index in 0..components {
        let right = latest.get(index).copied().unwrap_or(0);
        let left = current.get(index).copied().unwrap_or(0);
        if right != left {
            return right > left;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_versions_compare_component_by_component() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(is_newer("v0.10.0", "v0.9.9"));
        assert!(is_newer("1.0", "0.99.99"));
        assert!(!is_newer("v0.1.0", "0.1.0"));
        assert!(!is_newer("1.2", "1.2.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(
            !is_newer("nightly", "0.1.0"),
            "a stray tag is not an update"
        );
        assert!(!is_newer("", "0.1.0"));
    }

    #[test]
    fn display_versions_drop_the_tag_prefix_and_metadata() {
        assert_eq!(display_version("v0.2.0").as_deref(), Some("0.2.0"));
        assert_eq!(display_version("1.4.2-beta.1").as_deref(), Some("1.4.2"));
        assert_eq!(display_version("  V2.0  ").as_deref(), Some("2.0"));
        assert_eq!(display_version("v").as_deref(), None);
    }

    #[test]
    fn a_newer_release_becomes_an_update_offer() {
        let body = r#"{
            "tag_name": "v999.0.0",
            "html_url": "https://github.com/Bell09/utui/releases/tag/v999.0.0",
            "draft": false,
            "prerelease": false
        }"#;
        let update = parse_release(body).expect("a newer release is offered");
        assert_eq!(update.latest, "999.0.0");
        assert_eq!(update.current, current_version());
        assert_eq!(
            update.url,
            "https://github.com/Bell09/utui/releases/tag/v999.0.0"
        );
    }

    #[test]
    fn current_draft_and_prerelease_releases_stay_silent() {
        let current = format!(
            r#"{{"tag_name":"v{}","html_url":"x","draft":false,"prerelease":false}}"#,
            current_version()
        );
        assert!(parse_release(&current).is_none());

        let draft = r#"{"tag_name":"v999.0.0","draft":true,"prerelease":false}"#;
        assert!(parse_release(draft).is_none());
        let prerelease = r#"{"tag_name":"v999.0.0","draft":false,"prerelease":true}"#;
        assert!(parse_release(prerelease).is_none());
        assert!(parse_release("not json").is_none());
        assert!(parse_release("{}").is_none());
    }

    #[test]
    fn a_missing_release_link_falls_back_to_the_releases_page() {
        let body = r#"{"tag_name":"v999.0.0","draft":false,"prerelease":false}"#;
        let update = parse_release(body).expect("newer release");
        assert_eq!(update.url, RELEASES_PAGE);
    }
}
