//! A port of the parts of CPython 3.12's `urllib.parse` the source uses: `quote`, `unquote` and
//! `urlparse` with the `hostname` and `port` of its result.

use crate::py::exceptions::BuiltinError;
use crate::py::text;

/// The bytes `quote` never escapes (`_ALWAYS_SAFE`).
fn always_safe(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"_.-~".contains(&b)
}

/// `urllib.parse.quote(s, safe)`: each UTF-8 byte that is not a letter, a digit, one of `_.-~` or an
/// ASCII character of `safe` becomes `%XX`. Python refuses an escaped byte of a file name
/// (`text::is_escaped_byte`: a lone surrogate, `UnicodeEncodeError`); here it is written as the byte it
/// stands for, `%XX`.
pub fn quote(s: &str, safe: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut buf = [0u8; 4];
    for c in s.chars() {
        let bytes: Vec<u8> = if text::is_escaped_byte(c) {
            vec![(c as u32 & 0xFF) as u8]
        } else {
            c.encode_utf8(&mut buf).as_bytes().to_vec()
        };
        for b in bytes {
            if always_safe(b) || (b.is_ascii() && safe.as_bytes().contains(&b)) {
                out.push(char::from(b));
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

/// The value of an ASCII hex digit.
fn hex_value(b: u8) -> Option<u8> {
    char::from(b).to_digit(16).map(|d| d as u8)
}

/// `unquote_to_bytes` of an ASCII text: `%XX` (either case) is the byte; a `%` not followed by two hex
/// digits stays as it is.
fn unquote_to_bytes(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex_value),
                bytes.get(i + 2).copied().and_then(hex_value),
            ) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// `urllib.parse.unquote(s)` (encoding utf-8, errors="replace"): each run of ASCII characters is
/// unquoted to bytes and decoded on its own; other characters stay as they are.
pub fn unquote(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while !rest.is_empty() {
        let ascii_len = rest.find(|c: char| !c.is_ascii()).unwrap_or(rest.len());
        let (ascii, tail) = rest.split_at(ascii_len);
        if !ascii.is_empty() {
            let bytes = unquote_to_bytes(ascii);
            // Replace never fails.
            out.push_str(&text::decode_utf8(&bytes, text::Errors::Replace).unwrap_or_default());
        }
        let other_len = tail.find(|c: char| c.is_ascii()).unwrap_or(tail.len());
        out.push_str(&tail[..other_len]);
        rest = &tail[other_len..];
    }
    out
}

/// The result of `urlparse`: the six parts, as Python's `ParseResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseResult {
    pub scheme: String,
    pub netloc: String,
    pub path: String,
    pub params: String,
    pub query: String,
    pub fragment: String,
}

impl ParseResult {
    /// `_hostinfo`: the host and the port text of `netloc` (after the last `@`; a host in `[..]`).
    fn hostinfo(&self) -> (&str, Option<&str>) {
        let hostinfo = self
            .netloc
            .rsplit_once('@')
            .map_or(self.netloc.as_str(), |(_, h)| h);
        let (hostname, port) = match hostinfo.split_once('[') {
            Some((_, bracketed)) => {
                let (hostname, after) = bracketed.split_once(']').unwrap_or((bracketed, ""));
                (hostname, after.split_once(':').map_or("", |(_, p)| p))
            }
            None => hostinfo.split_once(':').unwrap_or((hostinfo, "")),
        };
        (hostname, if port.is_empty() { None } else { Some(port) })
    }

    /// `.hostname`: the host in lower case (an IPv6 zone after `%` kept as it is); `None` when empty.
    pub fn hostname(&self) -> Option<String> {
        let (hostname, _) = self.hostinfo();
        if hostname.is_empty() {
            return None;
        }
        Some(match hostname.split_once('%') {
            Some((host, zone)) => format!("{}%{zone}", host.to_lowercase()),
            None => hostname.to_lowercase(),
        })
    }

    /// `.port`, with Python's `ValueError` when the port is not ASCII digits
    /// (`Port could not be cast to integer value as '8a'`) or above 65535 (`Port out of range 0-65535`).
    pub fn try_port(&self) -> Result<Option<u16>, BuiltinError> {
        let Some(port) = self.hostinfo().1 else {
            return Ok(None);
        };
        if !port.bytes().all(|b| b.is_ascii_digit()) {
            return Err(BuiltinError::ValueError(format!(
                "Port could not be cast to integer value as {}",
                crate::py::fmt::repr_str(port)
            )));
        }
        let digits = port.trim_start_matches('0');
        match digits.parse::<u32>() {
            Ok(n) if n <= 65535 => Ok(Some(n as u16)),
            _ if digits.is_empty() => Ok(Some(0)),
            _ => Err(BuiltinError::ValueError(
                "Port out of range 0-65535".to_string(),
            )),
        }
    }

    /// `.port`; a port Python refuses (see `try_port`) gives `None` here.
    pub fn port(&self) -> Option<u16> {
        self.try_port().ok().flatten()
    }
}

/// The schemes whose path may hold `;params` (`uses_params`).
const USES_PARAMS: &[&str] = &[
    "", "ftp", "hdl", "prospero", "http", "imap", "https", "shttp", "rtsp", "rtsps", "rtspu",
    "sip", "sips", "mms", "sftp", "tel",
];

/// `_WHATWG_C0_CONTROL_OR_SPACE`
fn is_c0_control_or_space(c: char) -> bool {
    c <= ' '
}

/// `_check_bracketed_host`: `v<hex>.<anything>` or an IPv6 address (with an optional `%zone`).
fn check_bracketed_host(hostname: &str) -> Result<(), BuiltinError> {
    if let Some(rest) = hostname.strip_prefix('v') {
        let valid = match rest.split_once('.') {
            Some((hex, tail)) => {
                !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) && !tail.is_empty()
            }
            None => false,
        };
        return if valid {
            Ok(())
        } else {
            Err(BuiltinError::ValueError(
                "IPvFuture address is invalid".to_string(),
            ))
        };
    }
    if hostname.parse::<std::net::Ipv4Addr>().is_ok() {
        return Err(BuiltinError::ValueError(
            "An IPv4 address cannot be in brackets".to_string(),
        ));
    }
    let address = match hostname.split_once('%') {
        Some((addr, zone)) if !zone.is_empty() && !zone.contains('%') => addr,
        Some(_) => "",
        None => hostname,
    };
    if address.parse::<std::net::Ipv6Addr>().is_ok() {
        Ok(())
    } else {
        Err(BuiltinError::ValueError(format!(
            "{} does not appear to be an IPv4 or IPv6 address",
            crate::py::fmt::repr_str(hostname)
        )))
    }
}

/// `_check_bracketed_netloc`: nothing before `[`, nothing but `:port` after `]`, a valid host inside.
fn check_bracketed_netloc(netloc: &str) -> Result<(), BuiltinError> {
    let host_and_port = netloc.rsplit_once('@').map_or(netloc, |(_, h)| h);
    let hostname = match host_and_port.split_once('[') {
        Some((before, bracketed)) => {
            if !before.is_empty() {
                return Err(BuiltinError::ValueError("Invalid IPv6 URL".to_string()));
            }
            let (hostname, port) = bracketed.split_once(']').unwrap_or((bracketed, ""));
            if !port.is_empty() && !port.starts_with(':') {
                return Err(BuiltinError::ValueError("Invalid IPv6 URL".to_string()));
            }
            hostname
        }
        None => host_and_port
            .split_once(':')
            .map_or(host_and_port, |(h, _)| h),
    };
    check_bracketed_host(hostname)
}

/// `_splitparams`: the `;params` of the last path segment.
fn split_params(url: &str) -> (&str, &str) {
    let i = if let Some(slash) = url.rfind('/') {
        match url[slash..].find(';') {
            Some(i) => slash + i,
            None => return (url, ""),
        }
    } else {
        url.find(';').unwrap_or(0)
    };
    (&url[..i], &url[i + 1..])
}

/// `urllib.parse.urlparse(url)` with Python's `ValueError`s: `Invalid IPv6 URL` (a `[` or `]` alone, or
/// text around the brackets), `IPvFuture address is invalid`, `An IPv4 address cannot be in brackets`,
/// `'..' does not appear to be an IPv4 or IPv6 address`. Python's last check (a non-ASCII netloc that
/// NFKC normalisation turns into one with `/?#@:`) is not made: std has no NFKC.
pub fn try_urlparse(url: &str) -> Result<ParseResult, BuiltinError> {
    let (result, error) = parse(url);
    match error {
        Some(e) => Err(e),
        None => Ok(result),
    }
}

/// `urllib.parse.urlparse(url)`. Where Python raises `ValueError` (see `try_urlparse`, which a caller
/// with an `except ValueError` uses), this gives the parts Python had split before its check.
pub fn urlparse(url: &str) -> ParseResult {
    parse(url).0
}

/// `urlsplit` then `urlparse`'s params split; the parts, and the first `ValueError` Python raises.
fn parse(url: &str) -> (ParseResult, Option<BuiltinError>) {
    let url: String = url
        .trim_start_matches(is_c0_control_or_space)
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let mut error = None;
    let mut scheme = String::new();
    let mut rest = url.as_str();
    if let Some(i) = rest.find(':') {
        let candidate = &rest[..i];
        let first_ok = candidate
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic());
        if i > 0
            && first_ok
            && candidate
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        {
            scheme = candidate.to_lowercase();
            rest = &rest[i + 1..];
        }
    }
    let mut netloc = String::new();
    if let Some(after) = rest.strip_prefix("//") {
        let delim = after.find(['/', '?', '#']).unwrap_or(after.len());
        netloc = after[..delim].to_string();
        rest = &after[delim..];
        let open = netloc.contains('[');
        let close = netloc.contains(']');
        if open != close {
            error = Some(BuiltinError::ValueError("Invalid IPv6 URL".to_string()));
        } else if open && close {
            error = check_bracketed_netloc(&netloc).err();
        }
    }
    let mut fragment = "";
    if let Some((before, after)) = rest.split_once('#') {
        rest = before;
        fragment = after;
    }
    let mut query = "";
    if let Some((before, after)) = rest.split_once('?') {
        rest = before;
        query = after;
    }
    let (path, params) = if USES_PARAMS.contains(&scheme.as_str()) && rest.contains(';') {
        split_params(rest)
    } else {
        (rest, "")
    };
    let result = ParseResult {
        scheme,
        netloc,
        path: path.to_string(),
        params: params.to_string(),
        query: query.to_string(),
        fragment: fragment.to_string(),
    };
    (result, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values are CPython 3.12's.

    #[test]
    fn urlparse_quote_unquote() {
        assert_eq!(
            quote("a b/c?d=\u{e9}&~_.-", "/"),
            "a%20b/c%3Fd%3D%C3%A9%26~_.-"
        );
        assert_eq!(quote("a/b", ""), "a%2Fb");
        assert_eq!(quote("", "/"), "");
        assert_eq!(quote("x:y@z", "/:"), "x:y%40z");
        assert_eq!(unquote("a%20b%2Fc%C3%A9"), "a b/c\u{e9}");
        assert_eq!(unquote("%zz%2"), "%zz%2");
        assert_eq!(unquote("%C3\u{e9}%A9"), "\u{fffd}\u{e9}\u{fffd}");
        assert_eq!(unquote("%ff%41"), "\u{fffd}A");
        assert_eq!(unquote("plain"), "plain");
    }

    fn parts(r: &ParseResult) -> [&str; 6] {
        [
            &r.scheme,
            &r.netloc,
            &r.path,
            &r.params,
            &r.query,
            &r.fragment,
        ]
    }

    fn value_error(url: &str) -> String {
        match try_urlparse(url) {
            Err(BuiltinError::ValueError(m)) => m,
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn urlparse_parts() {
        let r = urlparse("https://Example.COM:8080/path;p?q=1#frag");
        assert_eq!(
            parts(&r),
            ["https", "Example.COM:8080", "/path", "p", "q=1", "frag"]
        );
        assert_eq!(r.hostname().as_deref(), Some("example.com"));
        assert_eq!(r.port(), Some(8080));
        let r = urlparse("http://[::1]:80/x");
        assert_eq!((r.hostname().as_deref(), r.port()), (Some("::1"), Some(80)));
        let r = urlparse("HTTP://user:pw@LocalHost/");
        assert_eq!(parts(&r), ["http", "user:pw@LocalHost", "/", "", "", ""]);
        assert_eq!(
            (r.hostname().as_deref(), r.port()),
            (Some("localhost"), None)
        );
        let r = urlparse("localhost:8080");
        assert_eq!(parts(&r), ["localhost", "", "8080", "", "", ""]);
        assert_eq!(r.hostname(), None);
        assert_eq!(parts(&urlparse("//host/p")), ["", "host", "/p", "", "", ""]);
        let r = urlparse("http://[fe80::1%tESt]:1234/keys");
        assert_eq!(
            (r.hostname().as_deref(), r.port()),
            (Some("fe80::1%tESt"), Some(1234))
        );
        assert_eq!(
            parts(&urlparse("ftp://h/a;b/c;d")),
            ["ftp", "h", "/a;b/c", "d", "", ""]
        );
        assert_eq!(
            parts(&urlparse("mailto:x@y")),
            ["mailto", "", "x@y", "", "", ""]
        );
        assert_eq!(
            parts(&urlparse("  \x00http://a\tb.com/")),
            ["http", "ab.com", "/", "", "", ""]
        );
        assert_eq!(
            parts(&urlparse("1http://x")),
            ["", "", "1http://x", "", "", ""]
        );
        assert_eq!(parts(&urlparse("http://")), ["http", "", "", "", "", ""]);
        assert_eq!(
            parts(&urlparse("path/only?x#y")),
            ["", "", "path/only", "", "x", "y"]
        );
        assert_eq!(
            parts(&urlparse("http://h/p#f?x")),
            ["http", "h", "/p", "", "", "f?x"]
        );
        assert_eq!(
            urlparse("http://[v1.x]/").hostname().as_deref(),
            Some("v1.x")
        );
    }

    #[test]
    fn urlparse_errors() {
        assert_eq!(value_error("http://[::1/x"), "Invalid IPv6 URL");
        assert_eq!(
            value_error("http://[1.2.3.4]/"),
            "An IPv4 address cannot be in brackets"
        );
        assert_eq!(
            value_error("http://[vx.y]/"),
            "IPvFuture address is invalid"
        );
        assert_eq!(value_error("http://a[::1]/"), "Invalid IPv6 URL");
        assert_eq!(
            value_error("http://[zz]/"),
            "'zz' does not appear to be an IPv4 or IPv6 address"
        );
        assert!(try_urlparse("http://[v1.x]/").is_ok());
        let port_error = |url: &str| match urlparse(url).try_port() {
            Err(BuiltinError::ValueError(m)) => m,
            other => format!("{other:?}"),
        };
        assert_eq!(
            port_error("http://h:abc/"),
            "Port could not be cast to integer value as 'abc'"
        );
        assert_eq!(port_error("http://h:99999/"), "Port out of range 0-65535");
        assert_eq!(urlparse("http://h:0080/").port(), Some(80));
    }
}
