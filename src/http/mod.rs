//! The app's answers keep the shapes other programs know: JSON as the Go app's encoder wrote
//! it, problem JSON for every refusal of the API, and plain text where its router answered.

pub mod body;
pub mod files;
pub mod handlers;
pub mod middleware;
pub mod query;
pub mod url;

use axum::body::Body;
use http::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use laravel::prelude::*;
use serde::Serialize;

use crate::go::{self, Json};
use crate::vault;

/// Marks an answer as the app's own, as opposed to one the framework gave for a request no
/// route took.
#[derive(Clone, Copy)]
pub struct Ours;

/// Marks an answer that says nothing of caching, where the API otherwise forbids storing.
#[derive(Clone, Copy)]
pub struct NoCacheRule;

/// A response with exactly these headers and this body.
pub fn respond(status: StatusCode, headers: &[(&str, &str)], body: impl Into<Body>) -> Response {
    let mut response = http::Response::new(body.into());
    *response.status_mut() = status;
    response.extensions_mut().insert(Ours);
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (HeaderName::try_from(*name), HeaderValue::try_from(*value)) {
            response.headers_mut().append(name, value);
        }
    }

    Response::from_http(response)
}

/// JSON as the API wrote it: no HTML escaping, and a line break at the end.
pub fn json(status: StatusCode, value: &impl Serialize) -> Response {
    let mut body = go::plain(value);
    body.push('\n');

    respond(status, &[(CONTENT_TYPE.as_str(), "application/json")], body)
}

pub fn no_content() -> Response {
    respond(StatusCode::NO_CONTENT, &[], Body::empty())
}

/// Go's `http.Error`: plain text and a line break.
pub fn text(status: StatusCode, message: &str) -> Response {
    respond(
        status,
        &[
            (CONTENT_TYPE.as_str(), "text/plain; charset=utf-8"),
            ("x-content-type-options", "nosniff"),
        ],
        format!("{message}\n"),
    )
}

/// What is wrong with one part of a request.
pub struct Detail {
    pub message: String,
    /// Where it is: `body`, `body.content`, `query.limit`.
    pub location: String,
    /// What was sent there; nothing for nothing.
    pub value: Option<Json>,
}

/// The names of the statuses the API answers with, as Go has them.
fn title(status: StatusCode) -> &'static str {
    match status.as_u16() {
        413 => "Request Entity Too Large",
        422 => "Unprocessable Entity",
        _ => status.canonical_reason().unwrap_or_default(),
    }
}

/// How the values of a problem are written: as they were decoded, without HTML escaping.
const ECHOED: go::Style = go::Style {
    escape_html: false,
    floats: true,
};

/// A problem document (RFC 9457): what the API answers every refusal with.
pub fn problem_with(status: StatusCode, detail: &str, errors: &[Detail]) -> Response {
    let text = |text: &str| Json::from(text).write(ECHOED);
    let mut body = format!(
        "{{\"title\":{},\"status\":{},\"detail\":{}",
        text(title(status)),
        status.as_u16(),
        text(detail)
    );
    if !errors.is_empty() {
        let errors: Vec<String> = errors
            .iter()
            .map(|error| {
                let value = error
                    .value
                    .as_ref()
                    .filter(|value| **value != Json::Null)
                    .map(|value| format!(",\"value\":{}", value.write(ECHOED)))
                    .unwrap_or_default();
                format!(
                    "{{\"message\":{},\"location\":{}{value}}}",
                    text(&error.message),
                    text(&error.location)
                )
            })
            .collect();
        body.push_str(&format!(",\"errors\":[{}]", errors.join(",")));
    }
    body.push_str("}\n");

    respond(status, &[(CONTENT_TYPE.as_str(), "application/problem+json")], body)
}

pub fn problem(status: StatusCode, detail: &str) -> Response {
    problem_with(status, detail, &[])
}

/// What a client is told when a request fails for a reason of the server's: what failed is for
/// the log.
const INTERNAL_FAILURE: &str = "Could not access the vault. Try again.";

/// The answer to a request that a vault refused. Only what is known to be safe is relayed: the
/// errors of a vault that say what is wrong with the request. Any other error can hold the
/// absolute path of the vault, so it is logged and the client is told nothing of its cause.
pub fn refusal(error: &vault::Error) -> Response {
    use vault::Error;

    let status = match error {
        Error::Conflict { current } => {
            // The one that tells what to do about it: the revision that is on disk now.
            return problem_with(
                StatusCode::CONFLICT,
                &error.to_string(),
                &[Detail {
                    message: "revision of the note on disk".to_owned(),
                    location: "body.revision".to_owned(),
                    value: Some(Json::from(current.as_str())),
                }],
            );
        }
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::InvalidPath | Error::EmptyQuery => StatusCode::BAD_REQUEST,
        Error::Exists => StatusCode::CONFLICT,
        Error::TooLarge => StatusCode::PAYLOAD_TOO_LARGE,
        Error::NotNote => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        Error::ReadOnly => StatusCode::METHOD_NOT_ALLOWED,
        Error::Failed(cause) => {
            tracing::error!("request failed: {cause}");
            return problem(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_FAILURE);
        }
    };

    problem(status, &error.to_string())
}

pub fn vault_not_found() -> Response {
    problem(StatusCode::NOT_FOUND, "vault not found")
}

/// Runs file work off the threads that answer requests.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> vault::Result<T> + Send + 'static) -> vault::Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|error| Err(vault::Error::Failed(format!("task failed: {error}"))))
}
