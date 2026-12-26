//! Format-blind scans over any bytes: printable ASCII strings, UTF-16LE
//! strings, zlib streams found by their header, and the identifier-like
//! tokens a hash dictionary is built from. Pure functions; the only crate
//! used is `flate2` (zlib).

use std::io::Read as _;

/// Which encoding a found string was in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Encoding {
    Ascii,
    Utf16le,
}

impl Encoding {
    pub fn label(self) -> &'static str {
        match self {
            Encoding::Ascii => "ascii",
            Encoding::Utf16le => "utf16le",
        }
    }
}

/// A string found at `offset` (bytes, inside the slice scanned).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub offset: usize,
    pub encoding: Encoding,
    pub text: String,
}

fn printable(b: u8) -> bool {
    (0x20..0x7f).contains(&b) || b == b'\t'
}

/// Runs of at least `min` printable ASCII bytes (tab included).
pub fn ascii_strings(bytes: &[u8], min: usize) -> Vec<Found> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, &b) in bytes.iter().chain(std::iter::once(&0)).enumerate() {
        if i < bytes.len() && printable(b) {
            start.get_or_insert(i);
        } else if let Some(s) = start.take() {
            if i - s >= min {
                out.push(Found {
                    offset: s,
                    encoding: Encoding::Ascii,
                    text: String::from_utf8_lossy(&bytes[s..i]).into_owned(),
                });
            }
        }
    }
    out
}

/// A UTF-16 unit that counts as text: printable Latin-1 and the general
/// punctuation block (curly quotes, dashes, ellipsis), line breaks and tabs.
fn text_unit(u: u16) -> bool {
    matches!(u, 0x09 | 0x0a | 0x0d | 0x20..=0x7e | 0xa0..=0xff | 0x2010..=0x2027 | 0x2122)
}

/// Runs of at least `min` text units of UTF-16LE at either byte alignment.
/// A run must hold at least one ASCII letter, so that runs of padding or
/// numbers do not count.
pub fn utf16_strings(bytes: &[u8], min: usize) -> Vec<Found> {
    let mut out = Vec::new();
    for align in 0..2 {
        let mut run: Vec<u16> = Vec::new();
        let mut start = align;
        let mut i = align;
        loop {
            let unit = (i + 1 < bytes.len()).then(|| u16::from_le_bytes([bytes[i], bytes[i + 1]]));
            match unit {
                Some(u) if text_unit(u) => {
                    if run.is_empty() {
                        start = i;
                    }
                    run.push(u);
                }
                _ => {
                    if run.len() >= min
                        && run
                            .iter()
                            .any(|&u| (u as u8).is_ascii_alphabetic() && u < 0x80)
                    {
                        out.push(Found {
                            offset: start,
                            encoding: Encoding::Utf16le,
                            text: String::from_utf16_lossy(&run),
                        });
                    }
                    run.clear();
                    if unit.is_none() {
                        break;
                    }
                }
            }
            i += 2;
        }
    }
    out.sort_by_key(|f| f.offset);
    out
}

/// A zlib stream found inside the bytes and what it inflates to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZlibStream {
    /// Where its two header bytes are.
    pub offset: usize,
    /// How many compressed bytes it took (header and Adler-32 included).
    pub compressed: usize,
    pub data: Vec<u8>,
}

/// Whether two bytes are a zlib header: deflate, window up to 32 KiB, no
/// preset dictionary, check bits right.
pub fn zlib_header(cmf: u8, flg: u8) -> bool {
    cmf & 0x0f == 8
        && cmf >> 4 <= 7
        && flg & 0x20 == 0
        && (u16::from(cmf) << 8 | u16::from(flg)) % 31 == 0
}

/// Every zlib stream that inflates cleanly (its Adler-32 checked by the
/// decoder) to at least `min_out` bytes. Found streams are skipped over;
/// at most `max_out` bytes are inflated from one stream.
pub fn zlib_streams(bytes: &[u8], min_out: usize, max_out: usize) -> Vec<ZlibStream> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if zlib_header(bytes[i], bytes[i + 1]) {
            if let Some((data, used)) = inflate(&bytes[i..], max_out) {
                if data.len() >= min_out {
                    out.push(ZlibStream {
                        offset: i,
                        compressed: used,
                        data,
                    });
                    i += used.max(1);
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// Inflates one zlib stream from the start of `bytes`: the data and the
/// bytes read, or None when it is not a whole valid stream.
pub fn inflate(bytes: &[u8], max_out: usize) -> Option<(Vec<u8>, usize)> {
    let mut d = flate2::bufread::ZlibDecoder::new(bytes);
    let mut data = Vec::new();
    let read = (&mut d)
        .take(max_out as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    if read > max_out {
        return None;
    }
    let used = d.total_in() as usize;
    Some((data, used))
}

/// Deflates bytes into a zlib stream (for tests and fixtures).
pub fn deflate(bytes: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    e.write_all(bytes).expect("writing to a Vec");
    e.finish().expect("writing to a Vec")
}

/// Identifier-like tokens of a printable string, for a hash dictionary:
/// maximal runs of `[A-Za-z0-9_.:-]` and the whole string itself (ids with
/// spaces exist). A run whose first one to three characters may be a
/// length or a tag byte that happened to be printable also gives the
/// tails without them (`lV;1D2_A1_x` → `D2_A1_x`).
pub fn id_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let s = s.trim();
    if (3..=96).contains(&s.len()) {
        out.push(s.to_string());
    }
    let id_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '-');
    for tok in s.split(|c: char| !id_char(c)) {
        if tok.len() < 3 {
            continue;
        }
        for cut in 0..=3.min(tok.len() - 3) {
            out.push(tok[cut..].to_string());
        }
    }
    out.sort();
    out.dedup();
    out
}
