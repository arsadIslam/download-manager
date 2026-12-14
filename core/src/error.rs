use thiserror::Error;

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("invalid HTTP(S) URL")]
    InvalidUrl,
    #[error("invalid configuration: {0}")]
    Configuration(&'static str),
    #[error("HTTP status {0}")]
    Status(u16),
    #[error("redirect rejected")]
    Redirect,
    #[error("HTTP request or response headers failed")]
    Transport,
    #[error("connection failed (DNS, TCP or TLS)")]
    Connect,
    #[error("connecting timed out")]
    ConnectTimeout,
    #[error("waiting for response headers timed out")]
    HeaderTimeout,
    #[error("waiting for body data timed out")]
    BodyTimeout,
    #[error("body transfer failed or framing was incomplete or malformed")]
    Body,
    #[error("invalid response: {0}")]
    Framing(&'static str),
    #[error("download exceeds configured byte limit")]
    Limit,
    #[error("length verification failed")]
    Length,
    #[error("trusted SHA-256 mismatch")]
    Digest,
    #[error("staged file failed readback verification")]
    Readback,
    #[error("destination exists")]
    DestinationExists,
    #[error("the selected destination directory is unavailable")]
    DestinationUnavailable,
    #[error("the file was published but its directory path could not be verified")]
    PublishedPathUnavailable,
    #[error("file operation failed: {0}")]
    Storage(#[from] std::io::Error),
    #[error("blocking file worker stopped")]
    Worker,
}

impl From<reqwest::Error> for DownloadError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            Self::ConnectTimeout
        } else if error.is_redirect() {
            Self::Redirect
        } else if error.is_connect() {
            Self::Connect
        } else {
            Self::Transport
        }
    }
}
