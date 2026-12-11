//! Request bodies, read by the app itself so that what it accepts and how it refuses stay what
//! they were: at most so many bytes, UTF-8, and JSON checked the way the Go API checked it.

use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use laravel::prelude::*;
use serde_json::Value;

use super::{Detail, problem, problem_with};
use crate::go::Json;

/// A request's body as it was sent, taken before anything else reads it.
#[derive(Clone, Default)]
pub struct Captured {
    pub content_type: Option<String>,
    pub bytes: Bytes,
}

/// What reading a body gave.
pub enum Read {
    Body(Bytes),
    TooLarge,
    Failed,
}

/// Reads up to `limit` bytes of a body.
pub async fn read(body: axum::body::Body, limit: usize) -> Read {
    match Limited::new(body, limit).collect().await {
        Ok(collected) => Read::Body(collected.to_bytes()),
        Err(error) if error.is::<http_body_util::LengthLimitError>() => Read::TooLarge,
        Err(_) => Read::Failed,
    }
}

pub fn captured(request: &Request) -> Captured {
    request.extension::<Captured>().cloned().unwrap_or_default()
}

/// A media type as Go's `mime.ParseMediaType` reads it: in lower case, without its parameters,
/// or nothing when it, or one of its parameters, is not well formed.
pub fn media_type(value: &str) -> Option<String> {
    let (base, mut rest) = match value.find(';') {
        Some(semicolon) => value.split_at(semicolon),
        None => (value, ""),
    };
    let media = base.trim().to_lowercase();
    let (kind, after) = token(&media);
    if kind.is_empty() {
        return None;
    }
    if !after.is_empty() {
        let (subtype, after) = token(after.strip_prefix('/')?);
        if subtype.is_empty() || !after.is_empty() {
            return None;
        }
    }
    let mut names: Vec<String> = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let Some((name, after)) = parameter(rest) else {
            // A semicolon at the end is ignored.
            return (rest.trim() == ";").then_some(media);
        };
        if names.contains(&name) {
            return None;
        }
        names.push(name);
        rest = after;
    }

    Some(media)
}

const fn is_token_char(c: u8) -> bool {
    c > 0x20 && c < 0x7f && !is_special(c)
}

const fn is_special(c: u8) -> bool {
    matches!(
        c,
        b'(' | b')' | b'<' | b'>' | b'@' | b',' | b';' | b':' | b'\\' | b'"' | b'/' | b'[' | b']' | b'?' | b'='
    )
}

/// The token `text` starts with, and what follows it.
fn token(text: &str) -> (&str, &str) {
    let end = text.bytes().position(|c| !is_token_char(c)).unwrap_or(text.len());

    text.split_at(end)
}

/// The name of the parameter `text` starts with (`; name=value`), and what follows its value.
fn parameter(text: &str) -> Option<(String, &str)> {
    let rest = text.trim_start().strip_prefix(';')?.trim_start();
    let (name, rest) = token(rest);
    if name.is_empty() {
        return None;
    }
    let rest = rest.trim_start().strip_prefix('=')?.trim_start();
    let after = if let Some(quoted) = rest.strip_prefix('"') {
        let bytes = quoted.as_bytes();
        let mut index = 0;
        loop {
            match *bytes.get(index)? {
                b'"' => break &quoted[index + 1..],
                b'\\' if bytes.get(index + 1).is_some_and(|c| is_special(*c)) => index += 2,
                b'\r' | b'\n' => return None,
                _ => index += 1,
            }
        }
    } else {
        let (value, after) = token(rest);
        if value.is_empty() {
            return None;
        }
        after
    };

    Some((name.to_lowercase(), after))
}

/// Whether a `Content-Type` names JSON as the typed API understood it: nothing at all, JSON, or
/// anything with a `+json` suffix, before any parameters.
fn is_json(content_type: &str) -> bool {
    let start = content_type.find('+').map_or(0, |plus| plus + 1);
    let end = content_type.find(';').unwrap_or(content_type.len());
    if end < start {
        return false;
    }

    matches!(
        content_type[start..end].to_lowercase().as_str(),
        "" | "application/json" | "json"
    )
}

/// One text property of a JSON body: its name, and whether it must be there.
pub struct Field(pub &'static str, pub bool);

/// The properties of a JSON body that passed its checks.
pub struct Fields(Vec<(&'static str, String)>);

impl Fields {
    /// A property; nothing when it was left out or null.
    pub fn text(&self, name: &str) -> &str {
        self.0
            .iter()
            .rev()
            .find(|(field, _)| *field == name)
            .map_or("", |(_, value)| value)
    }
}

/// Whether two names differ only in case, as Go's `strings.EqualFold` sees the ASCII names of
/// the properties: the long s and the Kelvin sign are an `s` and a `k`.
fn equal_fold(name: &str, key: &str) -> bool {
    let fold = |c: char| match c {
        '\u{17f}' => 's',
        '\u{212a}' => 'k',
        c => c.to_ascii_lowercase(),
    };

    name.chars().map(fold).eq(key.chars().map(fold))
}

const INVALID: &str = "validation failed";

/// JSON in which an escaped half of a surrogate pair that has no other half is the replacement
/// character, as Go's decoder reads it.
fn lone_surrogates_replaced(json: &[u8]) -> Vec<u8> {
    let code = |at: usize| -> Option<u32> {
        let escape = json.get(at..at + 6)?;
        if escape[0] != b'\\' || escape[1] != b'u' {
            return None;
        }

        u32::from_str_radix(std::str::from_utf8(&escape[2..]).ok()?, 16).ok()
    };
    let mut out = Vec::with_capacity(json.len());
    let mut index = 0;
    while index < json.len() {
        if json[index] != b'\\' {
            out.push(json[index]);
            index += 1;
            continue;
        }
        match code(index) {
            Some(0xd800..=0xdbff) if matches!(code(index + 6), Some(0xdc00..=0xdfff)) => {
                out.extend_from_slice(&json[index..index + 12]);
                index += 12;
            }
            Some(0xd800..=0xdfff) => {
                out.extend_from_slice(b"\\ufffd");
                index += 6;
            }
            _ => {
                // Any other escape: its two characters, so an escaped backslash is passed whole.
                out.extend_from_slice(&json[index..(index + 2).min(json.len())]);
                index += 2;
            }
        }
    }

    out
}

/// The JSON body of a request, checked the way the typed API checked it: present, JSON, and an
/// object of these text properties and no others. Names match in any case, and a property that
/// may be left out may also be null.
pub fn json_fields(request: &Request, fields: &[Field]) -> Result<Fields, Response> {
    let body = captured(request);
    if body.bytes.is_empty() {
        return Err(problem(StatusCode::BAD_REQUEST, "request body is required"));
    }
    let echo = || Some(Json::Text(String::from_utf8_lossy(&body.bytes).into_owned()));
    let content_type = body.content_type.clone().unwrap_or_default();
    if !is_json(&content_type) {
        return Err(problem_with(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            INVALID,
            &[Detail {
                message: format!("unknown content type: {content_type}"),
                location: "body".to_owned(),
                value: echo(),
            }],
        ));
    }
    let parsed: Value = match serde_json::from_slice(&lone_surrogates_replaced(&body.bytes)) {
        Ok(parsed) => parsed,
        Err(error) => {
            return Err(problem_with(
                StatusCode::BAD_REQUEST,
                INVALID,
                &[Detail {
                    message: error.to_string(),
                    location: "body".to_owned(),
                    value: echo(),
                }],
            ));
        }
    };
    let whole = Json::from(&parsed);
    let Value::Object(object) = &parsed else {
        return Err(problem_with(
            StatusCode::UNPROCESSABLE_ENTITY,
            INVALID,
            &[Detail {
                message: "expected object".to_owned(),
                location: "body".to_owned(),
                value: Some(whole),
            }],
        ));
    };

    let mut errors = Vec::new();
    // The properties in the order of their names.
    let mut sorted: Vec<&Field> = fields.iter().collect();
    sorted.sort_by_key(|field| field.0);
    for Field(name, required) in sorted {
        let value = object.get(*name).or_else(|| {
            object
                .iter()
                .find(|(key, _)| equal_fold(name, key))
                .map(|(_, value)| value)
        });
        match value {
            None if *required => errors.push(Detail {
                message: format!("expected required property {name} to be present"),
                location: "body".to_owned(),
                value: Some(whole.clone()),
            }),
            None | Some(Value::String(_)) => {}
            Some(Value::Null) if !required => {}
            Some(other) => errors.push(Detail {
                message: "expected string".to_owned(),
                location: format!("body.{name}"),
                value: Some(Json::from(other)),
            }),
        }
    }
    let mut keys: Vec<&String> = object.keys().collect();
    keys.sort();
    for key in keys {
        if !fields.iter().any(|field| equal_fold(field.0, key)) {
            errors.push(Detail {
                message: "unexpected property".to_owned(),
                location: format!("body.{key}"),
                value: Some(whole.clone()),
            });
        }
    }
    if !errors.is_empty() {
        return Err(problem_with(StatusCode::UNPROCESSABLE_ENTITY, INVALID, &errors));
    }

    // In the order of the document, so that of a property written twice the last one counts.
    let mut read = Vec::new();
    for (key, value) in object {
        if let (Some(Field(name, _)), Value::String(text)) =
            (fields.iter().find(|field| equal_fold(field.0, key)), value)
        {
            read.push((*name, text.clone()));
        }
    }

    Ok(Fields(read))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_types_are_read_as_go_reads_them() {
        for (value, media) in [
            ("application/json", Some("application/json")),
            ("APPLICATION/JSON", Some("application/json")),
            ("application/json; charset=utf-8", Some("application/json")),
            ("application/json ; charset=utf-8", Some("application/json")),
            ("application/json;", Some("application/json")),
            ("application/json; charset=\"utf-8\"", Some("application/json")),
            ("text/plain", Some("text/plain")),
            ("json", Some("json")),
            ("", None),
            ("application/json; charset", None),
            ("application/json, application/json", None),
            ("application/", None),
            ("application/json; a=1; a=2", None),
            ("application/json; charset=\"utf-8", None),
        ] {
            assert_eq!(media_type(value).as_deref(), media, "{value:?}");
        }
    }

    #[test]
    fn json_content_types_are_recognized() {
        for accepted in [
            "",
            "application/json",
            "application/json; charset=utf-8",
            "APPLICATION/JSON",
        ] {
            assert!(is_json(accepted), "{accepted}");
        }
        for refused in ["text/plain", "application/json ; charset=utf-8", "text/plain; a+json"] {
            assert!(!is_json(refused), "{refused}");
        }
    }

    #[test]
    fn a_lone_surrogate_is_the_replacement_character() {
        let fixed = |json: &str| String::from_utf8(lone_surrogates_replaced(json.as_bytes())).unwrap();

        assert_eq!(fixed(r#"{"a":"\ud800"}"#), r#"{"a":"\ufffd"}"#);
        assert_eq!(fixed(r#"{"a":"\udc00x"}"#), r#"{"a":"\ufffdx"}"#);
        assert_eq!(fixed(r#"{"a":"\ud83c\udf89"}"#), r#"{"a":"\ud83c\udf89"}"#);
        assert_eq!(fixed(r#"{"a":"\\ud800"}"#), r#"{"a":"\\ud800"}"#);
        assert_eq!(fixed(r#"{"a":"\ud800\ud83c\udf89"}"#), r#"{"a":"\ufffd\ud83c\udf89"}"#);
    }
}
