//! The page on the Orange Pi's own Wi-Fi network (wifi.rs), to choose the
//! Wi-Fi it connects to. As in balena's wifi-connect: a request for any other
//! host is sent to this page, so phones open it by themselves (they ask for
//! a known address to see if there is internet).
use crate::sys;
use crate::wifi::{Network, Security, SETUP, SETUP_IP, SETUP_SSID};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MAX_CONNECTIONS: usize = 16;
const MAX_HEAD: u64 = 16 * 1024;
const MAX_FORM: usize = 8 * 1024;

/// The network someone chose. No password: an open network.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub ssid: Vec<u8>,
    pub password: String,
}

impl Choice {
    pub fn name(&self) -> String {
        String::from_utf8_lossy(&self.ssid).into_owned()
    }
}

/// What became of the chosen network.
#[derive(Default)]
enum Progress {
    #[default]
    Nothing,
    Trying(Choice),
    Failed(Choice, String),
    /// And when a phone first got to know.
    Connected(Choice, Option<Instant>),
}

#[derive(Default)]
struct State {
    networks: Vec<Network>,
    progress: Progress,
    choice: Option<Choice>,
    used: Option<Instant>,
}

#[derive(Default)]
pub struct Page {
    state: Mutex<State>,
    connections: AtomicUsize,
}

impl Page {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_networks(&self, list: Vec<Network>) {
        self.state().networks = list;
    }

    pub fn reset(&self) {
        let mut s = self.state();
        s.progress = Progress::Nothing;
        s.choice = None;
    }

    pub fn set_result(&self, r: Result<(), String>) {
        let mut s = self.state();
        if let Progress::Trying(c) = std::mem::take(&mut s.progress) {
            s.progress = match r {
                Ok(()) => Progress::Connected(c, None),
                Err(e) => Progress::Failed(c, e),
            };
        }
    }

    /// A phone has had the "connected" page for this long.
    pub fn success_seen(&self, t: Duration) -> bool {
        matches!(self.state().progress, Progress::Connected(_, Some(at)) if at.elapsed() >= t)
    }

    pub fn take_choice(&self) -> Option<Choice> {
        self.state().choice.take()
    }

    pub fn used_within(&self, t: Duration) -> bool {
        self.state().used.is_some_and(|u| u.elapsed() < t)
    }
}

/// Answer one connection, in its own thread.
pub fn answer(page: &Arc<Page>, stream: TcpStream, peer: SocketAddr) {
    // Only from the setup network, not from the LAN port or the VPNs.
    let IpAddr::V4(ip) = peer.ip() else { return };
    if ip.octets()[..3] != SETUP_IP.octets()[..3] || page.connections.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
        return;
    }
    page.connections.fetch_add(1, Ordering::SeqCst);
    let p = page.clone();
    let started = std::thread::Builder::new().spawn(move || {
        // An error means that the phone is gone.
        let _ = connection(&p, stream);
        p.connections.fetch_sub(1, Ordering::SeqCst);
    });
    if started.is_err() {
        page.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

fn connection(page: &Page, mut stream: TcpStream) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let reply = match read_request(&mut BufReader::new((&stream).take(MAX_HEAD + MAX_FORM as u64)))? {
        Some(r) => respond(page, &r),
        None => response("400 Bad Request", "", "Bad request"),
    };
    stream.write_all(reply.as_bytes())?;
    stream.flush()
}

struct Request {
    method: String,
    path: String,
    host: String,
    body: Vec<u8>,
}

/// None: not a request, or too large.
fn read_request(r: &mut impl BufRead) -> io::Result<Option<Request>> {
    let mut head = String::new();
    let (mut host, mut length) = (String::new(), 0);
    loop {
        let from = head.len();
        if r.by_ref().take(MAX_HEAD).read_line(&mut head)? == 0 || head.len() as u64 > MAX_HEAD {
            return Ok(None);
        }
        let line = head[from..].trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            match name.to_ascii_lowercase().as_str() {
                "host" => host = value.trim().to_string(),
                "content-length" => match value.trim().parse() {
                    Ok(n) if n <= MAX_FORM => length = n,
                    _ => return Ok(None),
                },
                _ => {}
            }
        }
    }
    let mut first = head.lines().next().unwrap_or("").split(' ');
    let (Some(method), Some(path)) = (first.next(), first.next()) else { return Ok(None) };
    let mut body = vec![0; length];
    r.read_exact(&mut body)?;
    Ok(Some(Request { method: method.into(), path: path.into(), host, body }))
}

fn respond(page: &Page, r: &Request) -> String {
    let ip = SETUP_IP.to_string();
    let to_page = format!("Location: http://{ip}/\r\n");
    if r.host.strip_suffix(":80").unwrap_or(&r.host) != ip {
        return response("302 Found", &to_page, "");
    }
    let mut state = page.state();
    state.used = Some(Instant::now());
    sys::put(SETUP, &sys::uptime().to_string());
    let state = &mut *state;
    let to = |path: &str| response("303 See Other", &format!("Location: http://{ip}{path}\r\n"), "");
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/result") => match &mut state.progress {
            Progress::Nothing => to("/"),
            Progress::Trying(c) => html(&trying(&c.name())),
            Progress::Connected(c, seen) => {
                seen.get_or_insert_with(Instant::now);
                html(&connected(&c.name()))
            }
            Progress::Failed(c, e) => html(&failed(c, e, &state.networks)),
        },
        // Also for a phone that lost the network in between.
        ("GET", "/") if matches!(state.progress, Progress::Trying(_) | Progress::Connected(..)) => to("/result"),
        ("GET", "/") => html(&list(&state.networks)),
        ("GET", "/hidden") => html(&hidden("", "")),
        ("GET", path) => match path.strip_prefix("/join?ssid=").and_then(|h| find(&state.networks, h.as_bytes())) {
            Some(n) => html(&join(n, "")),
            None => to("/"),
        },
        ("POST", "/") if matches!(state.progress, Progress::Trying(_) | Progress::Connected(..)) => to("/result"),
        ("POST", "/") => match choice(&r.body, &state.networks) {
            Ok(c) => {
                state.progress = Progress::Trying(c.clone());
                state.choice = Some(c);
                to("/result")
            }
            // The same page again, with the reason.
            Err(e) => html(&match find(&state.networks, &field(&r.body, "ssid")) {
                Some(n) => join(n, &e),
                None => hidden(&String::from_utf8_lossy(&field(&r.body, "other")), &e),
            }),
        },
        _ => to("/"),
    }
}

fn response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn find<'a>(networks: &'a [Network], hex_ssid: &[u8]) -> Option<&'a Network> {
    networks.iter().find(|n| hex(&n.ssid).as_bytes() == hex_ssid)
}

/// The value of a form field; empty if it is not there.
fn field(body: &[u8], name: &str) -> Vec<u8> {
    let value = |f: &[u8]| f.strip_prefix(name.as_bytes())?.strip_prefix(b"=").map(decode);
    body.split(|&b| b == b'&').find_map(value).unwrap_or_default()
}

/// The form: `ssid` (hex, from the list) or `other` (the name of a hidden
/// network), and `password`.
fn choice(body: &[u8], networks: &[Network]) -> Result<Choice, String> {
    let password = field(body, "password");
    let (ssid, security) = match find(networks, &field(body, "ssid")) {
        Some(n) => (n.ssid.clone(), Some(n.security)),
        None => (field(body, "other"), None),
    };
    if ssid.is_empty() {
        return Err("Type the network's name.".into());
    }
    if ssid.len() > 32 || ssid == SETUP_SSID.as_bytes() {
        return Err("This network name can't be used.".into());
    }
    let password = match security {
        Some(Security::Unsupported) => return Err("This kind of network does not work with the printer.".into()),
        Some(Security::Open) => String::new(),
        None if password.is_empty() => String::new(),
        _ => match String::from_utf8(password) {
            Ok(p) if (8..=63).contains(&p.len()) && p.bytes().all(|b| (32..127).contains(&b)) => p,
            _ => return Err("The password must have 8 to 63 letters, digits or signs.".into()),
        },
    };
    // wpa_supplicant would take the # as the start of a comment
    // (wpa_config_get_line in its src/utils/config.c).
    if password.contains('"') && password.contains('#') {
        return Err("A password with both \" and # does not work.".into());
    }
    Ok(Choice { ssid, password })
}

/// application/x-www-form-urlencoded.
fn decode(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < s.len() {
        let code = s.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (s[i], code) {
            (b'%', Some(b)) => {
                out.push(b);
                i += 2;
            }
            (b'+', _) => out.push(b' '),
            (b, _) => out.push(b),
        }
        i += 1;
    }
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

fn escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out += "&amp;",
            '<' => out += "&lt;",
            '>' => out += "&gt;",
            '"' => out += "&quot;",
            c if c.is_control() => out.push('?'),
            c => out.push(c),
        }
    }
    out
}

/// Everything is in the page itself: the phone has no internet here.
const STYLE: &str = "\
:root{color-scheme:dark}*{box-sizing:border-box}\
body{margin:0;background:#0d1117;color:#e6edf3;font:17px/1.45 system-ui,sans-serif}\
main{max-width:27em;margin:auto;padding:1.6em 1.1em 2.5em}\
h1{font-size:1.5em;line-height:1.25;margin:.2em 0;overflow-wrap:anywhere}p{color:#9aa5b1;margin:.4em 0 1.3em}b{color:#e6edf3}\
.card{background:#161c26;border:1px solid #283142;border-radius:16px;overflow:hidden;margin-bottom:1em}\
.row{display:flex;align-items:center;gap:.8em;padding:.95em 1em;color:inherit;text-decoration:none;border-top:1px solid #283142}\
.row:first-child{border-top:0}a.row:active{background:#222b3a}\
.name{flex:1;min-width:0;overflow-wrap:anywhere}.name small{display:block;color:#9aa5b1}.off{opacity:.45}\
svg{flex:none;fill:#58a6ff}.dim{opacity:.25}.grey{fill:#7d8896}\
.back{display:inline-block;color:#58a6ff;text-decoration:none;padding:.4em 1em .6em 0}\
label{display:block;margin-bottom:1.1em;color:#9aa5b1;font-size:.9em}\
input{display:block;width:100%;margin-top:.4em;padding:.8em .9em;font-size:17px;color:#e6edf3;background:#161c26;border:1px solid #3a465a;border-radius:12px}\
input:focus{outline:2px solid #58a6ff;border-color:#58a6ff}\
button{width:100%;padding:.9em;font:600 17px system-ui,sans-serif;color:#fff;background:#1f6feb;border:0;border-radius:12px}button:active{background:#1a5fcc}button:disabled{background:#222b3a;color:#7d8896}::placeholder{color:#7d8896}\
.error{color:#ffb4ae;background:#3a1a1d;border:1px solid #7d2f34;border-radius:12px;padding:.8em 1em}\
.mid{text-align:center;padding-top:3.5em}.mark{width:76px;height:76px;margin:0 auto 1.4em;border-radius:50%}\
.spin{border:6px solid #283142;border-top-color:#58a6ff;animation:s 1s linear infinite}@keyframes s{to{transform:rotate(1turn)}}\
.ok{background:#238636}";

fn html(body: &str) -> String {
    let page = format!(
        "<!DOCTYPE html><html lang=en><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width,initial-scale=1\"><meta name=theme-color content=\"#0d1117\">\
         <title>Printer Wi-Fi</title><style>{STYLE}</style><main>{body}</main></html>"
    );
    response("200 OK", "", &page)
}

fn error_box(error: &str) -> String {
    if error.is_empty() {
        return String::new();
    }
    format!("<p class=error>{}</p>", escape(error))
}

/// Four bars; the ones the signal (dBm) does not reach are dim.
fn bars(signal: i32) -> String {
    let n = 1 + [-75, -67, -55].iter().filter(|&&s| signal >= s).count();
    let bar = |i: usize| {
        let (dim, h) = (if i < n { "" } else { " class=dim" }, 5 + 4 * i);
        format!("<rect{dim} x={} y={} width=4 height={h} rx=1 />", 6 * i, 18 - h)
    };
    format!("<svg width=22 height=18>{}</svg>", (0..4).map(bar).collect::<String>())
}

const LOCK: &str = "<svg class=grey width=14 height=18><path d=\"M2 8V5a5 5 0 0 1 10 0v3h1a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H1a1 1 0 0 1-1-1V9a1 1 0 0 1 1-1zm2 0h6V5a3 3 0 0 0-6 0z\"/></svg>";
const PLUS: &str = "<svg width=22 height=18><path d=\"M10 2h2v6h6v2h-6v6h-2v-6H4V8h6z\"/></svg>";

/// First page: the networks. Each one opens its own page.
fn list(networks: &[Network]) -> String {
    let mut out = String::from("<h1>Connect your printer</h1><p>Choose the Wi-Fi that the printer should use.</p><div class=card>");
    for n in networks {
        let name = escape(&String::from_utf8_lossy(&n.ssid));
        let bars = bars(n.signal);
        out += &match n.security {
            Security::Unsupported => {
                format!("<div class=\"row off\">{bars}<span class=name>{name}<small>Does not work with the printer</small></span></div>")
            }
            s => format!(
                "<a class=row href=\"/join?ssid={}\">{bars}<span class=name>{name}</span>{}</a>",
                hex(&n.ssid),
                if s == Security::Open { "" } else { LOCK }
            ),
        };
    }
    out + &format!("<a class=row href=/hidden>{PLUS}<span class=name>Hidden network&hellip;</span></a></div>")
}

const BACK: &str = "<a class=back href=/><svg width=16 height=14><path d=\"M9 1 3 7l6 6\" fill=none stroke=#58a6ff stroke-width=2 /></svg>All networks</a>";
const PASSWORD: &str = "<label>Password<input type=text name=password placeholder=\"At least 8 characters\" \
                        pattern=\"[ -~]{8,63}\" maxlength=63 autocapitalize=off autocorrect=off autocomplete=off \
                        spellcheck=false></label>";
/// Off until the fields can be right. In a script, so that it works without one too.
const BUTTON: &str = "<button>Connect</button></form>\
                      <script>{let f=document.forms[0],b=f.querySelector('button');\
                      (f.oninput=()=>b.disabled=!f.checkValidity())()}</script>";

/// Second page: the password of the chosen network.
fn join(n: &Network, error: &str) -> String {
    let (text, password) = if n.security == Security::Open {
        ("This network has no password.", String::new())
    } else {
        ("Type the password of this Wi-Fi.", PASSWORD.replace("<input", "<input required"))
    };
    format!(
        "{BACK}<h1>{}</h1><p>{text}</p>{}<form method=post action=/><input type=hidden name=ssid value={}>{password}{BUTTON}",
        escape(&String::from_utf8_lossy(&n.ssid)),
        error_box(error),
        hex(&n.ssid)
    )
}

/// Second page for a hidden network: its name and password.
fn hidden(name: &str, error: &str) -> String {
    format!(
        "{BACK}<h1>Hidden network</h1><p>Type its name exactly. No password? Leave that empty.</p>{}\
         <form method=post action=/><label>Network name\
         <input type=text name=other required placeholder=\"Name of the Wi-Fi\" maxlength=32 value=\"{}\" autocapitalize=off autocorrect=off autocomplete=off></label>\
         {PASSWORD}{BUTTON}",
        error_box(error),
        escape(name)
    )
}

/// Asks every second how it is going. In a script, not with a reload: one
/// lost answer must not end it.
fn trying(name: &str) -> String {
    format!(
        "<div class=mid id=trying><div class=\"mark spin\"></div><h1>Connecting to {}</h1><p>Keep this page open.</p>\
         <noscript><a class=back href=/result>Is it connected?</a></noscript></div>\
         <script>setInterval(()=>fetch('/result').then(r=>r.text()).then(t=>{{if(!t.includes('id=trying'))location.replace('/result')}}).catch(()=>0),1000)</script>",
        escape(name)
    )
}

fn connected(name: &str) -> String {
    format!(
        "<div class=mid><div class=\"mark ok\"><svg width=76 height=76><path d=\"M23 39l11 11 20-23\" fill=none stroke=#fff stroke-width=6 /></svg></div><h1>Connected</h1><p>The printer is now on <b>{}</b>.</p>\
         <p>You can close this page. {SETUP_SSID} turns off now.</p></div>",
        escape(name)
    )
}

/// The page of the chosen network again, with the reason.
fn failed(c: &Choice, error: &str, networks: &[Network]) -> String {
    let error = format!("Not connected: {error}");
    match networks.iter().find(|n| n.ssid == c.ssid) {
        Some(n) => join(n, &error),
        None => hidden(&c.name(), &error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some() -> Vec<Network> {
        let n = |s: &str, security| Network { ssid: s.into(), signal: -50, security };
        vec![n("Home", Security::Password), n("Cafe <b>", Security::Open), n("Office", Security::Unsupported)]
    }

    fn pick(ssid: &str, other: &str, password: &str) -> Result<Choice, String> {
        choice(format!("ssid={}&other={other}&password={password}", hex(ssid.as_bytes())).as_bytes(), &some())
    }

    #[test]
    fn choices() {
        let c = |s: &str, p: &str| Ok(Choice { ssid: s.into(), password: p.into() });
        assert_eq!(pick("Home", "", "a+b%26c%3D%2212"), c("Home", "a b&c=\"12"));
        assert_eq!(pick("Cafe <b>", "", "ignored"), c("Cafe <b>", ""));
        assert_eq!(pick("", "Hidden+one", "12345678"), c("Hidden one", "12345678"));
        assert_eq!(pick("", "Hidden", ""), c("Hidden", ""));
        for (s, o, p) in [
            ("Home", "", "short"),
            ("Home", "", ""),
            ("Home", "", "p%C3%A4ssword"),
            ("Home", "", "line%0Abreak"),
            ("Home", "", "a%22b%23cdefg"),
            ("Office", "", "12345678"),
            ("Unknown", "", "12345678"),
            ("", "", "12345678"),
            ("", "EPSON-L130-Setup", "12345678"),
            ("", "123456789012345678901234567890123", "12345678"),
        ] {
            assert!(pick(s, o, p).is_err(), "{s} {o} {p}");
        }
    }

    #[test]
    fn requests() {
        let read = |s: &str| read_request(&mut s.as_bytes()).ok().flatten();
        let r = read("POST / HTTP/1.1\r\nhost: 192.168.4.1\r\nContent-Length: 3\r\n\r\na=b").unwrap();
        assert_eq!((r.method.as_str(), r.path.as_str(), r.host.as_str(), &r.body[..]), ("POST", "/", "192.168.4.1", &b"a=b"[..]));
        assert!(read("").is_none());
        assert!(read("GET / HTTP/1.1\r\nHost: x\r\n").is_none());
        assert!(read("POST / HTTP/1.1\r\nContent-Length: 9000\r\n\r\n").is_none());
        assert!(read(&format!("GET / HTTP/1.1\r\nA: {}\r\n\r\n", "x".repeat(17000))).is_none());
    }

    #[test]
    fn pages() {
        let page = Page::default();
        let r = Request { method: "GET".into(), path: "/generate_204".into(), host: "example.com".into(), body: vec![] };
        let a = respond(&page, &r);
        assert!(a.starts_with("HTTP/1.1 302 Found\r\nLocation: http://192.168.4.1/\r\n"));
        assert!(!page.used_within(Duration::from_secs(1)));
        page.set_networks(some());
        let ask = |method: &str, path: &str, body: &str| {
            let r = Request { method: method.into(), path: path.into(), host: "192.168.4.1".into(), body: body.into() };
            respond(&page, &r)
        };
        assert!(ask("GET", "/", "").contains("/join?ssid=486f6d65\">"));
        assert!(ask("GET", "/join?ssid=486f6d65", "").contains("<h1>Home</h1>"));
        assert!(ask("GET", "/join?ssid=00", "").contains("303 See Other"));
        assert!(ask("GET", "/hidden", "").contains("name=other"));
        let short = ask("POST", "/", "ssid=486f6d65&password=short");
        assert!(short.contains("<h1>Home</h1>") && short.contains("class=error"));
        assert!(page.take_choice().is_none());
        assert!(ask("POST", "/", "ssid=486f6d65&password=12345678").contains("/result"));
        assert_eq!(page.take_choice().map(|c| c.password), Some("12345678".to_string()));
        assert!(ask("GET", "/result", "").contains("Connecting to Home"));
        assert!(ask("GET", "/", "").contains("192.168.4.1/result"));
        page.set_result(Err("wrong password".into()));
        let f = ask("GET", "/result", "");
        assert!(f.contains("<h1>Home</h1>") && f.contains("Not connected: wrong password") && !f.contains("id=trying"));
        assert!(ask("GET", "/", "").contains("Choose the Wi-Fi"));
        ask("POST", "/", "ssid=486f6d65&password=12345678");
        page.set_result(Ok(()));
        assert!(!page.success_seen(Duration::ZERO));
        assert!(ask("GET", "/result", "").contains("Connected"));
        assert!(page.success_seen(Duration::ZERO));
    }

    #[test]
    fn names_are_escaped() {
        let f = list(&some()) + &hidden("\"><b>", "<x>");
        assert!(f.contains("Cafe &lt;b&gt;") && f.contains("&lt;x&gt;") && !f.contains("<b>"));
    }
}
