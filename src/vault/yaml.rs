//! The YAML of a note's frontmatter, read the way the Go library that first read it did
//! (`yaml.v3`, decoding into a map of any values): how plain scalars become numbers, booleans,
//! nothing or times, what a tag changes, how `<<` merges, and what makes the whole block
//! unreadable.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use base64::Engine;
use saphyr_parser::{Event, Parser, ScalarStyle};

use super::time::{Moment, days_from_civil, days_in};
use crate::go::{Json, lossy, print_float};

/// A moment with the offset it was written with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Timestamp {
    moment: Moment,
    /// Seconds east of UTC.
    offset: i32,
}

impl Timestamp {
    fn local_fields(self) -> (String, String) {
        let local = Moment {
            seconds: self.moment.seconds + i64::from(self.offset),
            nanos: self.moment.nanos,
        };
        let text = local.rfc3339();
        let (date, time) = text.trim_end_matches('Z').split_once('T').unwrap_or_default();

        (date.to_owned(), time.to_owned())
    }

    fn zone(self, separator: &str) -> String {
        let minutes = self.offset.unsigned_abs() / 60;
        let sign = if self.offset < 0 { '-' } else { '+' };

        format!("{sign}{:02}{separator}{:02}", minutes / 60, minutes % 60)
    }

    /// As Go's JSON encoder writes a time: RFC 3339, with the offset it was written with.
    pub fn rfc3339(self) -> String {
        let (date, time) = self.local_fields();
        let zone = if self.offset == 0 {
            "Z".to_owned()
        } else {
            self.zone(":")
        };

        format!("{date}T{time}{zone}")
    }

    /// As Go prints a time: `2026-07-10 00:00:00 +0000 UTC`.
    pub fn print(self) -> String {
        let (date, time) = self.local_fields();
        let zone = self.zone("");
        let name = if self.offset == 0 { "UTC" } else { &zone };

        format!("{date} {time} {zone} {name}")
    }
}

/// What a value of the frontmatter is.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(f64),
    Text(String),
    Time(Timestamp),
    List(Vec<Self>),
    Map(BTreeMap<String, Self>),
}

impl Value {
    /// As Go's `fmt.Sprint` prints a scalar; nothing for a list, a mapping or nothing.
    pub fn print(&self) -> Option<String> {
        match self {
            Self::Bool(value) => Some(value.to_string()),
            Self::Int(value) => Some(value.to_string()),
            Self::Uint(value) => Some(value.to_string()),
            Self::Float(value) => Some(print_float(*value)),
            Self::Text(text) => Some(text.clone()),
            Self::Time(time) => Some(time.print()),
            Self::Null | Self::List(_) | Self::Map(_) => None,
        }
    }

    /// The value as JSON: a time as RFC 3339, and infinity and NaN as text.
    pub fn json(&self) -> Json {
        match self {
            Self::Null => Json::Null,
            Self::Bool(value) => Json::Bool(*value),
            Self::Int(value) => Json::Int(*value),
            Self::Uint(value) => Json::Uint(*value),
            Self::Float(value) if value.is_finite() => Json::Float(*value),
            Self::Float(value) => Json::Text(print_float(*value)),
            Self::Text(text) => Json::Text(text.clone()),
            Self::Time(time) => Json::Text(time.rfc3339()),
            Self::List(items) => Json::List(items.iter().map(Self::json).collect()),
            Self::Map(map) => Json::Map(map.iter().map(|(key, value)| (key.clone(), value.json())).collect()),
        }
    }

    /// What the JSON of the value holds: infinity and NaN are text from here on.
    fn json_safe(self) -> Self {
        match self {
            Self::Float(value) if !value.is_finite() => Self::Text(print_float(value)),
            Self::List(items) => Self::List(items.into_iter().map(Self::json_safe).collect()),
            Self::Map(map) => Self::Map(map.into_iter().map(|(key, value)| (key, value.json_safe())).collect()),
            other => other,
        }
    }
}

const CORE: &str = "tag:yaml.org,2002:";
const NULL: &str = "!!null";
const BOOL: &str = "!!bool";
const STR: &str = "!!str";
const INT: &str = "!!int";
const FLOAT: &str = "!!float";
const TIMESTAMP: &str = "!!timestamp";
const BINARY: &str = "!!binary";
const MERGE: &str = "!!merge";

fn short_tag(tag: &str) -> String {
    match tag.strip_prefix(CORE) {
        Some(rest) => format!("!!{rest}"),
        None => tag.to_owned(),
    }
}

enum Kind {
    Scalar { value: String, plain: bool },
    Mapping(Vec<(Rc<Node>, Rc<Node>)>),
    Sequence(Vec<Rc<Node>>),
    Alias { name: usize, target: Rc<Node> },
}

struct Node {
    kind: Kind,
    /// The tag that was written, in its short form; for a scalar without one, what it reads as.
    tag: String,
}

impl Node {
    /// The text two keys are compared by to tell that one is written twice.
    fn key_text(&self) -> (u8, String) {
        match &self.kind {
            Kind::Scalar { value, .. } => (0, value.clone()),
            Kind::Mapping(_) => (1, String::new()),
            Kind::Sequence(_) => (2, String::new()),
            Kind::Alias { name, .. } => (3, name.to_string()),
        }
    }

    fn written_tag(&self) -> bool {
        !self.tag.is_empty() && self.tag != "!"
    }

    /// A scalar that is text because of how it is written: quoted, a block, or tagged so.
    fn indicated_string(&self) -> bool {
        match &self.kind {
            Kind::Scalar { plain, .. } => self.tag == STR || (!self.written_tag() && !plain),
            _ => false,
        }
    }

    fn short_tag(&self) -> String {
        if self.indicated_string() {
            return STR.to_owned();
        }
        if self.written_tag() {
            return self.tag.clone();
        }
        match &self.kind {
            Kind::Mapping(_) => "!!map".to_owned(),
            Kind::Sequence(_) => "!!seq".to_owned(),
            Kind::Alias { target, .. } => target.short_tag(),
            Kind::Scalar { value, .. } => resolve("", value).map(|(tag, _)| tag).unwrap_or_default(),
        }
    }

    fn is_merge(&self) -> bool {
        matches!(&self.kind, Kind::Scalar { value, .. } if value == "<<")
            && (self.tag.is_empty() || self.tag == "!" || self.tag == MERGE)
    }

    fn is_mapping(&self) -> bool {
        match &self.kind {
            Kind::Mapping(_) => true,
            Kind::Alias { target, .. } => matches!(target.kind, Kind::Mapping(_)),
            _ => false,
        }
    }
}

/// The block cannot be read: the whole frontmatter then has no values.
struct Unreadable;

type Read<T> = Result<T, Unreadable>;

struct Builder<'a> {
    parser: Parser<'a, saphyr_parser::StrInput<'a>>,
    anchors: HashMap<usize, Rc<Node>>,
    /// The length of the text in characters, where the last event ended, and whether the text
    /// ends with a line break.
    length: usize,
    position: usize,
    ends_with_break: bool,
}

impl<'a> Builder<'a> {
    fn next(&mut self) -> Read<Event<'a>> {
        match self.parser.next_event() {
            Some(Ok((event, span))) => {
                self.position = span.end.index();
                Ok(event)
            }
            Some(Err(_)) => Err(Unreadable),
            None => Ok(Event::StreamEnd),
        }
    }

    fn anchor(&mut self, anchor: usize, node: Node) -> Rc<Node> {
        let node = Rc::new(node);
        if anchor != 0 {
            self.anchors.insert(anchor, node.clone());
        }

        node
    }

    fn node(&mut self, event: Event<'a>) -> Read<Rc<Node>> {
        let written = |tag: Option<&saphyr_parser::Tag>| {
            tag.map(|tag| short_tag(&format!("{}{}", tag.handle, tag.suffix)))
                .filter(|tag| !tag.is_empty() && tag != "!")
        };
        match event {
            Event::Alias(name) => {
                let target = self.anchors.get(&name).cloned().ok_or(Unreadable)?;

                Ok(Rc::new(Node {
                    kind: Kind::Alias { name, target },
                    tag: String::new(),
                }))
            }
            Event::Scalar(value, style, anchor, tag) => {
                // A block scalar on the last line, which the frontmatter ends without a break,
                // has no final break of its own.
                let block = matches!(style, ScalarStyle::Literal | ScalarStyle::Folded);
                let value = if block && !self.ends_with_break && self.position >= self.length {
                    value.strip_suffix('\n').unwrap_or(&value).to_owned()
                } else {
                    value.into_owned()
                };
                let plain = style == ScalarStyle::Plain;
                let tag = match written(tag.as_deref()) {
                    Some(tag) => tag,
                    None if !plain => STR.to_owned(),
                    None if value == "<<" => MERGE.to_owned(),
                    None => resolve("", &value)?.0,
                };

                Ok(self.anchor(
                    anchor,
                    Node {
                        kind: Kind::Scalar { value, plain },
                        tag,
                    },
                ))
            }
            Event::SequenceStart(anchor, tag) => {
                let tag = written(tag.as_deref()).unwrap_or_else(|| "!!seq".to_owned());
                let mut items = Vec::new();
                loop {
                    let event = self.next()?;
                    if matches!(event, Event::SequenceEnd) {
                        break;
                    }
                    items.push(self.node(event)?);
                }

                Ok(self.anchor(
                    anchor,
                    Node {
                        kind: Kind::Sequence(items),
                        tag,
                    },
                ))
            }
            Event::MappingStart(anchor, tag) => {
                let tag = written(tag.as_deref()).unwrap_or_else(|| "!!map".to_owned());
                let mut pairs = Vec::new();
                loop {
                    let event = self.next()?;
                    if matches!(event, Event::MappingEnd) {
                        break;
                    }
                    let key = self.node(event)?;
                    let event = self.next()?;
                    pairs.push((key, self.node(event)?));
                }

                Ok(self.anchor(
                    anchor,
                    Node {
                        kind: Kind::Mapping(pairs),
                        tag,
                    },
                ))
            }
            _ => Err(Unreadable),
        }
    }
}

/// A key of a mapping, by what it was read as: `1` and `"1"` are two keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Null,
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(u64),
    Text(String),
    Time(Timestamp),
}

impl Key {
    fn of(value: &Value) -> Read<Self> {
        Ok(match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Bool(*value),
            Value::Int(value) => Self::Int(*value),
            Value::Uint(value) => Self::Uint(*value),
            Value::Float(value) => Self::Float(value.to_bits()),
            Value::Text(text) => Self::Text(text.clone()),
            Value::Time(time) => Self::Time(*time),
            // A list or a mapping is no key.
            Value::List(_) | Value::Map(_) => return Err(Unreadable),
        })
    }

    /// The key as the text the JSON has it under.
    fn text(&self) -> String {
        match self {
            Self::Null => "null".to_owned(),
            Self::Bool(value) => value.to_string(),
            Self::Int(value) => value.to_string(),
            Self::Uint(value) => value.to_string(),
            Self::Float(bits) => print_float(f64::from_bits(*bits)),
            Self::Text(text) => text.clone(),
            Self::Time(time) => time.print(),
        }
    }
}

#[derive(Default)]
struct Decoder {
    /// The keys a mapping already has while what `<<` names is merged into it.
    merged: Option<HashSet<Key>>,
    /// The aliases being followed, to tell one that holds itself.
    following: Vec<usize>,
}

impl Decoder {
    fn value(&mut self, node: &Node) -> Read<Value> {
        match &node.kind {
            Kind::Alias { name, target } => {
                if self.following.contains(name) {
                    return Err(Unreadable);
                }
                self.following.push(*name);
                let value = self.value(target);
                self.following.pop();

                value
            }
            Kind::Scalar { value, .. } => scalar(node, value),
            Kind::Sequence(items) => items
                .iter()
                .map(|item| self.value(item))
                .collect::<Read<Vec<_>>>()
                .map(Value::List),
            Kind::Mapping(pairs) => {
                // A mapping whose keys are all text has text keys; in any other, the keys are
                // what they read as.
                let text_keys = pairs
                    .iter()
                    .all(|(key, _)| matches!(key.short_tag().as_str(), STR | MERGE));
                let mut out = BTreeMap::new();
                self.mapping(pairs, text_keys, &mut out)?;

                Ok(Value::Map(out))
            }
        }
    }

    /// The key of a mapping with text keys: the text as written, or nothing for a key that is
    /// nothing, which is left out.
    fn text_key(&mut self, node: &Node) -> Read<Option<Key>> {
        match &node.kind {
            Kind::Alias { name, target } => {
                if self.following.contains(name) {
                    return Err(Unreadable);
                }
                self.following.push(*name);
                let key = self.text_key(target);
                self.following.pop();

                key
            }
            Kind::Scalar { value, .. } => Ok(match scalar(node, value)? {
                Value::Null => None,
                Value::Text(text) => Some(Key::Text(text)),
                _ => Some(Key::Text(value.clone())),
            }),
            Kind::Mapping(_) | Kind::Sequence(_) => Err(Unreadable),
        }
    }

    fn mapping(
        &mut self,
        pairs: &[(Rc<Node>, Rc<Node>)],
        text_keys: bool,
        out: &mut BTreeMap<String, Value>,
    ) -> Read<()> {
        // A key written twice.
        for (index, (key, _)) in pairs.iter().enumerate() {
            if pairs[index + 1..]
                .iter()
                .any(|(other, _)| other.key_text() == key.key_text())
            {
                return Err(Unreadable);
            }
        }
        let mut merged = self.merged.take();
        let mut merge = None;
        for (key_node, value_node) in pairs {
            if key_node.is_merge() {
                merge = Some(value_node);
                continue;
            }
            let key = if text_keys {
                self.text_key(key_node)?
            } else {
                Some(Key::of(&self.value(key_node)?)?)
            };
            let Some(key) = key else { continue };
            if let Some(merged) = &mut merged
                && !merged.insert(key.clone())
            {
                continue;
            }
            let value = self.value(value_node)?;
            out.insert(key.text(), value);
        }
        self.merged = merged;

        if let Some(merge) = merge {
            let before = self.merged.clone();
            if self.merged.is_none() {
                let mut keys = HashSet::new();
                for (key_node, _) in pairs {
                    keys.insert(Key::of(&self.value(key_node)?)?);
                }
                self.merged = Some(keys);
            }
            let sources: Vec<&Rc<Node>> = match &merge.kind {
                Kind::Mapping(_) | Kind::Alias { .. } => vec![merge],
                Kind::Sequence(items) => items.iter().collect(),
                Kind::Scalar { .. } => return Err(Unreadable),
            };
            for source in sources {
                if !source.is_mapping() {
                    return Err(Unreadable);
                }
                let source = match &source.kind {
                    Kind::Alias { target, .. } => target,
                    _ => source,
                };
                if let Kind::Mapping(pairs) = &source.kind {
                    self.mapping(pairs, text_keys, out)?;
                }
            }
            self.merged = before;
        }

        Ok(())
    }
}

/// What a scalar is.
fn scalar(node: &Node, value: &str) -> Read<Value> {
    if node.indicated_string() {
        return Ok(Value::Text(value.to_owned()));
    }
    let (tag, resolved) = resolve(&node.tag, value)?;
    if tag == BINARY {
        let compact: String = value.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
        let data = base64::engine::general_purpose::STANDARD
            .decode(compact)
            .map_err(|_| Unreadable)?;

        return Ok(Value::Text(lossy(&data)));
    }

    Ok(resolved)
}

/// The tag a scalar reads as and its value, given the tag it was written with, if any. A tag
/// that the text does not fit makes the block unreadable.
fn resolve(tag: &str, text: &str) -> Read<(String, Value)> {
    if !matches!(tag, "" | STR | BOOL | INT | FLOAT | NULL | TIMESTAMP) {
        return Ok((tag.to_owned(), Value::Text(text.to_owned())));
    }
    let (resolved_tag, value) = resolve_plain(tag, text);
    match tag {
        "" | STR | BINARY => Ok((resolved_tag.to_owned(), value)),
        tag if tag == resolved_tag => Ok((resolved_tag.to_owned(), value)),
        FLOAT if resolved_tag == INT => match value {
            Value::Int(value) => Ok((FLOAT.to_owned(), Value::Float(value as f64))),
            _ => Err(Unreadable),
        },
        _ => Err(Unreadable),
    }
}

fn resolve_plain(tag: &str, text: &str) -> (&'static str, Value) {
    let as_text = || (STR, Value::Text(text.to_owned()));
    // What the first character says the text may be.
    let hint = match text.as_bytes().first() {
        None => 'N',
        Some(b'+' | b'-') => 'S',
        Some(b'0'..=b'9') => 'D',
        Some(b'y' | b'Y' | b'n' | b'N' | b't' | b'T' | b'f' | b'F' | b'o' | b'O' | b'~') => 'M',
        Some(b'.') => '.',
        Some(_) => return as_text(),
    };
    if tag == STR {
        return as_text();
    }
    match text {
        "true" | "True" | "TRUE" => return (BOOL, Value::Bool(true)),
        "false" | "False" | "FALSE" => return (BOOL, Value::Bool(false)),
        "" | "~" | "null" | "Null" | "NULL" => return (NULL, Value::Null),
        ".nan" | ".NaN" | ".NAN" => return (FLOAT, Value::Float(f64::NAN)),
        ".inf" | ".Inf" | ".INF" | "+.inf" | "+.Inf" | "+.INF" => return (FLOAT, Value::Float(f64::INFINITY)),
        "-.inf" | "-.Inf" | "-.INF" => return (FLOAT, Value::Float(f64::NEG_INFINITY)),
        _ => {}
    }
    match hint {
        '.' => match parse_float(text) {
            Some(value) => (FLOAT, Value::Float(value)),
            None => as_text(),
        },
        'D' | 'S' => {
            if matches!(tag, "" | TIMESTAMP)
                && let Some(time) = parse_timestamp(text)
            {
                return (TIMESTAMP, Value::Time(time));
            }
            let plain = text.replace('_', "");
            if let Some(value) = parse_integer(&plain) {
                return (INT, value);
            }
            if is_yaml_float(&plain)
                && let Some(value) = parse_float(&plain)
            {
                return (FLOAT, Value::Float(value));
            }
            for (prefix, radix) in [("0b", 2), ("0o", 8)] {
                if let Some(digits) = plain.strip_prefix(prefix) {
                    if let Some(value) = parse_radix(digits, radix, false) {
                        return (INT, value);
                    }
                } else if let Some(digits) = plain.strip_prefix('-').and_then(|rest| rest.strip_prefix(prefix))
                    && let Some(Value::Int(value)) = parse_radix(digits, radix, true)
                {
                    return (INT, Value::Int(value));
                }
            }

            as_text()
        }
        _ => as_text(),
    }
}

/// Digits in a base as a signed whole number, or one that only fits unsigned.
fn parse_radix(digits: &str, radix: u32, negative: bool) -> Option<Value> {
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let magnitude = u64::from_str_radix(digits, radix).ok()?;
    if negative {
        return (magnitude <= i64::MAX as u64 + 1).then(|| Value::Int((magnitude as i128).wrapping_neg() as i64));
    }

    Some(match i64::try_from(magnitude) {
        Ok(value) => Value::Int(value),
        Err(_) => Value::Uint(magnitude),
    })
}

/// A whole number as Go reads one with the base in its prefix: `0x`, `0b`, `0o`, or a leading
/// zero for octal.
fn parse_integer(text: &str) -> Option<Value> {
    let (negative, rest) = match text.as_bytes().first()? {
        b'+' => (false, &text[1..]),
        b'-' => (true, &text[1..]),
        _ => (false, text),
    };
    let signed = rest.len() != text.len();
    let lower = rest.to_ascii_lowercase();
    let (digits, radix) = if let Some(digits) = lower.strip_prefix("0x") {
        (digits, 16)
    } else if let Some(digits) = lower.strip_prefix("0b") {
        (digits, 2)
    } else if let Some(digits) = lower.strip_prefix("0o") {
        (digits, 8)
    } else if lower.len() > 1 && lower.starts_with('0') {
        (&lower[1..], 8)
    } else {
        (lower.as_str(), 10)
    };
    match parse_radix(digits, radix, negative)? {
        // Only a number without a sign may be larger than a signed one holds.
        Value::Uint(_) if signed => None,
        value => Some(value),
    }
}

/// `[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?`
fn is_yaml_float(text: &str) -> bool {
    let rest = text.strip_prefix(['-', '+']).unwrap_or(text);
    let digits = |text: &str| text.bytes().take_while(u8::is_ascii_digit).count();
    let rest = if let Some(fraction) = rest.strip_prefix('.') {
        let count = digits(fraction);
        if count == 0 {
            return false;
        }
        &fraction[count..]
    } else {
        let count = digits(rest);
        if count == 0 {
            return false;
        }
        let rest = &rest[count..];
        match rest.strip_prefix('.') {
            Some(fraction) => &fraction[digits(fraction)..],
            None => rest,
        }
    };
    if rest.is_empty() {
        return true;
    }
    let Some(exponent) = rest.strip_prefix(['e', 'E']) else {
        return false;
    };
    let exponent = exponent.strip_prefix(['-', '+']).unwrap_or(exponent);

    !exponent.is_empty() && digits(exponent) == exponent.len()
}

/// A decimal float as Go reads one: a number too large to hold is not one.
fn parse_float(text: &str) -> Option<f64> {
    if !is_yaml_float(text) {
        return None;
    }

    text.parse::<f64>().ok().filter(|value| value.is_finite())
}

/// A number of one or two digits at the start of `text`, and what follows it.
fn short_number(text: &str) -> Option<(u32, &str)> {
    let count = text.bytes().take(2).take_while(u8::is_ascii_digit).count();
    if count == 0 {
        return None;
    }

    Some((text[..count].parse().ok()?, &text[count..]))
}

/// A time as the frontmatter may write one: a date, a date and a time with a space between them
/// and no zone, or a date and a time with `T` or `t` between them and a zone.
fn parse_timestamp(text: &str) -> Option<Timestamp> {
    let year_digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if year_digits != 4 || !text[4..].starts_with('-') {
        return None;
    }
    let year: i64 = text[..4].parse().ok()?;
    let (month, rest) = short_number(&text[5..])?;
    let (day, rest) = short_number(rest.strip_prefix('-')?)?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in(month, year) {
        return None;
    }
    let date = days_from_civil(year, month, day) * 86_400;
    if rest.is_empty() {
        return Some(Timestamp {
            moment: Moment::from_seconds(date),
            offset: 0,
        });
    }
    let (zoned, rest) = match rest.as_bytes()[0] {
        b'T' | b't' => (true, &rest[1..]),
        b' ' => (false, &rest[1..]),
        _ => return None,
    };
    let (hour, rest) = short_number(rest)?;
    let (minute, rest) = short_number(rest.strip_prefix(':')?)?;
    let (second, mut rest) = short_number(rest.strip_prefix(':')?)?;
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let mut nanos = 0;
    if let Some(fraction) = rest.strip_prefix(['.', ','])
        && fraction.starts_with(|c: char| c.is_ascii_digit())
    {
        let count = fraction.bytes().take_while(u8::is_ascii_digit).count();
        let kept: String = fraction[..count].chars().chain("00000000".chars()).take(9).collect();
        nanos = kept.parse().ok()?;
        rest = &fraction[count..];
    }
    let seconds = date + i64::from(hour * 3600 + minute * 60 + second);
    if !zoned {
        return rest.is_empty().then_some(Timestamp {
            moment: Moment { seconds, nanos },
            offset: 0,
        });
    }
    let offset = if rest == "Z" {
        0
    } else {
        let bytes = rest.as_bytes();
        if bytes.len() != 6 || bytes[3] != b':' || !rest.is_char_boundary(1) {
            return None;
        }
        let sign = match bytes[0] {
            b'+' => 1,
            b'-' => -1,
            _ => return None,
        };
        let number = |text: &str| {
            text.bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| text.parse::<i32>().ok())
                .flatten()
        };
        let (hours, minutes) = (number(rest.get(1..3)?)?, number(rest.get(4..6)?)?);
        if hours > 24 || minutes > 60 {
            return None;
        }
        sign * (hours * 3600 + minutes * 60)
    };

    Some(Timestamp {
        moment: Moment {
            seconds: seconds - i64::from(offset),
            nanos,
        },
        offset,
    })
}

/// The values of a block of YAML that is a mapping; nothing for any other block, and for one
/// that cannot be read.
pub fn mapping(text: &str) -> Option<BTreeMap<String, Value>> {
    // A tab may not indent a line of YAML, though this parser lets it.
    let indented_with_tab = |line: &str| {
        let content = line.trim_start_matches(' ');
        content.starts_with('\t') && !content.trim_start().is_empty() && !content.trim_start().starts_with('#')
    };
    if text.lines().any(indented_with_tab) {
        return None;
    }
    let mut builder = Builder {
        parser: Parser::new_from_str(text),
        anchors: HashMap::new(),
        length: text.chars().count(),
        position: 0,
        ends_with_break: text.ends_with('\n'),
    };
    let read = (|| {
        let mut event = builder.next()?;
        if matches!(event, Event::StreamStart) {
            event = builder.next()?;
        }
        if matches!(event, Event::DocumentStart(_)) {
            event = builder.next()?;
        }
        if matches!(event, Event::StreamEnd | Event::DocumentEnd) {
            return Ok(None);
        }
        let root = builder.node(event)?;
        // What follows the first document must still be YAML, though nothing reads it.
        while !matches!(builder.next()?, Event::StreamEnd) {}
        let root = match &root.kind {
            Kind::Alias { target, .. } => target,
            _ => &root,
        };
        let Kind::Mapping(pairs) = &root.kind else {
            return Ok(None);
        };
        let mut out = BTreeMap::new();
        Decoder::default().mapping(pairs, true, &mut out)?;

        Ok::<_, Unreadable>(Some(out))
    })();

    read.ok()
        .flatten()
        .map(|map| map.into_iter().map(|(key, value)| (key, value.json_safe())).collect())
}
