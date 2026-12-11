//! The parts of Go's `net/url` the host and origin rules were written against: parsing, query
//! strings and escaping. A request is allowed or refused exactly as the Go app did it, so this
//! follows Go's rules rather than the WHATWG URL standard (which, for example, adds a slash to
//! a bare host).
//!
//! Go strings may hold any bytes; these are Rust strings, so an escape that decodes to invalid
//! UTF-8 is replaced with U+FFFD.

use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Path,
    PathSegment,
    Host,
    Zone,
    UserPassword,
    QueryComponent,
    Fragment,
}

/// Go's `url.URL`, with the fields a redirect needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Url {
    pub scheme: String,
    pub opaque: String,
    pub user: Option<(String, Option<String>)>,
    pub host: String,
    pub path: String,
    pub raw_path: String,
    pub force_query: bool,
    pub raw_query: String,
    pub fragment: String,
    pub raw_fragment: String,
    pub omit_host: bool,
}

/// Why a URL could not be parsed. The app never shows Go's wording, only that it failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

/// The values of a query string, keyed and sorted like Go's `url.Values` when encoded.
pub type Values = BTreeMap<String, Vec<String>>;

fn should_escape(c: u8, mode: Mode) -> bool {
    if c.is_ascii_alphanumeric() {
        return false;
    }
    if matches!(mode, Mode::Host | Mode::Zone)
        && matches!(
            c,
            b'!' | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'['
                | b']'
                | b'<'
                | b'>'
                | b'"'
        )
    {
        return false;
    }
    match c {
        b'-' | b'_' | b'.' | b'~' => return false,
        b'$' | b'&' | b'+' | b',' | b'/' | b':' | b';' | b'=' | b'?' | b'@' => match mode {
            Mode::Path => return c == b'?',
            Mode::PathSegment => return matches!(c, b'/' | b';' | b',' | b'?'),
            Mode::UserPassword => return matches!(c, b'@' | b'/' | b'?' | b':'),
            Mode::QueryComponent => return true,
            Mode::Fragment => return false,
            Mode::Host | Mode::Zone => {}
        },
        _ => {}
    }
    !(mode == Mode::Fragment && matches!(c, b'!' | b'(' | b')' | b'*'))
}

const fn unhex(c: u8) -> u8 {
    match c {
        b'0'..=b'9' => c - b'0',
        b'a'..=b'f' => c - b'a' + 10,
        _ => c - b'A' + 10,
    }
}

fn unescape(s: &str, mode: Mode) -> Result<String, ParseError> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                if i + 2 >= bytes.len() || !bytes[i + 1].is_ascii_hexdigit() || !bytes[i + 2].is_ascii_hexdigit() {
                    let end = (i + 3).min(bytes.len());
                    return Err(ParseError(format!("invalid URL escape {:?}", &s[i..end])));
                }
                let escaped = &s[i..i + 3];
                if mode == Mode::Host && unhex(bytes[i + 1]) < 8 && escaped != "%25" {
                    return Err(ParseError(format!("invalid URL escape {escaped:?}")));
                }
                if mode == Mode::Zone {
                    let v = (unhex(bytes[i + 1]) << 4) | unhex(bytes[i + 2]);
                    if escaped != "%25" && v != b' ' && should_escape(v, Mode::Host) {
                        return Err(ParseError(format!("invalid URL escape {escaped:?}")));
                    }
                }
                i += 3;
            }
            c => {
                if matches!(mode, Mode::Host | Mode::Zone) && c < 0x80 && c != b'+' && should_escape(c, mode) {
                    return Err(ParseError(format!("invalid character {:?} in host name", c as char)));
                }
                i += 1;
            }
        }
    }

    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                out.push((unhex(bytes[i + 1]) << 4) | unhex(bytes[i + 2]));
                i += 3;
                continue;
            }
            b'+' if mode == Mode::QueryComponent => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }

    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn escape(s: &str, mode: Mode) -> String {
    const UPPERHEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for &c in s.as_bytes() {
        if c == b' ' && mode == Mode::QueryComponent {
            out.push('+');
        } else if should_escape(c, mode) {
            out.push('%');
            out.push(UPPERHEX[(c >> 4) as usize] as char);
            out.push(UPPERHEX[(c & 15) as usize] as char);
        } else {
            out.push(c as char);
        }
    }

    out
}

/// Go's `url.QueryEscape`.
pub fn query_escape(s: &str) -> String {
    escape(s, Mode::QueryComponent)
}

/// Go's `url.PathEscape`.
pub fn path_escape(s: &str) -> String {
    escape(s, Mode::PathSegment)
}

/// Go's `url.QueryUnescape`.
pub fn query_unescape(s: &str) -> Result<String, ParseError> {
    unescape(s, Mode::QueryComponent)
}

/// Go's `url.PathUnescape`.
pub fn path_unescape(s: &str) -> Result<String, ParseError> {
    unescape(s, Mode::PathSegment)
}

/// Go's `url.ParseQuery`: the values that parse, and the first problem if any did not.
pub fn parse_query(query: &str) -> (Values, Option<ParseError>) {
    let mut values = Values::new();
    let mut error = None;
    if query.matches('&').count() + 1 > 10_000 {
        return (
            values,
            Some(ParseError("number of URL query parameters exceeded limit".into())),
        );
    }
    for pair in query.split('&') {
        if pair.contains(';') {
            error = Some(ParseError("invalid semicolon separator in query".into()));
            continue;
        }
        if pair.is_empty() {
            continue;
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        match (query_unescape(key), query_unescape(value)) {
            (Ok(key), Ok(value)) => values.entry(key).or_default().push(value),
            (Err(problem), _) | (_, Err(problem)) => {
                error.get_or_insert(problem);
            }
        }
    }

    (values, error)
}

/// Go's `url.Values.Encode`: keys sorted, each value in its order.
pub fn encode_query(values: &Values) -> String {
    let mut out = String::new();
    for (key, list) in values {
        let key = query_escape(key);
        for value in list {
            if !out.is_empty() {
                out.push('&');
            }
            out.push_str(&key);
            out.push('=');
            out.push_str(&query_escape(value));
        }
    }

    out
}

fn get_scheme(raw: &str) -> Result<(&str, &str), ParseError> {
    for (i, c) in raw.bytes().enumerate() {
        match c {
            b'a'..=b'z' | b'A'..=b'Z' => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' => {
                if i == 0 {
                    return Ok(("", raw));
                }
            }
            b':' => {
                if i == 0 {
                    return Err(ParseError("missing protocol scheme".into()));
                }
                return Ok((&raw[..i], &raw[i + 1..]));
            }
            _ => return Ok(("", raw)),
        }
    }

    Ok(("", raw))
}

fn valid_optional_port(port: &str) -> bool {
    port.is_empty() || (port.starts_with(':') && port[1..].bytes().all(|b| b.is_ascii_digit()))
}

fn valid_userinfo(s: &str) -> bool {
    s.chars().all(|c| {
        c.is_ascii_alphanumeric()
            || matches!(
                c,
                '-' | '.'
                    | '_'
                    | ':'
                    | '~'
                    | '!'
                    | '$'
                    | '&'
                    | '\''
                    | '('
                    | ')'
                    | '*'
                    | '+'
                    | ','
                    | ';'
                    | '='
                    | '%'
                    | '@'
            )
    })
}

fn parse_host(scheme: &str, host: &str) -> Result<String, ParseError> {
    if let Some(open) = host.rfind('[') {
        if open > 0 {
            return Err(ParseError("invalid IP-literal".into()));
        }
        let Some(close) = host.rfind(']') else {
            return Err(ParseError("missing ']' in host".into()));
        };
        let colon_port = &host[close + 1..];
        if !valid_optional_port(colon_port) {
            return Err(ParseError(format!("invalid port {colon_port:?} after host")));
        }
        let colon_port = unescape(colon_port, Mode::Host)?;
        let hostname = &host[1..close];
        let unescaped = match hostname.find("%25") {
            Some(zone) => unescape(&hostname[..zone], Mode::Host)? + &unescape(&hostname[zone..], Mode::Zone)?,
            None => unescape(hostname, Mode::Host)?,
        };
        let address = unescaped
            .split_once('%')
            .map_or(unescaped.as_str(), |(address, _)| address);
        if address.parse::<std::net::Ipv6Addr>().is_err() {
            return Err(ParseError("invalid host".into()));
        }
        return Ok(format!("[{unescaped}]{colon_port}"));
    }
    if let Some(first) = host.find(':') {
        let last = host.rfind(':').unwrap_or(first);
        let i = if last != first && !matches!(scheme, "http" | "https") {
            last
        } else {
            first
        };
        let colon_port = &host[i..];
        if !valid_optional_port(colon_port) {
            return Err(ParseError(format!("invalid port {colon_port:?} after host")));
        }
    }

    unescape(host, Mode::Host)
}

type Authority = (Option<(String, Option<String>)>, String);

fn parse_authority(scheme: &str, authority: &str) -> Result<Authority, ParseError> {
    let Some(at) = authority.rfind('@') else {
        return Ok((None, parse_host(scheme, authority)?));
    };
    let host = parse_host(scheme, &authority[at + 1..])?;
    let userinfo = &authority[..at];
    if !valid_userinfo(userinfo) {
        return Err(ParseError("net/url: invalid userinfo".into()));
    }
    let user = match userinfo.split_once(':') {
        None => (unescape(userinfo, Mode::UserPassword)?, None),
        Some((name, password)) => (
            unescape(name, Mode::UserPassword)?,
            Some(unescape(password, Mode::UserPassword)?),
        ),
    };

    Ok((Some(user), host))
}

fn valid_encoded(s: &str, mode: Mode) -> bool {
    s.bytes().all(|c| {
        matches!(
            c,
            b'!' | b'$'
                | b'&'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b'+'
                | b','
                | b';'
                | b'='
                | b':'
                | b'@'
                | b'['
                | b']'
                | b'%'
        ) || !should_escape(c, mode)
    })
}

impl Url {
    /// Go's `url.Parse`.
    pub fn parse(raw: &str) -> Result<Self, ParseError> {
        let (rest, fragment) = raw.split_once('#').map_or((raw, None), |(rest, f)| (rest, Some(f)));
        let mut url = Self::parse_reference(rest)?;
        if let Some(fragment) = fragment.filter(|f| !f.is_empty()) {
            url.fragment = unescape(fragment, Mode::Fragment)?;
            url.raw_fragment = if escape(&url.fragment, Mode::Fragment) == fragment {
                String::new()
            } else {
                fragment.to_owned()
            };
        }

        Ok(url)
    }

    fn parse_reference(raw: &str) -> Result<Self, ParseError> {
        if raw.bytes().any(|b| b < b' ' || b == 0x7f) {
            return Err(ParseError("net/url: invalid control character in URL".into()));
        }
        let mut url = Self::default();
        if raw == "*" {
            "*".clone_into(&mut url.path);
            return Ok(url);
        }
        let (scheme, rest) = get_scheme(raw)?;
        url.scheme = scheme.to_ascii_lowercase();

        let mut rest = rest;
        if rest.ends_with('?') && rest.matches('?').count() == 1 {
            url.force_query = true;
            rest = &rest[..rest.len() - 1];
        } else if let Some((before, query)) = rest.split_once('?') {
            rest = before;
            query.clone_into(&mut url.raw_query);
        }

        if !rest.starts_with('/') {
            if !url.scheme.is_empty() {
                rest.clone_into(&mut url.opaque);
                return Ok(url);
            }
            if rest.split('/').next().is_some_and(|segment| segment.contains(':')) {
                return Err(ParseError("first path segment in URL cannot contain colon".into()));
            }
        }

        if (!url.scheme.is_empty() || !rest.starts_with("///")) && rest.starts_with("//") {
            let authority = &rest[2..];
            let (authority, path) = authority
                .find('/')
                .map_or((authority, ""), |i| (&authority[..i], &authority[i..]));
            (url.user, url.host) = parse_authority(&url.scheme, authority)?;
            rest = path;
        } else if !url.scheme.is_empty() && rest.starts_with('/') {
            url.omit_host = true;
        }

        url.path = unescape(rest, Mode::Path)?;
        url.raw_path = if escape(&url.path, Mode::Path) == rest {
            String::new()
        } else {
            rest.to_owned()
        };

        Ok(url)
    }

    /// Go's `URL.EscapedPath`.
    pub fn escaped_path(&self) -> String {
        if !self.raw_path.is_empty()
            && valid_encoded(&self.raw_path, Mode::Path)
            && unescape(&self.raw_path, Mode::Path).is_ok_and(|path| path == self.path)
        {
            return self.raw_path.clone();
        }
        if self.path == "*" {
            return "*".into();
        }

        escape(&self.path, Mode::Path)
    }

    fn escaped_fragment(&self) -> String {
        if !self.raw_fragment.is_empty()
            && valid_encoded(&self.raw_fragment, Mode::Fragment)
            && unescape(&self.raw_fragment, Mode::Fragment).is_ok_and(|fragment| fragment == self.fragment)
        {
            return self.raw_fragment.clone();
        }

        escape(&self.fragment, Mode::Fragment)
    }
}

/// Go's `URL.String`.
impl std::fmt::Display for Url {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = String::new();
        if !self.scheme.is_empty() {
            out.push_str(&self.scheme);
            out.push(':');
        }
        if self.opaque.is_empty() {
            let no_authority = self.host.is_empty() && self.user.is_none();
            if (!self.scheme.is_empty() || !no_authority) && !(self.omit_host && no_authority) {
                if !self.host.is_empty() || !self.path.is_empty() || self.user.is_some() {
                    out.push_str("//");
                }
                if let Some((name, password)) = &self.user {
                    out.push_str(&escape(name, Mode::UserPassword));
                    if let Some(password) = password {
                        out.push(':');
                        out.push_str(&escape(password, Mode::UserPassword));
                    }
                    out.push('@');
                }
                out.push_str(&escape(&self.host, Mode::Host));
            }
            let mut path = self.escaped_path();
            if self.omit_host && no_authority && path.starts_with("//") {
                out.push_str("%2F");
                path.remove(0);
            }
            if !path.is_empty() && !path.starts_with('/') && !self.host.is_empty() {
                out.push('/');
            }
            if out.is_empty() && path.split('/').next().is_some_and(|segment| segment.contains(':')) {
                out.push_str("./");
            }
            out.push_str(&path);
        } else {
            out.push_str(&self.opaque);
        }
        if self.force_query || !self.raw_query.is_empty() {
            out.push('?');
            out.push_str(&self.raw_query);
        }
        if !self.fragment.is_empty() {
            out.push('#');
            out.push_str(&self.escaped_fragment());
        }

        f.write_str(&out)
    }
}
