use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::{DownloadError, http, storage::Stage};

/// Per-transfer limits and optional expectations supplied by a trusted caller.
#[derive(Clone)]
pub struct DownloadConfig {
    pub max_bytes: u64,
    pub connect_timeout: Duration,
    /// Time to receive response headers after connecting, independently for each redirect hop.
    pub header_timeout: Duration,
    pub no_progress_timeout: Duration,
    pub max_redirects: usize,
    pub trusted_length: Option<u64>,
    pub trusted_sha256: Option<[u8; 32]>,
    /// If supplied, trust only this PEM root instead of the system roots.
    pub trusted_root_pem: Option<Vec<u8>>,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            max_bytes: 8 * 1024 * 1024 * 1024,
            connect_timeout: Duration::from_secs(15),
            header_timeout: Duration::from_secs(30),
            no_progress_timeout: Duration::from_secs(30),
            max_redirects: 5,
            trusted_length: None,
            trusted_sha256: None,
            trusted_root_pem: None,
        }
    }
}

#[derive(Debug, Copy, Clone)]
pub struct DownloadProgress {
    pub received: u64,
    /// Bytes in successful whole writes. A syscall may write part of a failed chunk.
    pub written: u64,
    pub total: Option<u64>,
    pub elapsed: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verification {
    LocalReadback,
    TrustedSha256,
}

#[derive(Debug)]
pub struct DownloadResult {
    /// Absolute destination path verified against the bound directory after publication.
    /// Later namespace changes can invalidate this pathname.
    pub destination: PathBuf,
    pub written: u64,
    pub elapsed: Duration,
    pub sha256: [u8; 32],
    pub verification: Verification,
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, DownloadError> + Send + 'static,
) -> Result<T, DownloadError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| DownloadError::Worker)?
}

/// Download one whole resource on a Tokio runtime with I/O and timers enabled.
/// Progress callbacks run inline; keep them short. Success includes verified
/// readback and exclusive publication. Dropping the future during blocking
/// finalization may still publish the file. No partial file is resumable.
pub async fn download(
    input: &str,
    destination: impl AsRef<Path>,
    config: &DownloadConfig,
    progress: impl FnMut(DownloadProgress),
) -> Result<DownloadResult, DownloadError> {
    validate(config)?;
    let start = Instant::now();
    let url = http::parse_url(input)?;
    let destination = destination.as_ref().to_owned();
    let stage = blocking(move || Stage::create(&destination)).await?;
    let response = http::request(url, config).await?;
    consume(response, stage, config, progress, start).await
}

pub(crate) fn validate(config: &DownloadConfig) -> Result<(), DownloadError> {
    if [
        config.connect_timeout,
        config.header_timeout,
        config.no_progress_timeout,
    ]
    .into_iter()
    .any(|timeout| timeout.is_zero() || Instant::now().checked_add(timeout).is_none())
    {
        return Err(DownloadError::Configuration(
            "timeouts must be positive and representable",
        ));
    }
    if config
        .trusted_length
        .is_some_and(|length| length > config.max_bytes)
    {
        return Err(DownloadError::Limit);
    }
    Ok(())
}

async fn consume(
    mut response: reqwest::Response,
    mut stage: Stage,
    config: &DownloadConfig,
    mut progress: impl FnMut(DownloadProgress),
    start: Instant,
) -> Result<DownloadResult, DownloadError> {
    let total = response_length(&response, config)?;
    let mut state = DownloadProgress {
        received: 0,
        written: 0,
        total,
        elapsed: start.elapsed(),
    };
    progress(state);
    loop {
        let next = next_chunk(&mut response, config.no_progress_timeout).await?;
        let Some(bytes) = next else { break };
        let increment = u64::try_from(bytes.as_ref().len()).map_err(|_| DownloadError::Limit)?;
        state.received = state
            .received
            .checked_add(increment)
            .ok_or(DownloadError::Limit)?;
        state.elapsed = start.elapsed();
        progress(state);
        enforce_length(state.received, config.max_bytes, total)?;
        stage = blocking(move || {
            stage.write(bytes.as_ref())?;
            Ok(stage)
        })
        .await?;
        state.written = state
            .written
            .checked_add(increment)
            .ok_or(DownloadError::Limit)?;
        state.elapsed = start.elapsed();
        progress(state);
    }
    if total.is_some_and(|length| state.written != length) {
        return Err(DownloadError::Length);
    }
    let expected = config.trusted_sha256;
    let (destination, digest) = blocking(move || stage.publish(state.written, expected)).await?;
    tracing::debug!(bytes = state.written, "published verified download");
    Ok(DownloadResult {
        destination,
        written: state.written,
        elapsed: start.elapsed(),
        sha256: digest,
        verification: if expected.is_some() {
            Verification::TrustedSha256
        } else {
            Verification::LocalReadback
        },
    })
}

pub(crate) fn response_length(
    response: &reqwest::Response,
    config: &DownloadConfig,
) -> Result<Option<u64>, DownloadError> {
    if response.status() != reqwest::StatusCode::OK {
        return Err(DownloadError::Status(response.status().as_u16()));
    }
    http::length(response.headers(), config)
}

pub(crate) async fn next_chunk(
    response: &mut reqwest::Response,
    budget: Duration,
) -> Result<Option<impl AsRef<[u8]> + Send + use<>>, DownloadError> {
    next_chunk_classified(response, budget)
        .await
        .map_err(|failure| failure.error)
}

pub(crate) async fn next_chunk_classified(
    response: &mut reqwest::Response,
    budget: Duration,
) -> Result<Option<impl AsRef<[u8]> + Send + use<>>, http::NetworkFailure> {
    tokio::time::timeout(budget, async {
        loop {
            match response.chunk().await.map_err(http::NetworkFailure::body)? {
                Some(chunk) if chunk.is_empty() => continue,
                value => return Ok(value),
            }
        }
    })
    .await
    .map_err(|_| DownloadError::BodyTimeout)?
}

pub(crate) fn enforce_length(
    received: u64,
    limit: u64,
    total: Option<u64>,
) -> Result<(), DownloadError> {
    if received > limit {
        return Err(DownloadError::Limit);
    }
    if total.is_some_and(|length| received > length) {
        return Err(DownloadError::Length);
    }
    Ok(())
}

#[cfg(all(test, target_os = "macos"))]
mod wire_tests;
