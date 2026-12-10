//! `teff update [--check]`.
//!
//! Checks for and installs binary updates against GitHub releases of `REPO`,
//! verifying release checksums. Runs `teff setup` on completion so new model/RTK
//! pins are downloaded.

use std::process::ExitCode;

use crate::fetch;
use crate::release;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, serde::Deserialize)]
pub struct ReleaseInfo {
    #[serde(default)]
    pub tag_name: String,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Debug, serde::Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("network error: {0}")]
    Network(#[from] reqwest::Error),
    #[error("fetch error: {0}")]
    Fetch(#[from] fetch::FetchError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("update error: {0}")]
    Message(String),
}

pub type Result<T, E = UpdateError> = std::result::Result<T, E>;

/// Queries the latest release information.
pub async fn fetch_latest_release(client: &reqwest::Client) -> Result<ReleaseInfo> {
    let urls = release::latest_release_urls();
    let mut failure = None;
    for url in &urls {
        let resp = client
            .get(url)
            .header("User-Agent", "teff-updater")
            .send()
            .await?;
        if resp.status().is_success() {
            return resp.json::<ReleaseInfo>().await.map_err(Into::into);
        }
        failure.get_or_insert_with(|| {
            format!("failed to fetch latest release from {url}: status {}", resp.status())
        });
    }
    Err(UpdateError::Message(failure.unwrap_or_else(|| "no release URL".to_string())))
}

pub fn run(check: bool) -> ExitCode {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("teff update: failed to create runtime: {e}");
            return ExitCode::FAILURE;
        }
    };

    match rt.block_on(run_async(check)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("teff update: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The SHA-256 the release publishes for `asset_name`: from `<asset>.sha256`, else from the
/// line for the asset in `sha256.sum`. Missing or malformed is an error.
async fn release_checksum(
    client: &reqwest::Client,
    assets: &[ReleaseAsset],
    asset_name: &str,
) -> Result<String> {
    let own = format!("{asset_name}.sha256");
    let found = if let Some(cs) = assets.iter().find(|a| a.name == own) {
        let text = fetch::get_text(client, &cs.browser_download_url).await?;
        text.split_whitespace().next().map(str::to_string)
    } else if let Some(sum) = assets.iter().find(|a| a.name == "sha256.sum") {
        let text = fetch::get_text(client, &sum.browser_download_url).await?;
        text.lines().find_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let name = parts.next()?.trim_start_matches('*');
            (name == asset_name || name.ends_with(&format!("/{asset_name}"))).then(|| hash.to_string())
        })
    } else {
        None
    };

    match found {
        Some(hash) if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(hash),
        Some(_) => Err(UpdateError::Message(format!(
            "the release checksum for '{asset_name}' is not a SHA-256; nothing was installed"
        ))),
        None => Err(UpdateError::Message(format!(
            "the release publishes no checksum for '{asset_name}' ('{own}' or 'sha256.sum'); nothing was installed"
        ))),
    }
}

async fn run_async(check: bool) -> Result<()> {
    if !check {
        crate::provider_cmd::refresh_for_update().await;
    }
    let client = reqwest::Client::builder().build()?;
    let latest = fetch_latest_release(&client).await?;
    let latest_ver = latest.tag_name.trim_start_matches('v').to_string();

    if check {
        println!("current version: {CURRENT_VERSION}");
        println!("latest version:  {latest_ver}");
        if latest_ver == CURRENT_VERSION {
            println!("teff is up to date");
        }
        return Ok(());
    }

    if latest_ver == CURRENT_VERSION {
        println!("teff is already up to date ({CURRENT_VERSION})");
        return Ok(());
    }

    let triple = crate::cmd::setup::current_target_triple();
    let archive_ext = if cfg!(windows) { ".zip" } else { ".tar.gz" };
    let expected_asset_name = format!("teff-{triple}{archive_ext}");

    let asset = latest
        .assets
        .iter()
        .find(|a| a.name == expected_asset_name)
        .ok_or_else(|| {
            UpdateError::Message(format!(
                "no release asset found matching '{expected_asset_name}'"
            ))
        })?;

    // The release must publish a checksum for the archive (a `.sha256` file or a `sha256.sum`
    // listing); an archive nothing vouches for is never installed.
    let sha256 = release_checksum(&client, &latest.assets, &expected_asset_name).await?;

    let temp_dir = std::env::temp_dir().join(format!("teff-update-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir)?;
    struct TempCleaner(std::path::PathBuf);
    impl Drop for TempCleaner {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleaner = TempCleaner(temp_dir.clone());
    let temp_archive = temp_dir.join(&asset.name);

    fetch::download_file(&client, &asset.browser_download_url, &temp_archive, &sha256, None).await?;

    let bin_name = if cfg!(windows) { "teff.exe" } else { "teff" };
    let new_bin = fetch::unpack_binary(&temp_archive, &temp_dir, bin_name)?;

    let current_exe = std::env::current_exe()?;
    self_replace::self_replace(&new_bin)?;

    println!("updated teff to {latest_ver}");

    // Run setup from the new binary so updated pins download
    let status = std::process::Command::new(&current_exe)
        .arg("setup")
        .status()?;
    if !status.success() {
        eprintln!("warning: teff setup exited with status {status}");
    }

    Ok(())
}
