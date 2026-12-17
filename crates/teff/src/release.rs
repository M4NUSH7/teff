//! The release repository and asset URL resolution. Nothing else in the crate names the
//! repository.

/// The repository URL assumed for official releases.
pub const REPO: &str = "https://github.com/M4NUSH7/teff";

/// Environment variable that overrides the release download base for tests and mirrors.
pub const TEFF_RELEASE_BASE_ENV: &str = "TEFF_RELEASE_BASE";

const GITHUB: &str = "https://github.com/";
const GITHUB_API: &str = "https://api.github.com";

/// The mirror base from `$TEFF_RELEASE_BASE`, if set and non-empty.
fn mirror_base() -> Option<String> {
    match std::env::var(TEFF_RELEASE_BASE_ENV) {
        Ok(val) if !val.trim().is_empty() => Some(val.trim().trim_end_matches('/').to_string()),
        _ => None,
    }
}

/// `owner/name` of `REPO`.
fn repo_slug() -> &'static str {
    REPO.strip_prefix(GITHUB).unwrap_or(REPO).trim_matches('/')
}

/// Where the latest release is described, in the order to try. GitHub has one place; a
/// mirror serves it either at `<base>/releases/latest` or under the API's `repos/` path.
pub fn latest_release_urls() -> Vec<String> {
    let slug = repo_slug();
    match mirror_base() {
        Some(base) => vec![
            format!("{base}/releases/latest"),
            format!("{base}/repos/{slug}/releases/latest"),
        ],
        None => vec![format!("{GITHUB_API}/repos/{slug}/releases/latest")],
    }
}

/// Download URL of an RTK asset: `$TEFF_RELEASE_BASE` if set, else the pinned RTK `source`.
pub fn rtk_asset_url(source: &str, tag: &str, asset: &str) -> String {
    rtk_url(mirror_base().as_deref(), source, tag, asset)
}

fn rtk_url(mirror: Option<&str>, source: &str, tag: &str, asset: &str) -> String {
    let base = mirror.map_or_else(|| source.trim_end_matches('/').to_string(), str::to_string);
    format!("{base}/releases/download/{tag}/{asset}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtk_url_defaults_to_the_rtk_release() {
        assert_eq!(
            rtk_url(None, "https://github.com/rtk-ai/rtk/", "v1.4.0", "rtk-oss-x86_64-pc-windows-msvc.zip"),
            "https://github.com/rtk-ai/rtk/releases/download/v1.4.0/rtk-oss-x86_64-pc-windows-msvc.zip"
        );
    }

    #[test]
    fn rtk_url_follows_the_mirror_when_set() {
        assert_eq!(
            rtk_url(Some("http://127.0.0.1:9"), "https://github.com/rtk-ai/rtk", "v1.4.0", "rtk.zip"),
            "http://127.0.0.1:9/releases/download/v1.4.0/rtk.zip"
        );
    }

    #[test]
    fn the_api_url_comes_from_repo() {
        assert!(REPO.starts_with(GITHUB), "REPO must be a github.com URL");
        assert_eq!(repo_slug(), "M4NUSH7/teff", "the updater reads the public repository");
        let slug = repo_slug();
        assert_eq!(slug.matches('/').count(), 1, "{slug}");
        if mirror_base().is_none() {
            assert_eq!(
                latest_release_urls(),
                vec![format!("https://api.github.com/repos/{slug}/releases/latest")]
            );
        }
    }
}
