//! Playthroughs of the Palm original (EDGE) in the deterministic cp-uarm:
//! record a script, replay a playthrough and check the replays agree, and the
//! state vector by frame (`*.timeline.jsonl`) from the emulator's raw memory
//! samples (`*.state.jsonl`) and trap journal (`*.traps.tsv`).
//!
//! This is what `edge-port/emulator/playthrough.py` (`record`, `replay`,
//! `timeline`; branch `feature/autoplay-edge`) did for the automatic player,
//! now inside Brighella, with the memory layout of
//! `edge-port/emulator/gamestate.py`. The files it writes are the Python
//! tool's byte for byte: `*.timeline.jsonl` is `json.dumps` with its default
//! separators, keys in the same order, non-ASCII text as it is; a trap
//! journal is read as Latin-1, as Python read it. `palm-timeline-check`
//! compares the timelines it makes with ones the Python tool made (the
//! golden files), so the port stays checkable.
//!
//! Commands (`brighella autoplay …`):
//!
//! ```text
//! palm-record SCRIPT -o PLAY.json --project DIR [machine]
//! palm-replay PLAY.json [--times 3] [--jobs 3] [-o DIR] [--frames] --project DIR [machine]
//! palm-timeline STATE.jsonl [--trace TRAPS.tsv] [-o OUT] [--project DIR]
//! palm-timeline-check SRC_DIR --golden DIR [--project DIR]
//!   machine: [--cp-uarm PATH] [--nor PATH] [--nand PATH] [--mips N] [--trace-full]
//! ```

use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use super::lang::t;

// ─────────────────────────────────────────────────────────────────────────────
// What the emulator observes (playthrough.py: STATE_REGIONS, TRACE_*)
// ─────────────────────────────────────────────────────────────────────────────

/// Taken every frame (offsets from A5, `edge-port/docs/a5_dynamic_dump.md`);
/// the globals below A5 (0x72e8 bytes) go as a digest.
pub const STATE_REGIONS: [&str; 12] = [
    "a5-0x244:0x60:hero",
    "a5-0xfb4:2:map",
    "a5-0x718c:4:talk",
    "a5-0x71cd:2:charge",
    "a5-0x72e8:0x72e8:globals:sha256",
    "a5-0x6c58:0x2c:segments",
    "a5-0x7168:6:gear_hdr",
    "a5-0x2a8:0x64:gear_qty",
    "a5+0x346114:0xc8:gear_ids",
    "a5-0x323c:0x100:quests",
    "a5-0x6244:0x100:vars",
    "a5-0xbb4:0x100:keys",
];
pub const TRACE_WATCHES: [&str; 1] = ["a5-0xfb4:2:map"];
/// The world tick (`pc tick N`) and the NPC part of it (`pc npcs N`), cp-uarm
/// `--trace-pc`.
pub const TRACE_PCS: [&str; 2] = [
    "*(a5-0x6c58)+0x1642=0x47ed:tick",
    "*(a5-0x6c54)+0x2a5a:npcs",
];
const RAM_MB: u32 = 32;
pub const DEFAULT_MIPS: u32 = 200;

/// A5 of EDGE in the deterministic mode (always); before EDGE starts the
/// samples carry another program's A5.
const EDGE_A5: &str = "0x0031bf80";
/// Where the item id array lies at that A5.
const GEAR_IDS_ADDR: u32 = 0x0066_2094;

/// The hero entity struct (gamestate.py ENTITY_FIELDS): name, offset, u16?
const ENTITY_FIELDS: [(&str, usize, bool); 15] = [
    ("class", 0x04, false),
    ("sprite_type", 0x05, false),
    ("tile_x", 0x06, false),
    ("tile_y", 0x07, false),
    ("hp", 0x08, false),
    ("mana", 0x09, false),
    ("state", 0x0C, false),
    ("dir", 0x0F, false),
    ("facing", 0x10, false),
    ("gold", 0x30, true),
    ("level", 0x36, false),
    ("combat_class", 0x37, false),
    ("max_hp", 0x3C, false),
    ("max_mana", 0x3D, false),
    ("xp", 0x40, false),
];
/// Two stats per byte, high nibble first; shown `nibble + 3`.
const STAT_NIBBLES: [(usize, &str, &str); 3] = [
    (0x39, "str", "int"),
    (0x3A, "wis", "dex"),
    (0x3B, "vit", "cha"),
];
const STAT_DISPLAY_BIAS: i64 = 3;

// ─────────────────────────────────────────────────────────────────────────────
// JSON as Python's json.dumps(ensure_ascii=False) writes it
// ─────────────────────────────────────────────────────────────────────────────

/// A JSON value with the key order of a Python dict.
#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Int(i64),
    /// A number that came from JSON input as it was written there.
    Num(String),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    /// `d[key] = v`: an existing key keeps its place.
    fn set(&mut self, key: &str, v: J) {
        if let J::Obj(o) = self {
            if let Some(e) = o.iter_mut().find(|(k, _)| k == key) {
                e.1 = v;
            } else {
                o.push((key.to_string(), v));
            }
        }
    }

    fn from_value(v: &Value) -> J {
        match v {
            Value::Null => J::Null,
            Value::Bool(b) => J::Bool(*b),
            Value::Number(n) => n.as_i64().map(J::Int).unwrap_or(J::Num(n.to_string())),
            Value::String(s) => J::Str(s.clone()),
            Value::Array(a) => J::Arr(a.iter().map(J::from_value).collect()),
            Value::Object(o) => J::Obj(
                o.iter()
                    .map(|(k, v)| (k.clone(), J::from_value(v)))
                    .collect(),
            ),
        }
    }

    pub fn dump(&self, out: &mut String) {
        match self {
            J::Null => out.push_str("null"),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Int(i) => out.push_str(&i.to_string()),
            J::Num(n) => out.push_str(n),
            J::Str(s) => dump_str(s, out),
            J::Arr(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    v.dump(out);
                }
                out.push(']');
            }
            J::Obj(o) => {
                out.push('{');
                for (i, (k, v)) in o.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    dump_str(k, out);
                    out.push_str(": ");
                    v.dump(out);
                }
                out.push('}');
            }
        }
    }
}

/// A string as Python's encoder writes it with `ensure_ascii=False`.
fn dump_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

// ─────────────────────────────────────────────────────────────────────────────
// Reading the emulator's files
// ─────────────────────────────────────────────────────────────────────────────

/// A file's bytes; `*.gz` is unpacked.
fn read_bytes(p: &Path) -> Result<Vec<u8>, String> {
    let raw = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    if p.extension().is_some_and(|e| e == "gz") {
        let mut out = Vec::new();
        flate2::read::MultiGzDecoder::new(&raw[..])
            .read_to_end(&mut out)
            .map_err(|e| format!("{}: {e}", p.display()))?;
        return Ok(out);
    }
    Ok(raw)
}

/// `p`, or `p.gz` when only that exists (journals in git are packed).
fn or_gz(p: &Path) -> PathBuf {
    if !p.exists() {
        let mut g = p.as_os_str().to_owned();
        g.push(".gz");
        let g = PathBuf::from(g);
        if g.exists() {
            return g;
        }
    }
    p.to_path_buf()
}

/// Lines as Python's text mode reads them (universal newlines), without the
/// line end.
fn text_lines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = text.as_bytes();
    let (mut start, mut i) = (0, 0);
    while i < b.len() {
        match b[i] {
            b'\n' => {
                out.push(&text[start..i]);
                start = i + 1;
            }
            b'\r' => {
                out.push(&text[start..i]);
                if b.get(i + 1) == Some(&b'\n') {
                    i += 1;
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < b.len() {
        out.push(&text[start..]);
    }
    out
}

/// Python's `int(s)`.
fn py_int(s: &str) -> Result<i64, String> {
    let t = s.trim().replace('_', "");
    t.parse::<i64>().map_err(|_| format!("not a number: {s:?}"))
}

/// Python's `int(s, base)` for base 16 (an optional `0x`).
fn py_int16(s: &str) -> Result<i64, String> {
    let t = s.trim();
    let (neg, t) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let t = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    let v = i64::from_str_radix(&t.replace('_', ""), 16)
        .map_err(|_| format!("not a hex number: {s:?}"))?;
    Ok(if neg { -v } else { v })
}

/// Python's `int(s, 0)`: `0x`/`0o`/`0b` prefixes, else decimal without
/// leading zeros.
fn py_int0(s: &str) -> Result<i64, String> {
    let t = s.trim();
    let (neg, u) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let u = u.replace('_', "");
    let lower = u.to_ascii_lowercase();
    let v = if let Some(h) = lower.strip_prefix("0x") {
        i64::from_str_radix(h, 16)
    } else if let Some(o) = lower.strip_prefix("0o") {
        i64::from_str_radix(o, 8)
    } else if let Some(b) = lower.strip_prefix("0b") {
        i64::from_str_radix(b, 2)
    } else if u.len() > 1 && u.starts_with('0') && u.bytes().any(|c| c != b'0') {
        return Err(format!("not a number: {s:?}"));
    } else {
        u.parse::<i64>()
    }
    .map_err(|_| format!("not a number: {s:?}"))?;
    Ok(if neg { -v } else { v })
}

fn hex(s: &str) -> Result<Vec<u8>, String> {
    let t: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    if t.len() % 2 != 0 {
        return Err(format!("odd hex: {s:?}"));
    }
    t.chunks(2)
        .map(|p| {
            std::str::from_utf8(p)
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or(format!("bad hex: {s:?}"))
        })
        .collect()
}

/// The map names of the project (`extracted/maps.json`: `[{id, name}]`);
/// none when the file is missing or not that shape (as gamestate.py).
pub fn map_names(project: &Path) -> HashMap<i64, J> {
    let read = || -> Option<HashMap<i64, J>> {
        let t = std::fs::read_to_string(project.join("extracted/maps.json")).ok()?;
        let v: Value = serde_json::from_str(&t).ok()?;
        let mut m = HashMap::new();
        for e in v.as_array()? {
            let id = e.get("id")?;
            let name = e.get("name")?;
            if let Some(i) = id.as_i64() {
                m.insert(i, J::from_value(name));
            }
        }
        Some(m)
    };
    read().unwrap_or_default()
}

// ─────────────────────────────────────────────────────────────────────────────
// The state vector
// ─────────────────────────────────────────────────────────────────────────────

/// A non-empty string field of a sample (Python's truthiness).
fn field<'a>(s: &'a serde_json::Map<String, Value>, k: &str) -> Option<&'a str> {
    s.get(k).and_then(Value::as_str).filter(|v| !v.is_empty())
}

fn decode_hero(raw: &[u8]) -> Result<J, String> {
    if raw.len() < 0x40 + 1 {
        return Err(format!("hero sample too short ({} bytes)", raw.len()));
    }
    let mut o = J::Obj(Vec::new());
    for (name, off, word) in ENTITY_FIELDS {
        let v = if word {
            u16::from_be_bytes([raw[off], raw[off + 1]]) as i64
        } else {
            raw[off] as i64
        };
        o.set(name, J::Int(v));
    }
    for (off, hi, lo) in STAT_NIBBLES {
        o.set(hi, J::Int((raw[off] >> 4) as i64 + STAT_DISPLAY_BIAS));
        o.set(lo, J::Int((raw[off] & 0x0F) as i64 + STAT_DISPLAY_BIAS));
    }
    let name = &raw[0x14.min(raw.len())..0x24.min(raw.len())];
    let name = name.split(|&b| b == 0).next().unwrap_or(&[]);
    o.set("name", J::Str(name.iter().map(|&b| b as char).collect()));
    Ok(o)
}

/// The inventory: `[{id, qty}]` by slot; null when the id array is not where
/// the sample reads it.
fn decode_gear(s: &serde_json::Map<String, Value>) -> Result<J, String> {
    let hdr = hex(field(s, "gear_hdr").unwrap_or(""))?;
    if hdr.len() < 6 {
        return Err("gear_hdr: short".into());
    }
    let ptr = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let count = u16::from_be_bytes([hdr[4], hdr[5]]) as usize;
    if count == 0 {
        return Ok(J::Arr(Vec::new()));
    }
    let (Some(ids), Some(qty)) = (field(s, "gear_ids"), field(s, "gear_qty")) else {
        return Ok(J::Null);
    };
    if ptr != GEAR_IDS_ADDR {
        return Ok(J::Null);
    }
    let (ids, qty) = (hex(ids)?, hex(qty)?);
    let mut out = Vec::new();
    for i in 0..count.min(ids.len() / 2) {
        let q = *qty.get(i).ok_or("gear_qty: short")?;
        out.push(J::Obj(vec![
            (
                "id".into(),
                J::Int(u16::from_be_bytes([ids[2 * i], ids[2 * i + 1]]) as i64),
            ),
            ("qty".into(), J::Int(q as i64)),
        ]));
    }
    Ok(J::Arr(out))
}

/// A raw sample → the state fields.
fn decode_sample(
    s: &serde_json::Map<String, Value>,
    maps: &HashMap<i64, J>,
) -> Result<Vec<(String, J)>, String> {
    let a5 = s.get("a5").map(J::from_value).unwrap_or(J::Null);
    let edge = s.get("a5").and_then(Value::as_str) == Some(EDGE_A5);
    let mut st = J::Obj(vec![("a5".into(), a5)]);
    if let Some(h) = field(s, "hero") {
        st.set("hero", decode_hero(&hex(h)?)?);
    }
    if let Some(m) = field(s, "map") {
        let id = py_int16(m)?;
        st.set("map_id", J::Int(id));
        st.set("map_name", maps.get(&id).cloned().unwrap_or(J::Null));
    }
    if let Some(t) = field(s, "talk") {
        let t = hex(t)?;
        if t.len() < 4 {
            return Err("talk: short".into());
        }
        st.set(
            "talk",
            J::Obj(vec![
                ("id".into(), J::Int(u16::from_be_bytes([t[0], t[1]]) as i64)),
                (
                    "page".into(),
                    J::Int(u16::from_be_bytes([t[2], t[3]]) as i64),
                ),
            ]),
        );
    }
    if let Some(c) = field(s, "charge") {
        st.set(
            "charge",
            J::Arr(hex(c)?.into_iter().map(|b| J::Int(b as i64)).collect()),
        );
    }
    if edge && field(s, "gear_hdr").is_some() {
        st.set("gear", decode_gear(s)?);
    }
    for name in ["quests", "vars", "keys"] {
        if let (true, Some(r)) = (edge, field(s, name)) {
            let cells = hex(r)?
                .into_iter()
                .enumerate()
                .filter(|(_, v)| *v != 0)
                .map(|(i, v)| (i.to_string(), J::Int(v as i64)))
                .collect();
            st.set(name, J::Obj(cells));
        }
    }
    if let Some(g) = s.get("globals").filter(|v| truthy(v)) {
        st.set("globals_sha256", J::from_value(g));
    }
    match st {
        J::Obj(o) => Ok(o),
        _ => unreachable!(),
    }
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

fn segment_bases(s: &serde_json::Map<String, Value>) -> Result<Vec<u32>, String> {
    let raw = hex(s.get("segments").and_then(Value::as_str).unwrap_or(""))?;
    Ok(raw
        .chunks_exact(4)
        .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}

/// A 68k address → `codeN+0xOFF` by the segment bases.
pub fn resolve_pc(pc: i64, bases: &[u32]) -> String {
    let mut best: Option<(usize, i64)> = None;
    for (i, &b) in bases.iter().enumerate() {
        let b = b as i64;
        if b != 0 && b <= pc && best.is_none_or(|(_, bb)| b > bb) {
            best = Some((i + 1, b));
        }
    }
    match best {
        Some((seg, b)) => format!("code{seg}+0x{:x}", pc - b),
        None => format!("0x{pc:08x}"),
    }
}

/// A journal event; `rand` calls are finished when their frame is written
/// (their addresses need that frame's segment bases).
enum Ev {
    Done(J),
    Rand(Vec<String>),
}

fn s(v: &str) -> J {
    J::Str(v.to_string())
}

/// The trap journal → {frame: [event]} (plain `trap` lines skipped). Read as
/// Latin-1, as the Python tool read it.
fn read_trace_events(path: Option<&Path>) -> Result<BTreeMap<i64, Vec<Ev>>, String> {
    let mut events: BTreeMap<i64, Vec<Ev>> = BTreeMap::new();
    let Some(p) = path.map(or_gz) else {
        return Ok(events);
    };
    if !p.exists() {
        return Ok(events);
    }
    let text: String = read_bytes(&p)?.iter().map(|&b| b as char).collect();
    for line in text_lines(&text) {
        let line = line.trim_end_matches('\n');
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.len() < 3 {
            continue;
        }
        let tick = py_int(parts[0])?;
        let kind = parts[1];
        let ev = match kind {
            "trap" => continue,
            "trace" => J::Obj(vec![
                ("kind".into(), s("trace")),
                ("text".into(), s(parts[2])),
            ]),
            "rand" => {
                events
                    .entry(tick)
                    .or_default()
                    .push(Ev::Rand(parts[2..].iter().map(|p| p.to_string()).collect()));
                continue;
            }
            "ret" => {
                let (Some(trap), Some(v)) = (parts.get(3), parts.get(4)) else {
                    return Err(format!("{}: short ret line: {line:?}", p.display()));
                };
                J::Obj(vec![
                    ("kind".into(), s("ret")),
                    ("trap".into(), s(trap)),
                    ("value".into(), J::Int(py_int16(v)?)),
                ])
            }
            "watch" => {
                let Some(change) = parts.get(3) else {
                    return Err(format!("{}: short watch line: {line:?}", p.display()));
                };
                J::Obj(vec![
                    ("kind".into(), s("watch")),
                    ("name".into(), s(parts[2])),
                    ("change".into(), s(change)),
                ])
            }
            "pc" if parts[2] == "tick" && parts.len() > 3 => J::Obj(vec![
                ("kind".into(), s("game_tick")),
                ("n".into(), J::Int(py_int(parts[3])?)),
            ]),
            "pc" if parts[2] == "npcs" && parts.len() > 3 => J::Obj(vec![
                ("kind".into(), s("npc_tick")),
                ("n".into(), J::Int(py_int(parts[3])?)),
            ]),
            _ => J::Obj(vec![
                ("kind".into(), s(kind)),
                (
                    "args".into(),
                    J::Arr(parts[2..].iter().map(|a| s(a)).collect()),
                ),
            ]),
        };
        events.entry(tick).or_default().push(Ev::Done(ev));
    }
    Ok(events)
}

fn rand_event(args: &[String], bases: &[u32]) -> Result<J, String> {
    let mut ev = J::Obj(vec![("kind".into(), s("rand_call"))]);
    let mut pc = None;
    let mut caller = None;
    for a in args {
        let (k, v) = a.split_once('=').unwrap_or((a.as_str(), ""));
        let n = py_int0(v)?;
        ev.set(k, J::Int(n));
        match k {
            "pc" => pc = Some(n),
            "caller" => caller = Some(n),
            _ => {}
        }
    }
    let site = resolve_pc(pc.ok_or("rand line without pc=")?, bases);
    ev.set("site", J::Str(site.clone()));
    ev.set(
        "caller",
        J::Str(caller.map(|c| resolve_pc(c, bases)).unwrap_or(site)),
    );
    Ok(ev)
}

/// The timeline: a line per frame with a sample or an event — the current
/// state and that frame's events.
pub fn timeline(
    state: &Path,
    trace: Option<&Path>,
    maps: &HashMap<i64, J>,
) -> Result<Vec<u8>, String> {
    let sp = or_gz(state);
    let text = String::from_utf8(read_bytes(&sp)?).map_err(|e| format!("{}: {e}", sp.display()))?;
    let mut samples: BTreeMap<i64, serde_json::Map<String, Value>> = BTreeMap::new();
    for line in text_lines(&text) {
        let v: Value = serde_json::from_str(line).map_err(|e| format!("{}: {e}", sp.display()))?;
        let Value::Object(o) = v else {
            return Err(format!("{}: a sample is not an object", sp.display()));
        };
        let tick = o
            .get("tick")
            .and_then(Value::as_i64)
            .ok_or(format!("{}: a sample without tick", sp.display()))?;
        samples.insert(tick, o);
    }
    let mut events = read_trace_events(trace)?;
    let mut ticks: Vec<i64> = samples.keys().chain(events.keys()).copied().collect();
    ticks.sort_unstable();
    ticks.dedup();

    let mut current: Vec<(String, J)> = Vec::new();
    let mut bases: Vec<u32> = Vec::new();
    let mut out = String::new();
    for tick in ticks {
        if let Some(smp) = samples.get(&tick) {
            current = decode_sample(smp, maps)?;
            let b = segment_bases(smp)?;
            if !b.is_empty() {
                bases = b;
            }
        }
        let mut line = J::Obj(vec![("tick".into(), J::Int(tick))]);
        for (k, v) in &current {
            line.set(k, v.clone());
        }
        if let Some(evs) = events.remove(&tick) {
            let mut list = Vec::with_capacity(evs.len());
            for e in evs {
                list.push(match e {
                    Ev::Done(j) => j,
                    Ev::Rand(args) => rand_event(&args, &bases)?,
                });
            }
            line.set("events", J::Arr(list));
        }
        line.dump(&mut out);
        out.push('\n');
    }
    Ok(out.into_bytes())
}

pub fn write_timeline(
    state: &Path,
    trace: Option<&Path>,
    out: &Path,
    maps: &HashMap<i64, J>,
) -> Result<(), String> {
    let b = timeline(state, trace, maps)?;
    std::fs::write(out, b).map_err(|e| format!("{}: {e}", out.display()))
}

// ─────────────────────────────────────────────────────────────────────────────
// Running the emulator
// ─────────────────────────────────────────────────────────────────────────────

/// The emulator and the machine it runs.
#[derive(Clone, Debug)]
pub struct Machine {
    pub cp_uarm: PathBuf,
    pub nor: PathBuf,
    pub nand: PathBuf,
    /// The working folder (PRC paths of a script are relative to it) and
    /// the map names (`extracted/maps.json`).
    pub project: PathBuf,
    pub mips: u32,
    pub trace_full: bool,
}

/// The defaults of gamestate.py: `EDGE_CP_UARM`, `EDGE_ROM_NOR`,
/// `EDGE_ROM_NAND`, else the usual places.
impl Machine {
    pub fn new(project: &Path) -> Machine {
        let env = |k: &str, d: PathBuf| std::env::var_os(k).map(PathBuf::from).unwrap_or(d);
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_default();
        Machine {
            cp_uarm: env(
                "EDGE_CP_UARM",
                home.join("Projects/cloudpilot-emu/src/uarm/cp-uarm"),
            ),
            nor: env("EDGE_ROM_NOR", project.join("rom/TungstenE2.NOR.bin")),
            nand: env("EDGE_ROM_NAND", project.join("rom/TungstenE2.NAND.bin")),
            project: project.to_path_buf(),
            mips: DEFAULT_MIPS,
            trace_full: false,
        }
    }

    fn base(&self) -> Vec<String> {
        vec![
            self.cp_uarm.to_string_lossy().into_owned(),
            "--deterministic".into(),
            "--headless".into(),
            "--no-cli".into(),
        ]
    }

    fn rom(&self) -> Vec<String> {
        vec![
            self.nor.to_string_lossy().into_owned(),
            "--nand".into(),
            self.nand.to_string_lossy().into_owned(),
        ]
    }

    /// The observation flags for files `PREFIX.*`.
    pub fn observe(&self, prefix: &str, frames_dir: Option<&str>) -> Vec<String> {
        let mut a: Vec<String> = vec![
            "--hashes-out".into(),
            format!("{prefix}.hashes.json"),
            "--state-out".into(),
            format!("{prefix}.state.jsonl"),
            "--trace-traps".into(),
            format!("{prefix}.traps.tsv"),
        ];
        if !self.trace_full {
            a.push("--trace-events-only".into());
        }
        for spec in STATE_REGIONS {
            a.extend(["--state-a5".into(), spec.into()]);
        }
        for spec in TRACE_WATCHES {
            a.extend(["--trace-watch-a5".into(), spec.into()]);
        }
        for spec in TRACE_PCS {
            a.extend(["--trace-pc".into(), spec.into()]);
        }
        if let Some(d) = frames_dir {
            a.extend(["--frames-dir".into(), d.into()]);
        }
        a
    }

    /// The command of `record`.
    pub fn record_argv(&self, script: &Path, out: &Path, frames_dir: Option<&str>) -> Vec<String> {
        let prefix = strip_ext(&out.to_string_lossy());
        let mut a = self.base();
        a.extend([
            "--ram-size".into(),
            RAM_MB.to_string(),
            "--mips".into(),
            self.mips.to_string(),
            "--script".into(),
            script.to_string_lossy().into_owned(),
            "--record".into(),
            out.to_string_lossy().into_owned(),
            "--meta".into(),
            format!(
                "scenario={}",
                script
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default()
            ),
        ]);
        a.extend(self.observe(&prefix, frames_dir));
        a.extend(self.rom());
        a
    }

    /// The command of one replay.
    pub fn replay_argv(&self, play: &Path, prefix: &str, frames_dir: Option<&str>) -> Vec<String> {
        let mut a = self.base();
        a.extend(["--replay".into(), play.to_string_lossy().into_owned()]);
        a.extend(self.observe(prefix, frames_dir));
        a.extend(self.rom());
        a
    }

    /// Runs the emulator, its output into `log`; the exit code (minus the
    /// signal when it was killed). No window, no sound, not even a try at the
    /// owner's session.
    fn run(&self, argv: &[String], log: &Path) -> i32 {
        use std::os::unix::process::ExitStatusExt as _;
        let Ok(f) = std::fs::File::create(log) else {
            return -1;
        };
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .current_dir(&self.project)
            .stdin(Stdio::null())
            .stdout(f.try_clone().map(Stdio::from).unwrap_or(Stdio::null()))
            .stderr(f)
            // the emulator runs --headless; the display variables go so SDL
            // never reaches the owner's session (no file of SDL sets them back)
            // pre-review: allow env-vs-config — on purpose, see above
            .env_remove("WAYLAND_DISPLAY")
            // pre-review: allow env-vs-config — as above
            .env_remove("DISPLAY")
            .env("SDL_VIDEODRIVER", "x11")
            .env("SDL_AUDIODRIVER", "dummy");
        match cmd.status() {
            Ok(s) => s.code().unwrap_or_else(|| -s.signal().unwrap_or(1)),
            Err(e) => {
                eprintln!("{}: {e}", argv[0]);
                if let Err(w) = std::fs::write(log, format!("{}: {e}\n", argv[0])) {
                    eprintln!("{}: {w}", log.display());
                }
                -1
            }
        }
    }
}

fn strip_ext(p: &str) -> String {
    for ext in [".playthrough.json", ".json"] {
        if let Some(s) = p.strip_suffix(ext) {
            return s.to_string();
        }
    }
    p.to_string()
}

fn absolute(p: &str) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| PathBuf::from(p))
}

/// `record`: the script → the playthrough and, beside it, the state samples,
/// the trap journal and the timeline. The lines it prints; the exit code.
pub fn record(m: &Machine, script: &Path, out: &Path, frames_dir: Option<&str>) -> i32 {
    let prefix = strip_ext(&out.to_string_lossy());
    let rc = m.run(
        &m.record_argv(script, out, frames_dir),
        Path::new(&format!("{prefix}.log")),
    );
    println!("record: exit {rc} -> {}", out.display());
    if rc == 0 {
        if let Err(e) = write_timeline(
            Path::new(&format!("{prefix}.state.jsonl")),
            Some(Path::new(&format!("{prefix}.traps.tsv"))),
            Path::new(&format!("{prefix}.timeline.jsonl")),
            &map_names(&m.project),
        ) {
            eprintln!("record: timeline: {e}");
            return 1;
        }
    }
    rc
}

/// The emulator's verdict line of a replay (`REPLAY_…`), the last one.
fn verdict(log: &Path) -> String {
    let b = std::fs::read(log).unwrap_or_default();
    let t = String::from_utf8_lossy(&b);
    text_lines(&t)
        .into_iter()
        .rfind(|l| l.starts_with("REPLAY_"))
        .map(|l| l.trim().to_string())
        .unwrap_or_default()
}

/// `replay`: the playthrough `times` times (`jobs` at once); the emulator
/// checks the frames, this checks the trap journals and the memory samples
/// of all replays are the same. Prints `ИТОГ: совпало` when everything
/// agrees (the line the automatic player reads); exit 0, else 3.
pub fn replay(
    m: &Machine,
    play: &Path,
    times: usize,
    jobs: usize,
    outdir: &Path,
    frames: bool,
) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    if let Err(e) = std::fs::create_dir_all(outdir) {
        eprintln!("replay: {}: {e}", outdir.display());
        return 1;
    }
    let maps = map_names(&m.project);
    let next = AtomicUsize::new(1);
    let results = std::sync::Mutex::new(BTreeMap::new());
    std::thread::scope(|sc| {
        for _ in 0..jobs.max(1).min(times.max(1)) {
            sc.spawn(|| loop {
                let n = next.fetch_add(1, Ordering::SeqCst);
                if n > times {
                    break;
                }
                let prefix = outdir
                    .join(format!("run-{n}"))
                    .to_string_lossy()
                    .into_owned();
                let fd = frames.then(|| format!("{prefix}.frames"));
                let log = PathBuf::from(format!("{prefix}.log"));
                let rc = m.run(&m.replay_argv(play, &prefix, fd.as_deref()), &log);
                let v = verdict(&log);
                let state = PathBuf::from(format!("{prefix}.state.jsonl"));
                let mut rc2 = rc;
                if state.exists() {
                    if let Err(e) = write_timeline(
                        &state,
                        Some(Path::new(&format!("{prefix}.traps.tsv"))),
                        Path::new(&format!("{prefix}.timeline.jsonl")),
                        &maps,
                    ) {
                        eprintln!("replay: run-{n}: timeline: {e}");
                        if rc2 == 0 {
                            rc2 = 1;
                        }
                    }
                }
                results.lock().unwrap().insert(n, (rc2, v));
            });
        }
    });
    let mut ok = true;
    for (n, (rc, v)) in results.into_inner().unwrap() {
        println!("run-{n}: exit {rc} {v}");
        ok = ok && rc == 0;
    }
    for kind in ["state.jsonl", "traps.tsv"] {
        let blobs: Vec<Option<Vec<u8>>> = (1..=times)
            .map(|n| std::fs::read(outdir.join(format!("run-{n}.{kind}"))).ok())
            .collect();
        let same = blobs.iter().all(Option::is_some) && blobs.windows(2).all(|w| w[0] == w[1]);
        println!(
            "{kind}: {}",
            if same {
                "одинаковы во всех повторах"
            } else {
                "РАЗЛИЧАЮТСЯ"
            }
        );
        ok = ok && same;
    }
    println!(
        "ИТОГ: {}",
        if ok {
            "совпало"
        } else {
            "РАСХОЖДЕНИЕ"
        }
    );
    if ok {
        0
    } else {
        3
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The check against the Python tool's timelines
// ─────────────────────────────────────────────────────────────────────────────

/// One timeline against its golden file.
#[derive(Debug, PartialEq)]
pub enum Check {
    Same {
        lines: usize,
        bytes: usize,
    },
    /// The first line that differs (1-based), the golden and the made line.
    Differs {
        line: usize,
        golden: String,
        made: String,
    },
    Error(String),
}

/// The first differing line of two texts.
pub fn first_difference(golden: &[u8], made: &[u8]) -> Check {
    if golden == made {
        return Check::Same {
            lines: made.iter().filter(|&&b| b == b'\n').count(),
            bytes: made.len(),
        };
    }
    let g: Vec<&[u8]> = golden.split(|&b| b == b'\n').collect();
    let m: Vec<&[u8]> = made.split(|&b| b == b'\n').collect();
    let cut = |l: Option<&&[u8]>| {
        let s = l.map(|l| String::from_utf8_lossy(l).into_owned());
        match s {
            None => "—".to_string(),
            Some(s) if s.chars().count() > 300 => s.chars().take(300).collect::<String>() + "…",
            Some(s) => s,
        }
    };
    let i = (0..g.len().max(m.len()))
        .find(|&i| g.get(i) != m.get(i))
        .unwrap_or(0);
    Check::Differs {
        line: i + 1,
        golden: cut(g.get(i)),
        made: cut(m.get(i)),
    }
}

/// Every golden `NAME.timeline.jsonl` of `golden` against the timeline made
/// from `src/NAME.state.jsonl[.gz]` and `src/NAME.traps.tsv[.gz]`.
pub fn check_dir(
    src: &Path,
    golden: &Path,
    project: &Path,
) -> Result<Vec<(String, Check)>, String> {
    let maps = map_names(project);
    let mut names: Vec<String> = std::fs::read_dir(golden)
        .map_err(|e| format!("{}: {e}", golden.display()))?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_suffix(".timeline.jsonl"))
                .map(str::to_string)
        })
        .collect();
    names.sort();
    let mut out = Vec::new();
    for n in names {
        let want =
            std::fs::read(golden.join(format!("{n}.timeline.jsonl"))).map_err(|e| e.to_string())?;
        let c = match timeline(
            &src.join(format!("{n}.state.jsonl")),
            Some(&src.join(format!("{n}.traps.tsv"))),
            &maps,
        ) {
            Ok(made) => first_difference(&want, &made),
            Err(e) => Check::Error(e),
        };
        out.push((n, c));
    }
    Ok(out)
}

// ─────────────────────────────────────────────────────────────────────────────
// The command line
// ─────────────────────────────────────────────────────────────────────────────

pub const USAGE: &str = "       brighella autoplay palm-record SCRIPT -o PLAY.json --project DIR [MACHINE] [--frames-dir DIR]
       brighella autoplay palm-replay PLAY.json --project DIR [MACHINE] [--times 3] [--jobs 3] [-o DIR] [--frames]
       brighella autoplay palm-timeline STATE.jsonl [--trace TRAPS.tsv] [-o OUT] [--project DIR]
       brighella autoplay palm-timeline-check SRC_DIR --golden DIR [--project DIR]
         (palm: playthroughs of the original in cp-uarm; MACHINE: [--cp-uarm P] [--nor P] [--nand P] [--mips N] [--trace-full])";

fn opt<'a>(args: &'a [String], k: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == k)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// The first argument that is neither an option nor an option's value.
fn positional(args: &[String]) -> Option<&str> {
    const FLAGS: [&str; 3] = ["--trace-full", "--frames", "--trace-win"];
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a.starts_with('-') {
            i += if FLAGS.contains(&a.as_str()) { 1 } else { 2 };
            continue;
        }
        return Some(a);
    }
    None
}

fn machine(args: &[String]) -> Result<Machine, String> {
    let project = opt(args, "--project")
        .map(absolute)
        .ok_or("--project DIR (the edge-port tree) is needed")?;
    let mut m = Machine::new(&project);
    if let Some(p) = opt(args, "--cp-uarm") {
        m.cp_uarm = absolute(p);
    }
    if let Some(p) = opt(args, "--nor") {
        m.nor = absolute(p);
    }
    if let Some(p) = opt(args, "--nand") {
        m.nand = absolute(p);
    }
    if let Some(n) = opt(args, "--mips") {
        m.mips = n.parse().map_err(|_| format!("--mips {n}"))?;
    }
    m.trace_full = args.iter().any(|a| a == "--trace-full");
    if args.iter().any(|a| a == "--trace-win") {
        return Err(
            "--trace-win is not supported (the window dump is not part of the player)".into(),
        );
    }
    Ok(m)
}

/// `brighella autoplay palm-…`; `None` when `cmd` is not one of them.
pub fn cli(cmd: &str, args: &[String]) -> Option<i32> {
    let r: Result<i32, String> = match cmd {
        "palm-record" => (|| {
            let script = positional(args).ok_or("palm-record SCRIPT -o PLAY.json")?;
            let out = opt(args, "-o").ok_or("palm-record: -o PLAY.json")?;
            let m = machine(args)?;
            Ok(record(
                &m,
                &absolute(script),
                &absolute(out),
                opt(args, "--frames-dir"),
            ))
        })(),
        "palm-replay" => (|| {
            let play = absolute(positional(args).ok_or("palm-replay PLAY.json")?);
            let m = machine(args)?;
            let times = opt(args, "--times")
                .map_or(Ok(3), str::parse)
                .map_err(|_| "--times N")?;
            let jobs = opt(args, "--jobs")
                .map_or(Ok(3), str::parse)
                .map_err(|_| "--jobs N")?;
            let outdir = opt(args, "-o")
                .map(absolute)
                .unwrap_or_else(|| PathBuf::from(strip_ext(&play.to_string_lossy()) + ".replays"));
            Ok(replay(
                &m,
                &play,
                times,
                jobs,
                &outdir,
                args.iter().any(|a| a == "--frames"),
            ))
        })(),
        "palm-timeline" => (|| {
            let state = positional(args).ok_or("palm-timeline STATE.jsonl")?;
            let out = opt(args, "-o").map(str::to_string).unwrap_or_else(|| {
                strip_ext(&state.replace(".state.jsonl", "")) + ".timeline.jsonl"
            });
            let project = opt(args, "--project").map(absolute).unwrap_or_default();
            write_timeline(
                Path::new(state),
                opt(args, "--trace").map(Path::new),
                Path::new(&out),
                &map_names(&project),
            )?;
            println!("{out}");
            Ok(0)
        })(),
        "palm-timeline-check" => (|| {
            let src = positional(args).ok_or("palm-timeline-check SRC_DIR --golden DIR")?;
            let golden = opt(args, "--golden").ok_or("palm-timeline-check: --golden DIR")?;
            let project = opt(args, "--project").map(absolute).unwrap_or_default();
            let res = check_dir(Path::new(src), Path::new(golden), &project)?;
            let mut same = 0;
            for (n, c) in &res {
                match c {
                    Check::Same { lines, bytes } => {
                        same += 1;
                        println!(
                            "{}",
                            t!(
                                "{n}: same ({lines} lines, {bytes} bytes)",
                                "{n}: совпало ({lines} строк, {bytes} байт)"
                            )
                        );
                    }
                    Check::Differs { line, golden, made } => println!(
                        "{}",
                        t!(
                            "{n}: DIFFERS at line {line}\n  golden: {golden}\n  made:   {made}",
                            "{n}: РАСХОЖДЕНИЕ в строке {line}\n  эталон: {golden}\n  вышло:  {made}"
                        )
                    ),
                    Check::Error(e) => println!("{}", t!("{n}: ERROR {e}", "{n}: ОШИБКА {e}")),
                }
            }
            let total = res.len();
            println!(
                "{}",
                t!(
                    "TOTAL: {same} of {total} the same",
                    "ИТОГ: совпало {same} из {total}"
                )
            );
            Ok(if total > 0 && same == total { 0 } else { 3 })
        })(),
        _ => return None,
    };
    Some(match r {
        Ok(c) => c,
        Err(e) => {
            eprintln!("autoplay: {e}");
            2
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "brighella-palm-record-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn dumps(j: &J) -> String {
        let mut s = String::new();
        j.dump(&mut s);
        s
    }

    #[test]
    fn json_is_written_as_python_writes_it() {
        let j = J::Obj(vec![
            ("b".into(), J::Int(-2)),
            (
                "a".into(),
                J::Arr(vec![J::Null, J::Bool(true), s("é\"\\\n\u{1}/")]),
            ),
            ("e".into(), J::Arr(vec![])),
            ("o".into(), J::Obj(vec![])),
        ]);
        assert_eq!(
            dumps(&j),
            r#"{"b": -2, "a": [null, true, "é\"\\\n\u0001/"], "e": [], "o": {}}"#
        );
    }

    #[test]
    fn set_keeps_the_place_of_a_key() {
        let mut j = J::Obj(vec![("x".into(), J::Int(1)), ("y".into(), J::Int(2))]);
        j.set("x", J::Int(3));
        j.set("z", J::Int(4));
        assert_eq!(dumps(&j), r#"{"x": 3, "y": 2, "z": 4}"#);
    }

    #[test]
    fn numbers_parse_as_python_int() {
        assert_eq!(py_int0("0x00f599c6").unwrap(), 0x00f5_99c6);
        assert_eq!(py_int0("0").unwrap(), 0);
        assert_eq!(py_int0("12").unwrap(), 12);
        assert_eq!(py_int0("-0b101").unwrap(), -5);
        assert!(py_int0("012").is_err());
        assert_eq!(py_int0("000").unwrap(), 0);
        assert_eq!(py_int16("0x00000434").unwrap(), 0x434);
        assert_eq!(py_int16("ff").unwrap(), 255);
        assert_eq!(py_int(" 42 ").unwrap(), 42);
    }

    #[test]
    fn universal_newlines() {
        assert_eq!(text_lines("a\nb\r\nc\rd"), vec!["a", "b", "c", "d"]);
        assert_eq!(text_lines("a\n"), vec!["a"]);
        assert!(text_lines("").is_empty());
    }

    #[test]
    fn resolves_addresses_by_segment_bases() {
        let bases = [0x00f5_0000, 0, 0x00f6_0000];
        assert_eq!(resolve_pc(0x00f5_99c6, &bases), "code1+0x99c6");
        assert_eq!(resolve_pc(0x00f6_67ee, &bases), "code3+0x67ee");
        assert_eq!(resolve_pc(0x10, &bases), "0x00000010");
    }

    fn hero_hex() -> String {
        let mut h = [0u8; 0x60];
        h[0x04] = 1;
        h[0x06] = 18;
        h[0x07] = 8;
        h[0x08] = 10;
        h[0x30] = 0x01;
        h[0x31] = 0x02;
        h[0x39] = 0x6A;
        h[0x14..0x1A].copy_from_slice(b"Zodi\xe9x");
        h.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn builds_the_timeline_like_playthrough_py() {
        let d = tmp("timeline");
        std::fs::create_dir_all(d.join("extracted")).unwrap();
        std::fs::write(
            d.join("extracted/maps.json"),
            r#"[{"id": 1, "name": "Fireflight Inn & Tavern"}]"#,
        )
        .unwrap();
        let state = format!(
            "{{\"tick\": 5, \"a5\": \"0x00313118\", \"map\": \"0000\", \"segments\": \"\"}}\n\
             {{\"tick\": 9, \"a5\": \"{EDGE_A5}\", \"hero\": \"{}\", \"map\": \"0001\", \
             \"talk\": \"00020003\", \"charge\": \"0100\", \"gear_hdr\": \"006620940002\", \
             \"gear_qty\": \"0305\", \"gear_ids\": \"00070009\", \"quests\": \"000200\", \
             \"vars\": \"01\", \"keys\": \"\", \"globals\": \"ab\", \"segments\": \"00f5000000f60000\"}}\n",
            hero_hex()
        );
        std::fs::write(d.join("a.state.jsonl"), state).unwrap();
        let traps = b"3\thost\tselector=0x0101\n\
            9\ttrap\tA0F7\n\
            9\trand\tseed=0\tpc=0x00f599c6\n\
            9\trand\tseed=0\tpc=0x00f599c6\tcaller=0x00f667ee\n\
            9\tret\tA0F7\tTimGetTicks\t0x00000434\n\
            9\ttrace\tGo Toward Target. 3 4 \xe9\n\
            9\tpc\ttick\t1\n\
            9\tpc\tnpcs\t1\n\
            9\twatch\tmap\t0000->0001\n";
        std::fs::write(d.join("a.traps.tsv"), traps).unwrap();
        let maps = map_names(&d);
        let t = timeline(
            &d.join("a.state.jsonl"),
            Some(&d.join("a.traps.tsv")),
            &maps,
        )
        .unwrap();
        let t = String::from_utf8(t).unwrap();
        let want = concat!(
            r#"{"tick": 3, "events": [{"kind": "host", "args": ["selector=0x0101"]}]}"#,
            "\n",
            r#"{"tick": 5, "a5": "0x00313118", "map_id": 0, "map_name": null}"#,
            "\n",
            r#"{"tick": 9, "a5": "0x0031bf80", "hero": {"class": 1, "sprite_type": 0, "tile_x": 18, "tile_y": 8, "hp": 10, "mana": 0, "state": 0, "dir": 0, "facing": 0, "gold": 258, "level": 0, "combat_class": 0, "max_hp": 0, "max_mana": 0, "xp": 0, "str": 9, "int": 13, "wis": 3, "dex": 3, "vit": 3, "cha": 3, "name": "Zodiéx"}, "#,
            r#""map_id": 1, "map_name": "Fireflight Inn & Tavern", "talk": {"id": 2, "page": 3}, "charge": [1, 0], "#,
            r#""gear": [{"id": 7, "qty": 3}, {"id": 9, "qty": 5}], "quests": {"1": 2}, "vars": {"0": 1}, "globals_sha256": "ab", "#,
            r#""events": [{"kind": "rand_call", "seed": 0, "pc": 16095686, "site": "code1+0x99c6", "caller": "code1+0x99c6"}, "#,
            r#"{"kind": "rand_call", "seed": 0, "pc": 16095686, "caller": "code2+0x67ee", "site": "code1+0x99c6"}, "#,
            r#"{"kind": "ret", "trap": "TimGetTicks", "value": 1076}, {"kind": "trace", "text": "Go Toward Target. 3 4 é"}, "#,
            r#"{"kind": "game_tick", "n": 1}, {"kind": "npc_tick", "n": 1}, {"kind": "watch", "name": "map", "change": "0000->0001"}]}"#,
            "\n",
        );
        assert_eq!(t, want);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn gear_elsewhere_is_null_and_gz_is_read() {
        use std::io::Write as _;
        let d = tmp("gz");
        let state = format!(
            "{{\"tick\": 1, \"a5\": \"{EDGE_A5}\", \"gear_hdr\": \"001000000001\", \"gear_qty\": \"01\", \"gear_ids\": \"0001\"}}\n"
        );
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(state.as_bytes()).unwrap();
        std::fs::write(d.join("b.state.jsonl.gz"), gz.finish().unwrap()).unwrap();
        let t = timeline(
            &d.join("b.state.jsonl"),
            Some(&d.join("b.traps.tsv")),
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(t).unwrap(),
            "{\"tick\": 1, \"a5\": \"0x0031bf80\", \"gear\": null}\n"
        );
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_check_finds_the_first_differing_line() {
        assert_eq!(
            first_difference(b"a\nb\n", b"a\nb\n"),
            Check::Same { lines: 2, bytes: 4 }
        );
        match first_difference(b"a\nb\nc\n", b"a\nx\nc\n") {
            Check::Differs { line, golden, made } => {
                assert_eq!((line, golden.as_str(), made.as_str()), (2, "b", "x"))
            }
            c => panic!("{c:?}"),
        }
        match first_difference(b"a\n", b"a\nb\n") {
            Check::Differs { line, golden, .. } => assert_eq!((line, golden.as_str()), (2, "")),
            c => panic!("{c:?}"),
        }
    }

    #[test]
    fn check_dir_compares_golden_files() {
        let d = tmp("check");
        let (src, golden) = (d.join("src"), d.join("golden"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&golden).unwrap();
        std::fs::write(src.join("x.state.jsonl"), "{\"tick\": 2, \"a5\": null}\n").unwrap();
        std::fs::write(
            golden.join("x.timeline.jsonl"),
            "{\"tick\": 2, \"a5\": null}\n",
        )
        .unwrap();
        std::fs::write(src.join("y.state.jsonl"), "{\"tick\": 2}\n").unwrap();
        std::fs::write(
            golden.join("y.timeline.jsonl"),
            "{\"tick\": 3, \"a5\": null}\n",
        )
        .unwrap();
        let r = check_dir(&src, &golden, &d).unwrap();
        assert_eq!(
            r[0],
            (
                "x".into(),
                Check::Same {
                    lines: 1,
                    bytes: 24
                }
            )
        );
        assert!(matches!(r[1].1, Check::Differs { line: 1, .. }));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn record_and_replay_commands_are_those_of_playthrough_py() {
        let mut m = Machine::new(Path::new("/p"));
        m.cp_uarm = "/bin/cp-uarm".into();
        let a = m.record_argv(Path::new("/e/x.script"), Path::new("/e/x.json"), None);
        let j = a.join(" ");
        assert!(j.starts_with(
            "/bin/cp-uarm --deterministic --headless --no-cli --ram-size 32 --mips 200 \
             --script /e/x.script --record /e/x.json --meta scenario=x.script \
             --hashes-out /e/x.hashes.json --state-out /e/x.state.jsonl \
             --trace-traps /e/x.traps.tsv --trace-events-only --state-a5 a5-0x244:0x60:hero"
        ));
        assert!(j.contains("--trace-watch-a5 a5-0xfb4:2:map --trace-pc *(a5-0x6c58)+0x1642=0x47ed:tick --trace-pc *(a5-0x6c54)+0x2a5a:npcs /p/rom/TungstenE2.NOR.bin --nand /p/rom/TungstenE2.NAND.bin"));
        let r = m.replay_argv(Path::new("/e/x.json"), "/o/run-1", Some("/o/run-1.frames"));
        assert_eq!(&r[4..6], ["--replay", "/e/x.json"]);
        assert!(r.join(" ").contains("--frames-dir /o/run-1.frames /p/rom"));
        assert_eq!(strip_ext("/a/b.playthrough.json"), "/a/b");
    }

    #[test]
    fn replay_checks_that_the_runs_agree() {
        let d = tmp("replay");
        let fake = d.join("cp-uarm");
        // a fake emulator: the same files every run, a verdict line
        crate::test_support::write_script(
            &fake,
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in --state-out) s=$2;; --trace-traps) t=$2;; esac; shift; done\n\
             echo '{\"tick\": 1, \"a5\": null}' > \"$s\"\nprintf '1\\ttrace\\thi\\n' > \"$t\"\necho REPLAY_MATCH 1\n",
        );
        let mut m = Machine::new(&d);
        m.cp_uarm = fake;
        let out = d.join("out");
        assert_eq!(replay(&m, &d.join("p.json"), 2, 2, &out, false), 0);
        assert_eq!(verdict(&out.join("run-2.log")), "REPLAY_MATCH 1");
        assert_eq!(
            std::fs::read_to_string(out.join("run-1.timeline.jsonl")).unwrap(),
            "{\"tick\": 1, \"a5\": null, \"events\": [{\"kind\": \"trace\", \"text\": \"hi\"}]}\n"
        );
        // a run whose journal differs
        std::fs::remove_dir_all(&out).unwrap();
        crate::test_support::write_script(
            &m.cp_uarm,
            "#!/bin/sh\nwhile [ $# -gt 0 ]; do case \"$1\" in --state-out) s=$2;; --trace-traps) t=$2;; esac; shift; done\n\
             echo '{\"tick\": 1}' > \"$s\"\necho \"1\ttrace\t$$\" > \"$t\"\n",
        );
        assert_eq!(replay(&m, &d.join("p.json"), 2, 1, &out, false), 3);
        let _ = std::fs::remove_dir_all(&d);
    }
}
