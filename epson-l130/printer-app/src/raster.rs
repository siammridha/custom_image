//! Reads the page images that Macs and iPhones (URF) and Android phones (PWG)
//! send. Both hold the same packed rows; only the headers differ. Written
//! after CUPS's cups/raster-stream.c.

use std::io::{self, Read};

/// One page. `gray` pages have 1 byte per pixel, the others 3 (RGB).
#[derive(Clone, Debug, PartialEq)]
pub struct Page {
    pub width: usize,
    pub height: usize,
    pub dpi: [usize; 2],
    pub gray: bool,
}

impl Page {
    pub fn pixel_bytes(&self) -> usize {
        if self.gray { 1 } else { 3 }
    }
    fn row_bytes(&self) -> usize {
        self.width * self.pixel_bytes()
    }
}

enum Kind {
    Urf,
    Pwg,
}

pub struct Raster<R> {
    input: R,
    kind: Kind,
    page: Option<Page>,
    /// The current row, and how many more times it is used.
    row: Vec<u8>,
    repeat: usize,
    rows_left: usize,
}

fn bad(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

fn word(b: &[u8], at: usize) -> usize {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize
}

/// Bigger than any page the L130 takes (Legal at 1440 dpi), so a bad header
/// can't use up the memory.
const MAX_SIDE: usize = 24_000;

impl<R: Read> Raster<R> {
    pub fn open(mut input: R) -> io::Result<Self> {
        let mut sync = [0; 4];
        input.read_exact(&mut sync)?;
        let kind = match &sync {
            b"UNIR" => {
                // "UNIRAST", a zero and the number of pages. The number can be
                // wrong (0 or -1), so it isn't used.
                let mut rest = [0; 8];
                input.read_exact(&mut rest)?;
                if &rest[..4] != b"AST\0" {
                    return Err(bad("not a URF file"));
                }
                Kind::Urf
            }
            b"RaS2" => Kind::Pwg,
            _ => return Err(bad("not a URF or PWG file")),
        };
        Ok(Raster { input, kind, page: None, row: Vec::new(), repeat: 0, rows_left: 0 })
    }

    /// The next page, or None at the end. Rows of the last page that were not
    /// read are skipped.
    pub fn next_page(&mut self) -> io::Result<Option<Page>> {
        while self.next_row()?.is_some() {}
        let size = match self.kind {
            Kind::Urf => 32,
            Kind::Pwg => 1796,
        };
        let mut header = Vec::with_capacity(size);
        self.input.by_ref().take(size as u64).read_to_end(&mut header)?;
        if header.is_empty() {
            return Ok(None);
        }
        if header.len() < size {
            return Err(bad("the file ends inside a page header"));
        }
        let page = match self.kind {
            Kind::Urf => urf_page(&header)?,
            Kind::Pwg => pwg_page(&header)?,
        };
        if page.width == 0 || page.height == 0 || page.width > MAX_SIDE || page.height > MAX_SIDE {
            return Err(bad("wrong page size"));
        }
        if page.dpi.iter().any(|d| !(72..=2880).contains(d)) {
            return Err(bad("wrong resolution"));
        }
        self.row = vec![0; page.row_bytes()];
        self.rows_left = page.height;
        self.repeat = 0;
        self.page = Some(page.clone());
        Ok(Some(page))
    }

    /// The next row of this page, or None after the last one.
    pub fn next_row(&mut self) -> io::Result<Option<&[u8]>> {
        if self.rows_left == 0 {
            return Ok(None);
        }
        if self.repeat == 0 {
            self.unpack()?;
        }
        self.repeat -= 1;
        self.rows_left -= 1;
        Ok(Some(&self.row))
    }

    fn byte(&mut self) -> io::Result<usize> {
        let mut b = [0];
        self.input.read_exact(&mut b)?;
        Ok(b[0] as usize)
    }

    fn unpack(&mut self) -> io::Result<()> {
        let pixel = self.page.as_ref().map_or(1, Page::pixel_bytes);
        self.repeat = self.byte()? + 1;
        let len = self.row.len();
        let mut at = 0;
        while at < len {
            match self.byte()? {
                // The rest of the row is white.
                128 => {
                    self.row[at..].fill(0xff);
                    at = len;
                }
                n if n > 128 => {
                    let end = len.min(at + (257 - n) * pixel);
                    self.input.read_exact(&mut self.row[at..end])?;
                    at = end;
                }
                n => {
                    let end = len.min(at + (n + 1) * pixel);
                    self.input.read_exact(&mut self.row[at..at + pixel])?;
                    for i in at + pixel..end {
                        self.row[i] = self.row[i - pixel];
                    }
                    at = end;
                }
            }
        }
        Ok(())
    }
}

fn urf_page(h: &[u8]) -> io::Result<Page> {
    let gray = match (h[0], h[1]) {
        // Bits per pixel, color space: 0 sGray, 1 sRGB, 4 gray, 5 RGB.
        (8, 0 | 4) => true,
        (24, 1 | 5) => false,
        _ => return Err(bad("the page is not 8-bit gray or RGB")),
    };
    let dpi = word(h, 20);
    Ok(Page { width: word(h, 12), height: word(h, 16), dpi: [dpi, dpi], gray })
}

fn pwg_page(h: &[u8]) -> io::Result<Page> {
    let gray = match (word(h, 388), word(h, 400)) {
        // Bits per pixel, color space: 0 gray, 18 sGray, 1 RGB, 19 sRGB.
        (8, 0 | 18) => true,
        (24, 1 | 19) => false,
        _ => return Err(bad("the page is not 8-bit gray or RGB")),
    };
    let page = Page {
        width: word(h, 372),
        height: word(h, 376),
        dpi: [word(h, 276), word(h, 280)],
        gray,
    };
    if word(h, 392) != page.row_bytes() || word(h, 396) != 0 {
        return Err(bad("wrong row length"));
    }
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urf(width: u32, height: u32, bits: u8, space: u8, rows: &[u8]) -> Vec<u8> {
        let mut f = b"UNIRAST\0\0\0\0\x01".to_vec();
        let mut h = [0u8; 32];
        h[0] = bits;
        h[1] = space;
        h[12..16].copy_from_slice(&width.to_be_bytes());
        h[16..20].copy_from_slice(&height.to_be_bytes());
        h[20..24].copy_from_slice(&360u32.to_be_bytes());
        f.extend(h);
        f.extend(rows);
        f
    }

    #[test]
    fn unpacks_rows() {
        // Row 1 twice: 2 equal pixels, 2 different ones. Row 3: 1 pixel, then white.
        let rows = [1, 1, 9, 8, 7, 255, 1, 2, 3, 4, 5, 6, 0, 0, 5, 5, 5, 128];
        let mut r = Raster::open(io::Cursor::new(urf(4, 3, 24, 1, &rows))).unwrap();
        let page = r.next_page().unwrap().unwrap();
        assert_eq!((page.width, page.height, page.gray, page.dpi), (4, 3, false, [360, 360]));
        let first = [9, 8, 7, 9, 8, 7, 1, 2, 3, 4, 5, 6];
        assert_eq!(r.next_row().unwrap().unwrap(), first);
        assert_eq!(r.next_row().unwrap().unwrap(), first);
        let mut last = [255; 12];
        last[..3].fill(5);
        assert_eq!(r.next_row().unwrap().unwrap(), last);
        assert!(r.next_row().unwrap().is_none());
        assert!(r.next_page().unwrap().is_none());
    }

    #[test]
    fn refuses_bad_files() {
        assert!(Raster::open(&b"%PDF-1.4"[..]).is_err());
        let open = |f: Vec<u8>| Raster::open(io::Cursor::new(f)).unwrap().next_page();
        assert!(open(urf(0, 3, 24, 1, &[])).is_err());
        assert!(open(urf(u32::MAX, 3, 24, 1, &[])).is_err());
        assert!(open(urf(4, 3, 32, 6, &[])).is_err());
        // Cut off inside the rows.
        let mut r = Raster::open(io::Cursor::new(urf(4, 3, 8, 0, &[0, 3]))).unwrap();
        r.next_page().unwrap();
        assert!(r.next_row().is_err());
    }
}
