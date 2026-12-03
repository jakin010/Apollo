use std::fmt;

/// A content source (`main` or `fallback` of a [`Url`](super::Url)) for logs and error
/// messages: userinfo is dropped and a query or fragment shows as `?…` or
/// `#…`, since presigned URLs carry their tokens there. A source without
/// `://` (a local path) shows as written.
///
/// Also safe for strings that do not parse as URLs, such as a password with an
/// unescaped `/`, `?` or `#` (a URL parser ends the authority there, so its
/// error is exactly where such a string gets printed). Everything up to the
/// last `@` before any `?` or `#` is dropped, shown as `…@` when it holds a
/// `/`; and when what is left does not start with a plain `host[:port]`, or
/// has a port while an `@` follows in the query or fragment, only `scheme://…`
/// is shown. This over-redacts some valid URLs (an `@` in a path, say), which
/// is the safe side.
#[derive(Debug, Clone, Copy)]
pub struct RedactedSource<'a>(&'a str);

impl<'a> From<&'a str> for RedactedSource<'a> {
    fn from(source: &'a str) -> Self {
        Self(source)
    }
}

impl fmt::Display for RedactedSource<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(scheme_end) = self.0.find("://") else {
            return f.write_str(self.0);
        };
        let (scheme, mut rest) = self.0.split_at(scheme_end + "://".len());
        f.write_str(scheme)?;
        let query_start = rest.find(['?', '#']).unwrap_or(rest.len());
        if let Some(at) = rest[..query_start].rfind('@') {
            if rest[..at].contains(['/', '\\']) {
                f.write_str("…@")?;
            }
            rest = &rest[at + 1..];
        }
        let query_start = rest.find(['?', '#']).unwrap_or(rest.len());
        let authority = &rest[..rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len())];
        let Some(has_port) = plain_host_port(authority) else {
            return f.write_str("…");
        };
        // `user:pass?x@host` (or `user:1234?x@host`) leaves `user:pass` here
        // looking like a host and port; an `@` after the query hints at it.
        if has_port && rest[query_start..].contains('@') {
            return f.write_str("…");
        }
        match rest.get(query_start..=query_start) {
            Some(mark) => write!(f, "{}{mark}…", &rest[..query_start]),
            None => f.write_str(rest),
        }
    }
}

/// Whether `authority` is a plain `host[:port]` (an empty host, as in
/// `file:///`, counts): `Some(has_port)` if so, `None` if not.
fn plain_host_port(authority: &str) -> Option<bool> {
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let close = v6.find(']')?;
        let ip = &v6[..close];
        if !ip
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return None;
        }
        match &v6[close + 1..] {
            "" => ("", None),
            after => ("", Some(after.strip_prefix(':')?)),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    let host_ok = host
        .chars()
        .all(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '~' | '%'));
    let port_ok = port.is_none_or(|p| p.bytes().all(|b| b.is_ascii_digit()));
    (host_ok && port_ok).then_some(port.is_some())
}
