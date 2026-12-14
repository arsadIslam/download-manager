//! Platform-independent entry point for the download manager.

#![deny(unsafe_code)]

mod download;
mod error;
mod http;
mod manager;
mod storage;
#[cfg(all(test, target_os = "macos"))]
#[path = "../tests/support/mod.rs"]
mod test_support;

pub use download::{DownloadConfig, DownloadProgress, DownloadResult, Verification, download};
pub use error::DownloadError;
pub use manager::{
    DownloadExpectations, DownloadId, DownloadManager, DownloadState, ManagerConfig, ManagerError,
    RetryPolicy, Snapshot,
};

/// Version of the core library linked by the consumer.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
