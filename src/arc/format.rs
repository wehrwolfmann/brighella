//! The byte formats `arc` reads, as pure functions over byte slices: no
//! files, no output, nothing from the rest of Brighella. Every reader
//! returns what it found or a [`FormatError`] that says where it stopped.
//!
//! * the `A2.0` archive (and the older variant without the magic): a table
//!   of named entries ([`parse_archive`]);
//! * a RenderWare Studio stream: top-level chunks of 12-byte headers
//!   ([`walk_chunks`]) — the embedded asset (`0x716`, [`parse_asset`]), the
//!   entity (`0x704`, [`parse_entity`]) and the stream header (`0x71c`,
//!   [`parse_stream_header`]);
//! * the string database (`.sdb`): 31-bit hashes of text ids and UTF-16LE
//!   texts ([`parse_sdb`], [`text_hash`]).
//!
//! The layouts are described field by field in `docs/arc.md`.

use std::fmt;

/// Where a reader stopped and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatError {
    /// Byte offset inside the slice that was read.
    pub offset: usize,
    /// What was wrong there.
    pub what: String,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "at byte {:#x}: {}", self.offset, self.what)
    }
}

impl std::error::Error for FormatError {}

fn err<T>(offset: usize, what: impl Into<String>) -> Result<T, FormatError> {
    Err(FormatError {
        offset,
        what: what.into(),
    })
}

/// A little-endian `u32` at `at`, if the slice is long enough.
pub fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let b = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn need_u32(data: &[u8], at: usize, what: &str) -> Result<u32, FormatError> {
    match u32_at(data, at) {
        Some(v) => Ok(v),
        None => err(at, format!("the data ends before {what}")),
    }
}

/// Bytes up to the first NUL (or the end), as text; bytes that are not
/// UTF-8 are replaced.
pub fn c_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

// ---------------------------------------------------------------- archive

/// The magic of the newer archive layout.
pub const ARC_MAGIC: &[u8; 4] = b"A2.0";

/// Which layout an archive has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// `A2.0` magic, a 20-byte header, entry offsets from the start of the file.
    V2,
    /// No magic, a 16-byte header, entry offsets from the start of the data.
    V1,
}

impl Layout {
    /// The name shown in listings.
    pub fn label(self) -> &'static str {
        match self {
            Layout::V2 => "A2.0",
            Layout::V1 => "A1 (no magic)",
        }
    }
}

/// One named entry of an archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Its place in the entry table, from 0.
    pub index: usize,
    /// Its name from the name table.
    pub name: String,
    /// Where its bytes start, from the start of the file.
    pub offset: usize,
    /// How many bytes it has.
    pub size: usize,
    /// The fourth word of its table row (0 in every archive seen).
    pub flags: u32,
}

impl Entry {
    /// Its bytes inside the archive's bytes.
    pub fn bytes<'a>(&self, archive: &'a [u8]) -> &'a [u8] {
        &archive[self.offset..self.offset + self.size]
    }
}

/// An archive's table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archive {
    pub layout: Layout,
    /// Where the entry data starts (the header's field).
    pub data_start: usize,
    /// Where the name table is and how long it is.
    pub names_at: usize,
    pub names_len: usize,
    pub entries: Vec<Entry>,
}

/// Reads the archive table: the `A2.0` layout when the magic is there,
/// else the older layout, which is accepted only when every field agrees
/// (the table fits before the data, every entry and the name table lie
/// inside the file and every name offset points into the name table).
pub fn parse_archive(data: &[u8]) -> Result<Archive, FormatError> {
    let (layout, base) = if data.starts_with(ARC_MAGIC) {
        (Layout::V2, 4)
    } else {
        (Layout::V1, 0)
    };
    let count = need_u32(data, base, "the entry count")? as usize;
    let data_start = need_u32(data, base + 4, "the data offset")? as usize;
    let names_at = need_u32(data, base + 8, "the name table offset")? as usize;
    let names_len = need_u32(data, base + 12, "the name table length")? as usize;
    let table = base + 16;
    let table_end = count
        .checked_mul(16)
        .and_then(|n| n.checked_add(table))
        .filter(|&e| e <= data.len());
    let Some(table_end) = table_end else {
        return err(
            base,
            format!("{count} entries do not fit in {} bytes", data.len()),
        );
    };
    if table_end > data_start || data_start > data.len() {
        return err(
            base + 4,
            format!("the data offset {data_start:#x} is not after the table ({table_end:#x})"),
        );
    }
    if names_at
        .checked_add(names_len)
        .is_none_or(|e| e > data.len())
    {
        return err(
            base + 8,
            format!("the name table ({names_at:#x}+{names_len}) is outside the file"),
        );
    }
    let names = &data[names_at..names_at + names_len];
    let mut entries = Vec::with_capacity(count);
    for index in 0..count {
        let row = table + index * 16;
        let name_off = need_u32(data, row, "an entry")? as usize;
        let off = need_u32(data, row + 4, "an entry")? as usize;
        let size = need_u32(data, row + 8, "an entry")? as usize;
        let flags = need_u32(data, row + 12, "an entry")?;
        let offset = match layout {
            Layout::V2 => off,
            Layout::V1 => data_start.saturating_add(off),
        };
        if name_off >= names.len() {
            return err(
                row,
                format!("entry {index}: its name offset {name_off:#x} is outside the name table"),
            );
        }
        if offset.checked_add(size).is_none_or(|e| e > data.len()) {
            return err(
                row + 4,
                format!("entry {index}: {offset:#x}+{size} is outside the file"),
            );
        }
        let name = c_string(&names[name_off..]);
        if name.is_empty() {
            return err(row, format!("entry {index} has an empty name"));
        }
        entries.push(Entry {
            index,
            name,
            offset,
            size,
            flags,
        });
    }
    Ok(Archive {
        layout,
        data_start,
        names_at,
        names_len,
        entries,
    })
}

/// Builds an `A2.0` archive from named blobs (in this order; offsets
/// aligned to 32 bytes, as in the archives seen). The inverse of
/// [`parse_archive`]: tests and fixtures use it.
pub fn build_archive(files: &[(&str, &[u8])], layout: Layout) -> Vec<u8> {
    let base = if layout == Layout::V2 { 4 } else { 0 };
    let table_end = base + 16 + files.len() * 16;
    let align = |n: usize| n.div_ceil(32) * 32;
    let data_start = if layout == Layout::V2 {
        align(table_end)
    } else {
        table_end
    };
    let mut names = Vec::new();
    let mut rows = Vec::new();
    let mut body = Vec::new();
    for (name, bytes) in files {
        let at = body.len();
        rows.push((names.len() as u32, at, bytes.len() as u32));
        names.extend_from_slice(name.as_bytes());
        names.push(0);
        body.extend_from_slice(bytes);
        body.resize(align(body.len()), 0);
    }
    let names_at = data_start + body.len();
    let mut out = Vec::new();
    if layout == Layout::V2 {
        out.extend_from_slice(ARC_MAGIC);
    }
    for v in [files.len(), data_start, names_at, names.len()] {
        out.extend_from_slice(&(v as u32).to_le_bytes());
    }
    for (name_off, at, size) in rows {
        let off = if layout == Layout::V2 {
            data_start + at
        } else {
            at
        };
        for v in [name_off, off as u32, size, 0] {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out.resize(data_start, 0);
    out.extend_from_slice(&body);
    out.extend_from_slice(&names);
    out
}

// ---------------------------------------------------------------- what an entry is

/// What an entry's bytes are.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// A string database ([`parse_sdb`]).
    StringDb,
    /// A RenderWare Studio stream ([`walk_chunks`]).
    Stream,
    /// A bare RenderWare binary stream (a chunk with a 3.x library id).
    RwBinary,
    Xml,
    Jpeg,
    Png,
    /// UTF-16LE text without a byte-order mark.
    Utf16Text,
    /// Plain text (printable ASCII and line breaks).
    Text,
    Unknown,
}

impl Kind {
    /// The name shown in listings and in JSON.
    pub fn label(self) -> &'static str {
        match self {
            Kind::StringDb => "string-db",
            Kind::Stream => "rw-stream",
            Kind::RwBinary => "rw-binary",
            Kind::Xml => "xml",
            Kind::Jpeg => "jpeg",
            Kind::Png => "png",
            Kind::Utf16Text => "utf16-text",
            Kind::Text => "text",
            Kind::Unknown => "unknown",
        }
    }
}

/// Tells what an entry is from its bytes (the name only breaks ties: a
/// `.sdb` that does not parse is `unknown`, never a string database).
pub fn detect_kind(name: &str, bytes: &[u8]) -> Kind {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Kind::Jpeg;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Kind::Png;
    }
    if parse_sdb(bytes).is_ok() && (name.to_ascii_lowercase().ends_with(".sdb") || bytes.len() > 64)
    {
        return Kind::StringDb;
    }
    if !bytes.is_empty() && walk_chunks(bytes).is_ok() {
        return Kind::Stream;
    }
    if is_rw_binary(bytes) {
        return Kind::RwBinary;
    }
    let head = &bytes[..bytes.len().min(512)];
    let trimmed: &[u8] = {
        let start = head
            .iter()
            .position(|b| !b.is_ascii_whitespace())
            .unwrap_or(head.len());
        &head[start..]
    };
    if trimmed.starts_with(b"<")
        && head
            .iter()
            .all(|&b| b == b'\t' || b == b'\n' || b == b'\r' || (0x20..0x7f).contains(&b))
    {
        return Kind::Xml;
    }
    if head.len() >= 8
        && head.chunks_exact(2).all(|p| {
            p[1] == 0
                && (p[0] == 0 || p[0] >= 0x20 || p[0] == b'\n' || p[0] == b'\r' || p[0] == b'\t')
        })
    {
        return Kind::Utf16Text;
    }
    if !head.is_empty()
        && head
            .iter()
            .all(|&b| b == b'\t' || b == b'\n' || b == b'\r' || (0x20..0x7f).contains(&b))
    {
        return Kind::Text;
    }
    Kind::Unknown
}

// ---------------------------------------------------------------- RenderWare

/// The library id of the RenderWare Studio stream chunks seen (3.x, PSP).
pub const STUDIO_LIBRARY: u32 = 0x1802_ffff;

/// Stream chunk types `arc` knows.
pub const CHUNK_ENTITY: u32 = 0x704;
pub const CHUNK_ASSET: u32 = 0x716;
pub const CHUNK_STREAM_HEADER: u32 = 0x71c;

/// A chunk header: type, payload size, library id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    /// Where its 12-byte header starts inside the slice walked.
    pub offset: usize,
    pub kind: u32,
    /// Payload bytes after the header.
    pub size: usize,
    pub library: u32,
}

impl Chunk {
    /// The payload inside the slice walked.
    pub fn payload<'a>(&self, bytes: &'a [u8]) -> &'a [u8] {
        &bytes[self.offset + 12..self.offset + 12 + self.size]
    }
}

/// A RenderWare library id: `0xVVVVffff`-style Studio ids and the 3.x
/// binary-stream ids (`(version << 16) | build`, version 0x0400–0x1fff).
fn plausible_library(id: u32) -> bool {
    id == STUDIO_LIBRARY || (0x0400..=0x1fff).contains(&(id >> 16))
}

/// Whether the bytes start with one RenderWare binary chunk that covers
/// them (texture dictionaries, clumps…: type below 0x1000).
pub fn is_rw_binary(bytes: &[u8]) -> bool {
    match (u32_at(bytes, 0), u32_at(bytes, 4), u32_at(bytes, 8)) {
        (Some(kind), Some(size), Some(lib)) => {
            kind < 0x1000
                && kind != 0
                && (size as usize)
                    .checked_add(12)
                    .is_some_and(|e| e <= bytes.len() && e + 32 > bytes.len())
                && (lib >> 16) >= 0x0400
                && (lib >> 16) <= 0x1fff
        }
        _ => false,
    }
}

/// Walks the top-level chunks of a stream. The whole slice must be chunks
/// back to back (a tail of less than 12 zero bytes is padding), every one
/// with a RenderWare library id.
pub fn walk_chunks(bytes: &[u8]) -> Result<Vec<Chunk>, FormatError> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes.len() - at < 12 {
            if bytes[at..].iter().all(|&b| b == 0) {
                break;
            }
            return err(at, "a tail shorter than a chunk header");
        }
        let kind = need_u32(bytes, at, "a chunk type")?;
        let size = need_u32(bytes, at + 4, "a chunk size")? as usize;
        let library = need_u32(bytes, at + 8, "a library id")?;
        if !plausible_library(library) || kind == 0 {
            return err(
                at,
                format!("chunk {kind:#x}: {library:#x} is not a RenderWare library id"),
            );
        }
        // Some chunks (type 0x1300 in later archives) count their size
        // from after the type word: 8 bytes more than their payload. Such a
        // size is taken when the usual end is no chunk boundary and the
        // shorter one is.
        let boundary = |end: usize| {
            end == bytes.len()
                || u32_at(bytes, end + 8).is_some_and(plausible_library)
                || (bytes.len() - end < 12 && bytes[end..].iter().all(|&b| b == 0))
        };
        let payload = if at + 12 + size <= bytes.len() && boundary(at + 12 + size) {
            size
        } else if size >= 8 && at + 4 + size <= bytes.len() && boundary(at + 4 + size) {
            size - 8
        } else if at + 12 + size > bytes.len() {
            return err(
                at,
                format!("chunk {kind:#x} of {size} bytes runs past the end"),
            );
        } else {
            size
        };
        out.push(Chunk {
            offset: at,
            kind,
            size: payload,
            library,
        });
        at += 12 + payload;
    }
    if out.is_empty() {
        return err(0, "no chunks");
    }
    Ok(out)
}

/// A length-prefixed string of the stream chunks: `u32 n`, then `n` bytes
/// (NUL-terminated, padded to 4 with 0xbf). Returns the text and the
/// offset after it.
pub fn studio_string(bytes: &[u8], at: usize) -> Result<(String, usize), FormatError> {
    let n = need_u32(bytes, at, "a string length")? as usize;
    let start = at + 4;
    match start.checked_add(n).filter(|&e| e <= bytes.len()) {
        Some(end) => Ok((c_string(&bytes[start..end]), end)),
        None => err(at, format!("a string of {n} bytes runs past the end")),
    }
}

/// The header of an embedded asset (chunk `0x716`) and where its data is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    /// The asset's own name (often empty).
    pub name: String,
    /// Its GUID as the 16 bytes stored.
    pub guid: [u8; 16],
    /// Its type, e.g. `rwID_TEXDICTIONARY`, `rwID_CONVERSATION`.
    pub asset_type: String,
    /// The source path it was built from.
    pub file_name: String,
    /// The fifth field: a string (dependencies; empty in the archives seen).
    pub depends: String,
    /// The word after it.
    pub flags: u32,
    /// The data inside the payload: start and length.
    pub data_at: usize,
    pub data_len: usize,
}

/// Formats a stored GUID the usual way (first three fields little-endian).
pub fn guid_text(g: &[u8; 16]) -> String {
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g[3], g[2], g[1], g[0], g[5], g[4], g[7], g[6], g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[15]
    )
}

/// Reads an embedded asset from a `0x716` payload.
pub fn parse_asset(payload: &[u8]) -> Result<Asset, FormatError> {
    let header_len = need_u32(payload, 0, "the asset header length")? as usize;
    let header_end = 4usize
        .checked_add(header_len)
        .filter(|&e| e + 4 <= payload.len());
    let Some(header_end) = header_end else {
        return err(
            0,
            format!("an asset header of {header_len} bytes runs past the payload"),
        );
    };
    let (name, at) = studio_string(payload, 4)?;
    let Some(g) = payload.get(at..at + 16) else {
        return err(at, "the data ends inside the GUID");
    };
    let mut guid = [0u8; 16];
    guid.copy_from_slice(g);
    let (asset_type, at) = studio_string(payload, at + 16)?;
    let (file_name, at) = studio_string(payload, at)?;
    let (depends, at) = studio_string(payload, at)?;
    let flags = need_u32(payload, at, "the asset flags")?;
    if at + 4 != header_end {
        return err(
            at,
            format!(
                "the asset header ends at {:#x}, its length says {header_end:#x}",
                at + 4
            ),
        );
    }
    let data_len = need_u32(payload, header_end, "the asset data length")? as usize;
    let data_at = header_end + 4;
    if data_at + data_len > payload.len() {
        return err(
            header_end,
            format!("asset data of {data_len} bytes runs past the payload"),
        );
    }
    Ok(Asset {
        name,
        guid,
        asset_type,
        file_name,
        depends,
        flags,
        data_at,
        data_len,
    })
}

/// One packet of an entity chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packet {
    /// The tag word: `0x20000000` class, `0x40000000` GUID, `0x80000000`
    /// behaviour, a small number an attribute's index.
    pub tag: u32,
    pub data: Vec<u8>,
}

/// An entity (chunk `0x704`): its class, GUID, behaviour and attributes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entity {
    pub class: String,
    pub guid: Option<[u8; 16]>,
    pub behaviour: String,
    /// The attribute packets in order (tag below `0x20000000`).
    pub attributes: Vec<Packet>,
}

pub const TAG_CLASS: u32 = 0x2000_0000;
pub const TAG_GUID: u32 = 0x4000_0000;
pub const TAG_BEHAVIOUR: u32 = 0x8000_0000;

/// Reads an entity from a `0x704` payload: `u32 0`, then packets
/// `u32 size` (with these 8 bytes), `u32 tag`, `size - 8` bytes.
pub fn parse_entity(payload: &[u8]) -> Result<Entity, FormatError> {
    let mut e = Entity::default();
    let mut at = 4;
    while at < payload.len() {
        let size = need_u32(payload, at, "a packet size")? as usize;
        // Zero bytes after the last packet are padding.
        if size == 0 && payload[at..].iter().all(|&b| b == 0) {
            break;
        }
        let tag = need_u32(payload, at + 4, "a packet tag")?;
        if size < 8 || at + size > payload.len() {
            return err(at, format!("a packet of {size} bytes does not fit"));
        }
        let data = &payload[at + 8..at + size];
        match tag {
            TAG_CLASS => e.class = c_string(data),
            TAG_BEHAVIOUR => e.behaviour = c_string(data),
            TAG_GUID if data.len() >= 16 => {
                let mut g = [0u8; 16];
                g.copy_from_slice(&data[..16]);
                e.guid = Some(g);
            }
            _ => e.attributes.push(Packet {
                tag,
                data: data.to_vec(),
            }),
        }
        at += size;
    }
    Ok(e)
}

/// If an attribute's bytes are one C string (printable, NUL-terminated,
/// then only padding), that string.
pub fn attribute_string(data: &[u8]) -> Option<String> {
    let end = data.iter().position(|&b| b == 0)?;
    if end == 0 || !data[end..].iter().all(|&b| b == 0 || b == 0xbf) {
        return None;
    }
    let s = &data[..end];
    s.iter()
        .all(|&b| (0x20..0x7f).contains(&b))
        .then(|| String::from_utf8_lossy(s).into_owned())
}

/// The stream header (chunk `0x71c`): the strings it carries in order
/// (the loader or behaviour classes the stream needs).
pub fn parse_stream_header(payload: &[u8]) -> Vec<String> {
    // Pairs of `u32 word` (a count or an id) and a NUL-terminated string
    // padded to 4 with 0xbf; stops at the first pair that does not fit.
    let mut out = Vec::new();
    let mut at = 0;
    while at + 4 < payload.len() {
        let start = at + 4;
        let Some(len) = payload[start..].iter().position(|&b| b == 0) else {
            break;
        };
        let s = &payload[start..start + len];
        if !s.iter().all(|&b| (0x20..0x7f).contains(&b)) {
            break;
        }
        if !s.is_empty() {
            out.push(String::from_utf8_lossy(s).into_owned());
        }
        at = start + (len + 1).div_ceil(4) * 4;
    }
    out
}

// ---------------------------------------------------------------- string database

/// A string database: hashed text ids and their texts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StringDb {
    /// The first word (2 in every database seen).
    pub version: u32,
    /// `(hash, text)` in the stored order.
    pub texts: Vec<(u32, String)>,
    /// Whether the rows are sorted by hash with every hash below 2^31 (the
    /// later databases, [`TextHash::Add31`]); the earliest are neither
    /// ([`TextHash::Xor32`]).
    pub sorted: bool,
}

/// How a text id is hashed. Both start from 0 and go over the id's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum TextHash {
    /// `h = h * 33 + byte` wrapping at 32 bits, then the top bit cleared
    /// (the databases of later archives, rows sorted by hash).
    Add31,
    /// `h = (h * 33) ^ byte` wrapping at 32 bits (the earliest archive,
    /// rows unsorted).
    Xor32,
}

impl TextHash {
    pub const ALL: [TextHash; 2] = [TextHash::Add31, TextHash::Xor32];

    pub fn label(self) -> &'static str {
        match self {
            TextHash::Add31 => "x33-add-31",
            TextHash::Xor32 => "x33-xor-32",
        }
    }

    /// The hash of a text id.
    pub fn of(self, id: &str) -> u32 {
        match self {
            TextHash::Add31 => {
                id.bytes()
                    .fold(0u32, |h, b| h.wrapping_mul(33).wrapping_add(b as u32))
                    & 0x7fff_ffff
            }
            TextHash::Xor32 => id.bytes().fold(0u32, |h, b| h.wrapping_mul(33) ^ b as u32),
        }
    }
}

/// The hash of a text id in the later databases ([`TextHash::Add31`]).
pub fn text_hash(id: &str) -> u32 {
    TextHash::Add31.of(id)
}

/// Reads a string database: `u32 version`, `u32 n`, `n` rows of
/// `u32 hash, u32 index`, then UTF-16LE text; a row's text starts at
/// `index` UTF-16 units into the text and ends at a NUL unit. Every index
/// must be inside the text and start a string (0, or right after a NUL
/// unit).
pub fn parse_sdb(bytes: &[u8]) -> Result<StringDb, FormatError> {
    let version = need_u32(bytes, 0, "the version")?;
    if !(1..=16).contains(&version) {
        return err(0, format!("version {version} is not a string database's"));
    }
    let n = need_u32(bytes, 4, "the text count")? as usize;
    let base = n
        .checked_mul(8)
        .and_then(|x| x.checked_add(8))
        .filter(|&b| b <= bytes.len());
    let Some(base) = base else {
        return err(4, format!("{n} rows do not fit"));
    };
    if n == 0 {
        return err(4, "no texts");
    }
    let units = (bytes.len() - base) / 2;
    let unit = |i: usize| u16::from_le_bytes([bytes[base + 2 * i], bytes[base + 2 * i + 1]]);
    let mut texts = Vec::with_capacity(n);
    let mut sorted = true;
    let mut last: Option<u32> = None;
    for i in 0..n {
        let hash = need_u32(bytes, 8 + i * 8, "a row")?;
        let index = need_u32(bytes, 12 + i * 8, "a row")? as usize;
        if hash > 0x7fff_ffff || last.is_some_and(|l| hash <= l) {
            sorted = false;
        }
        last = Some(hash);
        if index >= units.max(1) {
            return err(
                12 + i * 8,
                format!("row {i}: text index {index} is outside the text ({units} units)"),
            );
        }
        if index > 0 && unit(index - 1) != 0 {
            return err(
                12 + i * 8,
                format!("row {i}: text index {index} is inside a string"),
            );
        }
        let mut s = Vec::new();
        let mut j = index;
        while j < units && unit(j) != 0 {
            s.push(unit(j));
            j += 1;
        }
        texts.push((hash, String::from_utf16_lossy(&s)));
    }
    Ok(StringDb {
        version,
        texts,
        sorted,
    })
}

/// Builds a string database from `(id, text)` pairs (ids hashed with
/// [`TextHash::Add31`], rows sorted): the inverse of [`parse_sdb`], for
/// tests and fixtures.
pub fn build_sdb(texts: &[(&str, &str)]) -> Vec<u8> {
    build_sdb_with(texts, TextHash::Add31)
}

/// [`build_sdb`] with a hash of choice; [`TextHash::Xor32`] rows stay in
/// the given order, as in the earliest archive.
pub fn build_sdb_with(texts: &[(&str, &str)], hash: TextHash) -> Vec<u8> {
    let mut rows: Vec<(u32, &str)> = texts.iter().map(|(id, t)| (hash.of(id), *t)).collect();
    if hash == TextHash::Add31 {
        rows.sort_by_key(|r| r.0);
        rows.dedup_by_key(|r| r.0);
    }
    let mut text: Vec<u16> = vec![0];
    let mut out = Vec::new();
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for (hash, t) in &rows {
        let index = if t.is_empty() {
            0
        } else {
            let i = text.len();
            text.extend(t.encode_utf16());
            text.push(0);
            i
        };
        out.extend_from_slice(&hash.to_le_bytes());
        out.extend_from_slice(&(index as u32).to_le_bytes());
    }
    for u in text {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Builds a stream chunk (for tests and fixtures).
pub fn build_chunk(kind: u32, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in [kind, payload.len() as u32, STUDIO_LIBRARY] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(payload);
    out
}

/// A studio string as stored: length, bytes, NUL, 0xbf padding to 4.
pub fn build_studio_string(s: &str) -> Vec<u8> {
    let mut b = s.as_bytes().to_vec();
    b.push(0);
    while b.len() % 4 != 0 {
        b.push(0xbf);
    }
    let mut out = (b.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&b);
    out
}

/// Builds a `0x716` payload (for tests and fixtures).
pub fn build_asset(asset_type: &str, file_name: &str, data: &[u8]) -> Vec<u8> {
    let mut header = build_studio_string("");
    header.extend_from_slice(&[0x11; 16]);
    header.extend_from_slice(&build_studio_string(asset_type));
    header.extend_from_slice(&build_studio_string(file_name));
    header.extend_from_slice(&build_studio_string(""));
    header.extend_from_slice(&0u32.to_le_bytes());
    let mut out = (header.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(&header);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

/// Builds a `0x704` payload (for tests and fixtures): class, behaviour and
/// string attributes.
pub fn build_entity(class: &str, behaviour: &str, attributes: &[&str]) -> Vec<u8> {
    let mut out = 0u32.to_le_bytes().to_vec();
    let mut packet = |tag: u32, data: &[u8]| {
        let mut d = data.to_vec();
        while d.len() % 4 != 0 {
            d.push(0xbf);
        }
        out.extend_from_slice(&((d.len() + 8) as u32).to_le_bytes());
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&d);
    };
    let cstr = |s: &str| {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        b
    };
    packet(TAG_CLASS, &cstr(class));
    packet(TAG_GUID, &[0x22; 16]);
    packet(TAG_BEHAVIOUR, &cstr(behaviour));
    for (i, a) in attributes.iter().enumerate() {
        packet(i as u32, &cstr(a));
    }
    out
}
