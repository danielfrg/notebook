mod handle_inertia_requests;

use axum::body::Body;
use http::header::{CONTENT_LENGTH, CONTENT_TYPE, TRANSFER_ENCODING};
use http_body::Body as _;
use laravel::http::{Method, Next, middleware};
use laravel::prelude::*;

use super::body::{self, Captured, Read, media_type};
use super::url::Url;
use super::{NoCacheRule, Ours, problem, respond, text};
use crate::config::notebook::valid_host;
use crate::notebook::Notebook;

pub use handle_inertia_requests::HandleInertiaRequests;

/// The most that a request to the API may send.
const MAX_REQUEST_BYTES: usize = 4 << 20;

/// The most that a request to MCP may send.
pub const MAX_MCP_BYTES: usize = 1 << 20;

pub fn is_api(path: &str) -> bool {
    path == "/api" || path.starts_with("/api/")
}

/// A header as it arrives over the wire: without white space around it.
fn header<'a>(request: &'a http::Request<Body>, name: &str) -> Option<&'a str> {
    request
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim_matches([' ', '\t']))
}

/// A path without `.` and `..` segments or doubled slashes, keeping a trailing slash.
fn clean(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let mut cleaned = format!("/{}", parts.join("/"));
    if path.ends_with('/') && cleaned != "/" {
        cleaned.push('/');
    }

    cleaned
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;")
}

/// Whether an `Origin` header names the host that was asked.
fn same_host(origin: &str, host: &str) -> bool {
    Url::parse(origin).is_ok_and(|url| {
        !url.host.is_empty()
            && url.host.eq_ignore_ascii_case(host)
            && matches!(url.scheme.as_str(), "http" | "https")
            && url.user.is_none()
            && url.raw_query.is_empty()
            && url.fragment.is_empty()
            && matches!(url.path.as_str(), "" | "/")
    })
}

/// Whether a request carries a body, and so needs a JSON content type. POST, PUT and PATCH do
/// even when the body is empty. Any other method does only if it announces one, so a DELETE
/// without a body needs no content type.
fn sends_body(request: &http::Request<Body>) -> bool {
    if matches!(*request.method(), Method::POST | Method::PUT | Method::PATCH) {
        return true;
    }
    match header(request, CONTENT_LENGTH.as_str()) {
        Some(length) => length.parse::<u64>() != Ok(0),
        None => request.headers().contains_key(TRANSFER_ENCODING) || !request.body().is_end_stream(),
    }
}

/// Checks a request that would change something, and takes its body. The ones that go on are
/// requests that a page of another site cannot make: they carry the header `X-Notebook`, which
/// a form cannot send, they come from this host if they say where from, and a body is JSON,
/// which a form cannot send either. A read-only instance refuses all of them first.
///
/// The body is read here so that every operation gets the same limits: at most 4 MiB, and
/// valid UTF-8. A JSON decoder would otherwise turn the bytes that are not into U+FFFD, and a
/// note, or the name of one, would be saved changed.
async fn admit(read_only: bool, mut request: http::Request<Body>) -> Result<http::Request<Body>, Response> {
    if read_only {
        return Err(problem(StatusCode::METHOD_NOT_ALLOWED, "Notebook is read-only").with_header("allow", "GET, HEAD"));
    }
    if header(&request, "x-notebook") != Some("1") {
        return Err(problem(StatusCode::FORBIDDEN, "X-Notebook header is required"));
    }
    let host = header(&request, "host").unwrap_or_default().to_owned();
    if let Some(origin) = header(&request, "origin").filter(|origin| !origin.is_empty())
        && !same_host(origin, &host)
    {
        return Err(problem(StatusCode::FORBIDDEN, "Origin does not match the request host"));
    }
    if !sends_body(&request) {
        return Ok(request);
    }
    let content_type = header(&request, CONTENT_TYPE.as_str()).map(str::to_owned);
    if content_type.as_deref().and_then(media_type).as_deref() != Some("application/json") {
        return Err(problem(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Use application/json"));
    }
    let sent = std::mem::replace(request.body_mut(), Body::empty());
    let bytes = match body::read(sent, MAX_REQUEST_BYTES).await {
        Read::Body(bytes) => bytes,
        Read::TooLarge => return Err(problem(StatusCode::PAYLOAD_TOO_LARGE, "Request exceeds 4 MiB")),
        Read::Failed => return Err(problem(StatusCode::BAD_REQUEST, "Could not read the request body")),
    };
    if std::str::from_utf8(&bytes).is_err() {
        return Err(problem(StatusCode::BAD_REQUEST, "Request body must be UTF-8"));
    }
    // The request goes on without a body or a content type, so nothing else tries to parse it.
    request.headers_mut().remove(CONTENT_TYPE);
    request.headers_mut().remove(CONTENT_LENGTH);
    request.headers_mut().remove(TRANSFER_ENCODING);
    request.extensions_mut().insert(Captured { content_type, bytes });

    Ok(request)
}

/// Everything that is the same for every request, the way the Go server did it: the guard of
/// the API, paths that are not in their clean form, what no route takes, and the headers every
/// answer carries.
#[middleware]
pub async fn front(notebook: Inject<Notebook>, request: Request, next: Next) -> Response {
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    let stored_never = is_api(&path) || path == "/healthz" || path == "/readyz";

    let response = answer(&notebook, request, next, &path, &method).await;
    let mut response = as_the_go_router(response, &method).into_http();
    let headers = response.headers_mut();
    headers.insert("referrer-policy", http::HeaderValue::from_static("no-referrer"));
    if stored_never && !headers.contains_key("cache-control") && response.extensions().get::<NoCacheRule>().is_none() {
        response
            .headers_mut()
            .insert("cache-control", http::HeaderValue::from_static("no-store"));
    }
    // The built files of the page are named by their content: one that is there never changes.
    if path.starts_with("/build/assets/") && response.status().is_success() {
        response.headers_mut().insert(
            "cache-control",
            http::HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }

    Response::from_http(response)
}

async fn answer(notebook: &Notebook, request: Request, next: Next, path: &str, method: &Method) -> Response {
    let mut request = request.into_http();
    // A request that may change something is held back unless it is the kind the app sends.
    let changes = !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if is_api(path) && changes {
        request = match admit(notebook.read_only, request).await {
            Ok(request) => request,
            Err(refusal) => return refusal,
        };
    }

    // A path that is not in its clean form is redirected to it before anything else looks at
    // the request, so `/api/vaults/..` never reaches a handler.
    let cleaned = clean(path);
    if cleaned != path {
        let location = match request.uri().query() {
            Some(query) => format!("{cleaned}?{query}"),
            None => cleaned,
        };
        if *method == Method::GET || *method == Method::HEAD {
            let body = format!("<a href=\"{}\">Temporary Redirect</a>.\n\n", escape(&location));
            return respond(
                StatusCode::TEMPORARY_REDIRECT,
                &[("content-type", "text/html; charset=utf-8"), ("location", &location)],
                body,
            );
        }
        return respond(
            StatusCode::TEMPORARY_REDIRECT,
            &[("location", &location)],
            Body::empty(),
        );
    }
    // A path with a slash at its end is another path, one that is not there.
    if path != "/" && path.ends_with('/') {
        return not_found();
    }

    next.run(Request::from_http(request)).await
}

fn not_found() -> Response {
    text(StatusCode::NOT_FOUND, "404 page not found")
}

/// What the framework refuses on its own, an unknown path or a method a path does not take, is
/// answered the way the Go server's router answered it: `404 page not found`, or
/// `Method Not Allowed` with the methods the path takes, sorted. `OPTIONS` is a method no route
/// takes, not a question to answer.
fn as_the_go_router(response: Response, method: &Method) -> Response {
    let status = response.status();
    if response.extensions().get::<Ours>().is_some() {
        return response;
    }
    let answered_options =
        *method == Method::OPTIONS && status.is_success() && response.headers().contains_key("allow");
    if status == StatusCode::NOT_FOUND {
        return not_found();
    }
    if status != StatusCode::METHOD_NOT_ALLOWED && !answered_options {
        return response;
    }
    let allow = response
        .headers()
        .get("allow")
        .and_then(|allow| allow.to_str().ok())
        .unwrap_or_default();
    let mut methods: Vec<&str> = allow
        .split(',')
        .map(str::trim)
        .filter(|method| !method.is_empty() && *method != "OPTIONS")
        .collect();
    // What can be read can be asked about.
    if methods.contains(&"GET") {
        methods.push("HEAD");
    }
    methods.sort_unstable();
    methods.dedup();

    text(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed").with_header("allow", methods.join(", "))
}

/// Guards `/mcp`, which has no authentication: it only answers on localhost and the hosts of
/// `NOTEBOOK_MCP_ALLOWED_HOSTS`, never to a web page of another site, and only to POST. The
/// body of a request that passes is taken here, at most 1 MiB of it.
#[middleware]
pub async fn protect_mcp(notebook: Inject<Notebook>, request: Request, next: Next) -> Response {
    let authority = request.header("host").unwrap_or_default().to_owned();
    let allowed = request_host(&authority).is_some_and(|host| notebook.allows_mcp_host(&host));
    let response = if !allowed {
        text(StatusCode::FORBIDDEN, "MCP host is not allowed")
    } else if !origin_allowed(&request, &authority) {
        text(StatusCode::FORBIDDEN, "MCP origin is not allowed")
    } else if *request.method() != Method::POST {
        text(StatusCode::METHOD_NOT_ALLOWED, "Use Streamable HTTP POST for MCP").with_header("allow", "POST")
    } else {
        let mut request = request.into_http();
        let content_type = header(&request, CONTENT_TYPE.as_str()).map(str::to_owned);
        let sent = std::mem::replace(request.body_mut(), Body::empty());
        match body::read(sent, MAX_MCP_BYTES).await {
            Read::Body(bytes) => {
                request.headers_mut().remove(CONTENT_TYPE);
                request.headers_mut().remove(CONTENT_LENGTH);
                request.headers_mut().remove(TRANSFER_ENCODING);
                request.extensions_mut().insert(Captured { content_type, bytes });
                next.run(Request::from_http(request)).await
            }
            Read::TooLarge => {
                request.extensions_mut().insert(TooLarge);
                next.run(Request::from_http(request)).await
            }
            Read::Failed => text(StatusCode::BAD_REQUEST, "failed to read body"),
        }
    };

    if response.headers().contains_key("cache-control") {
        return response;
    }
    response.with_header("cache-control", "no-store")
}

/// Marks a request to MCP whose body was more than it may send.
#[derive(Clone, Copy)]
pub struct TooLarge;

/// A request's `Origin`, if it sent one, must be this exact HTTP(S) origin and nothing more.
fn origin_allowed(request: &Request, authority: &str) -> bool {
    let mut origins = request.headers().get_all("origin").iter();
    let Some(first) = origins.next() else { return true };
    if origins.next().is_some() {
        return false;
    }
    let Ok(origin) = first.to_str() else { return false };
    let origin = origin.trim_matches([' ', '\t']);
    if origin.contains('#') {
        return false;
    }

    Url::parse(origin).is_ok_and(|url| {
        matches!(url.scheme.as_str(), "http" | "https")
            && url.host.eq_ignore_ascii_case(authority)
            && url.user.is_none()
            && url.path.is_empty()
            && url.raw_query.is_empty()
            && !url.force_query
            && url.fragment.is_empty()
    })
}

/// The host of a request's authority, in lower case, if the authority is well formed: a
/// hostname or IP address (IPv6 in brackets) with an optional port, and nothing else.
pub fn request_host(authority: &str) -> Option<String> {
    let url = Url::parse(&format!("http://{authority}")).ok()?;
    if url.host != authority || url.user.is_some() || !url.path.is_empty() || !url.raw_query.is_empty() {
        return None;
    }
    let (host, port) = split_host_port(&url.host);
    let host = host.to_lowercase();
    if !valid_host(&host) {
        return None;
    }
    match port {
        Some(port) => {
            let port: u32 = port.parse().ok()?;
            if !(1..=65535).contains(&port) {
                return None;
            }
        }
        None if authority.ends_with(':') => return None,
        None => {}
    }
    if host.contains(':') && !authority.starts_with('[') {
        return None;
    }

    Some(host)
}

fn split_host_port(host: &str) -> (&str, Option<&str>) {
    if let Some(rest) = host.strip_prefix('[') {
        let (address, after) = rest.split_once(']').unwrap_or((rest, ""));
        return (address, after.strip_prefix(':').filter(|port| !port.is_empty()));
    }
    match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') => (name, (!port.is_empty()).then_some(port)),
        _ => (host, None),
    }
}

#[cfg(test)]
mod tests {
    use super::{clean, request_host, same_host};

    #[test]
    fn paths_are_cleaned_as_the_go_router_cleaned_them() {
        for (path, cleaned) in [
            ("/", "/"),
            ("/api/vaults", "/api/vaults"),
            ("/api/vaults/", "/api/vaults/"),
            ("/api/vaults/..", "/api"),
            ("/api/./vaults", "/api/vaults"),
            ("/api//vaults", "/api/vaults"),
            ("/../..", "/"),
            ("/a/./b/", "/a/b/"),
            ("/api/vaults/%2e%2e", "/api/vaults/%2e%2e"),
        ] {
            assert_eq!(clean(path), cleaned, "{path}");
        }
    }

    #[test]
    fn an_origin_must_name_the_host_that_was_asked() {
        let host = "notes.example.com";
        for origin in [
            "http://notes.example.com",
            "https://NOTES.example.COM",
            "https://notes.example.com/",
            "https://notes.example.com?",
        ] {
            assert!(same_host(origin, host), "{origin}");
        }
        for origin in [
            "https://notes.example.com/page",
            "https://notes.example.com?x=1",
            "https://notes.example.com#x",
            "https://user@notes.example.com",
            "https://notes.example.com:8443",
            "https://other.example.com",
            "null",
            "notes.example.com",
            "ftp://notes.example.com",
        ] {
            assert!(!same_host(origin, host), "{origin}");
        }
    }

    #[test]
    fn an_authority_is_a_host_and_an_optional_port() {
        assert_eq!(request_host("LOCALHOST:8080").as_deref(), Some("localhost"));
        assert_eq!(request_host("[::1]:8080").as_deref(), Some("::1"));
        assert_eq!(request_host("192.0.2.10").as_deref(), Some("192.0.2.10"));
        for authority in [
            "localhost:",
            "localhost:0",
            "localhost:65536",
            "user@localhost",
            "::1",
            "localhost.",
        ] {
            assert_eq!(request_host(authority), None, "{authority}");
        }
    }
}
