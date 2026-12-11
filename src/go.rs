//! Text and JSON written the way Go writes them, so the answers the app gives stay the bytes
//! they have always been.

use std::collections::BTreeMap;
use std::fmt::Write;

use serde::Serialize;

/// A JSON value whose objects keep their keys sorted, as Go writes a map.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Text(String),
    List(Vec<Self>),
    Map(BTreeMap<String, Self>),
}

impl From<&str> for Json {
    fn from(text: &str) -> Self {
        Self::Text(text.to_owned())
    }
}

impl From<String> for Json {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<bool> for Json {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<usize> for Json {
    fn from(value: usize) -> Self {
        Self::Uint(value as u64)
    }
}

impl From<u64> for Json {
    fn from(value: u64) -> Self {
        Self::Uint(value)
    }
}

impl<T: Into<Self>> From<Option<T>> for Json {
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::Null, Into::into)
    }
}

impl<T: Into<Self>> From<Vec<T>> for Json {
    fn from(items: Vec<T>) -> Self {
        Self::List(items.into_iter().map(Into::into).collect())
    }
}

impl From<&serde_json::Value> for Json {
    /// Numbers become floats, as they do when Go decodes JSON without being told a type.
    fn from(value: &serde_json::Value) -> Self {
        use serde_json::Value;

        match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Bool(*value),
            Value::Number(number) => Self::Float(number.as_f64().unwrap_or(f64::NAN)),
            Value::String(text) => Self::Text(text.clone()),
            Value::Array(items) => Self::List(items.iter().map(Self::from).collect()),
            Value::Object(object) => Self::Map(
                object
                    .iter()
                    .map(|(key, value)| (key.clone(), Self::from(value)))
                    .collect(),
            ),
        }
    }
}

impl Json {
    /// A decoded value with its whole numbers kept whole.
    pub fn from_exact(value: &serde_json::Value) -> Self {
        use serde_json::Value;

        match value {
            Value::Number(number) => match (number.as_i64(), number.as_u64()) {
                (Some(value), _) => Self::Int(value),
                (_, Some(value)) => Self::Uint(value),
                _ => Self::Float(number.as_f64().unwrap_or(f64::NAN)),
            },
            Value::Array(items) => Self::List(items.iter().map(Self::from_exact).collect()),
            Value::Object(object) => Self::Map(
                object
                    .iter()
                    .map(|(key, value)| (key.clone(), Self::from_exact(value)))
                    .collect(),
            ),
            other => Self::from(other),
        }
    }
}

/// An object from its keys and values.
pub fn object<const N: usize>(pairs: [(&str, Json); N]) -> Json {
    Json::Map(pairs.into_iter().map(|(key, value)| (key.to_owned(), value)).collect())
}

/// How a value is written.
#[derive(Clone, Copy)]
pub struct Style {
    /// `<`, `>` and `&` as `<`, `>` and `&`: Go's default.
    pub escape_html: bool,
    /// Every number as the float it is once Go has decoded it without a type.
    pub floats: bool,
}

/// As Go's `json.Marshal` writes a value that went through a map.
pub const MARSHALED: Style = Style {
    escape_html: true,
    floats: true,
};

/// As Go's `json.Marshal` writes a typed value: HTML escaped, whole numbers as they are.
pub const TYPED: Style = Style {
    escape_html: true,
    floats: false,
};

/// As an encoder with HTML escaping turned off writes a typed value.
pub const PLAIN: Style = Style {
    escape_html: false,
    floats: false,
};

impl Json {
    pub fn write(&self, style: Style) -> String {
        let mut out = String::new();
        self.write_to(&mut out, style);

        out
    }

    fn write_to(&self, out: &mut String, style: Style) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::Int(value) if style.floats => out.push_str(&json_float(*value as f64)),
            Self::Uint(value) if style.floats => out.push_str(&json_float(*value as f64)),
            Self::Int(value) => {
                let _ = write!(out, "{value}");
            }
            Self::Uint(value) => {
                let _ = write!(out, "{value}");
            }
            Self::Float(value) => out.push_str(&json_float(*value)),
            Self::Text(text) => write_string(out, text, style.escape_html),
            Self::List(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write_to(out, style);
                }
                out.push(']');
            }
            Self::Map(map) => {
                out.push('{');
                for (index, (key, value)) in map.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_string(out, key, style.escape_html);
                    out.push(':');
                    value.write_to(out, style);
                }
                out.push('}');
            }
        }
    }
}

fn write_string(out: &mut String, text: &str, escape_html: bool) {
    let quoted = serde_json::to_string(text).unwrap_or_default();
    out.push_str(&escape(quoted, escape_html));
}

/// Line and paragraph separators are always escaped, as they are not valid in JavaScript; `<`,
/// `>` and `&` when asked. They only occur inside strings.
fn escape(json: String, html: bool) -> String {
    let special = |c: char| matches!(c, '\u{2028}' | '\u{2029}') || (html && matches!(c, '<' | '>' | '&'));
    if !json.contains(special) {
        return json;
    }
    let mut out = String::with_capacity(json.len() + 16);
    for c in json.chars() {
        match c {
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            '<' if html => out.push_str("\\u003c"),
            '>' if html => out.push_str("\\u003e"),
            '&' if html => out.push_str("\\u0026"),
            c => out.push(c),
        }
    }

    out
}

/// Compact JSON of a typed value, as an encoder with HTML escaping turned off writes it.
pub fn plain(value: &impl Serialize) -> String {
    escape(serde_json::to_string(value).unwrap_or_default(), false)
}

/// Compact JSON of a typed value, as Go's `json.Marshal` writes it: with `<`, `>` and `&` escaped.
pub fn marshal(value: &impl Serialize) -> String {
    escape(serde_json::to_string(value).unwrap_or_default(), true)
}

/// The shortest digits that read back as `value`, and the place of the decimal point after the
/// first of them.
fn digits(value: f64) -> (String, i32) {
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));

    (mantissa.replace('.', ""), exponent.parse().unwrap_or(0))
}

/// `d.ddde+xx` or `d.ddde-xx`, with at least `width` digits of exponent.
fn exponential(value: f64, width: usize) -> String {
    let (digits, exponent) = digits(value);
    let mut out = String::new();
    if value.is_sign_negative() {
        out.push('-');
    }
    out.push_str(&digits[..1]);
    if digits.len() > 1 {
        out.push('.');
        out.push_str(&digits[1..]);
    }
    let _ = write!(
        out,
        "e{}{:0width$}",
        if exponent < 0 { '-' } else { '+' },
        exponent.unsigned_abs()
    );

    out
}

/// A float as Go's JSON encoder writes it: plain digits, or an exponent below 1e-6 and from
/// 1e21 up.
pub fn json_float(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_owned();
    }
    let magnitude = value.abs();
    if magnitude != 0.0 && !(1e-6..1e21).contains(&magnitude) {
        return exponential(value, 1);
    }

    format!("{value}")
}

/// A float as Go's `%v` prints it: plain digits, or an exponent of at least two digits below
/// 1e-4 and from 1e6 up.
pub fn print_float(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value.is_infinite() {
        return if value > 0.0 { "+Inf" } else { "-Inf" }.to_owned();
    }
    let (_, exponent) = digits(value);
    if value != 0.0 && !(-4..6).contains(&exponent) {
        return exponential(value, 2);
    }

    format!("{value}")
}

/// Go's `strconv.Quote`.
pub fn quote(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            c if is_printable(c) => out.push(c),
            c if (c as u32) < 0x80 => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c if (c as u32) < 0x10000 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => {
                let _ = write!(out, "\\U{:08x}", c as u32);
            }
        }
    }
    out.push('"');

    out
}

/// What Go prints as it is: letters, marks, numbers, punctuation, symbols and the space.
fn is_printable(c: char) -> bool {
    use unicode_general_category::GeneralCategory::{
        Control, Format, LineSeparator, ParagraphSeparator, PrivateUse, SpaceSeparator, Surrogate, Unassigned,
    };

    c == ' '
        || !matches!(
            unicode_general_category::get_general_category(c),
            Control
                | Format
                | LineSeparator
                | ParagraphSeparator
                | PrivateUse
                | SpaceSeparator
                | Surrogate
                | Unassigned
        )
}

/// A decoded JSON value the way Go's `%v` prints it.
pub fn print(value: &serde_json::Value) -> String {
    use serde_json::Value;

    match value {
        Value::Null => "<invalid reflect.Value>".to_owned(),
        Value::Bool(value) => value.to_string(),
        Value::Number(number) => print_float(number.as_f64().unwrap_or(f64::NAN)),
        Value::String(text) => text.clone(),
        Value::Array(items) => format!("[{}]", items.iter().map(print).collect::<Vec<_>>().join(" ")),
        Value::Object(object) => {
            let mut entries: Vec<String> = object
                .iter()
                .map(|(key, item)| format!("{key}:{}", print(item)))
                .collect();
            entries.sort();
            format!("map[{}]", entries.join(" "))
        }
    }
}

/// Bytes as text, with every byte that is not UTF-8 replaced on its own.
pub fn lossy(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                return out;
            }
            Err(error) => {
                let (valid, invalid) = rest.split_at(error.valid_up_to());
                out.push_str(std::str::from_utf8(valid).unwrap_or_default());
                out.push('\u{fffd}');
                rest = &invalid[1..];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_are_written_as_go_writes_them() {
        for (value, json, printed) in [
            (0.0, "0", "0"),
            (-0.0, "-0", "-0"),
            (1.0, "1", "1"),
            (1.5, "1.5", "1.5"),
            (1000.0, "1000", "1000"),
            (1e6, "1000000", "1e+06"),
            (123_456_789.0, "123456789", "1.23456789e+08"),
            (1e20, "100000000000000000000", "1e+20"),
            (1_234_567.0, "1234567", "1.234567e+06"),
            (123_456.5, "123456.5", "123456.5"),
            (0.000_01, "0.00001", "1e-05"),
            (1e21, "1e+21", "1e+21"),
            (1e23, "1e+23", "1e+23"),
            (6.02e23, "6.02e+23", "6.02e+23"),
            (
                1.234_567_890_123_456_8e29,
                "1.2345678901234568e+29",
                "1.2345678901234568e+29",
            ),
            (0.000_001, "0.000001", "1e-06"),
            (0.000_1, "0.0001", "0.0001"),
            (0.000_012_5, "0.0000125", "1.25e-05"),
            (1e-7, "1e-7", "1e-07"),
            (-1.5e-7, "-1.5e-7", "-1.5e-07"),
            (
                1.797_693_134_862_315_7e308,
                "1.7976931348623157e+308",
                "1.7976931348623157e+308",
            ),
            (2.5, "2.5", "2.5"),
            (1e30, "1e+30", "1e+30"),
            (100_000.0, "100000", "100000"),
            (
                18_446_744_073_709_551_615.0,
                "18446744073709552000",
                "1.8446744073709552e+19",
            ),
        ] {
            assert_eq!(json_float(value), json, "{value:e} as JSON");
            assert_eq!(print_float(value), printed, "{value:e} printed");
        }
    }

    #[test]
    fn text_is_quoted_as_go_quotes_it() {
        assert_eq!(quote("a\\b"), "\"a\\\\b\"");
        assert_eq!(quote("tab\there"), "\"tab\\there\"");
        assert_eq!(quote("caf\u{e9} \u{1f389}"), "\"caf\u{e9} \u{1f389}\"");
        assert_eq!(quote("nul\0"), "\"nul\\x00\"");
        assert_eq!(quote("sep\u{2028}"), "\"sep\\u2028\"");
    }

    #[test]
    fn bytes_that_are_not_text_are_replaced_one_by_one() {
        assert_eq!(lossy(b"ok"), "ok");
        assert_eq!(lossy(b"\xff"), "\u{fffd}");
        assert_eq!(lossy(b"a\xe2\x82b"), "a\u{fffd}\u{fffd}b");
    }
}
