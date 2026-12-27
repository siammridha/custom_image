//! The page on the Orange Pi's own Wi-Fi network (wifi.rs), to choose the
//! Wi-Fi it connects to. As in balena's wifi-connect: a request for any other
//! host is sent to this page, so phones open it by themselves (they ask for
//! a known address to see if there is internet).
//!
//! Also the "Network" page of the printer's web page: the print server
//! forwards /network/... to wifi::SOCKET (epson-l130/src/network.rs). It
//! shows the settings, changes the Wi-Fi with the same pages, and resets it.
//! All links are relative, so they work at both places.
use crate::wifi::{self, Network, Security, SETUP, SETUP_IP, SETUP_SSID, SOCKET};
use crate::{settings, sys};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::unix::net::UnixListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const MAX_CONNECTIONS: usize = 16;
const MAX_HEAD: u64 = 16 * 1024;
const MAX_FORM: usize = 8 * 1024;
/// The list of networks is searched again after this long.
const FRESH: Duration = Duration::from_secs(60);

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
    scanned: Option<Instant>,
    want_scan: bool,
    forget: bool,
}

#[derive(Default)]
pub struct Page {
    /// The printer's "Network" page, not the one of the setup network.
    device: bool,
    can_reset: bool,
    state: Mutex<State>,
    connections: AtomicUsize,
}

impl Page {
    pub fn for_device(can_reset: bool) -> Page {
        Page { device: true, can_reset, ..Page::default() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_networks(&self, list: Vec<Network>) {
        let mut s = self.state();
        // One search can fail: the old list is better than none.
        if !list.is_empty() {
            s.networks = list;
        }
        s.scanned = Some(Instant::now());
        s.want_scan = false;
    }

    pub fn reset(&self) {
        let mut s = self.state();
        s.progress = Progress::Nothing;
        s.choice = None;
        s.scanned = None;
        s.want_scan = false;
        s.forget = false;
    }

    pub fn set_result(&self, r: Result<(), String>) {
        let mut s = self.state();
        if let Progress::Trying(c) = std::mem::take(&mut s.progress) {
            s.progress = match r {
                Ok(()) => Progress::Connected(c, None),
                Err(e) => Progress::Failed(c, e),
            };
            s.scanned = s.scanned.filter(|_| matches!(s.progress, Progress::Failed(..)));
        }
    }

    /// A phone has had the "connected" page for this long.
    pub fn success_seen(&self, t: Duration) -> bool {
        matches!(self.state().progress, Progress::Connected(_, Some(at)) if at.elapsed() >= t)
    }

    pub fn take_choice(&self) -> Option<Choice> {
        self.state().choice.take()
    }

    /// Someone waits for the list of networks.
    pub fn take_scan(&self) -> bool {
        std::mem::take(&mut self.state().want_scan)
    }

    /// Someone pressed "Reset Wi-Fi".
    pub fn take_forget(&self) -> bool {
        std::mem::take(&mut self.state().forget)
    }

    #[cfg(test)]
    pub fn used_within(&self, t: Duration) -> bool {
        self.state().used.is_some_and(|u| u.elapsed() < t)
    }
}

/// Answer one connection, in its own thread.
pub fn answer(page: &Arc<Page>, stream: TcpStream, peer: SocketAddr) {
    // Only from the setup network, not from the LAN port or the VPNs.
    let IpAddr::V4(ip) = peer.ip() else { return };
    if ip.octets()[..3] != SETUP_IP.octets()[..3] {
        return;
    }
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    let limit = Some(Duration::from_secs(10));
    if stream.set_read_timeout(limit).and_then(|()| stream.set_write_timeout(limit)).is_err() {
        return;
    }
    let Ok(out) = stream.try_clone() else { return };
    in_thread(page, stream, out);
}

/// The "Network" page, for the print server.
pub fn serve_device(page: &Arc<Page>) {
    let _ = std::fs::remove_file(SOCKET);
    let listener = match UnixListener::bind(SOCKET) {
        Ok(l) => l,
        Err(e) => return sys::log(&format!("{SOCKET}: {e}")),
    };
    let page = page.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else {
                sys::sleep(1);
                continue;
            };
            let limit = Some(Duration::from_secs(10));
            let _ = stream.set_read_timeout(limit).and_then(|()| stream.set_write_timeout(limit));
            if let Ok(out) = stream.try_clone() {
                in_thread(&page, stream, out);
            }
        }
    });
}

fn in_thread(page: &Arc<Page>, input: impl Read + Send + 'static, out: impl Write + Send + 'static) {
    if page.connections.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
        return;
    }
    page.connections.fetch_add(1, Ordering::SeqCst);
    let p = page.clone();
    let started = std::thread::Builder::new().spawn(move || {
        // An error means that the phone is gone.
        let _ = connection(&p, input, out);
        p.connections.fetch_sub(1, Ordering::SeqCst);
    });
    if started.is_err() {
        page.connections.fetch_sub(1, Ordering::SeqCst);
    }
}

fn connection(page: &Page, input: impl Read, mut out: impl Write) -> io::Result<()> {
    let reply = match read_request(&mut BufReader::new(input.take(MAX_HEAD + MAX_FORM as u64)))? {
        Some(r) => respond(page, &r),
        None => response("400 Bad Request", "", "Bad request"),
    };
    out.write_all(reply.as_bytes())?;
    out.flush()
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
    if page.device {
        return respond_device(page, r);
    }
    let ip = SETUP_IP.to_string();
    let to_page = format!("Location: http://{ip}/\r\n");
    if r.host.strip_suffix(":80").unwrap_or(&r.host) != ip {
        return response("302 Found", &to_page, "");
    }
    let mut state = page.state();
    state.used = Some(Instant::now());
    sys::put(SETUP, &sys::uptime().to_string());
    pages(page, &mut state, r)
}

/// To another page next to this one ("./": the first one).
fn to(path: &str) -> String {
    response("303 See Other", &format!("Location: {path}\r\n"), "")
}

/// The answer to a button (SCRIPT): the page to open next, or what is wrong.
/// Only buttons send POST, so loading a page again never does anything.
fn api(answer: Result<&str, &str>) -> String {
    match answer {
        Ok(page) => response("200 OK", "", page),
        Err(e) => response("400 Bad Request", "", e),
    }
}

/// The pages that only the printer's web page has. The others are the same
/// as in setup.
fn respond_device(page: &Page, r: &Request) -> String {
    if r.path == "/summary" {
        return response("200 OK", "", &summary());
    }
    let busy = !wifi::no_jobs();
    let wait = |what: &str| format!("Wait until all jobs are printed, then {what} the Wi-Fi.");
    let mut state = page.state();
    match (r.method.as_str(), r.path.as_str()) {
        (_, "/" | "/wifi" | "/reset") if matches!(state.progress, Progress::Trying(_)) => to("result"),
        ("GET", "/") => html(&network_page(page.can_reset, "")),
        ("GET", "/wifi") if busy => html(&network_page(page.can_reset, &wait("change"))),
        ("POST", "/api/connect") if busy => api(Err(&wait("change"))),
        ("GET", "/wifi") => {
            state.progress = Progress::Nothing;
            if state.scanned.is_some_and(|t| t.elapsed() < FRESH) {
                return html(&list(&state.networks, Some(&wifi::current().unwrap_or_default())));
            }
            state.want_scan = true;
            html(&(back("./", "Network") + &waiting("Looking for Wi-Fi", "This takes a few seconds.", "wifi", "")))
        }
        (_, "/reset") if !page.can_reset => to("./"),
        ("GET", "/reset") if busy => html(&network_page(page.can_reset, &wait("reset"))),
        ("GET", "/reset") => html(&ask_reset()),
        ("POST", "/api/reset") if matches!(state.progress, Progress::Trying(_)) => api(Ok("result")),
        ("POST", "/api/reset") if busy => api(Err(&wait("reset"))),
        ("POST", "/api/reset") if page.can_reset => {
            state.forget = true;
            api(Ok("forgotten"))
        }
        ("GET", "/forgotten") => html(&join_setup()),
        _ => pages(page, &mut state, r),
    }
}

/// Choosing a network.
fn pages(page: &Page, state: &mut State, r: &Request) -> String {
    let home = if page.device { "wifi" } else { "./" };
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/result") => match &mut state.progress {
            Progress::Nothing => to(home),
            Progress::Trying(c) => html(&trying(&c.name(), page.device)),
            Progress::Connected(c, seen) => {
                seen.get_or_insert_with(Instant::now);
                html(&connected(&c.name(), page.device))
            }
            Progress::Failed(c, e) => html(&failed(c, e, &state.networks, home)),
        },
        // Also for a phone that lost the network in between.
        ("GET", "/") if matches!(state.progress, Progress::Trying(_) | Progress::Connected(..)) => to("result"),
        ("GET", "/") => html(&list(&state.networks, None)),
        ("GET", "/hidden") => html(&hidden("", "", home)),
        ("GET", path) => match path.strip_prefix("/join-").and_then(|h| find(&state.networks, h.as_bytes())) {
            Some(n) => html(&join(n, "", home)),
            None => to(home),
        },
        ("POST", "/api/connect")
            if matches!(state.progress, Progress::Trying(_))
                || !page.device && matches!(state.progress, Progress::Connected(..)) =>
        {
            api(Ok("result"))
        }
        ("POST", "/api/connect") => match choice(&r.body, &state.networks) {
            Ok(c) => {
                state.progress = Progress::Trying(c.clone());
                state.choice = Some(c);
                api(Ok("result"))
            }
            Err(e) => api(Err(&e)),
        },
        _ => to(home),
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
button{width:100%;padding:.9em;font:600 17px system-ui,sans-serif;color:#fff;background:#1f6feb;border:0;border-radius:12px}button:active{background:#1a5fcc}button:disabled{background:#222b3a;color:#7d8896}\
.load::after{content:'';display:inline-block;width:1em;height:1em;margin-left:.7em;vertical-align:-.15em;border:3px solid #3a465a;border-top-color:#58a6ff;border-radius:50%;animation:s 1s linear infinite}::placeholder{color:#7d8896}\
.error{color:#ffb4ae;background:#3a1a1d;border:1px solid #7d2f34;border-radius:12px;padding:.8em 1em}\
.mid{text-align:center;padding-top:3.5em}.mark{width:76px;height:76px;margin:0 auto 1.4em;border-radius:50%}\
.spin{border:6px solid #283142;border-top-color:#58a6ff;animation:s 1s linear infinite}@keyframes s{to{transform:rotate(1turn)}}\
.ok{background:#238636}\
.go{display:block;text-align:center;padding:1em;color:#58a6ff;text-decoration:none}.note{color:#b6d7ff;background:#14253d;border:1px solid #28507f;border-radius:12px;padding:.8em 1em}\
summary{list-style:none;cursor:pointer}summary::-webkit-details-marker{display:none}details+*{border-top:1px solid #283142}\
.more{transition:transform .15s}[open] .more{transform:rotate(90deg)}.dot{width:10px;height:10px;border-radius:50%;background:#3fb950}\
dl{display:grid;grid-template-columns:auto 1fr;gap:.35em 1em;margin:0;padding:.1em 1em 1em 3.3em;font-size:.88em}dt{color:#9aa5b1}dd{margin:0;text-align:right;overflow-wrap:anywhere}\
.danger,.danger:active{background:#b62324}.red{fill:#f85149}";

fn html(body: &str) -> String {
    let page = format!(
        "<!DOCTYPE html><html lang=en><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width,initial-scale=1\"><meta name=theme-color content=\"#0d1117\">\
         <title>Printer Wi-Fi</title><style>{STYLE}</style><main>{body}</main></html>"
    );
    response("200 OK", "", &page)
}

fn error_box(error: &str) -> String {
    let hidden = if error.is_empty() { " hidden" } else { "" };
    format!("<p class=error{hidden}>{}</p>", escape(error))
}

/// Four bars; the ones the signal (dBm) does not reach are dim.
fn bars(signal: i32) -> String {
    let n = wifi::bars(signal);
    let bar = |i: usize| {
        let (dim, h) = (if i < n { "" } else { " class=dim" }, 5 + 4 * i);
        format!("<rect{dim} x={} y={} width=4 height={h} rx=1 />", 6 * i, 18 - h)
    };
    format!("<svg width=22 height=18>{}</svg>", (0..4).map(bar).collect::<String>())
}

const LOCK: &str = "<svg class=grey width=14 height=18><path d=\"M2 8V5a5 5 0 0 1 10 0v3h1a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H1a1 1 0 0 1-1-1V9a1 1 0 0 1 1-1zm2 0h6V5a3 3 0 0 0-6 0z\"/></svg>";
const PLUS: &str = "<svg width=22 height=18><path d=\"M10 2h2v6h6v2h-6v6h-2v-6H4V8h6z\"/></svg>";

/// First page: the networks. Each one opens its own page. `current`: on the
/// printer's web page, the network it is on.
fn list(networks: &[Network], current: Option<&[u8]>) -> String {
    let mut out = match current {
        Some(_) => back("./", "Network") + "<h1>Change Wi-Fi</h1>",
        None => "<h1>Connect your printer</h1>".into(),
    };
    out += "<p>Choose the Wi-Fi that the printer should use.</p><div class=card>";
    for n in networks {
        let name = escape(&String::from_utf8_lossy(&n.ssid));
        let bars = bars(n.signal);
        out += &match n.security {
            _ if current == Some(&n.ssid) => {
                format!("<div class=row>{bars}<span class=name>{name}<small>Connected now</small></span></div>")
            }
            Security::Unsupported => {
                format!("<div class=\"row off\">{bars}<span class=name>{name}<small>Does not work with the printer</small></span></div>")
            }
            s => format!(
                "<a class=row href=\"join-{}\">{bars}<span class=name>{name}</span>{}</a>",
                hex(&n.ssid),
                if s == Security::Open { "" } else { LOCK }
            ),
        };
    }
    out + &format!("<a class=row href=hidden>{PLUS}<span class=name>Hidden network&hellip;</span></a></div>")
}

fn back(to: &str, name: &str) -> String {
    format!("<a class=back href=\"{to}\"><svg width=16 height=14><path d=\"M9 1 3 7l6 6\" fill=none stroke=#58a6ff stroke-width=2 /></svg>{name}</a>")
}

const PASSWORD: &str = "<label>Password<input type=text name=password placeholder=\"At least 8 characters\" \
                        pattern=\"[ -~]{8,63}\" maxlength=63 autocapitalize=off autocorrect=off autocomplete=off \
                        spellcheck=false></label>";
const BUTTON: &str = "<button data-api=api/connect>Connect</button>";
/// The page's button sends the fields to its address (`api`) and opens the page
/// it gets back. It is off until the fields can be right, and during a request.
const SCRIPT: &str = "<script>{let b=document.querySelector('button'),e=document.querySelector('.error'),\
                      f=[...document.querySelectorAll('input')],check=()=>b.disabled=f.some(i=>!i.checkValidity());\
                      f.forEach(i=>{i.oninput=check;i.onkeydown=k=>{if(k.key=='Enter')b.click()}});check();\
                      b.onclick=()=>{let body=new URLSearchParams(f.map(i=>[i.name,i.value])),\
                      load=on=>{b.classList.toggle('load',on);[b,...f].forEach(x=>x.disabled=on)};e.hidden=true;load(true);\
                      fetch(b.dataset.api,{method:'POST',body,signal:AbortSignal.timeout(10000)})\
                      .then(async r=>{let t=await r.text();if(!r.ok)throw t;location.replace(t)})\
                      .catch(t=>{e.textContent=typeof t=='string'?t:'The printer did not answer. Try again.';e.hidden=false;load(false);check()})}}</script>";

/// Second page: the password of the chosen network.
fn join(n: &Network, error: &str, home: &str) -> String {
    let (text, password) = if n.security == Security::Open {
        ("This network has no password.", String::new())
    } else {
        ("Type the password of this Wi-Fi.", PASSWORD.replace("<input", "<input required"))
    };
    format!(
        "{}<h1>{}</h1><p>{text}<br>Security: <b>{}</b></p>{}<input type=hidden name=ssid value={}>{password}{BUTTON}{SCRIPT}",
        back(home, "All networks"),
        escape(&String::from_utf8_lossy(&n.ssid)),
        n.kind,
        error_box(error),
        hex(&n.ssid)
    )
}

/// Second page for a hidden network: its name and password.
fn hidden(name: &str, error: &str, home: &str) -> String {
    format!(
        "{}<h1>Hidden network</h1><p>Type its name exactly. No password? Leave that empty.</p>{}\
         <label>Network name\
         <input type=text name=other required placeholder=\"Name of the Wi-Fi\" maxlength=32 value=\"{}\" autocapitalize=off autocorrect=off autocomplete=off></label>\
         {PASSWORD}{BUTTON}{SCRIPT}",
        back(home, "All networks"),
        error_box(error),
        escape(name)
    )
}

/// Asks every second if it is done. In a script, not with a reload: one lost
/// answer must not end it. `gone`: shown when no answer has come for 20 s; it
/// keeps asking.
fn waiting(title: &str, text: &str, ask: &str, gone: &str) -> String {
    format!(
        "<div class=mid id=waiting><div class=\"mark spin\"></div><h1>{title}</h1><p>{text}</p>\
         <noscript><a class=back href={ask}>Is it done?</a></noscript></div><template>{gone}</template>\
         <script>{{let last=Date.now(),g=document.querySelector('template').innerHTML;setInterval(()=>{{\
         fetch('{ask}',{{signal:AbortSignal.timeout(4000)}}).then(r=>r.text()).then(t=>{{last=Date.now();if(!t.includes('id=waiting'))location.replace('{ask}')}}).catch(()=>0);\
         if(g&&Date.now()-last>20000){{document.getElementById('waiting').innerHTML=g;g=''}}}},1000)}}</script>"
    )
}

fn trying(name: &str, device: bool) -> String {
    let name = escape(name);
    // The browser may be on the Wi-Fi that the printer has just left.
    let gone = if device {
        format!(
            "<h1>Now join {name}</h1><p>The printer left this Wi-Fi, so this page can't reach it any more. Join <b>{name}</b> with your phone and open the printer page again.</p>\
             <p>If the printer could not connect, it goes back to the old Wi-Fi by itself.</p>"
        )
    } else {
        String::new()
    };
    waiting(&format!("Connecting to {name}"), "Keep this page open.", "result", &gone)
}

fn connected(name: &str, device: bool) -> String {
    format!(
        "<div class=mid><div class=\"mark ok\"><svg width=76 height=76><path d=\"M23 39l11 11 20-23\" fill=none stroke=#fff stroke-width=6 /></svg></div><h1>Connected</h1><p>The printer is now on <b>{}</b>.</p>\
         {}</div>",
        escape(name),
        if device {
            "<p>To print, your phone or computer must be on this Wi-Fi too.</p><a class=go href=../>Printer page</a>".to_string()
        } else {
            format!("<p>You can close this page. {SETUP_SSID} turns off now.</p>")
        }
    )
}

/// The page of the chosen network again, with the reason.
fn failed(c: &Choice, error: &str, networks: &[Network], home: &str) -> String {
    let error = format!("Not connected: {error}");
    match networks.iter().find(|n| n.ssid == c.ssid) {
        Some(n) => join(n, &error, home),
        None => hidden(&c.name(), &error, home),
    }
}

const WIFI: &str = "<svg width=24 height=24><path d=\"M2 9a14 14 0 0 1 20 0M5.5 13a9 9 0 0 1 13 0\" fill=none stroke=#58a6ff stroke-width=2 /><circle cx=12 cy=18 r=2 /></svg>";
const CABLE: &str = "<svg width=24 height=24><path d=\"M4 4h16v14h-4v3H8v-3H4z\" fill=none stroke=#58a6ff stroke-width=2 /><path d=\"M8 5v5M12 5v5M16 5v5\" stroke=#58a6ff stroke-width=2 /></svg>";
const TRASH: &str = "<svg class=red width=24 height=24><path d=\"M9 3h6l1 2h4v2H4V5h4zM6 9h12l-1 12H7z\"/></svg>";
const MORE: &str = "<svg class=more width=10 height=14><path d=\"M2 1l6 6-6 6\" fill=none stroke=#7d8896 stroke-width=2 /></svg>";

fn wifi_name() -> Option<String> {
    wifi::current().map(|s| escape(&String::from_utf8_lossy(&s)))
}

/// One line for the printer's page.
fn summary() -> String {
    let wifi = wifi_name().map(|n| format!("Wi-Fi: {n}"));
    let lan = settings::of(settings::LAN).map(|_| "LAN cable".to_string());
    let list: Vec<String> = wifi.into_iter().chain(lan).collect();
    if list.is_empty() { "Not connected".into() } else { list.join(", ") }
}

/// What the printer is connected to, and the ways to change it.
fn network_page(can_reset: bool, note: &str) -> String {
    let name = wifi_name();
    let interface = |icon: &str, title: &str, iface: &str| match settings::of(iface) {
        Some(list) => format!(
            "<details open><summary class=row>{icon}<span class=name>{title}<small>{}</small></span><span class=dot></span>{MORE}</summary><dl>{}</dl></details>",
            list[0].1,
            list.iter().map(|(k, v)| format!("<dt>{k}</dt><dd>{v}</dd>")).collect::<String>()
        ),
        None => format!("<div class=row>{icon}<span class=name>{title}<small>Not connected</small></span></div>"),
    };
    let mut out = back("../", "Printer") + "<h1>Network</h1><p>How the printer is connected.</p>";
    if !note.is_empty() {
        out += &format!("<p class=note>{note}</p>");
    }
    let title = name.as_ref().map_or("Wi-Fi".into(), |n| format!("Wi-Fi: {n}"));
    out += &format!("<div class=card>{}", interface(WIFI, &title, wifi::WLAN));
    if settings::exists(settings::LAN) {
        out += &interface(CABLE, "LAN cable", settings::LAN);
    }
    out += &format!("<a class=row href=wifi>{WIFI}<span class=name>Change Wi-Fi<small>Connect the printer to another network</small></span>{MORE}</a>");
    if let Some(n) = name.filter(|_| can_reset) {
        out += &format!("<a class=row href=reset>{TRASH}<span class=name>Reset Wi-Fi<small>Forget {n} and start the Wi-Fi setup</small></span>{MORE}</a>");
    }
    out + "</div>"
}

fn ask_reset() -> String {
    format!(
        "{}<h1>Reset Wi-Fi?</h1><p>The printer forgets <b>{}</b> and its password. You can't print over Wi-Fi until you set it up again.</p>\
         {}<button class=danger data-api=api/reset>Reset Wi-Fi</button><a class=go href=./>Cancel</a>{SCRIPT}",
        back("./", "Network"),
        wifi_name().unwrap_or("its Wi-Fi".into()),
        error_box("")
    )
}

fn join_setup() -> String {
    format!(
        "<h1>Now join {SETUP_SSID}</h1><p>The printer has forgotten its Wi-Fi. It turns on its own network now.</p>\
         <div class=card><div class=row><b>1</b><span class=name>Join <b>{SETUP_SSID}</b> with your phone<small>The password is in the printer's device file</small></span></div>\
         <div class=row><b>2</b><span class=name>Choose the new Wi-Fi<small>The page opens by itself</small></span></div></div>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some() -> Vec<Network> {
        let n = |s: &str, security| Network { ssid: s.into(), signal: -50, security, kind: "WPA2" };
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
        assert!(ask("GET", "/", "").contains("href=\"join-486f6d65\">"));
        assert!(ask("GET", "/join-486f6d65", "").contains("Security: <b>WPA2</b>"));
        assert!(ask("GET", "/join-00", "").contains("303 See Other"));
        assert!(ask("GET", "/hidden", "").contains("name=other"));
        assert!(ask("GET", "/join-486f6d65", "").contains("class=error hidden"));
        let short = ask("POST", "/api/connect", "ssid=486f6d65&password=short");
        assert!(short.starts_with("HTTP/1.1 400") && short.ends_with("letters, digits or signs."));
        assert!(page.take_choice().is_none());
        assert!(ask("POST", "/api/connect", "ssid=486f6d65&password=12345678").ends_with("\r\n\r\nresult"));
        assert_eq!(page.take_choice().map(|c| c.password), Some("12345678".to_string()));
        assert!(ask("GET", "/result", "").contains("Connecting to Home"));
        assert!(ask("GET", "/", "").contains("Location: result\r\n"));
        page.set_result(Err("wrong password".into()));
        let f = ask("GET", "/result", "");
        assert!(f.contains("<h1>Home</h1>") && f.contains("Not connected: wrong password") && !f.contains("id=waiting"));
        assert!(ask("GET", "/", "").contains("Choose the Wi-Fi"));
        ask("POST", "/api/connect", "ssid=486f6d65&password=12345678");
        page.set_result(Ok(()));
        assert!(!page.success_seen(Duration::ZERO));
        assert!(ask("GET", "/result", "").contains("Connected"));
        assert!(page.success_seen(Duration::ZERO));
    }

    #[test]
    fn device_pages() {
        let page = Page::for_device(true);
        let ask = |method: &str, path: &str, body: &str| {
            let r = Request { method: method.into(), path: path.into(), host: String::new(), body: body.into() };
            respond(&page, &r)
        };
        assert!(ask("GET", "/", "").contains("<h1>Network</h1>"));
        assert!(ask("GET", "/wifi", "").contains("id=waiting"));
        assert!(page.take_scan());
        page.set_networks(some());
        assert!(ask("GET", "/wifi", "").contains("<h1>Change Wi-Fi</h1>") && !page.take_scan());
        assert!(list(&some(), Some(b"Home")).contains("Home<small>Connected now"));
        assert!(ask("GET", "/join-486f6d65", "").contains("href=\"wifi\""));
        assert!(ask("POST", "/api/connect", "ssid=486f6d65&password=12345678").ends_with("\r\n\r\nresult"));
        assert!(ask("GET", "/", "").contains("Location: result\r\n"));
        assert!(ask("GET", "/result", "").contains("Now join Home"));
        page.set_result(Err("wrong password".into()));
        assert!(ask("GET", "/result", "").contains("Not connected: wrong password"));
        ask("POST", "/api/connect", "ssid=486f6d65&password=12345678");
        page.set_result(Ok(()));
        assert!(ask("GET", "/result", "").contains("Printer page"));
        // Not stuck at "Connected", and a new search.
        assert!(ask("GET", "/wifi", "").contains("id=waiting"));
        assert!(ask("GET", "/reset", "").contains("Reset Wi-Fi?"));
        assert!(ask("GET", "/forgotten", "").contains("EPSON-L130-Setup"));
        // Loading a page does nothing, and neither does a form.
        assert!(ask("GET", "/api/reset", "").contains("303") && ask("POST", "/reset", "").contains("303"));
        assert!(!page.take_forget());
        assert!(ask("POST", "/api/reset", "").ends_with("forgotten") && page.take_forget());
        let fixed = Page::for_device(false);
        respond_device(&fixed, &Request { method: "POST".into(), path: "/api/reset".into(), host: String::new(), body: vec![] });
        assert!(!fixed.take_forget());
    }

    #[test]
    fn names_are_escaped() {
        let f = list(&some(), None) + &hidden("\"><b>", "<x>", "./");
        assert!(f.contains("Cafe &lt;b&gt;") && f.contains("&lt;x&gt;") && !f.contains("<b>"));
    }
}
