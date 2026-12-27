//! A small HTTP/1.1 server: one thread per connection. What printing programs
//! need is taken from CUPS's tools/ippeveprinter.c (process_http).

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const MAX_CONNECTIONS: usize = 64;
const MAX_LINE: u64 = 8 * 1024;
const MAX_HEADERS: usize = 100;
const TIMEOUT: Duration = Duration::from_secs(60);

pub struct Request {
    pub method: String,
    /// The path without the part after `?`.
    pub path: String,
    headers: Vec<(String, String)>,
    /// Name or address and port the client used for this server.
    pub host: String,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|h| h.0.eq_ignore_ascii_case(name)).map(|h| h.1.as_str())
    }
}

pub struct Response {
    pub status: u16,
    pub kind: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn new(status: u16, kind: &'static str, body: impl Into<Vec<u8>>) -> Response {
        Response { status, kind, headers: Vec::new(), body: body.into() }
    }
    pub fn error(status: u16) -> Response {
        Response::new(status, "text/plain", format!("{status} {}\n", reason(status)))
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        303 => "See Other",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        415 => "Unsupported Media Type",
        417 => "Expectation Failed",
        _ => "Error",
    }
}

pub type Handler = dyn Fn(&Request, &mut dyn Read) -> Response + Send + Sync;

/// Only the local network and the VPNs (100.64.0.0/10) may print.
fn allowed(ip: IpAddr) -> bool {
    let v4 = |ip: Ipv4Addr| {
        let o = ip.octets();
        ip.is_private() || ip.is_loopback() || ip.is_link_local() || (o[0] == 100 && o[1] & 0xc0 == 64)
    };
    match ip {
        IpAddr::V4(ip) => v4(ip),
        IpAddr::V6(ip) => ip.to_ipv4_mapped().is_some_and(v4),
    }
}

pub fn listen(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind(("0.0.0.0", port))
}

pub fn serve(listener: TcpListener, handler: Arc<Handler>) -> io::Result<()> {
    let port = listener.local_addr()?.port();
    let count = Arc::new(AtomicUsize::new(0));
    loop {
        let (stream, peer) = match listener.accept() {
            Ok(c) => c,
            Err(e) => {
                crate::log!("accept: {e}");
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
        };
        if !allowed(peer.ip()) || count.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
            continue;
        }
        count.fetch_add(1, Ordering::SeqCst);
        let (handler, count2) = (handler.clone(), count.clone());
        let started = std::thread::Builder::new().spawn(move || {
            // Errors here mean that the client is gone.
            let _ = connection(stream, peer, port, &*handler);
            count2.fetch_sub(1, Ordering::SeqCst);
        });
        if started.is_err() {
            count.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

fn connection(stream: TcpStream, peer: SocketAddr, port: u16, handler: &Handler) -> io::Result<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    stream.set_nodelay(true)?;
    let local = stream.local_addr()?.ip();
    let mut out = stream.try_clone()?;
    let mut input = BufReader::with_capacity(32 * 1024, stream);
    while let Some(first) = line(&mut input)? {
        if first.is_empty() {
            continue; // Allowed before a request.
        }
        let mut keep = first.ends_with(" HTTP/1.1");
        let request = match read_request(&first, &mut input, local, port)? {
            Some(r) => r,
            None => return send(&mut out, &Response::error(400), false, false),
        };
        match request.header("connection") {
            Some(c) if c.eq_ignore_ascii_case("close") => keep = false,
            Some(c) if c.eq_ignore_ascii_case("keep-alive") => keep = true,
            _ => {}
        }
        let mut body = Body { input: &mut input, left: Left::Bytes(0), expect: None };
        match (request.header("transfer-encoding"), request.header("content-length")) {
            (Some(t), None) if t.eq_ignore_ascii_case("chunked") => body.left = Left::Chunks(0),
            (None, Some(n)) if n.bytes().all(|c| c.is_ascii_digit()) => match n.parse() {
                Ok(n) => body.left = Left::Bytes(n),
                Err(_) => return send(&mut out, &Response::error(400), false, false),
            },
            (None, None) if request.method != "POST" => {}
            (None, None) => return send(&mut out, &Response::error(411), false, false),
            _ => return send(&mut out, &Response::error(400), false, false),
        }
        match request.header("expect") {
            Some(e) if e.eq_ignore_ascii_case("100-continue") => body.expect = Some(&mut out),
            Some(_) => return send(&mut out, &Response::error(417), false, false),
            None => {}
        }
        let response = handler(&request, &mut body);
        // What the handler didn't read: read it, or the client doesn't see
        // the answer. A client that still waits for "100 Continue" sends
        // nothing.
        if body.expect.is_some() {
            keep = false;
        } else if let Err(e) = io::copy(&mut body, &mut io::sink()) {
            crate::log!("{}: {e}", peer.ip());
            keep = false;
        }
        send(&mut out, &response, keep, request.method == "HEAD")?;
        if !keep {
            break;
        }
    }
    Ok(())
}

/// One line without its end; None when the connection is closed.
fn line(input: &mut dyn BufRead) -> io::Result<Option<String>> {
    let mut b = Vec::new();
    input.take(MAX_LINE).read_until(b'\n', &mut b)?;
    if b.is_empty() {
        return Ok(None);
    }
    if b.pop() != Some(b'\n') {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a line is cut off or too long"));
    }
    if b.last() == Some(&b'\r') {
        b.pop();
    }
    Ok(Some(String::from_utf8_lossy(&b).into_owned()))
}

/// None: a wrong request.
fn read_request(
    first: &str,
    input: &mut dyn BufRead,
    local: IpAddr,
    port: u16,
) -> io::Result<Option<Request>> {
    let mut headers = Vec::new();
    loop {
        match line(input)? {
            Some(l) if l.is_empty() => break,
            Some(l) => match l.split_once(':') {
                Some((name, value)) if headers.len() < MAX_HEADERS => {
                    headers.push((name.to_string(), value.trim().to_string()))
                }
                _ => return Ok(None),
            },
            None => return Ok(None),
        }
    }
    let parts: Vec<&str> = first.split(' ').collect();
    let [method, target, "HTTP/1.1" | "HTTP/1.0"] = parts[..] else { return Ok(None) };
    // The target can be a whole URL: keep the part after the host.
    let path = match target.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("/", |i| &rest[i..]),
        None => target,
    };
    let path = path.split(['?', '#']).next().unwrap_or("/");
    let mut r = Request { method: method.into(), path: path.into(), headers, host: String::new() };
    r.host = host(r.header("host")).unwrap_or_else(|| local.to_string());
    r.host.push_str(&format!(":{port}"));
    Ok(Some(r))
}

/// The host name from the Host header, without the port. It goes into the
/// answers, so only the characters a name can have.
fn host(header: Option<&str>) -> Option<String> {
    let h = header?;
    let name = match h.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|c| c.is_ascii_digit()) => name,
        _ => h,
    };
    let good = |c: u8| c.is_ascii_alphanumeric() || b"-._".contains(&c);
    (!name.is_empty() && name.len() < 254 && name.bytes().all(good)).then(|| name.to_string())
}

enum Left {
    Bytes(u64),
    /// Bytes left in this chunk.
    Chunks(u64),
    End,
}

struct Body<'a> {
    input: &'a mut dyn BufRead,
    left: Left,
    /// Where "100 Continue" goes when the body is first read.
    expect: Option<&'a mut TcpStream>,
}

impl Read for Body<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let bad = |text| io::Error::new(io::ErrorKind::InvalidData, text);
        if buf.is_empty() {
            return Ok(0);
        }
        if let Some(out) = self.expect.take() {
            out.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        if let Left::Chunks(0) = self.left {
            let l = line(self.input)?.ok_or_else(|| bad("cut off"))?;
            let size = l.split(';').next().unwrap_or("").trim();
            if size.is_empty() || !size.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err(bad("wrong chunk size"));
            }
            match u64::from_str_radix(size, 16).map_err(|_| bad("wrong chunk size"))? {
                0 => {
                    // Headers after the last chunk: not used.
                    while !line(self.input)?.ok_or_else(|| bad("cut off"))?.is_empty() {}
                    self.left = Left::End;
                }
                n => self.left = Left::Chunks(n),
            }
        }
        let left = match &mut self.left {
            Left::Bytes(n) | Left::Chunks(n) => n,
            Left::End => return Ok(0),
        };
        if *left == 0 {
            return Ok(0);
        }
        let want = buf.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
        let n = self.input.read(&mut buf[..want])?;
        if n == 0 {
            return Err(bad("the request is cut off"));
        }
        *left -= n as u64;
        if let Left::Chunks(0) = self.left {
            line(self.input)?; // The end of the line after each chunk.
        }
        Ok(n)
    }
}

fn send(out: &mut TcpStream, r: &Response, keep: bool, head: bool) -> io::Result<()> {
    let mut b = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: {}\r\n",
        r.status,
        reason(r.status),
        r.kind,
        r.body.len(),
        if keep { "keep-alive" } else { "close" }
    );
    for (name, value) in &r.headers {
        b.push_str(&format!("{name}: {value}\r\n"));
    }
    b.push_str("\r\n");
    let mut b = b.into_bytes();
    if !head {
        b.extend(&r.body);
    }
    out.write_all(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_chunks() {
        let text = b"5\r\nhello\r\n6;x=y\r\n world\r\n0\r\nA: b\r\n\r\nnext";
        let mut input = &text[..];
        let mut body = Body { input: &mut input, left: Left::Chunks(0), expect: None };
        let mut s = String::new();
        body.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello world");
        assert_eq!(input, b"next");
        for bad in [&b"5\r\nhel"[..], b"-1\r\n", b"\r\n", b"fffffffffffffffff\r\n", b"3\r\nabc\r\n"] {
            let mut input = bad;
            let mut body = Body { input: &mut input, left: Left::Chunks(0), expect: None };
            assert!(body.read_to_end(&mut Vec::new()).is_err());
        }
    }

    #[test]
    fn checks_names_and_addresses() {
        assert_eq!(host(Some("pi.local:631")).as_deref(), Some("pi.local"));
        assert_eq!(host(Some("10.0.0.2")).as_deref(), Some("10.0.0.2"));
        assert_eq!(host(Some("a\"b")), None);
        assert_eq!(host(Some("")), None);
        for (ip, yes) in [
            ("192.168.1.5", true),
            ("100.70.1.2", true),
            ("127.0.0.1", true),
            ("100.128.0.1", false),
            ("8.8.8.8", false),
        ] {
            assert_eq!(allowed(ip.parse().unwrap()), yes, "{ip}");
        }
    }
}
