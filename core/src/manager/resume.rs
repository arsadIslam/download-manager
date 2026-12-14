use crate::{DownloadError, http};
use reqwest::{
    Response, Url,
    header::{CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderValue},
};

pub(super) const CONTEXT: &str = "identity-direct-http1-v1";

pub(super) struct Representation {
    pub url: Url,
    pub tag: HeaderValue,
    pub total: Option<u64>,
}

pub(super) enum RangeResponse {
    Part { end: u64, total: u64 },
    Restart,
}

pub(super) fn strong_tag(bytes: &[u8]) -> Option<HeaderValue> {
    let inner = bytes.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
    if !inner
        .iter()
        .all(|value| matches!(value, 0x21 | 0x23..=0x7e | 0x80..=0xff))
    {
        return None;
    }
    HeaderValue::from_bytes(bytes).ok()
}

fn invalid_range() -> DownloadError {
    DownloadError::Framing("invalid Content-Range")
}

fn number(value: &str) -> Result<u64, DownloadError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid_range());
    }
    value.parse().map_err(|_| invalid_range())
}

fn range_parts(value: &str) -> Result<(&str, &str), DownloadError> {
    let (unit, bounds) = value.split_once(' ').ok_or_else(invalid_range)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return Err(invalid_range());
    }
    bounds.split_once('/').ok_or_else(invalid_range)
}

pub(super) fn validate(
    response: &Response,
    current: &Representation,
    offset: u64,
    max_bytes: u64,
    trusted_length: Option<u64>,
) -> Result<RangeResponse, DownloadError> {
    use reqwest::StatusCode;
    match response.status() {
        StatusCode::OK => return Ok(RangeResponse::Restart),
        status if status.is_redirection() => return Ok(RangeResponse::Restart),
        StatusCode::RANGE_NOT_SATISFIABLE => {
            if let Some(value) = http::single(response.headers(), CONTENT_RANGE)? {
                let (bounds, total) = range_parts(value)?;
                if bounds != "*" || number(total)? > offset {
                    return Err(invalid_range());
                }
            }
            return Ok(RangeResponse::Restart);
        }
        StatusCode::PARTIAL_CONTENT => (),
        status => return Err(DownloadError::Status(status.as_u16())),
    }
    let headers = response.headers();
    if http::single(headers, CONTENT_TYPE)?.is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("multipart/byteranges"))
    }) {
        return Err(invalid_range());
    }
    let value = http::single(headers, CONTENT_RANGE)?.ok_or_else(invalid_range)?;
    let (bounds, total) = range_parts(value)?;
    let (start, end) = bounds.split_once('-').ok_or_else(invalid_range)?;
    let start = number(start)?;
    let end = number(end)?.checked_add(1).ok_or_else(invalid_range)?;
    let total = number(total)?;
    if start != offset || end <= start || end > total {
        return Err(invalid_range());
    }
    if total > max_bytes {
        return Err(DownloadError::Limit);
    }
    let (chunked, length) = http::framing(headers)?;
    if length.is_some_and(|length| length != end - start) || (!chunked && length.is_none()) {
        return Err(invalid_range());
    }
    if trusted_length.is_some_and(|trusted| trusted != total) {
        return Err(DownloadError::Length);
    }
    let mut tags = headers.get_all(ETAG).iter();
    let tag = tags.next().and_then(|tag| strong_tag(tag.as_bytes()));
    if tags.next().is_some() {
        return Err(DownloadError::Framing("multiple ETags"));
    }
    if response.url() != &current.url || tag.as_ref() != Some(&current.tag) {
        return Ok(RangeResponse::Restart);
    }
    if current.total.is_some_and(|known| known != total) {
        return Err(invalid_range());
    }
    Ok(RangeResponse::Part { end, total })
}
