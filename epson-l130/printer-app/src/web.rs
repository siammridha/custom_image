//! Which request goes where, and the page for people.

use crate::http::{Request, Response};
use crate::printer::{self, App};
use crate::queue::{Job, Printer, Work};
use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The start and end of a job for the printer itself (its "remote mode"), as
/// Gutenprint's escputil sends them.
const START: &[u8] = b"\0\0\0\x1b\x01@EJL 1284.4\n@EJL     \n\x1b@\x1b@\x1b(R\x08\0\0REMOTE1";
const END: &[u8] = b"\x1b\0\0\0\x1b\0\x0c\x1b\0\x1b\0";
const NOZZLES: &[u8] = b"VI\x02\0\0\0NC\x02\0\0\x10NC\x02\0\0\0";
const CLEAN: &[u8] = b"CH\x02\0\0\0";

/// When the printer is done with the last button. It takes the bytes at once, then works
/// on them, so the end of the job says nothing.
static BUSY: Mutex<Option<Instant>> = Mutex::new(None);

pub fn handle(app: &App, request: &Request, body: &mut dyn Read) -> Response {
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", _) if request.header("content-type") == Some("application/ipp") => {
            app.ipp(request, body)
        }
        // Made from icon.svg.
        ("GET" | "HEAD", "/icon.png") => {
            Response::new(200, "image/png", *include_bytes!("icon.png"))
        }
        ("GET" | "HEAD", "/en.strings") => Response::new(200, "text/strings", printer::strings()),
        ("GET" | "HEAD", "/") => page(app, 200, ""),
        ("GET" | "HEAD", "/sent") => page(app, 200, "Sent to the printer."),
        ("POST", "/") => button(app, request, body),
        ("GET" | "HEAD" | "POST", _) => Response::error(404),
        ("OPTIONS", _) => {
            let mut r = Response::new(200, "text/plain", "");
            r.headers.push(("Allow", "GET, HEAD, OPTIONS, POST".into()));
            r
        }
        _ => Response::error(405),
    }
}

/// The browser says which page a button is on ("Origin"). Only our own page may use these,
/// or any web site could print here.
fn button(app: &App, request: &Request, body: &mut dyn Read) -> Response {
    let own = request.header("host").map(|h| format!("http://{h}"));
    if request.header("origin").is_some_and(|o| Some(o) != own.as_deref()) {
        return Response::error(403);
    }
    let mut form = Vec::new();
    if body.take(4096).read_to_end(&mut form).is_err() {
        return Response::error(400);
    }
    let (name, command, seconds) = match field(&form, "do").as_slice() {
        b"nozzles" => ("Nozzle check", NOZZLES, 30),
        b"clean" => ("Head cleaning", CLEAN, 120),
        _ => return Response::error(400),
    };
    if app.queue.printer().0 != Printer::Fine {
        return page(app, 200, "Not sent: the printer is not ready.");
    }
    // Held until the job is in the queue: two clicks at once give one job.
    let mut busy = BUSY.lock().unwrap_or_else(|e| e.into_inner());
    let waiting = |j: &Job| matches!(j.work, Work::Raw) && !j.state.finished();
    if busy.is_some_and(|t| Instant::now() < t) || app.queue.jobs().iter().any(waiting) {
        return page(app, 200, "Already sent. Wait until the printer is done, then try again.");
    }
    let bytes = [START, command, END].concat();
    let sent = app
        .queue
        .create(name, "", Work::Raw)
        .and_then(|job| app.queue.receive(job.id, &mut bytes.as_slice()));
    match sent {
        // Another page, so that a reload does not press the button again.
        Ok(()) => {
            *busy = Some(Instant::now() + Duration::from_secs(seconds));
            crate::log!("web page: {name}");
            let mut r = Response::new(303, "text/plain", "");
            r.headers.push(("Location", "/sent".into()));
            r
        }
        Err(_) => page(app, 200, &format!("{name}: could not be sent.")),
    }
}

/// One field of a form (application/x-www-form-urlencoded).
fn field(form: &[u8], name: &str) -> Vec<u8> {
    let value = form
        .split(|c| *c == b'&')
        .find_map(|f| f.strip_prefix(name.as_bytes())?.strip_prefix(b"="))
        .unwrap_or(b"");
    let hex = |c: Option<&u8>| c.and_then(|c| (*c as char).to_digit(16));
    let mut out = Vec::new();
    let mut i = 0;
    while i < value.len() {
        match (value[i], hex(value.get(i + 1)), hex(value.get(i + 2))) {
            (b'%', Some(a), Some(b)) => {
                out.push((a * 16 + b) as u8);
                i += 2;
            }
            (b'+', ..) => out.push(b' '),
            (c, ..) => out.push(c),
        }
        i += 1;
    }
    out
}

fn page(app: &App, status: u16, message: &str) -> Response {
    let waiting = app.queue.jobs().iter().filter(|j| !j.state.finished()).count();
    let state = match app.queue.printer().0 {
        Printer::Fine if waiting > 0 => "Printing.",
        Printer::Fine => "Ready.",
        Printer::Offline => "The printer is off or not connected.",
        Printer::NoPaper => "The printer has no paper.",
        Printer::Error => "The printer reports an error.",
    };
    let buttons = "<form method=post action=/><p><button name=do value=nozzles>Print nozzle check</button>\
         <p><button name=do value=clean>Clean print head</button>\
         <p>Cleaning uses ink. Do it only when the nozzle check has gaps. Do not turn the \
         printer off while its power light blinks.</form>";
    let html = format!(
        "<!DOCTYPE html><html lang=en><meta charset=utf-8>\
         <meta name=viewport content=\"width=device-width\"><title>Epson L130</title>\
         <style>body{{font:1.1em sans-serif;max-width:30em;margin:2em auto;padding:0 1em}}\
         button{{font:inherit;padding:.4em}}</style>\
         <h1>Epson L130</h1><p>{state}<p>Jobs: {waiting}<p><b>{message}</b>{buttons}</html>\n"
    );
    let mut r = Response::new(status, "text/html; charset=utf-8", html);
    r.headers.push(("Cache-Control", "no-store".into()));
    r.headers.push(("X-Frame-Options", "DENY".into()));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_forms() {
        let form = b"name=a%26b+c%C3%A9%2&do=clean";
        assert_eq!(field(form, "name"), "a&b c\u{e9}%2".as_bytes());
        assert_eq!(field(form, "do"), b"clean");
        assert_eq!(field(form, "word"), b"");
    }
}
