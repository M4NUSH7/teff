//! Download, verification, range resumption, and archive extraction.
//!
//! Downloads use temporary files and atomic renames so that nothing is half-installed
//! after an interrupted download.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use std::io::Read;

#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    #[error("network error while downloading {url}: {source}")]
    Network {
        url: String,
        source: reqwest::Error,
    },
    #[error("http status {status} for {url}")]
    HttpStatus {
        url: String,
        status: reqwest::StatusCode,
    },
    #[error("io error on {}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("size mismatch for {file}: expected {expected} bytes, got {actual} bytes")]
    SizeMismatch {
        file: String,
        expected: u64,
        actual: u64,
    },
    #[error("sha256 mismatch for {file}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        file: String,
        expected: String,
        actual: String,
    },
    #[error("archive error on {file}: {message}")]
    Archive { file: String, message: String },
    #[error("file not found: {}", path.display())]
    NotFound { path: PathBuf },
}

pub type Result<T, E = FetchError> = std::result::Result<T, E>;

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> FetchError + '_ {
    move |source| FetchError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// An HTTP client with a user agent and the two timeouts a start-time task needs.
pub fn timed_client(
    user_agent: &str,
    connect: std::time::Duration,
    total: std::time::Duration,
) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(user_agent)
        .connect_timeout(connect)
        .timeout(total)
        .build()
}

/// Renames `from` over `to`; on Windows a file in use is tried 5 times over 1 second.
pub fn rename_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    retry_busy(|| std::fs::rename(from, to))
}

/// Opens `path` for reading and drops it; on Windows a file in use is tried 5 times over 1 second.
pub fn open_retry(path: &Path) -> std::io::Result<()> {
    retry_busy(|| File::open(path).map(drop))
}

fn retry_busy(mut action: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    let tries = if cfg!(windows) { 5 } else { 1 };
    let mut last = Ok(());
    for attempt in 0..tries {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        last = action();
        if last.is_ok() {
            break;
        }
    }
    last
}

/// The SHA-256 of a file as lower-case hex.
pub fn sha256_file(path: &Path) -> std::io::Result<String> {
    let mut f = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

fn display_name(dest: &Path) -> String {
    dest.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| dest.display().to_string())
}

/// Fetches a small text body (a manifest, a checksum file). A non-success status is an error.
pub async fn get_text(client: &reqwest::Client, url: &str) -> Result<String> {
    let network = |source| FetchError::Network {
        url: url.to_string(),
        source,
    };
    let resp = client.get(url).send().await.map_err(network)?;
    if !resp.status().is_success() {
        return Err(FetchError::HttpStatus {
            url: url.to_string(),
            status: resp.status(),
        });
    }
    resp.text().await.map_err(network)
}

/// Checks a finished `.part` file against the expected size and SHA-256 and, when both
/// hold, renames it to `dest`. On any mismatch the part file is removed.
fn finish_part(
    part_path: &Path,
    dest: &Path,
    expected_sha256: &str,
    expected_size: Option<u64>,
) -> Result<()> {
    if let Some(exp) = expected_size {
        let actual = std::fs::metadata(part_path).map_err(io(part_path))?.len();
        if actual != exp {
            let _ = std::fs::remove_file(part_path);
            return Err(FetchError::SizeMismatch {
                file: display_name(dest),
                expected: exp,
                actual,
            });
        }
    }

    let actual_sha = sha256_file(part_path).map_err(io(part_path))?;
    if !actual_sha.eq_ignore_ascii_case(expected_sha256) {
        let _ = std::fs::remove_file(part_path);
        return Err(FetchError::ChecksumMismatch {
            file: display_name(dest),
            expected: expected_sha256.to_string(),
            actual: actual_sha,
        });
    }

    std::fs::rename(part_path, dest).map_err(io(dest))
}

/// Downloads a URL to `dest`, verifying SHA-256 and size. Resumes partial files if supported.
/// The caller decides whether `dest` needs fetching at all.
pub async fn download_file(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    expected_sha256: &str,
    expected_size: Option<u64>,
) -> Result<()> {
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(io(parent))?;

    let part_path = dest.with_extension("part");
    let existing_len = if part_path.exists() {
        std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };

    let mut request = client.get(url);
    let mut resuming = false;
    if existing_len > 0
        && let Some(exp_size) = expected_size
        && existing_len < exp_size
    {
        request = request.header("Range", format!("bytes={existing_len}-"));
        resuming = true;
    }

    let mut response = request
        .send()
        .await
        .map_err(|source| FetchError::Network {
            url: url.to_string(),
            source,
        })?;

    let status = response.status();
    let mut file = if resuming && status == reqwest::StatusCode::PARTIAL_CONTENT {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&part_path)
            .map_err(io(&part_path))?
    } else {
        if !status.is_success() {
            return Err(FetchError::HttpStatus {
                url: url.to_string(),
                status,
            });
        }
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part_path)
            .map_err(io(&part_path))?
    };

    let mut total_len = if resuming && status == reqwest::StatusCode::PARTIAL_CONTENT {
        existing_len
    } else {
        0
    };

    while let Some(chunk) = response.chunk().await.map_err(|source| FetchError::Network {
        url: url.to_string(),
        source,
    })? {
        file.write_all(&chunk).map_err(io(&part_path))?;
        total_len += chunk.len() as u64;

        if let Some(exp) = expected_size
            && total_len > exp
        {
            drop(file);
            let _ = std::fs::remove_file(&part_path);
            return Err(FetchError::SizeMismatch {
                file: display_name(dest),
                expected: exp,
                actual: total_len,
            });
        }
    }
    drop(file);

    finish_part(&part_path, dest, expected_sha256, expected_size)
}

/// Copies a file from `src` to `dest` via a temporary file, verifying its size and SHA-256.
/// The caller decides whether `dest` needs copying at all.
pub fn copy_and_verify(
    src: &Path,
    dest: &Path,
    expected_sha256: &str,
    expected_size: Option<u64>,
) -> Result<()> {
    if !src.is_file() {
        return Err(FetchError::NotFound {
            path: src.to_path_buf(),
        });
    }

    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(io(parent))?;

    let part_path = dest.with_extension("part");
    std::fs::copy(src, &part_path).map_err(|source| {
        let _ = std::fs::remove_file(&part_path);
        FetchError::Io {
            path: part_path.clone(),
            source,
        }
    })?;

    finish_part(&part_path, dest, expected_sha256, expected_size)
}

/// Unpacks the binary `binary_name` from an archive into `dest_dir`.
pub fn unpack_binary(archive_path: &Path, dest_dir: &Path, binary_name: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dest_dir).map_err(io(dest_dir))?;

    let file_name = archive_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let target_file = dest_dir.join(binary_name);
    let tmp_dest = dest_dir.join(format!(".tmp-{}", binary_name));

    if file_name.ends_with(".zip") {
        let file = File::open(archive_path).map_err(io(archive_path))?;
        let mut zip = zip::ZipArchive::new(file).map_err(|e| FetchError::Archive {
            file: file_name.clone(),
            message: e.to_string(),
        })?;

        let mut found = false;
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| FetchError::Archive {
                file: file_name.clone(),
                message: e.to_string(),
            })?;
            let entry_name = entry.name().replace('\\', "/");
            let base_name = entry_name.split('/').next_back().unwrap_or("");
            if base_name == binary_name || base_name == binary_name.trim_end_matches(".exe") {
                let mut out = File::create(&tmp_dest).map_err(io(&tmp_dest))?;
                std::io::copy(&mut entry, &mut out).map_err(io(&tmp_dest))?;
                found = true;
                break;
            }
        }
        if !found {
            return Err(FetchError::Archive {
                file: file_name,
                message: format!("binary '{binary_name}' not found in zip archive"),
            });
        }
    } else if file_name.ends_with(".tar.gz") || file_name.ends_with(".tgz") {
        let file = File::open(archive_path).map_err(io(archive_path))?;
        let gz = flate2::read::GzDecoder::new(file);
        let mut tar = tar::Archive::new(gz);

        let mut found = false;
        for entry_res in tar.entries().map_err(io(archive_path))? {
            let mut entry = entry_res.map_err(io(archive_path))?;
            let path_bytes = entry.path_bytes();
            let entry_str = String::from_utf8_lossy(&path_bytes).replace('\\', "/");
            let base_name = entry_str.split('/').next_back().unwrap_or("");
            if base_name == binary_name || base_name == binary_name.trim_end_matches(".exe") {
                let mut out = File::create(&tmp_dest).map_err(io(&tmp_dest))?;
                std::io::copy(&mut entry, &mut out).map_err(io(&tmp_dest))?;
                found = true;
                break;
            }
        }
        if !found {
            return Err(FetchError::Archive {
                file: file_name,
                message: format!("binary '{binary_name}' not found in tar.gz archive"),
            });
        }
    } else {
        return Err(FetchError::Archive {
            file: file_name,
            message: "unsupported archive format".to_string(),
        });
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_dest, std::fs::Permissions::from_mode(0o755));
    }

    rename_retry(&tmp_dest, &target_file).map_err(io(&target_file))?;
    Ok(target_file)
}
