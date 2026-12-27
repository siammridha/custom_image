//! The printer as Macs, iPhones and Android phones see it: answers IPP
//! requests. The checks and answers follow CUPS's tools/ippeveprinter.c; what
//! a Mac makes from the answers is in CUPS's cups/ppd-cache.c.

use crate::gutenprint::Settings;
use crate::http::{Request, Response};
use crate::ipp::{self, date, find, status, tag, Attr, Message, Value};
use crate::queue::{Job, JobState, Printer, Queue, Refused, When, Work};
use std::io::Read;
use std::sync::Arc;

const MODEL: &str = "EPSON L130 Series";
const FORMATS: [&str; 3] = ["application/octet-stream", "image/pwg-raster", "image/urf"];
/// In 1/100 mm: Gutenprint's 9 points (0.125 inch), rounded down, so that Macs
/// show 0.12 inch and not 0.13.
const MARGIN: i32 = 317;
const MAX_COPIES: i32 = 99;
/// RS361, not 360: from 360, Macs make drafts in 360 x 180 dpi.
const URF: [&str; 8] = ["V1.4", "CP1", "W8", "PQ3-4-5", "OFU0", "SRGB24", "RS361", "FN3"];

/// PWG names (PWG 5101.1), width and height in 1/100 mm.
const SIZES: [(&str, i32, i32); 18] = [
    ("iso_a4_210x297mm", 21000, 29700),
    ("iso_a5_148x210mm", 14800, 21000),
    ("iso_a6_105x148mm", 10500, 14800),
    ("iso_b5_176x250mm", 17600, 25000),
    ("jis_b5_182x257mm", 18200, 25700),
    ("na_letter_8.5x11in", 21590, 27940),
    ("na_legal_8.5x14in", 21590, 35560),
    ("na_executive_7.25x10.5in", 18415, 26670),
    ("na_invoice_5.5x8.5in", 13970, 21590),
    ("na_index-4x6_4x6in", 10160, 15240),
    ("na_5x7_5x7in", 12700, 17780),
    ("na_govt-letter_8x10in", 20320, 25400),
    ("om_small-photo_100x150mm", 10000, 15000),
    ("jpn_hagaki_100x148mm", 10000, 14800),
    ("na_number-10_4.125x9.5in", 10477, 24130),
    ("iso_c5_162x229mm", 16200, 22900),
    ("iso_c6_114x162mm", 11400, 16200),
    ("iso_dl_110x220mm", 11000, 22000),
];

struct Media {
    /// IPP's name. Macs know the standard ones and make photo presets for them.
    ipp: &'static str,
    /// Gutenprint's name.
    gutenprint: &'static str,
    /// For people.
    text: &'static str,
}

const fn media(ipp: &'static str, gutenprint: &'static str, text: &'static str) -> Media {
    Media { ipp, gutenprint, text }
}

const MEDIA: [Media; 19] = [
    media("stationery", "Plain", "Plain Paper"),
    media("stationery-fast", "PlainFast", "Plain Paper Fast Load"),
    media("stationery-inkjet", "Inkjet", "Inkjet Paper"),
    media("stationery-coated", "Coated", "Photo Quality Inkjet Paper"),
    media("photographic", "Photo", "Photo Paper"),
    media("photographic-glossy", "GlossyPhoto", "Premium Glossy Photo Paper"),
    media("photographic-high-gloss", "GlossyPaper", "Photo Quality Glossy Paper"),
    media("photographic-semi-gloss", "Semigloss", "Premium Semigloss Photo Paper"),
    media("photographic-satin", "Luster", "Premium Luster Photo Paper"),
    media("photographic-matte", "Matte", "Matte Paper"),
    media("photographic-matte-heavy", "MatteHeavy", "Matte Paper Heavyweight"),
    media("photographic-film", "GlossyFilm", "Glossy Film"),
    media("back-print-film", "BackFilm", "Back Light Film"),
    media("transparency", "Transparency", "Transparencies"),
    media("cardstock", "Postcard", "Postcard"),
    media("envelope", "Envelope", "Envelopes"),
    media("heavy-paper", "Ilford", "Ilford Heavy Paper"),
    media("color-life", "ColorLife", "ColorLife Paper"),
    media("other", "Other", "Other"),
];

/// Names the old settings file for the Mac used.
const OLD_MEDIA: [(&str, &str); 11] = [
    ("plain", "Plain"),
    ("plain-fast", "PlainFast"),
    ("matte-heavy", "MatteHeavy"),
    ("photo", "Photo"),
    ("glossy-photo", "GlossyPhoto"),
    ("semigloss", "Semigloss"),
    ("luster", "Luster"),
    ("glossy-paper", "GlossyPaper"),
    ("glossy-film", "GlossyFilm"),
    ("back-film", "BackFilm"),
    ("postcard", "Postcard"),
];

fn gutenprint_media(name: &str) -> Option<&'static str> {
    let old = || OLD_MEDIA.iter().find(|m| m.0 == name).map(|m| m.1);
    MEDIA.iter().find(|m| m.ipp == name).map(|m| m.gutenprint).or_else(old)
}

mod op {
    pub const PRINT_JOB: u16 = 2;
    pub const VALIDATE_JOB: u16 = 4;
    pub const CREATE_JOB: u16 = 5;
    pub const SEND_DOCUMENT: u16 = 6;
    pub const CANCEL_JOB: u16 = 8;
    pub const GET_JOB_ATTRIBUTES: u16 = 9;
    pub const GET_JOBS: u16 = 10;
    pub const GET_PRINTER_ATTRIBUTES: u16 = 11;
    pub const CANCEL_MY_JOBS: u16 = 0x39;
    pub const CLOSE_JOB: u16 = 0x3b;
    pub const ALL: [i32; 10] = [2, 4, 5, 6, 8, 9, 10, 11, 0x39, 0x3b];
}

pub struct App {
    pub queue: Arc<Queue>,
    pub name: String,
    pub uuid: String,
    /// The port in the addresses of the web page.
    pub web_port: u16,
}

/// Status, a message for people, and groups for the answer.
type Answer = Result<(u16, Vec<(u8, Vec<Attr>)>), (u16, String)>;

fn no<T>(status: u16, text: &str) -> Result<T, (u16, String)> {
    Err((status, text.into()))
}

fn done(kind: u8, attrs: Vec<Attr>) -> Answer {
    Ok((status::OK, vec![(kind, attrs)]))
}

/// Paths that are this printer: ours, an empty queue name, and the one the old
/// print server (CUPS) had.
pub fn is_printer(path: &str) -> bool {
    matches!(
        path.trim_end_matches('/'),
        "" | "/ipp/print" | "/ipp" | "/printers/EPSON_L130_Series"
    )
}

/// A job's path is the printer's path and a number.
fn job_number(path: &str) -> Option<i32> {
    let (printer, id) = path.trim_end_matches('/').rsplit_once('/')?;
    (is_printer(printer) || printer == "/jobs").then(|| id.parse().ok())?
}

fn uri_path(uri: &str) -> &str {
    match uri.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("/", |i| &rest[i..]),
        None => uri,
    }
}

impl App {
    pub fn ipp(&self, http: &Request, body: &mut dyn Read) -> Response {
        let request = match Message::read(body) {
            Ok(r) => r,
            Err(_) => return Response::error(400),
        };
        let (code, text, groups) = match self.answer(http, &request, body) {
            Ok((code, groups)) => (code, String::new(), groups),
            Err((code, text)) => (code, text, Vec::new()),
        };
        let mut first = vec![
            Attr::text(tag::CHARSET, "attributes-charset", "utf-8"),
            Attr::text(tag::LANGUAGE, "attributes-natural-language", "en"),
        ];
        if !text.is_empty() {
            crate::log!("request 0x{:04x}: {text}", request.code);
            first.push(Attr::text(tag::TEXT, "status-message", &text));
        }
        let version = if request.version[0] == 1 { [1, 1] } else { [2, 0] };
        let mut answer = Message { version, code, id: request.id, groups: vec![(ipp::OPERATION, first)] };
        answer.groups.extend(groups);
        Response::new(200, "application/ipp", answer.write())
    }

    fn answer(&self, http: &Request, r: &Message, body: &mut dyn Read) -> Answer {
        if !(1..=2).contains(&r.version[0]) {
            return no(status::VERSION_NOT_SUPPORTED, "Bad request version number.");
        }
        if r.id == 0 || r.id > i32::MAX as u32 {
            return no(status::BAD_REQUEST, "Bad request-id.");
        }
        if r.groups.windows(2).any(|g| g[0].0 > g[1].0) {
            return no(status::BAD_REQUEST, "Attribute groups are out of order.");
        }
        let ops = r.group(ipp::OPERATION);
        let named = |i: usize, name: &str| {
            ops.get(i).filter(|a: &&Attr| a.name == name && a.values.len() == 1).and_then(Attr::as_text)
        };
        let (Some(charset), Some(_)) =
            (named(0, "attributes-charset"), named(1, "attributes-natural-language"))
        else {
            return no(status::BAD_REQUEST, "Missing required attributes.");
        };
        if !["utf-8", "us-ascii"].contains(&charset.to_ascii_lowercase().as_str()) {
            return no(status::CHARSET_NOT_SUPPORTED, "Unsupported character set.");
        }
        let Some(uri) = find(ops, "printer-uri").or_else(|| find(ops, "job-uri")).and_then(Attr::as_text)
        else {
            return no(status::BAD_REQUEST, "Missing printer-uri or job-uri.");
        };
        let path = uri_path(uri);
        if !is_printer(path) && job_number(path).is_none() {
            return no(status::NOT_FOUND, &format!("There is no such printer: {path}"));
        }
        let user = find(ops, "requesting-user-name").and_then(Attr::as_text).unwrap_or("anonymous");
        let title = |ops| {
            find(ops, "job-name")
                .or_else(|| find(ops, "document-name"))
                .and_then(Attr::as_text)
                .unwrap_or("Untitled")
                .to_string()
        };

        match r.code {
            op::VALIDATE_JOB => {
                let (_, ignored) = job_settings(r)?;
                Ok(with_ignored(ignored, None))
            }
            op::PRINT_JOB | op::CREATE_JOB => {
                let (work, ignored) = job_settings(r)?;
                let work = Work::Pages { settings: work.0, copies: work.1 };
                let mut job = self.queue.create(&title(ops), user, work).map_err(refused)?;
                if r.code == op::PRINT_JOB {
                    self.queue.receive(job.id, body).map_err(refused)?;
                    job = self.queue.job(job.id).unwrap_or(job);
                }
                crate::log!("job {}: {:?}", job.id, job.work);
                Ok(with_ignored(ignored, Some(self.job_attrs(http, &job, user, &Wanted::job_status()))))
            }
            op::SEND_DOCUMENT => {
                let job = self.find_job(ops, path)?;
                own(&job, user)?;
                if find(ops, "last-document").and_then(Attr::as_bool).is_none() {
                    return no(status::BAD_REQUEST, "Missing required last-document attribute.");
                }
                check_format(ops)?;
                if job.state != JobState::Incoming {
                    // An empty last document only ends the job.
                    let mut one = [0];
                    if matches!(body.read(&mut one), Ok(0)) {
                        return done(ipp::JOB, self.job_attrs(http, &job, user, &Wanted::job_status()));
                    }
                    return no(status::NOT_POSSIBLE, "The job has its document already.");
                }
                self.queue.receive(job.id, body).map_err(refused)?;
                let job = self.queue.job(job.id).unwrap_or(job);
                done(ipp::JOB, self.job_attrs(http, &job, user, &Wanted::job_status()))
            }
            op::CLOSE_JOB => {
                let job = self.find_job(ops, path)?;
                own(&job, user)?;
                Ok((status::OK, vec![]))
            }
            op::CANCEL_JOB => {
                let job = self.find_job(ops, path)?;
                own(&job, user)?;
                if !self.queue.cancel(job.id) {
                    return no(status::NOT_POSSIBLE, "The job is already finished.");
                }
                Ok((status::OK, vec![]))
            }
            op::CANCEL_MY_JOBS => {
                let ids = find(ops, "job-ids").map(|a| a.values.clone());
                for j in self.queue.jobs() {
                    let listed = ids.as_ref().is_none_or(|v| v.contains(&Value::Int(tag::INTEGER, j.id)));
                    if j.user == user && listed {
                        self.queue.cancel(j.id);
                    }
                }
                Ok((status::OK, vec![]))
            }
            op::GET_JOB_ATTRIBUTES => {
                let job = self.find_job(ops, path)?;
                done(ipp::JOB, self.job_attrs(http, &job, user, &Wanted::from(ops, &["all"])))
            }
            op::GET_JOBS => self.get_jobs(http, ops, user),
            op::GET_PRINTER_ATTRIBUTES => {
                let wanted = Wanted::from(ops, &["all"]);
                done(ipp::PRINTER, self.printer_attrs(http, &wanted))
            }
            _ => no(status::OPERATION_NOT_SUPPORTED, "Operation not supported."),
        }
    }

    fn find_job(&self, ops: &[Attr], path: &str) -> Result<Job, (u16, String)> {
        let id = find(ops, "job-id").and_then(Attr::as_int).or_else(|| job_number(path));
        match id.map(|id| self.queue.job(id)) {
            Some(Some(job)) => Ok(job),
            Some(None) => no(status::NOT_FOUND, "There is no such job."),
            None => no(status::BAD_REQUEST, "Missing job-id."),
        }
    }

    fn get_jobs(&self, http: &Request, ops: &[Attr], user: &str) -> Answer {
        let which = find(ops, "which-jobs").and_then(Attr::as_text).unwrap_or("not-completed");
        let mut jobs = self.queue.jobs();
        match which {
            "not-completed" => jobs.retain(|j| !j.state.finished()),
            "completed" => jobs.retain(|j| j.state.finished()),
            "all" => {}
            _ => {
                let bad = vec![Attr::keywords("which-jobs", &[which])];
                return Ok((status::VALUES_NOT_SUPPORTED, vec![(ipp::UNSUPPORTED, bad)]));
            }
        }
        if find(ops, "my-jobs").and_then(Attr::as_bool) == Some(true) {
            jobs.retain(|j| j.user == user);
        }
        if let Some(first) = find(ops, "first-job-id").and_then(Attr::as_int) {
            jobs.retain(|j| j.id >= first);
        }
        // Finished jobs: the newest first.
        if which == "completed" {
            jobs.reverse();
        }
        if let Some(limit) = find(ops, "limit").and_then(Attr::as_int) {
            jobs.truncate(limit.max(1) as usize);
        }
        let wanted = Wanted::from(ops, &["job-id", "job-uri"]);
        let groups = jobs.iter().map(|j| (ipp::JOB, self.job_attrs(http, j, user, &wanted)));
        Ok((status::OK, groups.collect()))
    }

    fn job_attrs(&self, http: &Request, j: &Job, user: &str, wanted: &Wanted) -> Vec<Attr> {
        let reason = match j.state {
            JobState::Incoming => "job-incoming",
            JobState::Pending => "none",
            JobState::Printing if j.canceling() => "processing-to-stop-point",
            JobState::Printing => "job-printing",
            JobState::Canceled => "job-canceled-by-user",
            JobState::Aborted => "aborted-by-system",
            JobState::Completed => "job-completed-successfully",
        };
        let printer = format!("ipp://{}/ipp/print", http.host);
        let mut a = vec![
            Attr::int("job-id", j.id),
            Attr::text(tag::URI, "job-uri", &format!("{printer}/{}", j.id)),
            Attr::text(tag::URI, "job-printer-uri", &printer),
            Attr::enums("job-state", &[j.state as i32]),
            Attr::keywords("job-state-reasons", &[reason]),
            Attr::text(tag::TEXT, "job-state-message", &j.message),
            Attr::int("job-impressions-completed", j.pages),
            Attr::int("job-media-sheets-completed", j.pages),
            Attr::int("job-k-octets", (j.bytes / 1024) as i32),
            Attr::int("job-printer-up-time", self.queue.now().up),
        ];
        // As in CUPS: only the owner sees whose job it is and its name.
        if j.user == user {
            a.push(Attr::text(tag::NAME, "job-name", &j.name));
            a.push(Attr::text(tag::NAME, "job-originating-user-name", &j.user));
        }
        for (name, when) in
            [("creation", Some(j.created)), ("processing", j.started), ("completed", j.ended)]
        {
            let (time, day) = (format!("time-at-{name}"), format!("date-time-at-{name}"));
            match when {
                Some(w) => a.extend([Attr::int(&time, w.up), date(&day, w.date)]),
                None => a.extend([Attr::no_value(&time), Attr::no_value(&day)]),
            }
        }
        a.retain(|a| wanted.has(&a.name, "job-description"));
        a
    }

    fn printer_attrs(&self, http: &Request, wanted: &Wanted) -> Vec<Attr> {
        let mut a = job_template();
        a.retain(|a| wanted.has(&a.name, "job-template"));
        let (printer, changed) = self.queue.printer();
        let mut d = self.printer_description(http, printer, changed);
        d.retain(|a| wanted.has(&a.name, "printer-description"));
        a.append(&mut d);
        // Long, so only for those who ask for it by name.
        if wanted.names.iter().any(|n| n == "media-col-database") {
            let all = SIZES.iter().map(|&s| media_col(s, None)).collect();
            a.push(Attr::new("media-col-database", all));
        }
        a
    }

    fn printer_description(&self, http: &Request, printer: Printer, changed: When) -> Vec<Attr> {
        let host = http.host.rsplit_once(':').map_or(http.host.as_str(), |h| h.0);
        let web = format!("http://{host}:{}", self.web_port);
        let now = self.queue.now();
        let waiting: Vec<Job> = self.queue.jobs().into_iter().filter(|j| !j.state.finished()).collect();
        let printing = waiting.iter().any(|j| j.state == JobState::Printing);
        let (reason, text) = match printer {
            Printer::Fine => ("none", if printing { "Printing." } else { "Ready." }),
            Printer::Offline => ("offline-report", "The printer is off or not connected."),
            Printer::NoPaper => ("media-empty-error", "The printer has no paper."),
            Printer::Error => ("other-error", "The printer reports an error."),
        };
        let id = format!(
            "MFG:EPSON;MDL:L130 Series;CLS:PRINTER;DES:{MODEL};CMD:URF,PWGRaster;URF:{};",
            URF.join(",")
        );
        vec![
            Attr::text(tag::CHARSET, "charset-configured", "utf-8"),
            Attr::texts(tag::CHARSET, "charset-supported", &["us-ascii", "utf-8"]),
            Attr::yes_no("color-supported", true),
            Attr::keywords("compression-supported", &["none"]),
            Attr::text(tag::MIME, "document-format-default", "application/octet-stream"),
            Attr::texts(tag::MIME, "document-format-supported", &FORMATS),
            Attr::text(tag::MIME, "document-format-preferred", "image/urf"),
            Attr::text(tag::LANGUAGE, "generated-natural-language-supported", "en"),
            Attr::keywords("ipp-features-supported", &["airprint-1.7"]),
            Attr::keywords("ipp-versions-supported", &["1.1", "2.0"]),
            Attr::yes_no("job-ids-supported", true),
            Attr::new("job-k-octets-supported", vec![Value::Range(0, 2 << 20)]),
            Attr::int("multiple-operation-time-out", 300),
            Attr::keywords("multiple-operation-time-out-action", &["abort-job"]),
            Attr::yes_no("multiple-document-jobs-supported", false),
            Attr::text(tag::LANGUAGE, "natural-language-configured", "en"),
            Attr::enums("operations-supported", &op::ALL),
            Attr::keywords("pdl-override-supported", &["attempted"]),
            Attr::keywords(
                "job-creation-attributes-supported",
                &["copies", "document-name", "ipp-attribute-fidelity", "job-name", "media", "media-col",
                  "print-color-mode", "print-content-optimize", "print-quality", "printer-resolution",
                  "sides"],
            ),
            Attr::keywords(
                "media-col-supported",
                &["media-size", "media-type", "media-top-margin", "media-bottom-margin",
                  "media-left-margin", "media-right-margin"],
            ),
            Attr::keywords(
                "printer-get-attributes-supported",
                &["document-format"],
            ),
            Attr::new("pwg-raster-document-resolution-supported", vec![Value::Dpi(360, 360)]),
            Attr::keywords("pwg-raster-document-sheet-back", &["normal"]),
            Attr::keywords("pwg-raster-document-type-supported", &["sgray_8", "srgb_8"]),
            // 1, as CUPS says when it does not know the speed.
            Attr::int("pages-per-minute", 1),
            Attr::int("pages-per-minute-color", 1),
            // No job-presets-supported: with it, Macs leave out all their own presets (black
            // and white, color, photo) and do not show these either.
            Attr::keywords("urf-supported", &URF),
            Attr::keywords("which-jobs-supported", &["completed", "not-completed", "all"]),
            Attr::text(tag::TEXT, "printer-device-id", &id),
            Attr::text(tag::NAME, "printer-dns-sd-name", &self.name),
            Attr::text(tag::NAME, "printer-name", "EPSON_L130_Series"),
            Attr::text(tag::TEXT, "printer-info", &self.name),
            Attr::text(tag::TEXT, "printer-location", ""),
            Attr::new("printer-geo-location", vec![Value::Raw(tag::UNKNOWN, Vec::new())]),
            Attr::keywords("printer-kind", &["document", "envelope", "photo", "postcard"]),
            Attr::text(tag::TEXT, "printer-make-and-model", MODEL),
            // Without these two, the supply level in the Mac's print window keeps loading.
            Attr::text(tag::URI, "printer-more-info", &format!("{web}/")),
            Attr::text(tag::URI, "printer-supply-info-uri", &format!("{web}/")),
            // The Mac takes its picture of the printer from here when the printer is added.
            Attr::text(tag::URI, "printer-icons", &format!("{web}/icon.png")),
            // The Mac shows its supply text only for a printer that lists its inks. The L130
            // does not know its levels (it says 105 for each): -2 is "unknown" (RFC 3805).
            Attr::texts(tag::NAME, "marker-names", &["Black ink", "Cyan ink", "Magenta ink", "Yellow ink"]),
            Attr::texts(tag::NAME, "marker-colors", &["#000000", "#00FFFF", "#FF00FF", "#FFFF00"]),
            Attr::keywords("marker-types", &["ink"; 4]),
            Attr::new("marker-low-levels", vec![Value::Int(tag::INTEGER, 15); 4]),
            Attr::new("marker-high-levels", vec![Value::Int(tag::INTEGER, 100); 4]),
            Attr::new("marker-levels", vec![Value::Int(tag::INTEGER, -2); 4]),
            Attr::text(tag::TEXT, "printer-organization", ""),
            Attr::text(tag::TEXT, "printer-organizational-unit", ""),
            Attr::text(tag::URI, "printer-strings-uri", &format!("{web}/en.strings")),
            Attr::text(tag::LANGUAGE, "printer-strings-languages-supported", "en"),
            Attr::text(tag::URI, "printer-uuid", &format!("urn:uuid:{}", self.uuid)),
            Attr::text(tag::URI, "printer-uri-supported", &format!("ipp://{}/ipp/print", http.host)),
            Attr::text(tag::KEYWORD, "uri-authentication-supported", "requesting-user-name"),
            Attr::text(tag::KEYWORD, "uri-security-supported", "none"),
            Attr::yes_no("printer-is-accepting-jobs", true),
            Attr::int("queued-job-count", waiting.len() as i32),
            // Idle, printing, or stopped.
            Attr::enums(
                "printer-state",
                &[if printer != Printer::Fine { 5 } else if printing { 4 } else { 3 }],
            ),
            Attr::keywords("printer-state-reasons", &[reason]),
            Attr::text(tag::TEXT, "printer-state-message", text),
            Attr::int("printer-state-change-time", changed.up),
            date("printer-state-change-date-time", changed.date),
            Attr::int("printer-config-change-time", 1),
            date("printer-config-change-date-time", now.date.saturating_sub(now.up as u64 - 1)),
            date("printer-current-time", now.date),
            Attr::int("printer-up-time", now.up),
        ]
    }
}

/// The names of the paper types for people, in the form Macs read.
pub fn strings() -> String {
    MEDIA.iter().map(|m| format!("\"media-type.{}\" = \"{}\";\n", m.ipp, m.text)).collect()
}

fn size_col(s: (&str, i32, i32)) -> Value {
    Value::Col(vec![Attr::int("x-dimension", s.1), Attr::int("y-dimension", s.2)])
}

fn media_col(s: (&str, i32, i32), kind: Option<&str>) -> Value {
    let mut c = vec![Attr::new("media-size", vec![size_col(s)])];
    for side in ["top", "bottom", "left", "right"] {
        c.push(Attr::int(&format!("media-{side}-margin"), MARGIN));
    }
    if let Some(k) = kind {
        c.push(Attr::keywords("media-type", &[k]));
    }
    Value::Col(c)
}

/// What can be chosen for a job.
fn job_template() -> Vec<Attr> {
    let types: Vec<&str> = MEDIA.iter().map(|m| m.ipp).collect();
    let names: Vec<&str> = SIZES.iter().map(|s| s.0).collect();
    let a4 = || media_col(SIZES[0], Some(types[0]));
    let mut a = vec![
        Attr::int("copies-default", 1),
        Attr::new("copies-supported", vec![Value::Range(1, MAX_COPIES)]),
        Attr::enums("finishings-default", &[3]),
        Attr::enums("finishings-supported", &[3]),
        Attr::keywords("media-default", &names[..1]),
        Attr::keywords("media-supported", &names),
        Attr::keywords("media-ready", &names[..1]),
        Attr::new("media-col-default", vec![a4()]),
        Attr::new("media-col-ready", vec![a4()]),
        Attr::new("media-size-supported", SIZES.iter().map(|&s| size_col(s)).collect()),
        Attr::keywords("media-type-supported", &types),
        Attr::enums("orientation-requested-default", &[3]),
        Attr::enums("orientation-requested-supported", &[3]),
        // Face up: the Mac then sends the last page first.
        Attr::keywords("output-bin-default", &["face-up"]),
        Attr::keywords("output-bin-supported", &["face-up"]),
        Attr::keywords("print-color-mode-default", &["color"]),
        Attr::keywords("print-color-mode-supported", &["auto", "color", "monochrome"]),
        Attr::keywords("print-content-optimize-default", &["auto"]),
        Attr::keywords(
            "print-content-optimize-supported",
            &["auto", "graphic", "photo", "text", "text-and-graphic"],
        ),
        Attr::enums("print-quality-default", &[4]),
        Attr::enums("print-quality-supported", &[3, 4, 5]),
        Attr::new("printer-resolution-default", vec![Value::Dpi(360, 360)]),
        Attr::new("printer-resolution-supported", vec![Value::Dpi(360, 360)]),
        Attr::keywords("sides-default", &["one-sided"]),
        Attr::keywords("sides-supported", &["one-sided"]),
    ];
    for side in ["bottom", "left", "right", "top"] {
        a.push(Attr::int(&format!("media-{side}-margin-supported"), MARGIN));
    }
    a
}

/// The attributes the client asked for.
struct Wanted {
    names: Vec<String>,
}

impl Wanted {
    fn from(ops: &[Attr], otherwise: &[&str]) -> Wanted {
        let asked = find(ops, "requested-attributes").map(|a| {
            a.values.iter().filter_map(|v| match v {
                Value::Text(_, t) => Some(t.clone()),
                _ => None,
            })
        });
        Wanted {
            names: match asked {
                Some(a) => a.collect(),
                None => otherwise.iter().map(|s| s.to_string()).collect(),
            },
        }
    }
    /// What the answer to a new job has.
    fn job_status() -> Wanted {
        let names = ["job-id", "job-uri", "job-state", "job-state-reasons", "job-state-message"];
        Wanted { names: names.map(String::from).to_vec() }
    }
    fn has(&self, name: &str, group: &str) -> bool {
        self.names.iter().any(|n| n == name || n == group || n == "all")
    }
}

fn own(job: &Job, user: &str) -> Result<(), (u16, String)> {
    if job.user != user {
        return no(status::NOT_AUTHORIZED, "This is someone else's job.");
    }
    Ok(())
}

fn refused(r: Refused) -> (u16, String) {
    match r {
        Refused::Format => {
            (status::FORMAT_NOT_SUPPORTED, "The document is not URF or PWG raster.".into())
        }
        Refused::Busy => (status::BUSY, "Too many jobs are waiting.".into()),
        Refused::TooLarge => (status::TOO_LARGE, "The document is too large.".into()),
        Refused::Failed(e) => (status::INTERNAL_ERROR, format!("Can't take the document: {e}")),
    }
}

fn with_ignored(ignored: Vec<Attr>, job: Option<Vec<Attr>>) -> (u16, Vec<(u8, Vec<Attr>)>) {
    let mut groups = Vec::new();
    let mut code = status::OK;
    if let Some(j) = job {
        groups.push((ipp::JOB, j));
    }
    if !ignored.is_empty() {
        code = status::OK_IGNORED;
        groups.push((ipp::UNSUPPORTED, ignored));
    }
    (code, groups)
}

fn check_format(ops: &[Attr]) -> Result<(), (u16, String)> {
    if let Some(c) = find(ops, "compression").and_then(Attr::as_text) {
        if c != "none" {
            return no(status::COMPRESSION_NOT_SUPPORTED, "Compression is not supported.");
        }
    }
    if let Some(f) = find(ops, "document-format").and_then(Attr::as_text) {
        if !FORMATS.contains(&f) {
            return no(status::FORMAT_NOT_SUPPORTED, &format!("{f} is not supported."));
        }
    }
    Ok(())
}

/// Settings and copies for a new job, and the attributes we can't do.
fn job_settings(r: &Message) -> Result<((Settings, u32), Vec<Attr>), (u16, String)> {
    let ops = r.group(ipp::OPERATION);
    check_format(ops)?;
    let mut ignored = Vec::new();
    let mut s = Settings {
        quality: "Standard".into(),
        media: MEDIA[0].gutenprint.into(),
        image: "TextGraphics".into(),
        gray: false,
    };
    let mut copies = 1;
    let mut photo = false;
    for a in r.group(ipp::JOB) {
        let known = match (a.name.as_str(), &a.values[..]) {
            ("copies", [Value::Int(_, n)]) if (1..=MAX_COPIES).contains(n) => {
                copies = *n as u32;
                true
            }
            // What the old print server used.
            ("print-quality", [Value::Int(_, n @ 3..=5)]) => {
                s.quality = ["Draft", "Standard", "Photo"][*n as usize - 3].into();
                photo |= *n == 5;
                true
            }
            ("print-color-mode", [Value::Text(_, m)]) => {
                s.gray = m == "monochrome";
                ["auto", "color", "monochrome"].contains(&m.as_str())
            }
            ("print-content-optimize", [Value::Text(_, m)]) => {
                photo |= m == "photo";
                ["auto", "graphic", "photo", "text", "text-and-graphic"].contains(&m.as_str())
            }
            ("media-col", [Value::Col(c)]) => match find(c, "media-type").and_then(Attr::as_text) {
                None => true,
                Some(t) => match gutenprint_media(t) {
                    Some(g) => {
                        s.media = g.into();
                        true
                    }
                    None => t == "auto",
                },
            },
            // The page image has its own size: these change nothing.
            ("media", [Value::Text(..)]) => true,
            ("sides", [Value::Text(_, v)]) => v == "one-sided",
            ("copies" | "print-quality" | "media-col" | "media" | "print-color-mode" | "sides", _) => false,
            _ => true,
        };
        if !known {
            ignored.push(a.clone());
        }
    }
    if photo {
        s.image = "Photo".into();
    }
    if !ignored.is_empty() && find(ops, "ipp-attribute-fidelity").and_then(Attr::as_bool) == Some(true) {
        return no(status::VALUES_NOT_SUPPORTED, "Some of the job's settings are not supported.");
    }
    Ok(((s, copies), ignored))
}
