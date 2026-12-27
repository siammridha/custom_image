//! Print server for one Epson L130.

mod gutenprint;
mod http;
mod ipp;
mod printer;
mod queue;
mod raster;
mod usb;
mod web;

use std::ffi::{c_char, c_int, CString};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Write};
use std::sync::Arc;

extern "C" {
    fn openlog(ident: *const c_char, options: c_int, facility: c_int);
    fn syslog(priority: c_int, format: *const c_char, ...);
}

const LOG_PERROR: c_int = 0x20;
const LOG_DAEMON: c_int = 3 << 3;
const LOG_INFO: c_int = 6;

/// One line to syslog and to standard error (like eprintln!).
#[macro_export]
macro_rules! log {
    ($($text:tt)*) => { $crate::log_line(format!($($text)*)) };
}

fn log_line(text: String) {
    if let Ok(text) = CString::new(text) {
        // SAFETY: both are C strings, and "%s" takes one.
        unsafe { syslog(LOG_INFO, c"%s".as_ptr(), text.as_ptr()) }
    }
}

const USAGE: &str = "usage: l130-app serve <port> <job folder> <printer name> <uuid> [web=<port>] [out=<folder>]
       l130-app render <file.urf> <quality> <media> <image> color|gray";

fn main() {
    // SAFETY: the name is a C string that is always there.
    unsafe { openlog(c"l130-app".as_ptr(), LOG_PERROR, LOG_DAEMON) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args[..] {
        ["render", file, quality, media, image, color] => {
            render(file, quality, media, image, color == "gray")
        }
        ["serve", port, dir, name, uuid, ref more @ ..] => serve(port, dir, name, uuid, more),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        log!("{e}");
        std::process::exit(1);
    }
}

fn serve(port: &str, dir: &str, name: &str, uuid: &str, more: &[&str]) -> io::Result<()> {
    let number = |p: &str| p.parse::<u16>().map_err(|_| io::Error::other("wrong port"));
    let port = number(port)?;
    let mut web_port = port;
    let mut target = queue::Target::Usb;
    for arg in more {
        match arg.split_once('=') {
            Some(("web", p)) => web_port = number(p)?,
            // For tests: files instead of the printer.
            Some(("out", folder)) => target = queue::Target::Folder(folder.into()),
            _ => return Err(io::Error::other(format!("unknown argument: {arg}"))),
        }
    }
    let queue = queue::Queue::open(dir.into(), target)?;
    let app = printer::App { queue, name: name.into(), uuid: uuid.into(), web_port };
    let handler: Arc<http::Handler> = Arc::new(move |request, body| web::handle(&app, request, body));
    if web_port != port {
        let web = http::listen(web_port)?;
        let handler = handler.clone();
        std::thread::spawn(move || http::serve(web, handler));
    }
    http::serve(http::listen(port)?, handler)
}

/// Write the printer's commands for a page file to the output (for tests).
fn render(file: &str, quality: &str, media: &str, image: &str, gray: bool) -> io::Result<()> {
    let mut input = raster::Raster::open(BufReader::new(File::open(file)?))?;
    let settings = gutenprint::Settings {
        quality: quality.into(),
        media: media.into(),
        image: image.into(),
        gray,
    };
    let mut out = BufWriter::new(io::stdout().lock());
    gutenprint::print(&mut input, &settings, &mut out, &mut |n| eprintln!("page {n} done"))?;
    out.flush()
}
