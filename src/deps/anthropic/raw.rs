//! The plain-socket path of `models_list`: for auth values that h11 sends but `http::HeaderValue` refuses
//! (a control byte such as `\x01`, `\x1b` or `\x7f`; see `h11_value_ok`). The http crate has no safe way to
//! hold such a byte, so this path writes the HTTP/1.1 GET by hand on a `TcpStream`, with the same headers,
//! redirects and time limit as the reqwest path.
//!
//! Only plain `http://` with no proxy in the environment. An `https://` URL (also as a redirect target) or
//! a proxy gives no answer, where Python would send: a known gap, as TLS here would need a crate the facade
//! does not have.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, LOCATION, TRANSFER_ENCODING};
use reqwest::{StatusCode, Url};

use super::{
    Outcome, ANTHROPIC_VERSION, DEFAULT_CONNECT_TIMEOUT_SECS, HTTPX_LOG, MAX_REDIRECTS, USER_AGENT,
};

/// The proxy variables httpx and reqwest read for an `http://` URL.
const PROXY_VARS: [&str; 4] = ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"];

/// One try of the GET, redirects followed (at most `MAX_REDIRECTS`), all within `timeout`. `auth`: the
/// auth headers as `Anthropic::auth_headers` gives them, already checked by `h11_value_ok`.
pub(super) fn try_once(url: &Url, auth: &[(&'static str, String)], timeout: Duration) -> Outcome {
    let no_answer = |timed_out| Outcome::NoAnswer { timed_out };
    if PROXY_VARS
        .iter()
        .any(|name| crate::py::env::var(name).is_some_and(|v| !v.is_empty()))
    {
        return no_answer(false);
    }
    let deadline = Instant::now() + timeout;
    let mut url = url.clone();
    // reqwest drops `Authorization` for good once a redirect goes to another host or port.
    let mut keep_authorization = true;
    for _ in 0..=MAX_REDIRECTS {
        let answer = match send(&url, auth, keep_authorization, deadline) {
            Ok(answer) => answer,
            Err(e) => return no_answer(is_timeout(&e)),
        };
        let Some(next) = redirect_target(&url, &answer) else {
            HTTPX_LOG.info(&format!(
                "HTTP Request: GET {} \"{} {} {}\"",
                url,
                answer.version,
                answer.status.as_u16(),
                answer.status.canonical_reason().unwrap_or("")
            ));
            return Outcome::Answer {
                status: answer.status,
                headers: answer.headers,
                body: answer.body,
            };
        };
        if next.host_str() != url.host_str()
            || next.port_or_known_default() != url.port_or_known_default()
        {
            keep_authorization = false;
        }
        url = next;
    }
    // one redirect too many: reqwest's error
    no_answer(false)
}

/// One answer read off the socket.
struct RawAnswer {
    /// `HTTP/1.1` or `HTTP/1.0`, as the status line says.
    version: String,
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

/// The next URL of a redirect answer (301, 302, 303, 307, 308 with a `Location` that resolves), as
/// reqwest follows it. `None`: the answer is the last one.
fn redirect_target(url: &Url, answer: &RawAnswer) -> Option<Url> {
    if !matches!(answer.status.as_u16(), 301 | 302 | 303 | 307 | 308) {
        return None;
    }
    let location = answer.headers.get(LOCATION)?.to_str().ok()?;
    url.join(location).ok()
}

/// `TimedOut` (or `WouldBlock`, what a read time-out gives on some systems).
fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// The time left before `deadline`; a `TimedOut` error when none is left.
fn left(deadline: Instant) -> io::Result<Duration> {
    let rest = deadline.saturating_duration_since(Instant::now());
    if rest.is_zero() {
        Err(io::Error::new(io::ErrorKind::TimedOut, "timed out"))
    } else {
        Ok(rest)
    }
}

/// The first address of `host:port` that takes the connection within the connect time limit.
fn connect(host: &str, port: u16, deadline: Instant) -> io::Result<TcpStream> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let mut last = io::Error::new(io::ErrorKind::NotFound, "no address");
    for addr in (host, port).to_socket_addrs()? {
        let limit = left(deadline)?.min(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS));
        match TcpStream::connect_timeout(&addr, limit) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// The socket, its read time limit set to what is left before the deadline at each read.
struct Timed {
    stream: TcpStream,
    deadline: Instant,
}

impl Read for Timed {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(left(self.deadline)?))?;
        self.stream.read(buf)
    }
}

/// An error for an answer that is no HTTP/1 answer.
fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

/// Sends the GET to `url` and reads the whole answer. Only `http://`.
fn send(
    url: &Url,
    auth: &[(&'static str, String)],
    keep_authorization: bool,
    deadline: Instant,
) -> io::Result<RawAnswer> {
    if url.scheme() != "http" {
        return Err(bad("not http"));
    }
    let host = url.host_str().ok_or_else(|| bad("no host"))?;
    let port = url.port_or_known_default().ok_or_else(|| bad("no port"))?;
    let mut stream = connect(host, port, deadline)?;
    let host_header = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let target = match url.query() {
        Some(query) => format!("{}?{query}", url.path()),
        None => url.path().to_string(),
    };
    // the headers reqwest sends: the client's defaults, the auth headers, then `host`
    let mut request = format!(
        "GET {target} HTTP/1.1\r\naccept: application/json\r\nuser-agent: {USER_AGENT}\r\nanthropic-version: {ANTHROPIC_VERSION}\r\n"
    )
    .into_bytes();
    for (name, value) in auth {
        let name = if *name == "Authorization" {
            if !keep_authorization {
                continue;
            }
            "authorization"
        } else {
            "x-api-key"
        };
        request.extend_from_slice(name.as_bytes());
        request.extend_from_slice(b": ");
        request.extend_from_slice(value.as_bytes());
        request.extend_from_slice(b"\r\n");
    }
    request.extend_from_slice(format!("host: {host_header}\r\n\r\n").as_bytes());
    stream.set_write_timeout(Some(left(deadline)?))?;
    stream.write_all(&request)?;
    stream.flush()?;
    read_answer(&mut BufReader::new(Timed { stream, deadline }))
}

/// One line with its end (`\r\n` or `\n`) cut off; an error at the end of the stream.
fn read_line(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    if reader.read_until(b'\n', &mut line)? == 0 {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "closed"));
    }
    if line.last() == Some(&b'\n') {
        line.pop();
        if line.last() == Some(&b'\r') {
            line.pop();
        }
    }
    Ok(line)
}

/// The status line and the headers, then the body (chunked, by `Content-Length`, or up to the close).
/// Informational answers (1xx) are skipped.
fn read_answer(reader: &mut impl BufRead) -> io::Result<RawAnswer> {
    let (version, status, headers) = loop {
        let line = read_line(reader)?;
        let line = String::from_utf8_lossy(&line).into_owned();
        let mut parts = line.splitn(3, ' ');
        let version = parts.next().unwrap_or_default().to_string();
        if !version.starts_with("HTTP/1.") {
            return Err(bad("no HTTP/1 status line"));
        }
        let status = parts
            .next()
            .and_then(|code| StatusCode::from_bytes(code.as_bytes()).ok())
            .ok_or_else(|| bad("no status code"))?;
        let mut headers = HeaderMap::new();
        loop {
            let line = read_line(reader)?;
            if line.is_empty() {
                break;
            }
            let colon = line
                .iter()
                .position(|b| *b == b':')
                .ok_or_else(|| bad("header line without a colon"))?;
            let name =
                HeaderName::from_bytes(&line[..colon]).map_err(|_| bad("bad header name"))?;
            let value = line[colon + 1..].trim_ascii();
            let value = HeaderValue::from_bytes(value).map_err(|_| bad("bad header value"))?;
            headers.append(name, value);
        }
        if !status.is_informational() || status == StatusCode::SWITCHING_PROTOCOLS {
            break (version, status, headers);
        }
    };
    let body = if status == StatusCode::NO_CONTENT || status == StatusCode::NOT_MODIFIED {
        Vec::new()
    } else if headers.get_all(TRANSFER_ENCODING).iter().any(|v| {
        v.to_str()
            .is_ok_and(|v| v.to_ascii_lowercase().contains("chunked"))
    }) {
        read_chunked(reader)?
    } else if let Some(length) = headers.get(reqwest::header::CONTENT_LENGTH) {
        let length: usize = length
            .to_str()
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .ok_or_else(|| bad("bad content length"))?;
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        body
    } else {
        let mut body = Vec::new();
        reader.read_to_end(&mut body)?;
        body
    };
    Ok(RawAnswer {
        version,
        status,
        headers,
        body,
    })
}

/// A chunked body: hex size lines (extensions after `;` ignored), the chunks, then the trailer lines.
fn read_chunked(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let line = read_line(reader)?;
        let line = String::from_utf8_lossy(&line).into_owned();
        let size = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).map_err(|_| bad("bad chunk size"))?;
        if size == 0 {
            while !read_line(reader)?.is_empty() {}
            return Ok(body);
        }
        let start = body.len();
        body.resize(start + size, 0);
        reader.read_exact(&mut body[start..])?;
        if !read_line(reader)?.is_empty() {
            return Err(bad("no line end after a chunk"));
        }
    }
}
