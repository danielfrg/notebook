use laravel::prelude::*;

use crate::http::body::{captured, media_type};
use crate::http::middleware::{MAX_MCP_BYTES, TooLarge};
use crate::http::{respond, text};
use crate::mcp::{self, Answer, PROTOCOL_VERSIONS};
use crate::notebook::Notebook;

/// Whether an `Accept` header takes a media type: by name, by its kind, or anything at all.
fn accepts(accept: &str, kind: &str, subtype: &str) -> bool {
    accept.split(',').any(|range| {
        let range = range.split(';').next().unwrap_or_default().trim().to_lowercase();

        range == "*/*" || range == format!("{kind}/*") || range == format!("{kind}/{subtype}")
    })
}

/// One JSON-RPC message (or a batch) in, its answer out.
pub async fn store(notebook: Inject<Notebook>, request: Request) -> Response {
    let accept = request.header("accept").unwrap_or_default();
    if !(accepts(accept, "application", "json") && accepts(accept, "text", "event-stream")) {
        return text(
            StatusCode::BAD_REQUEST,
            "Accept must contain both 'application/json' and 'text/event-stream'",
        );
    }
    let body = captured(&request);
    let sent_json = request.extension::<TooLarge>().is_some()
        || body.content_type.as_deref().and_then(media_type).as_deref() == Some("application/json");
    if !sent_json {
        return text(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be 'application/json'",
        );
    }
    if let Some(version) = request.header("mcp-protocol-version")
        && !PROTOCOL_VERSIONS.contains(&version)
    {
        return text(
            StatusCode::BAD_REQUEST,
            &format!(
                "Bad Request: Unsupported protocol version (supported versions: {})",
                PROTOCOL_VERSIONS.join(",")
            ),
        );
    }
    if request.extension::<TooLarge>().is_some() {
        return text(
            StatusCode::PAYLOAD_TOO_LARGE,
            &format!("request body exceeds {MAX_MCP_BYTES} bytes"),
        );
    }
    if body.bytes.is_empty() {
        return text(StatusCode::BAD_REQUEST, "POST requires a non-empty body");
    }

    match mcp::handle(&notebook, &body.bytes).await {
        Answer::Json(answer) => respond(
            StatusCode::OK,
            &[
                ("content-type", "application/json"),
                ("cache-control", "no-cache, no-transform"),
            ],
            answer,
        ),
        Answer::Accepted => respond(StatusCode::ACCEPTED, &[], ""),
        Answer::BadRequest(reason) => text(StatusCode::BAD_REQUEST, &reason),
    }
}
