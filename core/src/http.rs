use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, HeaderMap, IF_RANGE, RANGE,
    TRANSFER_ENCODING,
};
use reqwest::{Client, Response, Url};
use std::future::{Future, pending, poll_fn};
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, timeout_at};
use tower::ServiceBuilder;

use crate::{DownloadConfig, DownloadError};

fn allowed(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
}

pub(crate) fn parse_url(input: &str) -> Result<Url, DownloadError> {
    let url = Url::parse(input).map_err(|_| DownloadError::InvalidUrl)?;
    if !allowed(&url) {
        return Err(DownloadError::InvalidUrl);
    }
    Ok(url)
}

pub(crate) async fn request(url: Url, config: &DownloadConfig) -> Result<Response, DownloadError> {
    request_part(url, config, None)
        .await
        .map_err(|failure| failure.error)
}

pub(crate) struct NetworkFailure {
    pub error: DownloadError,
    pub transient: bool,
}

impl NetworkFailure {
    pub(crate) fn body(error: reqwest::Error) -> Self {
        Self {
            transient: transient(&error),
            error: DownloadError::Body,
        }
    }
}

impl From<DownloadError> for NetworkFailure {
    fn from(error: DownloadError) -> Self {
        let transient = matches!(
            error,
            DownloadError::ConnectTimeout
                | DownloadError::HeaderTimeout
                | DownloadError::BodyTimeout
        );
        Self { error, transient }
    }
}

fn transient(error: &reqwest::Error) -> bool {
    use std::error::Error as _;
    use std::io::ErrorKind;
    let mut current = error.source();
    let mut retryable = false;
    while let Some(reason) = current {
        if reason.is::<rustls::Error>() {
            return false;
        }
        if let Some(io) = reason.downcast_ref::<std::io::Error>() {
            if io
                .get_ref()
                .is_some_and(|inner| inner.is::<rustls::Error>())
            {
                return false;
            }
            if matches!(
                io.kind(),
                ErrorKind::InvalidData | ErrorKind::InvalidInput | ErrorKind::PermissionDenied
            ) {
                return false;
            }
            retryable |= matches!(
                io.kind(),
                ErrorKind::ConnectionRefused
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::TimedOut
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::NetworkUnreachable
                    | ErrorKind::HostUnreachable
            );
        }
        retryable |= reason
            .downcast_ref::<hyper::Error>()
            .is_some_and(hyper::Error::is_incomplete_message);
        current = reason.source();
    }
    retryable || error.is_timeout()
}

pub(crate) async fn request_part(
    url: Url,
    config: &DownloadConfig,
    range: Option<(u64, reqwest::header::HeaderValue)>,
) -> Result<Response, NetworkFailure> {
    let limit = config.max_redirects;
    let policy = reqwest::redirect::Policy::custom(move |attempt| {
        let downgrade = attempt
            .previous()
            .last()
            .is_some_and(|prev| prev.scheme() == "https" && attempt.url().scheme() == "http");
        if attempt.previous().len() > limit || downgrade || !allowed(attempt.url()) {
            return attempt.error("redirect policy");
        }
        attempt.follow()
    });
    let (connected, updates) = watch::channel(None);
    let connecting = connected.clone();
    let connector = ServiceBuilder::new()
        .map_request(move |request| {
            connecting.send_replace(None);
            request
        })
        .map_response(move |connection| {
            connected.send_replace(Some(Instant::now()));
            connection
        });
    let mut builder = Client::builder()
        .http1_only()
        .pool_max_idle_per_host(0)
        .no_proxy()
        .referer(false)
        .redirect(if range.is_some() {
            reqwest::redirect::Policy::none()
        } else {
            policy
        })
        .retry(reqwest::retry::never())
        .no_gzip()
        .no_deflate()
        .no_brotli()
        .no_zstd()
        .connect_timeout(config.connect_timeout)
        .connector_layer(connector);
    if let Some(pem) = &config.trusted_root_pem {
        let root = reqwest::Certificate::from_pem(pem)
            .map_err(|_| DownloadError::Configuration("invalid trust root"))?;
        builder = builder.tls_certs_only([root]);
    }
    let client = builder.build().map_err(DownloadError::from)?;
    let mut request = client.get(url).header(ACCEPT_ENCODING, "identity");
    if let Some((offset, tag)) = range {
        request = request
            .header(RANGE, format!("bytes={offset}-"))
            .header(IF_RANGE, tag);
    }
    let mut request = pin!(request.send());
    let mut deadline = pin!(header_deadline(updates, config.header_timeout));
    poll_fn(|context| {
        if let Poll::Ready(result) = request.as_mut().poll(context) {
            return Poll::Ready(result.map_err(|error| NetworkFailure {
                transient: transient(&error),
                error: error.into(),
            }));
        }
        if deadline.as_mut().poll(context).is_ready() {
            return Poll::Ready(Err(DownloadError::HeaderTimeout.into()));
        }
        Poll::Pending
    })
    .await
}

async fn header_deadline(mut updates: watch::Receiver<Option<Instant>>, budget: Duration) {
    loop {
        let connected = *updates.borrow_and_update();
        let change = if let Some(deadline) = connected.and_then(|start| start.checked_add(budget)) {
            match timeout_at(deadline, updates.changed()).await {
                Ok(change) => change,
                Err(_) => return,
            }
        } else {
            updates.changed().await
        };
        if change.is_err() {
            pending::<()>().await;
        }
    }
}

pub(crate) fn single(
    headers: &HeaderMap,
    name: reqwest::header::HeaderName,
) -> Result<Option<&str>, DownloadError> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(|value| value.to_str())
        .transpose()
        .map_err(|_| DownloadError::Framing("invalid header value"))?;
    if values.next().is_some() {
        return Err(DownloadError::Framing(
            "repeated framing or encoding header",
        ));
    }
    Ok(value)
}

pub(crate) fn length(
    headers: &HeaderMap,
    config: &DownloadConfig,
) -> Result<Option<u64>, DownloadError> {
    if headers.contains_key(CONTENT_RANGE) {
        return Err(DownloadError::Framing("unexpected Content-Range"));
    }
    let (transfer, length) = framing(headers)?;
    if !transfer
        && length.is_none()
        && config.trusted_length.is_none()
        && config.trusted_sha256.is_none()
    {
        return Err(DownloadError::Framing(
            "close-delimited body requires independent length or digest",
        ));
    }
    if length
        .zip(config.trusted_length)
        .is_some_and(|(actual, expected)| actual != expected)
    {
        return Err(DownloadError::Length);
    }
    if length.is_some_and(|value| value > config.max_bytes) {
        return Err(DownloadError::Limit);
    }
    Ok(length.or(config.trusted_length))
}

pub(crate) fn framing(headers: &HeaderMap) -> Result<(bool, Option<u64>), DownloadError> {
    if single(headers, CONTENT_ENCODING)?
        .is_some_and(|value| !value.eq_ignore_ascii_case("identity"))
    {
        return Err(DownloadError::Framing("unexpected content encoding"));
    }
    let transfer = single(headers, TRANSFER_ENCODING)?;
    let length = single(headers, CONTENT_LENGTH)?
        .map(|value| {
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(DownloadError::Framing("invalid Content-Length"));
            }
            value
                .parse::<u64>()
                .map_err(|_| DownloadError::Framing("Content-Length overflow"))
        })
        .transpose()?;
    if transfer.is_some_and(|value| !value.eq_ignore_ascii_case("chunked") || length.is_some()) {
        return Err(DownloadError::Framing(
            "unsupported or contradictory transfer encoding",
        ));
    }
    Ok((transfer.is_some(), length))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_deadline_is_armed_only_after_connection_and_resets_for_redirect() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let budget = Duration::from_secs(10);
                let (connected, updates) = watch::channel(None);
                let mut deadline = pin!(header_deadline(updates, budget));
                poll_fn(|context| {
                    assert!(deadline.as_mut().poll(context).is_pending());
                    connected.send_replace(Some(Instant::now()));
                    assert!(deadline.as_mut().poll(context).is_pending());
                    connected.send_replace(None);
                    assert!(deadline.as_mut().poll(context).is_pending());
                    connected.send_replace(Some(Instant::now() - budget - Duration::from_secs(1)));
                    Poll::Ready(())
                })
                .await;
                tokio::time::timeout(Duration::from_secs(1), deadline)
                    .await
                    .expect("an already-expired header budget must fire");
            });
    }

    #[test]
    fn mapping_a_reqwest_url_error_discards_its_url() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let url = "ftp://example.invalid/file?signature=test-private-marker";
                let error = Client::new().get(url).send().await.unwrap_err();
                assert_eq!(error.url().unwrap().as_str(), url);
                let redacted = DownloadError::from(error);
                assert!(!redacted.to_string().contains("test-private-marker"));
                assert!(!format!("{redacted:?}").contains("test-private-marker"));
            });
    }
}
