//! Turns pages into the L130's commands with libgutenprint. Does the same calls
//! in the same order as Gutenprint's own CUPS filter
//! (src/cups/rastertogutenprint.c), with the settings our l130.ppd had.

use crate::raster::{Page, Raster};
use std::ffi::{c_char, c_int, c_void, CString};
use std::io::{self, Read, Write};
use std::ptr;
use std::sync::Once;

#[repr(C)]
struct Vars {
    _private: [u8; 0],
}
#[repr(C)]
struct Printer {
    _private: [u8; 0],
}

/// stp_image_t: how Gutenprint asks for the page.
#[repr(C)]
struct Image {
    init: extern "C" fn(*mut Image),
    reset: Option<extern "C" fn(*mut Image)>,
    width: extern "C" fn(*mut Image) -> c_int,
    height: extern "C" fn(*mut Image) -> c_int,
    get_row: extern "C" fn(*mut Image, *mut u8, usize, c_int) -> c_int,
    get_appname: extern "C" fn(*mut Image) -> *const c_char,
    conclude: extern "C" fn(*mut Image),
    rep: *mut c_void,
}

type Out = extern "C" fn(*mut c_void, *const c_char, usize);

#[link(name = "gutenprint")]
extern "C" {
    fn stp_init() -> c_int;
    fn stp_set_global_errfunc(f: Out);
    fn stp_set_global_dbgfunc(f: Out);
    fn stp_vars_create() -> *mut Vars;
    fn stp_vars_create_copy(v: *const Vars) -> *mut Vars;
    fn stp_vars_destroy(v: *mut Vars);
    fn stp_set_outfunc(v: *mut Vars, f: Out);
    fn stp_set_outdata(v: *mut Vars, data: *mut c_void);
    fn stp_get_printer_by_driver(name: *const c_char) -> *const Printer;
    fn stp_set_printer_defaults(v: *mut Vars, p: *const Printer);
    fn stp_printer_get_defaults(p: *const Printer) -> *const Vars;
    fn stp_merge_printvars(v: *mut Vars, defaults: *const Vars);
    fn stp_set_string_parameter(v: *mut Vars, name: *const c_char, value: *const c_char);
    fn stp_set_float_parameter(v: *mut Vars, name: *const c_char, value: f64);
    fn stp_set_int_parameter(v: *mut Vars, name: *const c_char, value: c_int);
    fn stp_set_boolean_parameter(v: *mut Vars, name: *const c_char, value: c_int);
    fn stp_set_page_width(v: *mut Vars, value: f64);
    fn stp_set_page_height(v: *mut Vars, value: f64);
    fn stp_get_imageable_area(
        v: *const Vars,
        left: *mut f64,
        right: *mut f64,
        bottom: *mut f64,
        top: *mut f64,
    );
    fn stp_set_left(v: *mut Vars, value: f64);
    fn stp_set_top(v: *mut Vars, value: f64);
    fn stp_set_width(v: *mut Vars, value: f64);
    fn stp_set_height(v: *mut Vars, value: f64);
    fn stp_start_job(v: *const Vars, image: *mut Image) -> c_int;
    fn stp_print(v: *const Vars, image: *mut Image) -> c_int;
    fn stp_end_job(v: *const Vars, image: *mut Image) -> c_int;
}

/// What the person chose for the job, as Gutenprint's names.
#[derive(Clone, Debug)]
pub struct Settings {
    /// Draft, Standard, Photo, ...
    pub quality: String,
    /// Plain, Photo, GlossyPhoto, Matte, ...
    pub media: String,
    /// TextGraphics, Photo, ...
    pub image: String,
    /// Print in black ink only, also when the page has colors.
    pub gray: bool,
}

/// Gutenprint's paper sizes for the L130, in points (1/72 inch).
const SIZES: [(&str, usize, usize); 18] = [
    ("Letter", 612, 792),
    ("Legal", 612, 1008),
    ("Executive", 522, 756),
    ("Postcard", 283, 416),
    ("w288h432", 288, 432),
    ("w360h504", 360, 504),
    ("c8x10", 576, 720),
    ("Statement", 396, 612),
    ("A4", 595, 842),
    ("A5", 420, 595),
    ("A6", 297, 420),
    ("ISOB5", 498, 708),
    ("B5", 518, 727),
    ("C5", 459, 649),
    ("C6", 323, 459),
    ("DL", 311, 623),
    ("w283h425", 283, 425),
    ("COM10", 297, 684),
];

/// The page's paper: a named size when one is at most 2 points off.
fn paper(page: &Page) -> (Option<&'static str>, usize, usize) {
    let w = (page.width * 72 + page.dpi[0] / 2) / page.dpi[0];
    let h = (page.height * 72 + page.dpi[1] / 2) / page.dpi[1];
    SIZES
        .iter()
        .map(|&(name, sw, sh)| (w.abs_diff(sw).max(h.abs_diff(sh)), name, sw, sh))
        .filter(|s| s.0 <= 2)
        .min()
        .map_or((None, w, h), |(_, name, sw, sh)| (Some(name), sw, sh))
}

/// What the callbacks need: the page being read and where the output goes.
struct Work<'a> {
    rows: &'a mut dyn FnMut(&mut dyn FnMut(&[u8])) -> io::Result<bool>,
    row: usize,
    /// Bytes cut off on the left (the margin), and pixels per row after it.
    skip: usize,
    width: usize,
    height: usize,
    /// The page has colors, but black ink only was asked for.
    to_gray: bool,
    error: Option<io::Error>,
}

struct Output<'a> {
    out: &'a mut dyn Write,
    error: Option<io::Error>,
}

extern "C" fn write_out(data: *mut c_void, buf: *const c_char, len: usize) {
    // SAFETY: `data` is the Output set in `print`, alive while it runs.
    let o = unsafe { &mut *(data as *mut Output) };
    let bytes = unsafe { std::slice::from_raw_parts(buf as *const u8, len) };
    if o.error.is_none() {
        o.error = o.out.write_all(bytes).err();
    }
}

extern "C" fn message(_: *mut c_void, buf: *const c_char, len: usize) {
    let bytes = unsafe { std::slice::from_raw_parts(buf as *const u8, len) };
    eprint!("gutenprint: {}", String::from_utf8_lossy(bytes));
}

struct Pair<'a, 'b> {
    work: Work<'a>,
    output: *const Output<'b>,
}

fn pair<'x>(image: *mut Image) -> &'x mut Pair<'x, 'x> {
    // SAFETY: `rep` is the Pair set in `print`, alive while Gutenprint runs.
    unsafe { &mut *((*image).rep as *mut Pair) }
}

extern "C" fn nothing(_: *mut Image) {}
extern "C" fn image_width(image: *mut Image) -> c_int {
    pair(image).work.width as c_int
}
extern "C" fn image_height(image: *mut Image) -> c_int {
    pair(image).work.height as c_int
}
extern "C" fn app_name(_: *mut Image) -> *const c_char {
    c"l130-app".as_ptr()
}

const OK: c_int = 0;
const ABORT: c_int = 1;

extern "C" fn get_row(image: *mut Image, data: *mut u8, limit: usize, row: c_int) -> c_int {
    let p = pair(image);
    // The printer is gone: stop making the page.
    if unsafe { (*p.output).error.is_some() } || p.work.error.is_some() {
        return ABORT;
    }
    let w = &mut p.work;
    let data = unsafe { std::slice::from_raw_parts_mut(data, limit) };
    // Gutenprint may leave out rows, but never goes back.
    while w.row <= row as usize {
        let (skip, to_gray) = (w.skip, w.to_gray);
        let got = (w.rows)(&mut |line| copy_row(line, skip, to_gray, data));
        match got {
            Ok(true) => w.row += 1,
            Ok(false) => {
                data.fill(0xff);
                break;
            }
            Err(e) => {
                w.error = Some(e);
                return ABORT;
            }
        }
    }
    OK
}

/// The part of the row between the margins; white where the page is narrower.
fn copy_row(line: &[u8], skip: usize, to_gray: bool, data: &mut [u8]) {
    let line = &line[skip.min(line.len())..];
    if to_gray {
        let mut pixels = line.chunks_exact(3);
        for d in data.iter_mut() {
            // sRGB's own weights.
            *d = pixels.next().map_or(0xff, |p| {
                ((p[0] as u32 * 2126 + p[1] as u32 * 7152 + p[2] as u32 * 722 + 5000) / 10000) as u8
            });
        }
    } else {
        let n = line.len().min(data.len());
        data[..n].copy_from_slice(&line[..n]);
        data[n..].fill(0xff);
    }
}

/// A Gutenprint settings object that is freed by itself.
struct Set(*mut Vars);

impl Set {
    fn text(&self, name: &str, value: &str) {
        let (n, v) = (CString::new(name).unwrap(), CString::new(value).unwrap_or_default());
        unsafe { stp_set_string_parameter(self.0, n.as_ptr(), v.as_ptr()) }
    }
    fn int(&self, name: &str, value: i32) {
        let n = CString::new(name).unwrap();
        unsafe { stp_set_int_parameter(self.0, n.as_ptr(), value) }
    }
    fn yes_no(&self, name: &str, value: bool) {
        let n = CString::new(name).unwrap();
        unsafe { stp_set_boolean_parameter(self.0, n.as_ptr(), value as c_int) }
    }
}

impl Drop for Set {
    fn drop(&mut self) {
        unsafe { stp_vars_destroy(self.0) }
    }
}

/// Print all pages of `input` to `out`. `page_done` is called after each page.
/// Returns the number of pages.
pub fn print<R: Read>(
    input: &mut Raster<R>,
    settings: &Settings,
    out: &mut dyn Write,
    page_done: &mut dyn FnMut(usize),
) -> io::Result<usize> {
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        stp_set_global_errfunc(message);
        stp_set_global_dbgfunc(message);
        stp_init();
    });
    let printer = unsafe { stp_get_printer_by_driver(c"escp2-l130".as_ptr()) };
    if printer.is_null() {
        return Err(io::Error::other("Gutenprint has no L130 driver (its data files are missing?)"));
    }

    let mut output = Output { out, error: None };
    let output: *mut Output = &mut output;
    let defaults = Set(unsafe { stp_vars_create() });
    unsafe {
        stp_set_outfunc(defaults.0, write_out);
        stp_set_outdata(defaults.0, output as *mut c_void);
        stp_set_printer_defaults(defaults.0, printer);
        stp_set_float_parameter(defaults.0, c"AppGamma".as_ptr(), 1.0);
    }
    defaults.text("Quality", &settings.quality);
    defaults.text("MediaType", &settings.media);
    defaults.text("ImageType", &settings.image);
    defaults.text("Resolution", "None");
    defaults.text("ChannelBitDepth", "8");
    defaults.text("JobMode", "Job");
    defaults.yes_no("FullBleed", false);

    let mut pages = 0;
    // The last page's settings: also needed to end the job.
    let mut last: Option<Set> = None;
    let mut result = Ok(());
    loop {
        let page = match input.next_page() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(e) => {
                result = Err(e);
                break;
            }
        };
        let set = Set(unsafe { stp_vars_create_copy(defaults.0) });
        let gray = page.gray || settings.gray;
        set.text("PrintingMode", if gray { "BW" } else { "Color" });
        set.text("InputImageType", if gray { "Whitescale" } else { "RGB" });
        let (name, w, h) = paper(&page);
        if let Some(name) = name {
            set.text("PageSize", name);
        }
        let (mut left, mut right, mut bottom, mut top) = (0.0, 0.0, 0.0, 0.0);
        unsafe {
            stp_set_page_width(set.0, w as f64);
            stp_set_page_height(set.0, h as f64);
            stp_get_imageable_area(set.0, &mut left, &mut right, &mut bottom, &mut top);
            stp_set_left(set.0, left);
            stp_set_top(set.0, top);
            stp_set_width(set.0, right - left);
            stp_set_height(set.0, bottom - top);
            stp_merge_printvars(set.0, stp_printer_get_defaults(printer));
        }
        set.yes_no("Collate", false);
        set.int("NumCopies", 1);
        set.int("PageNumber", pages as i32);

        let pixels = |points: f64, dpi: usize| (points * dpi as f64 / 72.0) as usize;
        let skip_rows = pixels(top.max(0.0), page.dpi[1]);
        let mut skipped = 0;
        let mut rows = |take: &mut dyn FnMut(&[u8])| -> io::Result<bool> {
            while skipped < skip_rows {
                input.next_row()?;
                skipped += 1;
            }
            Ok(input.next_row()?.map(|r| take(r)).is_some())
        };
        let mut p = Pair {
            work: Work {
                rows: &mut rows,
                row: 0,
                skip: pixels(left.max(0.0), page.dpi[0]) * page.pixel_bytes(),
                width: pixels(right - left, page.dpi[0]),
                height: pixels(bottom - top, page.dpi[1]),
                to_gray: gray && !page.gray,
                error: None,
            },
            output,
        };
        let mut image = Image {
            init: nothing,
            reset: None,
            width: image_width,
            height: image_height,
            get_row,
            get_appname: app_name,
            conclude: nothing,
            rep: &mut p as *mut Pair as *mut c_void,
        };
        let printed = unsafe {
            if last.is_none() {
                stp_start_job(set.0, &mut image);
            }
            stp_print(set.0, &mut image)
        };
        last = Some(set);
        if let Some(e) = p.work.error {
            result = Err(e);
            break;
        }
        if printed == 0 || unsafe { (*output).error.is_some() } {
            result = Err(io::Error::other("Gutenprint could not print the page"));
            break;
        }
        pages += 1;
        page_done(pages);
    }
    if let Some(set) = &last {
        // Ends the job on the printer too, so a broken file doesn't leave half
        // a page in it. No image is asked for here.
        let mut image = Image {
            init: nothing,
            reset: None,
            width: image_width,
            height: image_height,
            get_row,
            get_appname: app_name,
            conclude: nothing,
            rep: ptr::null_mut(),
        };
        unsafe { stp_end_job(set.0, &mut image) };
    }
    if let Some(e) = unsafe { (*output).error.take() } {
        return Err(e);
    }
    result.map(|()| pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_paper() {
        let page = |width, height| Page { width, height, dpi: [360, 360], gray: false };
        assert_eq!(paper(&page(2976, 4209)), (Some("A4"), 595, 842));
        assert_eq!(paper(&page(1440, 2160)), (Some("w288h432"), 288, 432));
        assert_eq!(paper(&page(1417, 2126)), (Some("w283h425"), 283, 425));
        assert_eq!(paper(&page(1000, 1000)), (None, 200, 200));
    }

    #[test]
    fn cuts_the_margin() {
        let mut out = [0; 6];
        copy_row(&[1, 1, 1, 2, 2, 2, 3, 3, 3], 3, false, &mut out);
        assert_eq!(out, [2, 2, 2, 3, 3, 3]);
        copy_row(&[1, 1, 1, 2, 2, 2], 3, false, &mut out);
        assert_eq!(out, [2, 2, 2, 255, 255, 255]);
        let mut out = [0; 3];
        copy_row(&[0, 0, 0, 255, 255, 255], 0, true, &mut out);
        assert_eq!(out, [0, 255, 255]);
    }
}
