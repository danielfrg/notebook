//! The query string, read the way the Go API read it: the first value of a parameter, a
//! parameter without a value as `true`, and a broken escape as nothing.

/// Go's `url.QueryUnescape`, as bytes: an escape may decode to what is not UTF-8.
fn unescape(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = bytes.get(index + 1..index + 3)?;
                let hex = std::str::from_utf8(hex).ok()?;
                if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return None;
                }
                out.push(u8::from_str_radix(hex, 16).ok()?);
                index += 2;
            }
            byte => out.push(byte),
        }
        index += 1;
    }

    Some(out)
}

/// The value of the first parameter called `name`, as the bytes it decodes to; nothing when
/// there is none.
pub fn bytes(query: Option<&str>, name: &str) -> Vec<u8> {
    let query = query.unwrap_or_default();
    let mut position = 0;
    while position < query.len() {
        let rest = &query[position..];
        let end = rest.find('=').or_else(|| rest.find('&')).unwrap_or(rest.len());
        let found = unescape(&rest[..end]).unwrap_or_default();
        if found == name.as_bytes() {
            if end == rest.len() || rest.as_bytes()[end] == b'&' {
                return b"true".to_vec();
            }
            let value = &rest[end + 1..];
            let value = &value[..value.find('&').unwrap_or(value.len())];

            return unescape(value).unwrap_or_default();
        }
        match rest.find('&') {
            Some(next) => position += next + 1,
            None => break,
        }
    }

    Vec::new()
}

/// The value of the first parameter called `name`, when it is text.
pub fn text(query: Option<&str>, name: &str) -> Option<String> {
    String::from_utf8(bytes(query, name)).ok()
}

#[cfg(test)]
mod tests {
    use super::{bytes, text};

    fn first(query: &str, name: &str) -> String {
        text(Some(query), name).unwrap()
    }

    #[test]
    fn parameters_are_read_as_the_go_api_read_them() {
        assert_eq!(first("path=a.md&path=b.md", "path"), "a.md");
        assert_eq!(first("x=1&path=a%2Fb.md&y=2", "path"), "a/b.md");
        assert_eq!(first("path=a+b.md", "path"), "a b.md");
        assert_eq!(first("path=a%2Bb.md", "path"), "a+b.md");
        assert_eq!(first("path", "path"), "true");
        assert_eq!(first("path&x=1", "path"), "");
        assert_eq!(first("x=1&path", "path"), "true");
        assert_eq!(first("path=", "path"), "");
        assert_eq!(first("Path=a.md", "path"), "");
        assert_eq!(first("path=%zz.md", "path"), "");
        assert_eq!(first("path=a.md;x=1", "path"), "a.md;x=1");
        assert_eq!(first("p%61th=a.md", "path"), "a.md");
        assert_eq!(first("", "path"), "");
        assert_eq!(first("q=a=b", "q"), "a=b");
        assert_eq!(bytes(Some("path=%FF.md"), "path"), b"\xff.md");
        assert_eq!(text(Some("path=%FF.md"), "path"), None);
    }
}
