//! IPP messages: reading and writing (RFC 8010). Checked against CUPS's
//! cups/ipp.c.

use std::io::{self, Read};

/// Group tags.
pub const OPERATION: u8 = 1;
pub const JOB: u8 = 2;
pub const END: u8 = 3;
pub const PRINTER: u8 = 4;
pub const UNSUPPORTED: u8 = 5;

/// Value tags.
pub mod tag {
    pub const UNKNOWN: u8 = 0x12;
    pub const NO_VALUE: u8 = 0x13;
    pub const INTEGER: u8 = 0x21;
    pub const BOOLEAN: u8 = 0x22;
    pub const ENUM: u8 = 0x23;
    pub const DATE: u8 = 0x31;
    pub const RESOLUTION: u8 = 0x32;
    pub const RANGE: u8 = 0x33;
    pub const COLLECTION: u8 = 0x34;
    pub const TEXT_LANG: u8 = 0x35;
    pub const NAME_LANG: u8 = 0x36;
    pub const END_COLLECTION: u8 = 0x37;
    pub const TEXT: u8 = 0x41;
    pub const NAME: u8 = 0x42;
    pub const KEYWORD: u8 = 0x44;
    pub const URI: u8 = 0x45;
    pub const CHARSET: u8 = 0x47;
    pub const LANGUAGE: u8 = 0x48;
    pub const MIME: u8 = 0x49;
    pub const MEMBER: u8 = 0x4a;
}

/// Answers.
pub mod status {
    pub const OK: u16 = 0;
    pub const OK_IGNORED: u16 = 1;
    pub const BAD_REQUEST: u16 = 0x400;
    pub const NOT_AUTHORIZED: u16 = 0x403;
    pub const NOT_POSSIBLE: u16 = 0x404;
    pub const NOT_FOUND: u16 = 0x406;
    pub const TOO_LARGE: u16 = 0x408;
    pub const FORMAT_NOT_SUPPORTED: u16 = 0x40a;
    pub const VALUES_NOT_SUPPORTED: u16 = 0x40b;
    pub const CHARSET_NOT_SUPPORTED: u16 = 0x40d;
    pub const COMPRESSION_NOT_SUPPORTED: u16 = 0x40f;
    pub const INTERNAL_ERROR: u16 = 0x500;
    pub const OPERATION_NOT_SUPPORTED: u16 = 0x501;
    pub const VERSION_NOT_SUPPORTED: u16 = 0x503;
    pub const BUSY: u16 = 0x507;
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Tag (integer or enum) and value.
    Int(u8, i32),
    Bool(bool),
    /// Tag (keyword, name, URI, ...) and text.
    Text(u8, String),
    Range(i32, i32),
    /// Dots per inch.
    Dpi(i32, i32),
    Col(Vec<Attr>),
    /// Anything else, as it came (also "no value" and "unsupported").
    Raw(u8, Vec<u8>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attr {
    pub name: String,
    pub values: Vec<Value>,
}

impl Attr {
    pub fn new(name: &str, values: Vec<Value>) -> Attr {
        Attr { name: name.into(), values }
    }
    pub fn int(name: &str, v: i32) -> Attr {
        Attr::new(name, vec![Value::Int(tag::INTEGER, v)])
    }
    pub fn enums(name: &str, v: &[i32]) -> Attr {
        Attr::new(name, v.iter().map(|&v| Value::Int(tag::ENUM, v)).collect())
    }
    pub fn yes_no(name: &str, v: bool) -> Attr {
        Attr::new(name, vec![Value::Bool(v)])
    }
    pub fn text(tag: u8, name: &str, v: &str) -> Attr {
        Attr::texts(tag, name, &[v])
    }
    pub fn texts<S: AsRef<str>>(tag: u8, name: &str, v: &[S]) -> Attr {
        Attr::new(name, v.iter().map(|v| Value::Text(tag, v.as_ref().into())).collect())
    }
    pub fn keywords<S: AsRef<str>>(name: &str, v: &[S]) -> Attr {
        Attr::texts(tag::KEYWORD, name, v)
    }
    pub fn no_value(name: &str) -> Attr {
        Attr::new(name, vec![Value::Raw(tag::NO_VALUE, Vec::new())])
    }

    pub fn as_int(&self) -> Option<i32> {
        match self.values.first() {
            Some(Value::Int(_, v)) => Some(*v),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self.values.first() {
            Some(Value::Bool(v)) => Some(*v),
            _ => None,
        }
    }
    pub fn as_text(&self) -> Option<&str> {
        match self.values.first() {
            Some(Value::Text(_, v)) => Some(v),
            _ => None,
        }
    }
}

pub fn find<'a>(attrs: &'a [Attr], name: &str) -> Option<&'a Attr> {
    attrs.iter().find(|a| a.name == name)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub version: [u8; 2],
    /// The operation in a request, the status in an answer.
    pub code: u16,
    pub id: u32,
    pub groups: Vec<(u8, Vec<Attr>)>,
}

/// A request can't use more memory than this for its attributes.
const MAX_BYTES: u64 = 256 * 1024;
const MAX_DEPTH: usize = 8;

fn bad(text: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, text)
}

impl Message {
    /// The attributes of the first group of this kind.
    pub fn group(&self, kind: u8) -> &[Attr] {
        self.groups.iter().find(|g| g.0 == kind).map_or(&[], |g| &g.1)
    }

    /// Reads up to the end of the attributes. The document, if any, is what
    /// comes after it in `input`.
    pub fn read(input: &mut dyn Read) -> io::Result<Message> {
        let mut r = Reader { input: input.take(MAX_BYTES) };
        let version = [r.byte()?, r.byte()?];
        let code = r.short()?;
        let id = r.int()? as u32;
        let mut m = Message { version, code, id, groups: Vec::new() };
        loop {
            let t = r.byte()?;
            if t == END {
                return Ok(m);
            }
            if t < 0x10 {
                m.groups.push((t, Vec::new()));
                continue;
            }
            let name = r.text()?;
            let value = r.value(t, 0)?;
            let group = &mut m.groups.last_mut().ok_or_else(|| bad("a value before a group"))?.1;
            if !name.is_empty() {
                group.push(Attr { name, values: vec![value] });
            } else {
                group.last_mut().ok_or_else(|| bad("a value without a name"))?.values.push(value);
            }
        }
    }

    pub fn write(&self) -> Vec<u8> {
        let mut out = self.version.to_vec();
        out.extend(self.code.to_be_bytes());
        out.extend(self.id.to_be_bytes());
        for (kind, attrs) in &self.groups {
            out.push(*kind);
            for a in attrs {
                for (i, v) in a.values.iter().enumerate() {
                    put(&mut out, if i == 0 { &a.name } else { "" }, v);
                }
            }
        }
        out.push(END);
        out
    }
}

struct Reader<'a> {
    input: io::Take<&'a mut dyn Read>,
}

impl Reader<'_> {
    fn byte(&mut self) -> io::Result<u8> {
        let mut b = [0];
        self.input.read_exact(&mut b)?;
        Ok(b[0])
    }
    fn short(&mut self) -> io::Result<u16> {
        Ok(u16::from_be_bytes([self.byte()?, self.byte()?]))
    }
    fn int(&mut self) -> io::Result<i32> {
        let mut b = [0; 4];
        self.input.read_exact(&mut b)?;
        Ok(i32::from_be_bytes(b))
    }
    fn bytes(&mut self) -> io::Result<Vec<u8>> {
        let len = self.short()?;
        if len > 0x7fff {
            return Err(bad("a value is too long"));
        }
        let mut b = vec![0; len as usize];
        self.input.read_exact(&mut b)?;
        Ok(b)
    }
    fn text(&mut self) -> io::Result<String> {
        Ok(String::from_utf8_lossy(&self.bytes()?).into_owned())
    }

    /// The value after its tag and name.
    fn value(&mut self, t: u8, depth: usize) -> io::Result<Value> {
        let b = self.bytes()?;
        let int = |at: usize| i32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        Ok(match (t, b.len()) {
            (tag::INTEGER | tag::ENUM, 4) => Value::Int(t, int(0)),
            (tag::BOOLEAN, 1) => Value::Bool(b[0] != 0),
            (tag::RANGE, 8) => Value::Range(int(0), int(4)),
            // 3 is dots per inch, 4 per cm (then kept as it came).
            (tag::RESOLUTION, 9) if b[8] == 3 => Value::Dpi(int(0), int(4)),
            (tag::INTEGER | tag::ENUM | tag::BOOLEAN | tag::RANGE, _) => {
                return Err(bad("a value has the wrong length"))
            }
            (tag::COLLECTION, _) => self.collection(depth)?,
            // The text after the language: the language isn't used.
            (tag::TEXT_LANG | tag::NAME_LANG, _) => {
                let mut rest = &b[..];
                let mut part = || -> Option<&[u8]> {
                    let len = u16::from_be_bytes([*rest.first()?, *rest.get(1)?]) as usize;
                    let p = rest.get(2..2 + len)?;
                    rest = &rest[2 + len..];
                    Some(p)
                };
                part();
                let text = part().ok_or_else(|| bad("wrong text with language"))?;
                let t = if t == tag::TEXT_LANG { tag::TEXT } else { tag::NAME };
                Value::Text(t, String::from_utf8_lossy(text).into_owned())
            }
            (0x40..=0x5f, _) => Value::Text(t, String::from_utf8_lossy(&b).into_owned()),
            _ => Value::Raw(t, b),
        })
    }

    fn collection(&mut self, depth: usize) -> io::Result<Value> {
        if depth >= MAX_DEPTH {
            return Err(bad("too many collections in each other"));
        }
        let mut attrs: Vec<Attr> = Vec::new();
        loop {
            let t = self.byte()?;
            if t < 0x10 {
                return Err(bad("a group inside a collection"));
            }
            self.bytes()?; // The name: always empty here.
            match t {
                tag::END_COLLECTION => {
                    self.bytes()?;
                    attrs.retain(|a| !a.values.is_empty());
                    return Ok(Value::Col(attrs));
                }
                tag::MEMBER => attrs.push(Attr { name: self.text()?, values: Vec::new() }),
                _ => {
                    let v = self.value(t, depth + 1)?;
                    attrs.last_mut().ok_or_else(|| bad("a member without a name"))?.values.push(v);
                }
            }
        }
    }
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    let b = &b[..b.len().min(0x7fff)];
    out.extend((b.len() as u16).to_be_bytes());
    out.extend(b);
}

fn put(out: &mut Vec<u8>, name: &str, v: &Value) {
    let t = match v {
        Value::Int(t, _) | Value::Text(t, _) | Value::Raw(t, _) => *t,
        Value::Bool(_) => tag::BOOLEAN,
        Value::Range(..) => tag::RANGE,
        Value::Dpi(..) => tag::RESOLUTION,
        Value::Col(_) => tag::COLLECTION,
    };
    out.push(t);
    put_bytes(out, name.as_bytes());
    match v {
        Value::Int(_, v) => put_bytes(out, &v.to_be_bytes()),
        Value::Text(_, v) => put_bytes(out, v.as_bytes()),
        Value::Raw(_, v) => put_bytes(out, v),
        Value::Bool(v) => put_bytes(out, &[*v as u8]),
        Value::Range(a, b) => put_bytes(out, &[a.to_be_bytes(), b.to_be_bytes()].concat()),
        Value::Dpi(a, b) => {
            put_bytes(out, &[&a.to_be_bytes()[..], &b.to_be_bytes()[..], &[3]].concat())
        }
        Value::Col(attrs) => {
            put_bytes(out, b"");
            for a in attrs {
                out.push(tag::MEMBER);
                put_bytes(out, b"");
                put_bytes(out, a.name.as_bytes());
                for v in &a.values {
                    put(out, "", v);
                }
            }
            out.push(tag::END_COLLECTION);
            put_bytes(out, b"");
            put_bytes(out, b"");
        }
    }
}

/// A date value (RFC 2579), in UTC, from seconds since 1970.
pub fn date(name: &str, seconds: u64) -> Attr {
    // Days to a date: Howard Hinnant's civil_from_days.
    let (days, s) = (seconds / 86400 + 719_468, seconds % 86400);
    let era = days / 146_097;
    let doe = days % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + (month <= 2) as u64;
    let mut b = (year as u16).to_be_bytes().to_vec();
    b.extend([month, day, s / 3600, s / 60 % 60, s % 60, 0].map(|v| v as u8));
    b.extend(b"+\0\0");
    Attr::new(name, vec![Value::Raw(tag::DATE, b)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message() -> Message {
        let size = vec![Attr::int("x-dimension", 21000), Attr::int("y-dimension", 29700)];
        Message {
            version: [2, 0],
            code: 2,
            id: 7,
            groups: vec![
                (OPERATION, vec![Attr::text(tag::CHARSET, "attributes-charset", "utf-8")]),
                (
                    JOB,
                    vec![
                        Attr::enums("print-quality-supported", &[3, 4, 5]),
                        Attr::new(
                            "media-col",
                            vec![Value::Col(vec![
                                Attr::new("media-size", vec![Value::Col(size)]),
                                Attr::keywords("media-type", &["stationery"]),
                            ])],
                        ),
                        Attr::new("copies-supported", vec![Value::Range(1, 99)]),
                        Attr::new("dpi", vec![Value::Dpi(360, 360)]),
                        Attr::yes_no("x", true),
                        Attr::no_value("y"),
                    ],
                ),
            ],
        }
    }

    #[test]
    fn writes_and_reads() {
        let mut bytes = message().write();
        bytes.extend(b"document");
        let mut input = &bytes[..];
        assert_eq!(Message::read(&mut input).unwrap(), message());
        assert_eq!(input, b"document");
    }

    #[test]
    fn broken_messages_are_errors() {
        let bytes = message().write();
        for n in 0..bytes.len() {
            assert!(Message::read(&mut &bytes[..n]).is_err());
        }
        // Collections in each other without end.
        let mut deep = bytes[..9].to_vec();
        for _ in 0..1000 {
            deep.extend([0x34, 0, 0, 0, 0, 0x4a, 0, 0, 0, 1, b'a']);
        }
        assert!(Message::read(&mut &deep[..]).is_err());
        // Any changed byte: an error or another message, never a crash.
        for i in 0..bytes.len() {
            for v in [0, 1, 0x34, 0x37, 0x4a, 0x7f, 0xff] {
                let mut b = bytes.clone();
                b[i] = v;
                let _ = Message::read(&mut &b[..]);
            }
        }
    }

    #[test]
    fn makes_dates() {
        let Value::Raw(_, b) = date("d", 1_798_329_845).values.remove(0) else { panic!() };
        // 2026-12-27 00:04:05 UTC
        assert_eq!(b, [7, 234, 12, 27, 0, 4, 5, 0, b'+', 0, 0]);
    }
}
