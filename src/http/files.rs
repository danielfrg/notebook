//! A file sent the way Go's `http.ServeContent` sent it: conditional requests, ranges and all,
//! so browsers cache and resume as they did.

use std::io::SeekFrom;

use axum::body::Body;
use bytes::Bytes;
use http::HeaderMap;
use http::header::{
    ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, HeaderName, HeaderValue, LAST_MODIFIED, RANGE,
};
use laravel::http::Method;
use laravel::prelude::*;
use tokio::io::{AsyncReadExt, AsyncSeekExt};

use super::{NoCacheRule, Ours, text};
use crate::vault::time::Moment;

#[derive(Clone, Copy)]
struct ByteRange {
    start: u64,
    length: u64,
}

enum RangeError {
    Invalid,
    NoOverlap,
}

/// The ranges of a `Range` header over a file of `size` bytes.
fn parse_range(header: &str, size: u64) -> Result<Vec<ByteRange>, RangeError> {
    if header.is_empty() {
        return Ok(Vec::new());
    }
    let spec = header.strip_prefix("bytes=").ok_or(RangeError::Invalid)?;
    let number = |text: &str| {
        text.parse::<i64>()
            .ok()
            .filter(|&number| number >= 0)
            .map(i64::cast_unsigned)
            .ok_or(RangeError::Invalid)
    };
    let blank: &[char] = &[' ', '\t', '\n', '\r'];
    let mut ranges = Vec::new();
    let mut no_overlap = false;
    for part in spec.split(',') {
        let part = part.trim_matches(blank);
        if part.is_empty() {
            continue;
        }
        let (start, end) = part.split_once('-').ok_or(RangeError::Invalid)?;
        let (start, end) = (start.trim_matches(blank), end.trim_matches(blank));
        if start.is_empty() {
            // The last bytes of the file.
            if end.is_empty() || end.starts_with('-') {
                return Err(RangeError::Invalid);
            }
            let length = number(end)?.min(size);
            ranges.push(ByteRange {
                start: size - length,
                length,
            });
        } else {
            let start = number(start)?;
            if start >= size {
                no_overlap = true;
                continue;
            }
            let length = if end.is_empty() {
                size - start
            } else {
                let end = number(end)?;
                if start > end {
                    return Err(RangeError::Invalid);
                }
                end.min(size - 1) - start + 1
            };
            ranges.push(ByteRange { start, length });
        }
    }
    if no_overlap && ranges.is_empty() {
        return Err(RangeError::NoOverlap);
    }

    Ok(ranges)
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

/// Whether the file changed after the time a header names. Nothing when the header does not.
fn modified_after(headers: &HeaderMap, name: &str, modified: Moment) -> Option<bool> {
    let since = Moment::parse_http_date(header(headers, name))?;

    Some(modified.seconds > since.seconds)
}

fn random_hex(bytes: usize) -> String {
    let mut random = vec![0_u8; bytes];
    let _ = getrandom::fill(&mut random);

    hex::encode(random)
}

/// The open file, or the part of it the request asks for. `headers` are the ones already
/// decided for the answer: its content type and the cache rule.
pub async fn serve(
    method: &Method,
    request: &HeaderMap,
    file: std::fs::File,
    size: u64,
    modified: Moment,
    mut headers: Vec<(HeaderName, String)>,
) -> Response {
    let file = tokio::fs::File::from_std(file);
    let modified = modified.to_the_second();
    let reads = *method == Method::GET || *method == Method::HEAD;
    // What an error drops: it says nothing of the file.
    let kept_by_errors: Vec<(HeaderName, String)> = headers
        .iter()
        .filter(|(name, _)| *name != CONTENT_TYPE && *name != http::header::CACHE_CONTROL)
        .cloned()
        .collect();
    // A file dated at the epoch has no date worth telling.
    if modified.seconds != 0 {
        headers.push((LAST_MODIFIED, modified.http_date()));
    }
    let build = |status: StatusCode, headers: &[(HeaderName, String)], body: Body| {
        let mut response = http::Response::new(body);
        *response.status_mut() = status;
        response.extensions_mut().insert(Ours);
        for (name, value) in headers {
            if let Ok(value) = HeaderValue::try_from(value.as_str()) {
                response.headers_mut().insert(name.clone(), value);
            }
        }
        Response::from_http(response)
    };
    let without = |headers: &[(HeaderName, String)], dropped: &[HeaderName]| -> Vec<_> {
        headers
            .iter()
            .filter(|(name, _)| !dropped.contains(name))
            .cloned()
            .collect()
    };
    let not_modified = |headers: &[(HeaderName, String)]| {
        build(
            StatusCode::NOT_MODIFIED,
            &without(headers, &[CONTENT_TYPE, CONTENT_LENGTH]),
            Body::empty(),
        )
    };
    let precondition_failed = |headers: &[(HeaderName, String)]| {
        let mut headers = headers.to_vec();
        headers.push((CONTENT_LENGTH, "0".to_owned()));
        build(StatusCode::PRECONDITION_FAILED, &headers, Body::empty())
    };

    // The file has no entity tag, so only `*` can match one.
    let if_match = header(request, "if-match");
    let matched = if if_match.is_empty() {
        modified_after(request, "if-unmodified-since", modified).map(|after| !after)
    } else {
        Some(if_match.trim() == "*")
    };
    if matched == Some(false) {
        return precondition_failed(&headers);
    }
    let if_none_match = header(request, "if-none-match");
    if if_none_match.is_empty() {
        if reads && modified_after(request, "if-modified-since", modified) == Some(false) {
            return not_modified(&headers);
        }
    } else if if_none_match.trim().starts_with('*') {
        return if reads {
            not_modified(&headers)
        } else {
            precondition_failed(&headers)
        };
    }

    let mut range_header = header(request, RANGE.as_str());
    let if_range = header(request, "if-range");
    if reads && !range_header.is_empty() && !if_range.is_empty() {
        // Only the file's own date keeps the range; a tag never matches.
        let same =
            !if_range.trim_start().starts_with(['"', 'W']) && Moment::parse_http_date(if_range) == Some(modified);
        if !same {
            range_header = "";
        }
    }

    let failed = |message: &str, range: Option<String>| {
        let mut response = text(StatusCode::RANGE_NOT_SATISFIABLE, message).into_http();
        response.extensions_mut().insert(NoCacheRule);
        for (name, value) in &kept_by_errors {
            if let Ok(value) = HeaderValue::try_from(value.as_str()) {
                response.headers_mut().insert(name.clone(), value);
            }
        }
        if let Some(range) = range
            && let Ok(value) = HeaderValue::try_from(range)
        {
            response.headers_mut().insert(CONTENT_RANGE, value);
        }
        Response::from_http(response)
    };
    let mut ranges = match parse_range(range_header, size) {
        Ok(ranges) => ranges,
        Err(RangeError::NoOverlap) if size == 0 => Vec::new(),
        Err(RangeError::NoOverlap) => {
            return failed("invalid range: failed to overlap", Some(format!("bytes */{size}")));
        }
        Err(RangeError::Invalid) => return failed("invalid range", None),
    };
    // Ranges that add up to more than the file are an attack or a mistake: the whole file.
    if ranges.iter().map(|range| range.length).sum::<u64>() > size {
        ranges.clear();
    }

    let content_range = |range: ByteRange| {
        format!(
            "bytes {}-{}/{size}",
            range.start,
            (range.start + range.length).cast_signed() - 1
        )
    };
    let mut status = StatusCode::OK;
    let mut parts: Vec<(Bytes, ByteRange)> = Vec::new();
    let mut closing = Bytes::new();
    let send_size = match ranges.as_slice() {
        [] => {
            ranges.push(ByteRange { start: 0, length: size });
            size
        }
        [range] => {
            status = StatusCode::PARTIAL_CONTENT;
            headers.push((CONTENT_RANGE, content_range(*range)));
            range.length
        }
        many => {
            status = StatusCode::PARTIAL_CONTENT;
            let boundary = random_hex(30);
            let kind = headers
                .iter()
                .find(|(name, _)| *name == CONTENT_TYPE)
                .map(|(_, kind)| kind.clone())
                .unwrap_or_default();
            for (index, range) in many.iter().enumerate() {
                let lead = if index == 0 { "" } else { "\r\n" };
                let head = format!(
                    "{lead}--{boundary}\r\nContent-Range: {}\r\nContent-Type: {kind}\r\n\r\n",
                    content_range(*range)
                );
                parts.push((Bytes::from(head), *range));
            }
            closing = Bytes::from(format!("\r\n--{boundary}--\r\n"));
            headers.retain(|(name, _)| *name != CONTENT_TYPE);
            headers.push((CONTENT_TYPE, format!("multipart/byteranges; boundary={boundary}")));
            parts
                .iter()
                .map(|(head, range)| head.len() as u64 + range.length)
                .sum::<u64>()
                + closing.len() as u64
        }
    };
    headers.push((ACCEPT_RANGES, "bytes".to_owned()));
    headers.push((CONTENT_LENGTH, send_size.to_string()));
    if *method == Method::HEAD {
        return build(status, &headers, Body::empty());
    }
    if parts.is_empty() {
        parts = ranges.iter().map(|range| (Bytes::new(), *range)).collect();
    }

    // The file is read as it is sent, a piece at a time.
    let stream = futures_util::stream::unfold(
        (file, parts.into_iter(), None::<u64>, Some(closing)),
        |(mut file, mut parts, mut remaining, mut closing)| async move {
            loop {
                if let Some(left) = remaining {
                    if left == 0 {
                        remaining = None;
                        continue;
                    }
                    let mut buffer = vec![0; left.min(64 * 1024) as usize];
                    return match file.read(&mut buffer).await {
                        Ok(0) => None,
                        Ok(read) => {
                            buffer.truncate(read);
                            let left = left - read as u64;
                            Some((Ok(Bytes::from(buffer)), (file, parts, Some(left), closing)))
                        }
                        Err(error) => Some((Err(error), (file, parts, Some(0), None))),
                    };
                }
                match parts.next() {
                    Some((head, range)) => {
                        if let Err(error) = file.seek(SeekFrom::Start(range.start)).await {
                            return Some((Err(error), (file, parts, Some(0), None)));
                        }
                        remaining = Some(range.length);
                        if !head.is_empty() {
                            return Some((Ok(head), (file, parts, remaining, closing)));
                        }
                    }
                    None => {
                        let closing = closing.take().filter(|closing| !closing.is_empty())?;
                        return Some((Ok(closing), (file, parts, None, None)));
                    }
                }
            }
        },
    );

    build(status, &headers, Body::from_stream(stream))
}
