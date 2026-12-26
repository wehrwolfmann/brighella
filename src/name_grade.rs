//! The name guesser's grades (`brighella grade …`).
//!
//! Arlecchino's `port-rust --names auto` proposes readable names for an
//! obfuscated game (`<crate>/names.map`). These commands grade them against
//! a truth: the names a person gave a twin game (`twin`, `ewj`, `map`, or
//! `ref` for a person's rename map `class:OBF=Name`, `OWNER.member:DESC=Name`), or
//! the real names of an open-source program built and obfuscated by the
//! corpus stand (`truth` makes the truth from ProGuard's mapping and the
//! debug build, `metrics` grades). The rest are the corpus stand's small
//! tools: sums and tables of the metrics, the decompiled code's constructs
//! against the source, a jar's strings, an Antenna-style preprocessor.
//!
//! A name is graded the same way everywhere ([`grade`]): `exact` (equal
//! after normalising), `close` (a shared meaningful word, with plurals,
//! abbreviations and a synonym table), `miss` (a meaningful name, but
//! wrong) or `none` (still a generated name). `right` = exact + close.
//!
//! `[[grade]]` entries of `j2me-check --audits` run the stand scripts, which
//! call these commands; `right-wrong` turns a grade into the JSON line the
//! robot reads. `self-test` spoils a small known case and must notice every
//! spoil.
//!
//! The outputs are byte-for-byte those of the stand's former Python tools,
//! the JSON files too (key order and layout of Python's `json.dump(indent=1)`).

use crate::j2me::{expand, parse_class};
use serde::de::{Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

// ───────────────────────── text helpers (Python's rules)

/// Python's `str.isspace`.
fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python's `\w`.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn py_strip(s: &str) -> &str {
    s.trim_matches(py_space)
}

/// `str.split()`.
fn py_split(s: &str) -> Vec<&str> {
    s.split(py_space).filter(|w| !w.is_empty()).collect()
}

/// `str.rsplit(None, 1)`.
fn py_rsplit1(s: &str) -> Vec<&str> {
    let t = py_strip(s);
    match t.char_indices().rev().find(|(_, c)| py_space(*c)) {
        None if t.is_empty() => vec![],
        None => vec![t],
        Some((i, c)) => vec![t[..i].trim_end_matches(py_space), &t[i + c.len_utf8()..]],
    }
}

/// A text file as Python's text mode reads it: invalid UTF-8 replaced,
/// `\r\n` and `\r` turned into `\n`.
fn read_text(p: &Path) -> Result<String, String> {
    let b = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(newlines(&String::from_utf8_lossy(&b)))
}

fn newlines(s: &str) -> String {
    if s.contains('\r') {
        s.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        s.to_string()
    }
}

/// `for line in file`: the lines with their `\n`.
fn py_lines(s: &str) -> impl Iterator<Item = &str> {
    s.split_inclusive('\n')
}

fn chars_take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// Files under `root` in `os.walk` order (top-down, directory order).
fn walk(root: &Path, out: &mut Vec<PathBuf>, skip_dir: &dyn Fn(&Path) -> bool) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    let mut dirs = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        let is_dir = std::fs::metadata(&p).map(|m| m.is_dir()).unwrap_or(false);
        if is_dir {
            let link = e.file_type().map(|t| t.is_symlink()).unwrap_or(false);
            if !link {
                dirs.push(p);
            }
        } else if !skip_dir(root) {
            out.push(p);
        }
    }
    for d in dirs {
        walk(&d, out, skip_dir);
    }
}

fn files_ending(root: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut v = Vec::new();
    walk(root, &mut v, &|_| false);
    v.retain(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(suffix))
    });
    v
}

// ───────────────────────── JSON in Python's key order and layout

/// A JSON value that keeps the key order (Python's dicts do).
#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn get(&self, k: &str) -> Option<&J> {
        match self {
            J::Obj(v) => v.iter().find(|(a, _)| a == k).map(|(_, b)| b),
            _ => None,
        }
    }
    fn s(&self) -> &str {
        match self {
            J::Str(s) => s,
            _ => "",
        }
    }
    fn i(&self) -> i64 {
        match self {
            J::Int(n) => *n,
            J::Float(f) => *f as i64,
            J::Bool(b) => *b as i64,
            _ => 0,
        }
    }
    fn obj(&self) -> &[(String, J)] {
        match self {
            J::Obj(v) => v,
            _ => &[],
        }
    }
    fn arr(&self) -> &[J] {
        match self {
            J::Arr(v) => v,
            _ => &[],
        }
    }
    /// `d.get(k, 0)` of a number.
    fn n(&self, k: &str) -> i64 {
        self.get(k).map(J::i).unwrap_or(0)
    }
}

impl<'de> Deserialize<'de> for J {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<J, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = J;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E: serde::de::Error>(self) -> Result<J, E> {
                Ok(J::Null)
            }
            fn visit_none<E: serde::de::Error>(self) -> Result<J, E> {
                Ok(J::Null)
            }
            fn visit_bool<E: serde::de::Error>(self, b: bool) -> Result<J, E> {
                Ok(J::Bool(b))
            }
            fn visit_i64<E: serde::de::Error>(self, n: i64) -> Result<J, E> {
                Ok(J::Int(n))
            }
            fn visit_u64<E: serde::de::Error>(self, n: u64) -> Result<J, E> {
                Ok(J::Int(n as i64))
            }
            fn visit_f64<E: serde::de::Error>(self, n: f64) -> Result<J, E> {
                Ok(J::Float(n))
            }
            fn visit_str<E: serde::de::Error>(self, s: &str) -> Result<J, E> {
                Ok(J::Str(s.to_owned()))
            }
            fn visit_string<E: serde::de::Error>(self, s: String) -> Result<J, E> {
                Ok(J::Str(s))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<J, A::Error> {
                let mut v = Vec::new();
                while let Some(x) = a.next_element()? {
                    v.push(x);
                }
                Ok(J::Arr(v))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<J, A::Error> {
                let mut ob = ObjB::default();
                while let Some((k, x)) = a.next_entry::<String, J>()? {
                    ob.set(k, x);
                }
                Ok(ob.done())
            }
        }
        d.deserialize_any(V)
    }
}

/// A dict being built: a key set again keeps its first place (Python).
#[derive(Default)]
struct ObjB {
    v: Vec<(String, J)>,
    idx: HashMap<String, usize>,
}

impl ObjB {
    fn set(&mut self, k: String, x: J) {
        match self.idx.get(&k) {
            Some(&i) => self.v[i].1 = x,
            None => {
                self.idx.insert(k.clone(), self.v.len());
                self.v.push((k, x));
            }
        }
    }
    fn done(self) -> J {
        J::Obj(self.v)
    }
}

fn parse_json(text: &str) -> Result<J, String> {
    serde_json::from_str::<J>(text).map_err(|e| e.to_string())
}

fn py_json_str(s: &str, out: &mut String) {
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
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `json.dumps(j, indent=1, ensure_ascii=False)`.
pub fn py_json(j: &J) -> String {
    fn go(j: &J, lv: usize, out: &mut String) {
        let pad = |out: &mut String, n: usize| out.extend(std::iter::repeat_n(' ', n));
        match j {
            J::Null => out.push_str("null"),
            J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            J::Int(n) => {
                let _ = write!(out, "{n}");
            }
            J::Float(f) => {
                let _ = write!(out, "{f:?}");
            }
            J::Str(s) => py_json_str(s, out),
            J::Arr(v) if v.is_empty() => out.push_str("[]"),
            J::Obj(v) if v.is_empty() => out.push_str("{}"),
            J::Arr(v) => {
                out.push('[');
                for (i, x) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('\n');
                    pad(out, lv + 1);
                    go(x, lv + 1, out);
                }
                out.push('\n');
                pad(out, lv);
                out.push(']');
            }
            J::Obj(v) => {
                out.push('{');
                for (i, (k, x)) in v.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push('\n');
                    pad(out, lv + 1);
                    py_json_str(k, out);
                    out.push_str(": ");
                    go(x, lv + 1, out);
                }
                out.push('\n');
                pad(out, lv);
                out.push('}');
            }
        }
    }
    let mut s = String::new();
    go(j, 0, &mut s);
    s
}

/// A `Counter` that remembers the order its keys first appeared in.
#[derive(Clone, Debug, Default)]
struct OC(Vec<(String, i64)>);

impl OC {
    fn add(&mut self, k: &str, n: i64) {
        match self.0.iter_mut().find(|(a, _)| a == k) {
            Some(e) => e.1 += n,
            None => self.0.push((k.to_string(), n)),
        }
    }
    fn inc(&mut self, k: &str) {
        self.add(k, 1)
    }
    fn get(&self, k: &str) -> i64 {
        self.0
            .iter()
            .find(|(a, _)| a == k)
            .map(|e| e.1)
            .unwrap_or(0)
    }
}

// ───────────────────────── the grade of one name

const STOP: &[&str] = &[
    "get", "set", "is", "has", "do", "on", "the", "a", "an", "of", "to", "for", "by", "with",
    "and", "new", "my", "tmp", "temp", "obj", "object", "value", "val", "item", "auto", "update",
    "handle", "process", "make", "create", "init", "m", "s", "cur", "current",
];

const SYN_GROUPS: &[&str] = &[
    "text str string msg message caption label title line word",
    "image img icon picture pic bitmap",
    "count num number size total amount length len cnt",
    "index idx pos position cursor sel selected",
    "buffer buf data bytes packet array arr bytearray",
    "screen canvas display form list displayable view window",
    "listener handler callback",
    "width w",
    "height h",
    "color colour rgb",
    "connection conn socket sc sock",
    "stream input in is dis reader",
    "output out os dos writer",
    "store rs recordstore storage record db",
    "error e ex exception exc err",
    "time timestamp millis date ms",
    "key keycode code",
    "thread worker runner task timer",
    "command cmd action",
    "name nick nickname",
    "uin uid id userid",
    "contact buddy user",
    "option options setting settings config pref",
    "font fnt",
    "graphics g gc",
    "offset off ofs start",
    "flag flags state status mode",
    "host server srv addr address",
    "file filename path",
    "group grp",
    "history hist",
    "sound audio player media",
    "show activate",
    "word short",
    "dword int",
];

/// Short names a programmer really writes (not generated).
const KEEP_SHORT: &[&str] = &[
    "x", "y", "g", "i", "j", "k", "n", "e", "w", "h", "id", "in", "is", "ch", "sb", "dx", "dy",
    "ms",
];

fn syn() -> &'static HashMap<&'static str, HashSet<&'static str>> {
    static S: OnceLock<HashMap<&'static str, HashSet<&'static str>>> = OnceLock::new();
    S.get_or_init(|| {
        let mut m: HashMap<&str, HashSet<&str>> = HashMap::new();
        for g in SYN_GROUPS {
            let ws: Vec<&str> = g.split_whitespace().collect();
            for w in &ws {
                m.entry(w).or_default().extend(ws.iter().copied());
            }
        }
        m
    })
}

/// `_1a2b3c4d` or `_1a2b3c4d_2` at the end (the renamer's hash) cut off.
fn strip_hash_suffix(n: &str) -> &str {
    let b = n.as_bytes();
    for i in 0..b.len() {
        if b[i] != b'_' || i + 9 > b.len() {
            continue;
        }
        if !b[i + 1..i + 9]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
        {
            continue;
        }
        let rest = &b[i + 9..];
        if rest.is_empty()
            || (rest[0] == b'_' && rest.len() > 1 && rest[1..].iter().all(u8::is_ascii_digit))
        {
            return &n[..i];
        }
    }
    n
}

fn trim_digits(s: &str) -> &str {
    s.trim_end_matches(|c: char| c.is_ascii_digit())
}

/// A name a decompiler or an obfuscator made up (`a`, `b_1f2e3d4c`, `var3`).
pub fn looks_generated(n: &str) -> bool {
    for p in [
        "var", "param", "local", "arg", "field_", "method_", "class_",
    ] {
        if let Some(r) = n.strip_prefix(p) {
            if !r.is_empty() && r.chars().all(|c| c.is_ascii_digit()) {
                return true;
            }
        }
    }
    let base = trim_digits(strip_hash_suffix(n));
    base.chars().count() <= 2 && !KEEP_SHORT.contains(&n)
}

/// The words of a name (camelCase, `_`, digits), lower case, singular.
pub fn words(n: &str) -> Vec<String> {
    let c: Vec<char> = n.chars().collect();
    let mut s1 = Vec::with_capacity(c.len() + 4);
    for j in 0..c.len() {
        if j > 0
            && c[j].is_ascii_uppercase()
            && (c[j - 1].is_ascii_lowercase() || c[j - 1].is_ascii_digit())
        {
            s1.push(' ');
        }
        s1.push(c[j]);
    }
    let mut s2 = Vec::with_capacity(s1.len() + 4);
    let mut j = 0;
    while j < s1.len() {
        if s1[j].is_ascii_uppercase() {
            let mut k = j;
            while k < s1.len() && s1[k].is_ascii_uppercase() {
                k += 1;
            }
            if k - j >= 2 && k < s1.len() && s1[k].is_ascii_lowercase() {
                s2.extend_from_slice(&s1[j..k - 1]);
                s2.push(' ');
                s2.push(s1[k - 1]);
            } else {
                s2.extend_from_slice(&s1[j..k]);
            }
            j = k;
        } else {
            s2.push(s1[j]);
            j += 1;
        }
    }
    let s: String = s2.into_iter().collect();
    let mut out = Vec::new();
    for w in s.split(|c: char| !c.is_ascii_alphabetic()) {
        if w.is_empty() {
            continue;
        }
        let w = w.to_ascii_lowercase();
        let b = w.as_bytes();
        let l = b.len();
        let w2 = if l > 4 && w.ends_with("es") && !w.ends_with("ses") {
            if b"xsh".contains(&b[l - 3]) {
                w[..l - 2].to_string()
            } else {
                w[..l - 1].to_string()
            }
        } else if l > 3 && w.ends_with('s') && !b"saiuo".contains(&b[l - 2]) {
            w[..l - 1].to_string()
        } else {
            w
        };
        out.push(w2);
    }
    out
}

fn norm(n: &str, method: bool) -> String {
    let mut s = trim_digits(n);
    for p in ["m_", "s_", "_"] {
        if let Some(r) = s.strip_prefix(p) {
            s = r;
            break;
        }
    }
    if method {
        for p in ["get", "set", "is"] {
            if let Some(r) = s.strip_prefix(p) {
                if r.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    s = r;
                    break;
                }
            }
        }
    }
    s.replace('_', "").to_lowercase()
}

fn related(a: &str, b: &str) -> bool {
    if a == b {
        return true;
    }
    let s = syn();
    if s.get(a).is_some_and(|g| g.contains(b)) || s.get(b).is_some_and(|g| g.contains(a)) {
        return true;
    }
    if a.len() >= 3 && b.len() >= 3 && (a.starts_with(b) || b.starts_with(a)) {
        return true;
    }
    // a one-letter abbreviation: c ↔ command, d ↔ displayable
    (a.len() == 1) != (b.len() == 1) && a.as_bytes()[0] == b.as_bytes()[0]
}

/// `exact` | `close` | `miss` | `none`: a proposed name against the true one.
pub fn grade(pred: Option<&str>, truth: &str, method: bool) -> &'static str {
    let Some(pred) = pred.filter(|p| !looks_generated(p)) else {
        return "none";
    };
    if norm(pred, method) == norm(truth, method) {
        return "exact";
    }
    let meaningful = |n: &str| {
        let all = words(n);
        let w: Vec<String> = all
            .iter()
            .filter(|w| !STOP.contains(&w.as_str()))
            .cloned()
            .collect();
        if w.is_empty() {
            all
        } else {
            w
        }
    };
    let pw = meaningful(pred);
    let tw = meaningful(truth);
    if pw.iter().any(|a| tw.iter().any(|b| related(a, b))) {
        "close"
    } else {
        "miss"
    }
}

// ───────────────────────── names.map (the format port-rust writes)

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MapField {
    pub ty: String,
    pub name: String,
    pub was: String,
    pub src: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MapMethod {
    pub ret: String,
    pub name: String,
    pub was: String,
    pub params: Vec<(String, String)>,
    pub locals: Vec<(String, String)>,
    pub ctor: bool,
    pub src: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MapClass {
    pub name: String,
    pub was: String,
    pub src: String,
    pub fields: Vec<MapField>,
    pub methods: Vec<MapMethod>,
}

fn starts(c: &[char], p: usize, lit: &str) -> bool {
    lit.chars()
        .enumerate()
        .all(|(k, x)| c.get(p + k) == Some(&x))
}

fn skip_ws(c: &[char], mut p: usize) -> usize {
    while p < c.len() && py_space(c[p]) {
        p += 1;
    }
    p
}

fn run_end(c: &[char], mut p: usize) -> usize {
    while p < c.len() && !py_space(c[p]) {
        p += 1;
    }
    p
}

fn cs(c: &[char], a: usize, b: usize) -> String {
    c[a..b].iter().collect()
}

/// `/\*\s*was\s+(\S+)\s*\*/` from `from` on: (start, end, was).
fn find_was(c: &[char], from: usize) -> Option<(usize, usize, String)> {
    let mut i = from;
    while i + 1 < c.len() {
        if starts(c, i, "/*") {
            if let Some((e, w)) = was_at(c, i) {
                return Some((i, e, w));
            }
        }
        i += 1;
    }
    None
}

fn was_at(c: &[char], i: usize) -> Option<(usize, String)> {
    let mut p = skip_ws(c, i + 2);
    if !starts(c, p, "was") {
        return None;
    }
    p += 3;
    let q = skip_ws(c, p);
    if q == p {
        return None;
    }
    let r = run_end(c, q);
    for xe in (q + 1..=r).rev() {
        let t = skip_ws(c, xe);
        if starts(c, t, "*/") {
            return Some((t + 2, cs(c, q, xe)));
        }
    }
    None
}

/// `(?:class|interface|enum)\s+(\S+)\s*(?:/\*\s*was\s+(\S+)\s*\*/)?\s*\{`
fn class_header(s: &str) -> Option<(String, Option<String>)> {
    let kw = ["class", "interface", "enum"]
        .into_iter()
        .find(|k| s.starts_with(k))?;
    let c: Vec<char> = s.chars().collect();
    let st = kw.len();
    let ns = skip_ws(&c, st);
    if ns == st {
        return None;
    }
    let r = run_end(&c, ns);
    for e in (ns + 1..=r).rev() {
        let p = skip_ws(&c, e);
        if starts(&c, p, "/*") {
            if let Some((ge, w)) = was_at(&c, p) {
                let q = skip_ws(&c, ge);
                if c.get(q) == Some(&'{') {
                    return Some((cs(&c, ns, e), Some(w)));
                }
            }
        }
        if c.get(p) == Some(&'{') {
            return Some((cs(&c, ns, e), None));
        }
    }
    None
}

/// `// auto: (\w+)` and, with `conf`, `// auto: (\w+) ([0-9.]+)`.
fn auto_src(s: &str, conf: bool) -> Option<String> {
    let c: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < c.len() {
        if starts(&c, i, "// auto: ") {
            let p = i + 9;
            let mut q = p;
            while q < c.len() && is_word(c[q]) {
                q += 1;
            }
            if q > p {
                if !conf {
                    return Some(cs(&c, p, q));
                }
                if c.get(q) == Some(&' ')
                    && c.get(q + 1)
                        .is_some_and(|x| x.is_ascii_digit() || *x == '.')
                {
                    return Some(cs(&c, p, q));
                }
            }
        }
        i += 1;
    }
    None
}

/// `(.*?)(\S+)\s*\((.*)\)\s*$`: (return type, name, parameters).
fn method_shape(body: &str) -> Option<(String, String, String)> {
    let c: Vec<char> = body.chars().collect();
    let n = c.len();
    let last = (0..n).rev().find(|&i| !py_space(c[i]))?;
    if c[last] != ')' {
        return None;
    }
    for i in 0..n {
        if py_space(c[i]) {
            continue;
        }
        let r = run_end(&c, i);
        for e in (i + 1..=r).rev() {
            let p = skip_ws(&c, e);
            if p < last && c[p] == '(' {
                return Some((cs(&c, 0, i), cs(&c, i, e), cs(&c, p + 1, last)));
            }
        }
    }
    None
}

/// The classes of a names.map, as port-rust writes it.
pub fn parse_map(text: &str) -> Vec<MapClass> {
    let mut classes: Vec<MapClass> = Vec::new();
    let mut have = false;
    for line in py_lines(text) {
        let s = py_strip(line);
        if s.starts_with("//") || s.is_empty() {
            continue;
        }
        if let Some((name, was)) = class_header(s) {
            classes.push(MapClass {
                was: was.unwrap_or_else(|| name.clone()),
                name,
                src: auto_src(s, false).unwrap_or_else(|| "-".into()),
                ..Default::default()
            });
            have = true;
            continue;
        }
        if s.starts_with('}') || !have {
            continue;
        }
        let cur = classes.last_mut().unwrap();
        let src = match auto_src(s, true) {
            Some(a) => a,
            None if !s.contains("//") => "manual".into(),
            None => "auto".into(),
        };
        let mut body: String = match s.find("; //") {
            Some(i) => s[..i].to_string(),
            None => s.to_string(),
        };
        let mut locals: Vec<(String, String)> = Vec::new();
        if let Some((ls, g)) = find_locals(&body) {
            for kv in g.split(',') {
                if kv.contains('=') {
                    let kv = py_strip(kv);
                    let (k, v) = kv.split_once('=').unwrap();
                    let (k, v) = (py_strip(k).to_string(), py_strip(v).to_string());
                    match locals.iter_mut().find(|(a, _)| *a == k) {
                        Some(e) => e.1 = v,
                        None => locals.push((k, v)),
                    }
                }
            }
            body = body.chars().take(ls).collect();
        }
        let mut was = None;
        {
            let c: Vec<char> = body.chars().collect();
            if let Some((a, b, w)) = find_was(&c, 0) {
                was = Some(w);
                body = format!("{}{}", cs(&c, 0, a), cs(&c, b, c.len()));
            }
        }
        let body = py_strip(py_strip(&body).trim_end_matches(';')).to_string();
        if let Some((ret, name, params)) = method_shape(&body) {
            let mut ps: Vec<String> = Vec::new();
            let mut depth = 0i32;
            let mut curp = String::new();
            for ch in params.chars() {
                if ch == ',' && depth == 0 {
                    ps.push(std::mem::take(&mut curp));
                } else {
                    depth += (ch == '<') as i32;
                    depth -= (ch == '>') as i32;
                    curp.push(ch);
                }
            }
            if !py_strip(&curp).is_empty() {
                ps.push(curp);
            }
            let params = ps
                .iter()
                .map(|p| {
                    let v = py_rsplit1(p);
                    match v.as_slice() {
                        [t, n] => (t.to_string(), n.to_string()),
                        [t] => (t.to_string(), String::new()),
                        _ => (String::new(), String::new()),
                    }
                })
                .collect();
            let ret = py_strip(&ret).to_string();
            cur.methods.push(MapMethod {
                ctor: ret.is_empty(),
                ret,
                was: was.unwrap_or_else(|| name.clone()),
                name,
                params,
                locals,
                src,
            });
        } else {
            let parts = py_rsplit1(&body);
            if parts.len() == 2 {
                cur.fields.push(MapField {
                    ty: parts[0].to_string(),
                    name: parts[1].to_string(),
                    was: was.unwrap_or_else(|| parts[1].to_string()),
                    src,
                });
            }
        }
    }
    classes
}

/// `/\*\s*locals:\s*([^*]*)\*/`: (start in chars, the list).
fn find_locals(body: &str) -> Option<(usize, String)> {
    let c: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i + 1 < c.len() {
        if starts(&c, i, "/*") {
            let p = skip_ws(&c, i + 2);
            if starts(&c, p, "locals:") {
                let g = skip_ws(&c, p + 7);
                let mut j = g;
                while j < c.len() && c[j] != '*' {
                    j += 1;
                }
                if starts(&c, j, "*/") {
                    return Some((i, cs(&c, g, j)));
                }
            }
        }
        i += 1;
    }
    None
}

/// The member renamer's maps under a decompile folder (not under
/// `merged`): `owner.old desc -> new` → ((owner, new, desc), old), in order.
pub fn read_rename_map(dec: &Path) -> Vec<((String, String, String), String)> {
    let mut files = Vec::new();
    walk(dec, &mut files, &|root: &Path| {
        root.to_string_lossy().contains("merged")
    });
    files.retain(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with("rename-map.txt"))
    });
    let mut out: Vec<((String, String, String), String)> = Vec::new();
    let mut idx: HashMap<(String, String, String), usize> = HashMap::new();
    for f in files {
        let Ok(t) = read_text(&f) else { continue };
        for line in py_lines(&t) {
            if let Some((k, old)) = rename_line(line) {
                match idx.get(&k) {
                    Some(&i) => out[i].1 = old,
                    None => {
                        idx.insert(k.clone(), out.len());
                        out.push((k, old));
                    }
                }
            }
        }
    }
    out
}

/// `\s*(\S+)\.([^.\s]+)\s+(\S+)\s+->\s+(\S+)`
fn rename_line(line: &str) -> Option<((String, String, String), String)> {
    let c: Vec<char> = line.chars().collect();
    let a = skip_ws(&c, 0);
    let ae = run_end(&c, a);
    let t1 = cs(&c, a, ae);
    let dot = t1.rfind('.')?;
    let (owner, old) = (&t1[..dot], &t1[dot + 1..]);
    if owner.is_empty() || old.is_empty() {
        return None;
    }
    let b = skip_ws(&c, ae);
    if b == ae || b >= c.len() {
        return None;
    }
    let be = run_end(&c, b);
    let x = skip_ws(&c, be);
    if x == be || !starts(&c, x, "->") {
        return None;
    }
    let y = skip_ws(&c, x + 2);
    if y == x + 2 || y >= c.len() {
        return None;
    }
    let ye = run_end(&c, y);
    Some((
        (owner.replace('.', "/"), cs(&c, y, ye), cs(&c, b, be)),
        old.to_string(),
    ))
}

// ───────────────────────── metrics: a names.map against a corpus truth

const PRIM: &[(&str, &str)] = &[
    ("void", "V"),
    ("boolean", "Z"),
    ("byte", "B"),
    ("char", "C"),
    ("short", "S"),
    ("int", "I"),
    ("long", "J"),
    ("float", "F"),
    ("double", "D"),
];

const JL: &[(&str, &str)] = &[
    ("String", "java/lang/String"),
    ("Object", "java/lang/Object"),
    ("Thread", "java/lang/Thread"),
    ("StringBuffer", "java/lang/StringBuffer"),
    ("Integer", "java/lang/Integer"),
    ("Exception", "java/lang/Exception"),
    ("Runnable", "java/lang/Runnable"),
    ("Class", "java/lang/Class"),
    ("Long", "java/lang/Long"),
    ("Boolean", "java/lang/Boolean"),
    ("Character", "java/lang/Character"),
    ("Throwable", "java/lang/Throwable"),
    ("Byte", "java/lang/Byte"),
    ("Short", "java/lang/Short"),
];

fn lookup(t: &[(&'static str, &'static str)], k: &str) -> Option<&'static str> {
    t.iter().find(|(a, _)| *a == k).map(|(_, b)| *b)
}

/// `re.sub(r'<.*>', '', t).strip()`, the `[]` counted and dropped.
fn bare_type(t: &str) -> (String, usize) {
    let mut s = t.to_string();
    if let (Some(i), Some(j)) = (s.find('<'), s.rfind('>')) {
        if j > i {
            s.replace_range(i..=j, "");
        }
    }
    let s = py_strip(&s);
    let dims = s.matches("[]").count();
    (py_strip(&s.replace("[]", "")).to_string(), dims)
}

fn simple_name(t: &str) -> &str {
    t.rsplit('.').next().unwrap_or(t)
}

/// `\[*(?:L[^;]+;|\?[A-Za-z0-9_$]+|[ZBCSIJFDV])` (the `?` form only with `q`).
fn desc_tokens(s: &str, q: bool) -> Vec<String> {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let mut j = i;
        while j < c.len() && c[j] == '[' {
            j += 1;
        }
        let end = match c.get(j) {
            Some('L') => {
                let mut k = j + 1;
                while k < c.len() && c[k] != ';' {
                    k += 1;
                }
                (k > j + 1 && k < c.len()).then_some(k + 1)
            }
            _ => None,
        }
        .or_else(|| {
            if q && c.get(j) == Some(&'?') {
                let mut k = j + 1;
                while k < c.len() && (c[k].is_ascii_alphanumeric() || c[k] == '_' || c[k] == '$') {
                    k += 1;
                }
                (k > j + 1).then_some(k)
            } else {
                None
            }
        })
        .or_else(|| {
            c.get(j)
                .filter(|x| "ZBCSIJFDV".contains(**x))
                .map(|_| j + 1)
        });
        match end {
            Some(e) => {
                out.push(cs(&c, i, e));
                i = e;
            }
            None => i += 1,
        }
    }
    out
}

fn desc_match(p: &str, t: &str) -> bool {
    if p == t {
        return true;
    }
    let tp = desc_tokens(p, true);
    let tt = desc_tokens(t, false);
    if tp.len() != tt.len() {
        return false;
    }
    for (p, t) in tp.iter().zip(&tt) {
        if p == t {
            continue;
        }
        if p.contains('?') {
            let mut it = p.split('?');
            let pre = it.next().unwrap_or("");
            let ps = it.next().unwrap_or("");
            let ts = t.trim_end_matches(';').rsplit('/').next().unwrap_or("");
            let tpre: String = t.chars().take_while(|c| *c == '[').collect();
            if pre == tpre && ps == ts {
                continue;
            }
        }
        return false;
    }
    true
}

/// One graded names.map: the printed report and the JSON (`--json`).
pub struct Metrics {
    pub text: String,
    pub json: J,
}

type RenameMap = [((String, String, String), String)];

/// `names_metrics`: a names.map (`map_text`) against a corpus truth
/// (`truth.py`'s JSON) through the member renamer's map.
pub fn metrics(
    truth: &J,
    rmap: &RenameMap,
    map_text: &str,
    label: &str,
    map_arg: &str,
    misses_n: usize,
    src_filter: &str,
) -> Metrics {
    let m = parse_map(map_text);
    let mut new2was: HashMap<&str, &str> = HashMap::new();
    for c in &m {
        new2was.insert(&c.name, &c.was);
    }
    let tdesc = |t: &str| -> String {
        let (t, dims) = bare_type(t);
        let d = match lookup(PRIM, &t) {
            Some(p) => p.to_string(),
            None => {
                let s = simple_name(&t);
                if let Some(w) = new2was.get(s) {
                    format!("L{};", w.replace('.', "/"))
                } else if let Some(j) = lookup(JL, s) {
                    format!("L{j};")
                } else {
                    format!("?{s}")
                }
            }
        };
        format!("{}{d}", "[".repeat(dims))
    };
    let tclasses: HashMap<&str, &str> = truth
        .get("classes")
        .map(J::obj)
        .unwrap_or(&[])
        .iter()
        .map(|(k, v)| (k.as_str(), v.s()))
        .collect();
    let mut tfields: HashMap<(String, String), Vec<(String, String)>> = HashMap::new();
    for (k, v) in truth.get("fields").map(J::obj).unwrap_or(&[]) {
        let (cls, rest) = k.split_once('.').unwrap_or((k, ""));
        let (name, desc) = rest.split_once(':').unwrap_or((rest, ""));
        tfields
            .entry((cls.into(), name.into()))
            .or_default()
            .push((desc.into(), v.s().into()));
    }
    let mut tmeth: HashMap<(String, String), Vec<(String, &J)>> = HashMap::new();
    for (k, v) in truth.get("methods").map(J::obj).unwrap_or(&[]) {
        let (cls, rest) = k.split_once('.').unwrap_or((k, ""));
        let i = rest.find('(').unwrap_or(rest.len());
        tmeth
            .entry((cls.into(), rest[..i].into()))
            .or_default()
            .push((rest[i..].into(), v));
    }
    let unrename = |owner: &str, name: &str, dp: &str, is_m: bool| -> String {
        for ((o, n, d), old) in rmap {
            if o == owner && n == name && d.contains('(') == is_m && desc_match(dp, d) {
                return old.clone();
            }
        }
        name.to_string()
    };
    let kinds = ["classes", "fields", "methods", "params", "locals"];
    let mut r: Vec<OC> = vec![OC::default(); 5];
    let ki = |k: &str| kinds.iter().position(|x| *x == k).unwrap();
    let mut misses = ObjB::default();
    let mut bysrc: HashMap<(String, String, String), i64> = HashMap::new();
    let mut rec = |r: &mut Vec<OC>,
                   misses: &mut ObjB,
                   kind: &str,
                   g: &str,
                   pred: &str,
                   tr: &str,
                   wh: &str,
                   src: &str| {
        r[ki(kind)].inc(g);
        *bysrc
            .entry((kind.into(), src.into(), g.into()))
            .or_insert(0) += 1;
        let key = format!("{kind}:{g}");
        let row = J::Arr(vec![
            J::Str(wh.into()),
            J::Str(pred.into()),
            J::Str(tr.into()),
            J::Str(src.into()),
        ]);
        match misses.idx.get(&key) {
            Some(&i) => {
                if let J::Arr(v) = &mut misses.v[i].1 {
                    if v.len() < 5000 {
                        v.push(row);
                    }
                }
            }
            None => misses.set(key, J::Arr(vec![row])),
        }
    };
    let mut seen_cls: HashSet<String> = HashSet::new();
    for c in &m {
        let obf = c.was.replace('.', "/");
        let Some(tc) = tclasses.get(obf.as_str()) else {
            continue;
        };
        seen_cls.insert(obf.clone());
        let tr = simple_name(tc);
        if c.name == c.was && tr == obf {
            r[0].inc("kept");
        } else {
            let g = grade(Some(&c.name), tr, false);
            rec(&mut r, &mut misses, "classes", g, &c.name, tr, &obf, &c.src);
        }
        for f in &c.fields {
            let d = tdesc(&f.ty);
            let name = unrename(&obf, &f.was, &d, false);
            let cands: Vec<&(String, String)> = tfields
                .get(&(obf.clone(), name))
                .map(|v| v.iter().filter(|(dd, _)| desc_match(&d, dd)).collect())
                .unwrap_or_default();
            let Some((_, tr)) = cands.first() else {
                r[1].inc("unmatched");
                continue;
            };
            if *tr == f.was && f.was == f.name {
                r[1].inc("kept");
            } else {
                let g = grade(Some(&f.name), tr, false);
                let wh = format!("{obf}.{}", f.was);
                rec(&mut r, &mut misses, "fields", g, &f.name, tr, &wh, &f.src);
            }
        }
        for mm in &c.methods {
            let ps: String = mm.params.iter().map(|(t, _)| tdesc(t)).collect();
            let pd = format!(
                "({ps}){}",
                if mm.ctor {
                    "V".to_string()
                } else {
                    tdesc(&mm.ret)
                }
            );
            let mname = if mm.ctor { "<init>" } else { mm.was.as_str() };
            let oname = unrename(&obf, mname, &pd, true);
            let cands: Vec<&J> = tmeth
                .get(&(obf.clone(), oname.clone()))
                .map(|v| {
                    v.iter()
                        .filter(|(dd, _)| desc_match(&pd, dd))
                        .map(|(_, j)| *j)
                        .collect()
                })
                .unwrap_or_default();
            let Some(tv) = cands.first() else {
                r[2].inc("unmatched");
                continue;
            };
            let tname = tv.get("name").map(J::s).unwrap_or("");
            let wh = format!("{obf}.{}", mm.was);
            if !mm.ctor && tname != "<clinit>" {
                if tname == oname {
                    r[2].inc("kept");
                } else {
                    let g = grade(Some(&mm.name), tname, true);
                    let whd = format!("{wh}{pd}");
                    rec(
                        &mut r,
                        &mut misses,
                        "methods",
                        g,
                        &mm.name,
                        tname,
                        &whd,
                        &mm.src,
                    );
                }
            }
            if let Some(tps) = tv.get("params") {
                let tps = tps.arr();
                if tps.len() == mm.params.len() {
                    for ((_, pn), tn) in mm.params.iter().zip(tps) {
                        let tn = tn.s();
                        if !tn.is_empty() {
                            let g = grade(Some(pn), tn, false);
                            rec(&mut r, &mut misses, "params", g, pn, tn, &wh, "-");
                        }
                    }
                }
            }
            if let Some(tl) = tv.get("locals") {
                let tl: Vec<&str> = tl.arr().iter().map(J::s).collect();
                for (_, ln) in &mm.locals {
                    if tl.is_empty() {
                        r[4].inc("no_truth");
                        continue;
                    }
                    let gs: Vec<&str> = tl.iter().map(|t| grade(Some(ln), t, false)).collect();
                    let g = if gs.contains(&"exact") {
                        "exact"
                    } else if gs.contains(&"close") {
                        "close"
                    } else {
                        grade(Some(ln), "zzzz", false)
                    };
                    let shown = tl.iter().take(6).copied().collect::<Vec<_>>().join(",");
                    rec(&mut r, &mut misses, "locals", g, ln, &shown, &wh, "-");
                }
            }
        }
    }
    for obf in tclasses.keys() {
        if !seen_cls.contains(*obf) {
            r[0].inc("absent");
        }
    }
    let mut out = String::new();
    let _ = writeln!(out, "== {label} {map_arg}");
    let _ = writeln!(
        out,
        "{:<10} {:>6} {:>7} {:>7} {:>7} {:>7} {:>7}   (сохр./без пары)",
        "вид", "всего", "точно", "близко", "т+б", "промах", "нет"
    );
    let mut summary = ObjB::default();
    for (i, k) in kinds.iter().enumerate() {
        let c = &r[i];
        let (e, cl, mi, no) = (c.get("exact"), c.get("close"), c.get("miss"), c.get("none"));
        let tot = e + cl + mi + no;
        let pct = |x: i64| {
            if tot != 0 {
                100.0 * x as f64 / tot as f64
            } else {
                0.0
            }
        };
        let mut o = ObjB::default();
        for (a, b) in &c.0 {
            o.set(a.clone(), J::Int(*b));
        }
        o.set("total".into(), J::Int(tot));
        summary.set(k.to_string(), o.done());
        let _ = writeln!(
            out,
            "{:<10} {:>6} {:>6.1}% {:>6.1}% {:>6.1}% {:>6.1}% {:>6.1}%   ({}/{})",
            k,
            tot,
            pct(e),
            pct(cl),
            pct(e + cl),
            pct(mi),
            pct(no),
            c.get("kept"),
            c.get("unmatched") + c.get("absent") + c.get("no_truth")
        );
    }
    let nm = truth
        .get("methods")
        .map(J::obj)
        .unwrap_or(&[])
        .iter()
        .filter(|(k, v)| {
            let n = v.get("name").map(J::s).unwrap_or("");
            let obf_name = k
                .split_once('.')
                .map(|x| x.1)
                .unwrap_or("")
                .split('(')
                .next()
                .unwrap_or("");
            n != "<init>" && n != "<clinit>" && n != obf_name
        })
        .count() as i64;
    let tot3 = [
        ("classes", tclasses.len() as i64),
        (
            "fields",
            truth.get("fields").map(J::obj).unwrap_or(&[]).len() as i64,
        ),
        ("methods", nm),
    ];
    let parts: Vec<String> = tot3
        .iter()
        .enumerate()
        .map(|(i, (k, t))| {
            let ec = r[i].get("exact") + r[i].get("close");
            format!(
                "{k} {ec}/{t} = {:.1}% (точно {})",
                100.0 * ec as f64 / *t as f64,
                r[i].get("exact")
            )
        })
        .collect();
    let _ = writeln!(
        out,
        "от ВСЕГО эталона (переименованные обфускатором): {}",
        parts.join("; ")
    );
    let mut of_truth = ObjB::default();
    for (i, (k, t)) in tot3.iter().enumerate() {
        of_truth.set(
            k.to_string(),
            J::Obj(vec![
                ("total".into(), J::Int(*t)),
                ("exact".into(), J::Int(r[i].get("exact"))),
                ("close".into(), J::Int(r[i].get("close"))),
            ]),
        );
    }
    summary.set("of_truth".into(), of_truth.done());
    out.push_str(
        "(locals: доли от предложенных имён; 'нет' для них не считается — см. names.txt)\n",
    );
    out.push_str("по источнику (классы/поля/методы): вид источник: точно/близко/промах\n");
    for kind in ["classes", "fields", "methods"] {
        let srcs: BTreeSet<&str> = bysrc
            .keys()
            .filter(|k| k.0 == kind)
            .map(|k| k.1.as_str())
            .collect();
        let get = |s: &str, g: &str| {
            bysrc
                .get(&(kind.to_string(), s.to_string(), g.to_string()))
                .copied()
                .unwrap_or(0)
        };
        let items: Vec<String> = srcs
            .iter()
            .map(|s| {
                format!(
                    "{s} {}/{}/{}",
                    get(s, "exact"),
                    get(s, "close"),
                    get(s, "miss")
                )
            })
            .collect();
        let _ = writeln!(out, "  {kind}: {}", items.join("; "));
    }
    if misses_n > 0 {
        let mut keys: Vec<&(String, J)> = misses.v.iter().collect();
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        for (key, rows) in keys {
            if !key.ends_with(":miss") {
                continue;
            }
            let _ = writeln!(out, "-- {key}: первые {misses_n}");
            let sel = rows
                .arr()
                .iter()
                .filter(|x| src_filter.is_empty() || x.arr()[3].s() == src_filter)
                .take(misses_n);
            for x in sel {
                let a = x.arr();
                let _ = writeln!(
                    out,
                    "   {:<40} {:<24} настоящее: {:<24} [{}]",
                    a[0].s(),
                    a[1].s(),
                    a[2].s(),
                    a[3].s()
                );
            }
        }
    }
    let json = J::Obj(vec![
        ("summary".into(), summary.done()),
        ("misses".into(), misses.done()),
    ]);
    Metrics { text: out, json }
}

// ───────────────────────── truth: ProGuard's mapping + the debug build

/// One member line of a ProGuard mapping: (type, name, params, new name).
type MappingMember = (String, String, Option<Vec<String>>, String);

/// `:\d+:\d+` exactly.
fn is_line_numbers(s: &str) -> bool {
    let Some(r) = s.strip_prefix(':') else {
        return false;
    };
    let mut it = r.splitn(2, ':');
    let (a, b) = (it.next().unwrap_or(""), it.next());
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|c| c.is_ascii_digit());
    digits(a) && b.is_some_and(digits)
}

/// `\s+(?:\d+:\d+:)?(\S+) (\S+?)(\((.*)\))?(?::\d+:\d+)? -> (\S+)$`
fn mapping_member(line: &str) -> Option<MappingMember> {
    let lead = line.len() - line.trim_start_matches(py_space).len();
    if lead == 0 {
        return None;
    }
    let rest = &line[lead..];
    let idx = rest.rfind(" -> ")?;
    let new = &rest[idx + 4..];
    if new.is_empty() || new.chars().any(py_space) {
        return None;
    }
    let left = &rest[..idx];
    let mut tries = Vec::new();
    // the optional `\d+:\d+:` first
    if let Some(p) = strip_numbers_prefix(left) {
        tries.push(p);
    }
    tries.push(left);
    for l in tries {
        let te = l.find(|c: char| py_space(c)).unwrap_or(l.len());
        if te == 0 || !l[te..].starts_with(' ') {
            continue;
        }
        let typ = &l[..te];
        let n: Vec<char> = l[te + 1..].chars().collect();
        for k in 1..=n.len() {
            if py_space(n[k - 1]) {
                break;
            }
            let rem: String = n[k..].iter().collect();
            let name: String = n[..k].iter().collect();
            if rem.starts_with('(') {
                let found = rem
                    .char_indices()
                    .rev()
                    .filter(|(_, c)| *c == ')')
                    .find(|(j, _)| {
                        let tail = &rem[j + 1..];
                        tail.is_empty() || is_line_numbers(tail)
                    });
                if let Some((j, _)) = found {
                    let params = rem[1..j]
                        .split(',')
                        .filter(|p| !p.is_empty())
                        .map(String::from)
                        .collect();
                    return Some((typ.into(), name, Some(params), new.into()));
                }
            }
            if rem.is_empty() || is_line_numbers(&rem) {
                return Some((typ.into(), name, None, new.into()));
            }
        }
    }
    None
}

fn strip_numbers_prefix(s: &str) -> Option<&str> {
    let a = s.find(|c: char| !c.is_ascii_digit())?;
    if a == 0 || !s[a..].starts_with(':') {
        return None;
    }
    let r = &s[a + 1..];
    let b = r.find(|c: char| !c.is_ascii_digit())?;
    if b == 0 || !r[b..].starts_with(':') {
        return None;
    }
    Some(&r[b + 1..])
}

/// (orig class → obf class, members (orig class, obf class, …)).
type Mapping = (Vec<(String, String)>, Vec<(String, String, MappingMember)>);

fn parse_mapping(text: &str) -> Result<Mapping, String> {
    let mut classes: Vec<(String, String)> = Vec::new();
    let mut members = Vec::new();
    let mut cur: Option<(String, String)> = None;
    for line in py_lines(text) {
        let line = line.strip_suffix('\n').unwrap_or(line);
        if py_strip(line).is_empty() || line.starts_with('#') {
            continue;
        }
        if !line.starts_with(' ') {
            // (\S+) -> (\S+):
            let bad = || format!("mapping: unreadable class line: {line}");
            let te = line.find(|c: char| py_space(c)).ok_or_else(bad)?;
            if te == 0 || !line[te..].starts_with(" -> ") {
                return Err(bad());
            }
            let r = &line[te + 4..];
            let re = r.find(|c: char| py_space(c)).unwrap_or(r.len());
            let tok = &r[..re];
            let colon = tok.rfind(':').filter(|&i| i > 0).ok_or_else(bad)?;
            let (orig, obf) = (line[..te].to_string(), tok[..colon].to_string());
            classes.push((orig.clone(), obf.clone()));
            cur = Some((orig, obf));
            continue;
        }
        if let Some(m) = mapping_member(line) {
            let (o, b) = cur.clone().ok_or("mapping: a member before any class")?;
            members.push((o, b, m));
        }
    }
    Ok((classes, members))
}

fn desc_of(t: &str, cmap: &HashMap<String, String>) -> String {
    let mut t = t;
    let mut dims = 0;
    while let Some(x) = t.strip_suffix("[]") {
        dims += 1;
        t = x;
    }
    let d = match lookup(PRIM, t) {
        Some(p) => p.to_string(),
        None => format!(
            "L{};",
            cmap.get(t)
                .map(String::as_str)
                .unwrap_or(t)
                .replace('.', "/")
        ),
    };
    format!("{}{d}", "[".repeat(dims))
}

/// (index, start, name, descriptor) of a LocalVariableTable.
type Lvt = Vec<(u16, u16, String, String)>;

/// (name, descriptor) → (static, locals table) of a class.
type ClassMethods = HashMap<(String, String), (bool, Lvt)>;

/// A debug class file: its name and every method's (static, locals table).
fn class_locals(data: &[u8]) -> Result<(String, ClassMethods), String> {
    let u2 = |p: usize| -> Result<usize, String> {
        data.get(p..p + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
            .ok_or_else(|| "truncated class file".to_string())
    };
    let u4 = |p: usize| -> Result<usize, String> {
        data.get(p..p + 4)
            .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
            .ok_or_else(|| "truncated class file".to_string())
    };
    let n = u2(8)?;
    let (mut i, mut pos) = (1usize, 10usize);
    let mut utf: HashMap<usize, String> = HashMap::new();
    let mut cls: HashMap<usize, usize> = HashMap::new();
    while i < n {
        let tag = *data.get(pos).ok_or("truncated constant pool")?;
        pos += 1;
        match tag {
            1 => {
                let ln = u2(pos)?;
                let b = data.get(pos + 2..pos + 2 + ln).ok_or("truncated utf8")?;
                utf.insert(i, String::from_utf8_lossy(b).into_owned());
                pos += 2 + ln;
            }
            3 | 4 => pos += 4,
            5 | 6 => {
                pos += 8;
                i += 1;
            }
            7 => {
                cls.insert(i, u2(pos)?);
                pos += 2;
            }
            8 => pos += 2,
            9..=12 => pos += 4,
            t => return Err(format!("constant pool tag {t}")),
        }
        i += 1;
    }
    let s = |k: usize| -> Result<String, String> {
        utf.get(&k).cloned().ok_or_else(|| format!("no utf8 #{k}"))
    };
    let this = s(*cls.get(&u2(pos + 2)?).ok_or("no this class")?)?;
    pos += 6;
    pos += 2 + 2 * u2(pos)?;
    let nf = u2(pos)?;
    pos += 2;
    for _ in 0..nf {
        pos += 6;
        let na = u2(pos)?;
        pos += 2;
        for _ in 0..na {
            pos += 6 + u4(pos + 2)?;
        }
    }
    let mut methods = HashMap::new();
    let nm = u2(pos)?;
    pos += 2;
    for _ in 0..nm {
        let acc = u2(pos)?;
        let name = s(u2(pos + 2)?)?;
        let desc = s(u2(pos + 4)?)?;
        pos += 6;
        let na = u2(pos)?;
        pos += 2;
        let mut lvt = Vec::new();
        for _ in 0..na {
            let an = s(u2(pos)?)?;
            let ln = u4(pos + 2)?;
            let body = pos + 6;
            if an == "Code" {
                let cl = u4(body + 4)?;
                let mut q = body + 8 + cl;
                q += 2 + 8 * u2(q)?;
                let nca = u2(q)?;
                q += 2;
                for _ in 0..nca {
                    let can = s(u2(q)?)?;
                    let cln = u4(q + 2)?;
                    if can == "LocalVariableTable" {
                        let mut r = q + 6;
                        for _ in 0..u2(r)? {
                            let start = u2(r + 2)? as u16;
                            let ni = u2(r + 6)?;
                            let di = u2(r + 8)?;
                            let idx = u2(r + 10)? as u16;
                            lvt.push((idx, start, s(ni)?, s(di)?));
                            r += 10;
                        }
                    }
                    q += 6 + cln;
                }
            }
            pos += 6 + ln;
        }
        methods.insert((name, desc), (acc & 0x0008 != 0, lvt));
    }
    Ok((this, methods))
}

fn param_slots(desc: &str, is_static: bool) -> Vec<u16> {
    let inner = &desc[1..desc.find(')').unwrap_or(1)];
    let mut slots = Vec::new();
    let mut s: u16 = if is_static { 0 } else { 1 };
    for p in desc_tokens(inner, false) {
        if p == "V" {
            continue;
        }
        slots.push(s);
        s += if p == "J" || p == "D" { 2 } else { 1 };
    }
    slots
}

fn jar_entries(path: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| e.to_string())?;
        let name = e.name().to_string();
        if !name.ends_with(".class") {
            continue;
        }
        let mut b = Vec::new();
        e.read_to_end(&mut b).map_err(|e| e.to_string())?;
        out.push((name, b));
    }
    Ok(out)
}

/// `truth`: the truth of an obfuscated build — obfuscated names → real
/// names, parameters and locals from the debug build. (JSON, summary line).
pub fn truth(
    mapping_text: &str,
    debug_classes: &[(String, Vec<u8>)],
) -> Result<(J, String), String> {
    let (classes, members) = parse_mapping(mapping_text)?;
    let mut cmap: HashMap<String, String> = HashMap::new();
    for (o, b) in &classes {
        cmap.insert(o.clone(), b.clone());
    }
    let mut dbg: HashMap<String, ClassMethods> = HashMap::new();
    for (_, data) in debug_classes {
        let (this, ms) = class_locals(data)?;
        dbg.insert(this.replace('/', "."), ms);
    }
    // `dict(classes)` first: an original named twice keeps its first place
    let mut by_orig = ObjB::default();
    for (o, b) in &classes {
        by_orig.set(o.clone(), J::Str(b.clone()));
    }
    let mut rc = ObjB::default();
    for (o, b) in &by_orig.v {
        rc.set(b.s().replace('.', "/"), J::Str(o.clone()));
    }
    let mut rf = ObjB::default();
    let mut rm = ObjB::default();
    let empty = HashMap::new();
    for (orig_cls, obf_cls, (typ, name, params, new)) in &members {
        let oc = obf_cls.replace('.', "/");
        let Some(params) = params else {
            rf.set(
                format!("{oc}.{new}:{}", desc_of(typ, &cmap)),
                J::Str(name.clone()),
            );
            continue;
        };
        let clean = match name.rfind('$') {
            Some(i)
                if i + 1 < name.len()
                    && name[i + 1..]
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) =>
            {
                &name[..i]
            }
            _ => name.as_str(),
        };
        let changed = clean != name;
        let pd: String = params.iter().map(|p| desc_of(p, &cmap)).collect();
        let odesc = format!("({pd}){}", desc_of(typ, &cmap));
        let mut entry = vec![
            ("name".to_string(), J::Str(clean.to_string())),
            ("changed_signature".to_string(), J::Bool(changed)),
            ("orig_class".to_string(), J::Str(orig_cls.clone())),
        ];
        let ms = dbg.get(orig_cls).unwrap_or(&empty);
        let opd: String = params.iter().map(|p| desc_of(p, &empty_s())).collect();
        let orig_desc = format!("({opd}){}", desc_of(typ, &empty_s()));
        if !changed {
            if let Some((st, lvt)) = ms.get(&(name.clone(), orig_desc.clone())) {
                let slots = param_slots(&orig_desc, *st);
                let mut byslot: HashMap<u16, &str> = HashMap::new();
                for (idx, start, n, _) in lvt {
                    if *start == 0 {
                        byslot.entry(*idx).or_insert(n);
                    }
                }
                let ps: Vec<String> = slots
                    .iter()
                    .map(|s| byslot.get(s).copied().unwrap_or("").to_string())
                    .collect();
                let pset: HashSet<&str> = ps.iter().map(String::as_str).collect();
                let locals: BTreeSet<&str> = lvt
                    .iter()
                    .map(|l| l.2.as_str())
                    .filter(|n| *n != "this" && !pset.contains(n))
                    .collect();
                entry.push((
                    "params".into(),
                    J::Arr(ps.iter().map(|p| J::Str(p.clone())).collect()),
                ));
                entry.push((
                    "locals".into(),
                    J::Arr(locals.iter().map(|l| J::Str(l.to_string())).collect()),
                ));
            }
        }
        rm.set(format!("{oc}.{new}{odesc}"), J::Obj(entry));
    }
    let line = format!(
        "классов {}, полей {}, методов {}",
        rc.v.len(),
        rf.v.len(),
        rm.v.len()
    );
    let j = J::Obj(vec![
        ("classes".into(), rc.done()),
        ("fields".into(), rf.done()),
        ("methods".into(), rm.done()),
    ]);
    Ok((j, line))
}

fn empty_s() -> HashMap<String, String> {
    HashMap::new()
}

// ───────────────────────── twins: a person's names of a game

fn new2was_of(m: &[MapClass]) -> HashMap<String, String> {
    let mut h = HashMap::new();
    for c in m {
        h.insert(c.name.clone(), c.was.clone());
    }
    h
}

/// The summary lines of a twin grade (per kind, then ИТОГО).
fn twin_summary(
    r: &HashMap<(String, String), i64>,
    kinds: &[&str],
    tw: usize,
    gw: usize,
    itogo_right: &str,
) -> String {
    let g = |k: &str, x: &str| r.get(&(k.to_string(), x.to_string())).copied().unwrap_or(0);
    let mut out = String::new();
    for k in kinds {
        let tot: i64 = r.iter().filter(|(a, _)| a.0 == *k).map(|(_, v)| v).sum();
        let _ = writeln!(
            out,
            "{:<7} всего {:>tw$}: точно {:>gw$} близко {:>gw$} промах {:>gw$} нет {:>gw$}",
            k,
            tot,
            g(k, "exact"),
            g(k, "close"),
            g(k, "miss"),
            g(k, "none")
        );
    }
    let sum = |f: &dyn Fn(&str) -> bool| -> i64 {
        r.iter().filter(|(a, _)| f(&a.1)).map(|(_, v)| v).sum()
    };
    let tot = sum(&|_| true);
    let ok = sum(&|x| x == "exact" || x == "close");
    let _ = writeln!(
        out,
        "ИТОГО {tot}: {itogo_right} {ok}, промах {}, нет {}",
        sum(&|x| x == "miss"),
        sum(&|x| x == "none")
    );
    out
}

/// `twin`: a names.map against a twin's `twin-map.tsv` (every line of it).
pub fn twin(tsv: &str, map_text: &str, show: bool) -> Result<String, String> {
    let m = parse_map(map_text);
    let n2w = new2was_of(&m);
    let tdesc = |t: &str| -> String {
        let (t, dims) = bare_type(t);
        let d = match lookup(PRIM, &t) {
            Some(p) => p.to_string(),
            None => {
                let s = simple_name(&t);
                if let Some(w) = n2w.get(s) {
                    format!("L{w};")
                } else if let Some(j) = lookup(JL, s) {
                    format!("L{j};")
                } else {
                    let x = match s {
                        "Vector" => "java/util/Vector",
                        "Image" => "javax/microedition/lcdui/Image",
                        o => o,
                    };
                    format!("L{x};")
                }
            }
        };
        format!("{}{d}", "[".repeat(dims))
    };
    let mut got: HashMap<(String, String, String, String), (String, String)> = HashMap::new();
    for c in &m {
        got.insert(
            ("class".into(), c.was.clone(), "-".into(), "-".into()),
            (c.name.clone(), c.src.clone()),
        );
        for f in &c.fields {
            got.insert(
                ("field".into(), c.was.clone(), f.was.clone(), tdesc(&f.ty)),
                (f.name.clone(), f.src.clone()),
            );
        }
        for mm in &c.methods {
            if mm.ctor {
                continue;
            }
            let ps: String = mm.params.iter().map(|(t, _)| tdesc(t)).collect();
            let d = format!("({ps}){}", tdesc(&mm.ret));
            got.insert(
                ("method".into(), c.was.clone(), mm.was.clone(), d),
                (mm.name.clone(), mm.src.clone()),
            );
        }
    }
    let mut r: HashMap<(String, String), i64> = HashMap::new();
    let mut out = String::new();
    for line in py_lines(tsv) {
        if line.starts_with('#') || py_strip(line).is_empty() {
            continue;
        }
        let f: Vec<&str> = line
            .strip_suffix('\n')
            .unwrap_or(line)
            .split('\t')
            .collect();
        let [kind, owner, member, desc, name, conf, _ev] = f[..] else {
            return Err(format!("twin-map: not 7 columns: {line}"));
        };
        let (pred, src) = match got.get(&(kind.into(), owner.into(), member.into(), desc.into())) {
            Some((p, s)) => (Some(p.as_str()), s.as_str()),
            None => (None, "-"),
        };
        let mut g = grade(pred, name, kind == "method");
        if pred == Some(member) || (kind == "class" && pred == Some(owner)) {
            g = "none";
        }
        *r.entry((kind.into(), g.into())).or_insert(0) += 1;
        if show {
            let d = if desc == "-" { "" } else { desc };
            let _ = writeln!(
                out,
                "{:<6} {:<6} {}.{}{:<16} {:<22} настоящее {:<18} [{}] ({})",
                g,
                kind,
                owner,
                member,
                d,
                pred.unwrap_or("None"),
                name,
                src,
                conf
            );
        }
    }
    out.push_str(&twin_summary(
        &r,
        &["class", "field", "method"],
        3,
        2,
        "верно (точно+близко)",
    ));
    Ok(out)
}

/// The `simple` type of ewj/map grades: last segment, back to the
/// obfuscated name, `[]` kept.
fn simple_type(t: &str, n2w: &HashMap<String, String>) -> String {
    let (t, dims) = bare_type(t);
    let s = simple_name(&t);
    format!(
        "{}{}",
        n2w.get(s).map(String::as_str).unwrap_or(s),
        "[]".repeat(dims)
    )
}

/// `ewj`: a names.map against Earthworm Jim's iOS-twin rows
/// (`owner member param-types | … -> true name`).
pub fn ewj(compare: &str, map_text: &str, show: bool) -> Result<String, String> {
    let m = parse_map(map_text);
    let n2w = new2was_of(&m);
    let mut r: HashMap<(String, String), i64> = HashMap::new();
    let mut out = String::new();
    for line in py_lines(compare) {
        if !line.contains('|') || !line.contains("->") {
            continue;
        }
        let (left, right) = line.split_once('|').unwrap();
        let owner = *py_split(left).first().ok_or("ewj: an empty row")?;
        let skip = owner.chars().count();
        let rest_s: String = left.chars().skip(skip).collect();
        let rest = py_strip(&rest_s);
        let tr = right.rsplit_once("->").map(|x| x.1).unwrap_or("");
        let tr = py_strip(tr.split('[').next().unwrap_or(""));
        let cls = m.iter().find(|c| c.was == owner);
        let (kind, pred): (&str, Option<String>) = if rest.starts_with("(class)") {
            let p = cls.map(|c| c.name.clone()).filter(|p| p != owner);
            ("class", p)
        } else {
            let c: Vec<char> = rest.chars().collect();
            if c.is_empty() {
                return Err(format!("ewj: no member: {line}"));
            }
            let me = run_end(&c, 0);
            let member = cs(&c, 0, me);
            let ps_s = cs(&c, skip_ws(&c, me), c.len());
            let ps = py_strip(&ps_s);
            let mut pred = None;
            if let Some(cls) = cls {
                for x in &cls.methods {
                    if x.was != member || x.ctor {
                        continue;
                    }
                    let sig = x
                        .params
                        .iter()
                        .map(|(t, _)| simple_type(t, &n2w))
                        .collect::<Vec<_>>()
                        .join(",");
                    if (ps.is_empty() && sig.is_empty()) || (!ps.is_empty() && sig.starts_with(ps))
                    {
                        pred = Some(x.name.clone());
                        break;
                    }
                }
            }
            ("method", pred.filter(|p| *p != member))
        };
        let g = grade(pred.as_deref(), tr, kind == "method");
        *r.entry((kind.into(), g.into())).or_insert(0) += 1;
        if show {
            let _ = writeln!(
                out,
                "{:<6} {:<6} {}.{:<28} {:<22} настоящее {}",
                g,
                kind,
                owner,
                chars_take(rest, 28),
                pred.as_deref().unwrap_or("None"),
                tr
            );
        }
    }
    out.push_str(&twin_summary(
        &r,
        &["class", "method"],
        3,
        2,
        "верно (точно+близко)",
    ));
    Ok(out)
}

/// `map`: the person's lines of a twin's names.map (`truth_text`) grade the
/// auto names of a fresh `--names auto` run.
pub fn map_grade(truth_text: &str, pred_text: &str, show: bool) -> String {
    let filtered: String = py_lines(truth_text)
        .filter(|l| !(l.contains("/* was") && l.contains("// auto:") && !is_class_line(l)))
        .collect();
    let keyed = |text: &str| -> BTreeMap<(String, String, String, String), String> {
        let m = parse_map(text);
        let n2w = new2was_of(&m);
        let mut out = BTreeMap::new();
        for c in &m {
            for f in &c.fields {
                out.insert(
                    ("field".into(), c.was.clone(), f.was.clone(), String::new()),
                    f.name.clone(),
                );
            }
            for mm in &c.methods {
                if mm.ctor {
                    continue;
                }
                let sig = mm
                    .params
                    .iter()
                    .map(|(t, _)| simple_type(t, &n2w))
                    .collect::<Vec<_>>()
                    .join(",");
                out.insert(
                    ("method".into(), c.was.clone(), mm.was.clone(), sig),
                    mm.name.clone(),
                );
            }
        }
        out
    };
    let truth = keyed(&filtered);
    let pred = keyed(pred_text);
    let mut r: HashMap<(String, String), i64> = HashMap::new();
    let mut out = String::new();
    for (k, name) in &truth {
        let p = pred.get(k).filter(|p| **p != k.2);
        let g = grade(p.map(String::as_str), name, k.0 == "method");
        *r.entry((k.0.clone(), g.into())).or_insert(0) += 1;
        if show {
            let _ = writeln!(
                out,
                "{:<6} {:<6} {}.{}({}) {} настоящее {}",
                g,
                k.0,
                k.1,
                k.2,
                k.3,
                p.map(String::as_str).unwrap_or("None"),
                name
            );
        }
    }
    out.push_str(&twin_summary(&r, &["field", "method"], 4, 3, "верно"));
    out
}

/// `\s*(class|interface|enum)\b`
fn is_class_line(l: &str) -> bool {
    let t = l.trim_start_matches(py_space);
    ["class", "interface", "enum"].iter().any(|k| {
        t.strip_prefix(k)
            .is_some_and(|r| !r.chars().next().is_some_and(is_word))
    })
}

// ───────────────────────── the corpus: sums and tables of metrics files

fn summary_of(p: &Path) -> Result<J, String> {
    let j = parse_json(&read_text(p)?).map_err(|e| format!("{}: {e}", p.display()))?;
    j.get("summary")
        .cloned()
        .ok_or_else(|| format!("{}: no summary", p.display()))
}

/// `corpus-sum BASE NEW`: per project and in total, right/miss of two labels.
pub fn corpus_sum(metrics_dir: &Path, base: &str, new: &str) -> Result<String, String> {
    let suffix = format!("-{new}.json");
    let mut files: Vec<PathBuf> = std::fs::read_dir(metrics_dir)
        .map_err(|e| format!("{}: {e}", metrics_dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                !n.starts_with('.') && n.ends_with(&suffix) && n.len() >= suffix.len()
            })
        })
        .collect();
    files.sort();
    let kinds = ["classes", "fields", "methods"];
    let gs = ["exact", "close", "miss", "none"];
    let mut tot: [HashMap<(String, String), i64>; 2] = Default::default();
    let mut out = String::new();
    for f in files {
        let fname = f.file_name().unwrap().to_string_lossy().to_string();
        let n = &fname[..fname.len() - suffix.len()];
        let fb = metrics_dir.join(format!("{n}-{base}.json"));
        if !fb.exists() {
            continue;
        }
        let mut row = Vec::new();
        for (li, p) in [&fb, &f].into_iter().enumerate() {
            let s = summary_of(p)?;
            for k in kinds {
                let sk = s.get(k).cloned().unwrap_or(J::Null);
                for g in gs {
                    *tot[li].entry((k.into(), g.into())).or_insert(0) += sk.n(g);
                }
            }
            row.push(
                kinds
                    .iter()
                    .map(|k| {
                        let sk = s.get(k).cloned().unwrap_or(J::Null);
                        format!(
                            "{}:{}/{}",
                            &k[..1],
                            sk.n("exact") + sk.n("close"),
                            sk.n("miss")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
        let _ = writeln!(out, "{n:<12} {base}: {:<34} {new}: {}", row[0], row[1]);
    }
    out.push('\n');
    for k in kinds {
        let g = |i: usize, x: &str| {
            tot[i]
                .get(&(k.to_string(), x.to_string()))
                .copied()
                .unwrap_or(0)
        };
        let _ = writeln!(
            out,
            "{:<8} верно {:>5} -> {:<5} промах {:>5} -> {:<5} (точно {} -> {})",
            k,
            g(0, "exact") + g(0, "close"),
            g(1, "exact") + g(1, "close"),
            g(0, "miss"),
            g(1, "miss"),
            g(0, "exact"),
            g(1, "exact")
        );
    }
    Ok(out)
}

/// `-[^-]+\.json$` cut off: the project of a metrics file name.
fn project_of(f: &str) -> String {
    if let Some(i) = f.rfind('-') {
        let tail = &f[i + 1..];
        if tail.len() > 5 && tail.ends_with(".json") {
            return f[..i].to_string();
        }
    }
    f.to_string()
}

/// `corpus-table LABEL [LABEL2]`: a Markdown table of right/total per kind,
/// per project and per half (train/holdout); with two labels, before → after.
pub fn corpus_table(study: &Path, labels: &[String]) -> Result<String, String> {
    if labels.is_empty() || labels.len() > 2 {
        return Err("corpus-table: one or two labels".into());
    }
    let mdir = study.join("work/metrics");
    let split = |p: &str| -> String {
        let Ok(t) = std::fs::read_to_string(study.join(format!("corpus/projects/{p}.conf"))) else {
            return "train".into();
        };
        let c: Vec<char> = t.chars().collect();
        let mut i = 0;
        while i < c.len() {
            if starts(&c, i, "SPLIT=") {
                let mut j = i + 6;
                while j < c.len() && is_word(c[j]) {
                    j += 1;
                }
                if j > i + 6 {
                    return cs(&c, i + 6, j);
                }
            }
            i += 1;
        }
        "train".into()
    };
    let kinds = ["classes", "fields", "methods", "params", "locals"];
    type Row = [(i64, i64, i64); 5];
    let load = |p: &str, l: &str| -> Result<Option<Row>, String> {
        let f = mdir.join(format!("{p}-{l}.json"));
        if !f.exists() {
            return Ok(None);
        }
        let s = summary_of(&f)?;
        let mut r: Row = [(0, 0, 0); 5];
        for (i, k) in kinds.iter().enumerate() {
            let o = if i < 3 {
                s.get("of_truth")
                    .and_then(|x| x.get(k))
                    .cloned()
                    .ok_or_else(|| format!("{}: no of_truth.{k}", f.display()))?
            } else {
                s.get(k).cloned().unwrap_or(J::Null)
            };
            r[i] = (o.n("exact") + o.n("close"), o.n("exact"), o.n("total"));
        }
        Ok(Some(r))
    };
    let projects: BTreeSet<String> = std::fs::read_dir(&mdir)
        .map_err(|e| format!("{}: {e}", mdir.display()))?
        .flatten()
        .map(|e| project_of(&e.file_name().to_string_lossy()))
        .collect();
    let pc = |a: (i64, i64, i64)| {
        if a.2 != 0 {
            100.0 * a.0 as f64 / a.2 as f64
        } else {
            0.0
        }
    };
    let cell = |v: &[(i64, i64, i64)]| -> String {
        if v.len() == 1 {
            format!("{}/{} {:.1}%", v[0].0, v[0].2, pc(v[0]))
        } else {
            format!("{:.1}→{:.1}%", pc(v[0]), pc(v[1]))
        }
    };
    let mut out = String::new();
    let _ = writeln!(out, "| проект | часть | {} |", kinds.join(" | "));
    let _ = writeln!(out, "|---|---|{}", "---|".repeat(kinds.len()));
    let mut tot: HashMap<(&str, usize, usize), (i64, i64, i64)> = HashMap::new();
    for sp in ["train", "holdout"] {
        for p in &projects {
            if split(p) != sp {
                continue;
            }
            let mut rs = Vec::new();
            for l in labels {
                rs.push(load(p, l)?);
            }
            if rs.iter().any(Option::is_none) {
                continue;
            }
            let rs: Vec<Row> = rs.into_iter().flatten().collect();
            let cells: Vec<String> = (0..5)
                .map(|k| cell(&rs.iter().map(|r| r[k]).collect::<Vec<_>>()))
                .collect();
            let _ = writeln!(out, "| {p} | {sp} | {} |", cells.join(" | "));
            for (i, r) in rs.iter().enumerate() {
                for (k, x) in r.iter().enumerate() {
                    let t = tot.entry((sp, i, k)).or_insert((0, 0, 0));
                    t.0 += x.0;
                    t.1 += x.1;
                    t.2 += x.2;
                }
            }
        }
        if tot.contains_key(&(sp, 0, 2)) {
            let cells: Vec<String> = (0..5)
                .map(|k| {
                    cell(
                        &(0..labels.len())
                            .map(|i| tot[&(sp, i, k)])
                            .collect::<Vec<_>>(),
                    )
                })
                .collect();
            let _ = writeln!(out, "| **итого** | {sp} | {} |", cells.join(" | "));
        }
    }
    Ok(out)
}

// ───────────────────────── code-quality: constructs of the decompiled code

const FAIL_MARKS: &[&str] = &[
    "Couldn't be decompiled",
    "$VF:",
    "<undefinedtype>",
    "This method failed to decompile",
    "/* Error",
    "<unrepresentable>",
    "Exception decompiling",
];

pub const CQ_KEYS: &[&str] = &[
    "files",
    "lines",
    "for",
    "while",
    "do",
    "switch",
    "case",
    "try",
    "catch",
    "label",
    "break_label",
    "continue_label",
    "str_plus",
    "append",
    "ternary",
    "fail",
    "casts",
];

fn word_at(c: &[char], i: usize, w: &str) -> bool {
    starts(c, i, w) && (i == 0 || !is_word(c[i - 1]))
}

fn word_end(c: &[char], i: usize) -> bool {
    i >= c.len() || !is_word(c[i])
}

/// `\btodo_ai\b`
fn count_word(c: &[char], w: &str) -> i64 {
    let n = w.chars().count();
    (0..c.len())
        .filter(|&i| word_at(c, i, w) && word_end(c, i + n))
        .count() as i64
}

/// Comments out, string and char literals replaced by `"S"` and `'C'`.
fn strip_code(code: &str) -> Vec<char> {
    let c: Vec<char> = code.chars().collect();
    // /\*.*?\*/ (DOTALL) → ' '
    let mut a = Vec::with_capacity(c.len());
    let mut i = 0;
    while i < c.len() {
        if starts(&c, i, "/*") {
            if let Some(e) = (i + 2..c.len().saturating_sub(1)).find(|&j| starts(&c, j, "*/")) {
                a.push(' ');
                i = e + 2;
                continue;
            }
            a.extend_from_slice(&c[i..]);
            break;
        }
        a.push(c[i]);
        i += 1;
    }
    // //[^\n]* → ' '
    let mut b = Vec::with_capacity(a.len());
    let mut i = 0;
    while i < a.len() {
        if starts(&a, i, "//") {
            b.push(' ');
            while i < a.len() && a[i] != '\n' {
                i += 1;
            }
            continue;
        }
        b.push(a[i]);
        i += 1;
    }
    let lit = |s: Vec<char>, q: char, rep: &str, min: usize| -> Vec<char> {
        let mut o = Vec::with_capacity(s.len());
        let mut i = 0;
        while i < s.len() {
            if s[i] == q {
                let mut j = i + 1;
                let mut items = 0;
                let end = loop {
                    match s.get(j) {
                        None => break None,
                        Some(&x) if x == q => break (items >= min).then_some(j + 1),
                        Some('\\') => {
                            if s.get(j + 1).is_some_and(|x| *x != '\n') {
                                j += 2;
                                items += 1;
                            } else {
                                break None;
                            }
                        }
                        Some(_) => {
                            j += 1;
                            items += 1;
                        }
                    }
                };
                if let Some(e) = end {
                    o.extend(rep.chars());
                    i = e;
                    continue;
                }
            }
            o.push(s[i]);
            i += 1;
        }
        o
    };
    let s = lit(b, '"', "\"S\"", 0);
    lit(s, '\'', "'C'", 1)
}

/// `\bKW\s*X` (KW a keyword, X `(` or `{`).
fn count_kw(s: &[char], kw: &str, x: char) -> i64 {
    let n = kw.len();
    (0..s.len())
        .filter(|&i| word_at(s, i, kw) && s.get(skip_ws(s, i + n)) == Some(&x))
        .count() as i64
}

/// `(?m)^\s*(?!default\b)[A-Za-z_]\w*\s*:\s*(?:$|\{|for|while|do|switch|if|try)`
fn label_at(s: &[char], st: usize) -> Option<usize> {
    let q = skip_ws(s, st);
    if starts(s, q, "default") && word_end(s, q + 7) {
        return None;
    }
    if !s
        .get(q)
        .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
    {
        return None;
    }
    let mut r = q + 1;
    while r < s.len() && is_word(s[r]) {
        r += 1;
    }
    let t = skip_ws(s, r);
    if s.get(t) != Some(&':') {
        return None;
    }
    let u = t + 1;
    let w = skip_ws(s, u);
    if w == s.len() {
        return Some(w);
    }
    if s[w] == '{' {
        return Some(w + 1);
    }
    for k in ["for", "while", "do", "switch", "if", "try"] {
        if starts(s, w, k) {
            return Some(w + k.len());
        }
    }
    (u..w).rev().find(|&p| s[p] == '\n')
}

fn count_labels(s: &[char]) -> i64 {
    let mut n = 0;
    let mut pos = 0;
    let mut st = 0;
    while st <= s.len() {
        if st >= pos && (st == 0 || s[st - 1] == '\n') {
            if let Some(e) = label_at(s, st) {
                n += 1;
                pos = e;
                st = e;
                continue;
            }
        }
        st += 1;
    }
    n
}

/// `\bKW\s+[A-Za-z_]\w*\s*;`
fn count_jump_label(s: &[char], kw: &str) -> i64 {
    let n = kw.len();
    (0..s.len())
        .filter(|&i| {
            if !word_at(s, i, kw) {
                return false;
            }
            let p = skip_ws(s, i + n);
            if p == i + n
                || !s
                    .get(p)
                    .is_some_and(|c| c.is_ascii_alphabetic() || *c == '_')
            {
                return false;
            }
            let mut r = p + 1;
            while r < s.len() && is_word(s[r]) {
                r += 1;
            }
            s.get(skip_ws(s, r)) == Some(&';')
        })
        .count() as i64
}

/// Python's `str.splitlines()` boundaries.
fn is_line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\r'
            | '\u{b}'
            | '\u{c}'
            | '\u{1c}'
            | '\u{1d}'
            | '\u{1e}'
            | '\u{85}'
            | '\u{2028}'
            | '\u{2029}'
    )
}

/// The constructs of one Java file, added to `c`.
pub fn count_constructs(raw: &str, c: &mut HashMap<&'static str, i64>) {
    let rc: Vec<char> = raw.chars().collect();
    let mut fail = 0;
    for m in FAIL_MARKS {
        fail += raw.matches(m).count() as i64;
    }
    fail += count_word(&rc, "todo_ai");
    *c.entry("fail").or_default() += fail;
    let s = strip_code(raw);
    *c.entry("files").or_default() += 1;
    let mut lines = 0;
    let mut has = false;
    for (i, &ch) in s.iter().enumerate() {
        if is_line_break(ch) {
            if ch == '\r' && s.get(i + 1) == Some(&'\n') {
                continue;
            }
            lines += has as i64;
            has = false;
        } else if !py_space(ch) {
            has = true;
        }
    }
    lines += has as i64;
    *c.entry("lines").or_default() += lines;
    *c.entry("for").or_default() += count_kw(&s, "for", '(');
    *c.entry("do").or_default() += count_kw(&s, "do", '{');
    let closing_while = (0..s.len())
        .filter(|&i| {
            s[i] == '}' && {
                let p = skip_ws(&s, i + 1);
                starts(&s, p, "while") && s.get(skip_ws(&s, p + 5)) == Some(&'(')
            }
        })
        .count() as i64;
    *c.entry("while").or_default() += count_kw(&s, "while", '(') - closing_while;
    *c.entry("switch").or_default() += count_kw(&s, "switch", '(');
    // \bcase\b[^:]*:
    let mut case = 0;
    let mut i = 0;
    while i < s.len() {
        if word_at(&s, i, "case") && word_end(&s, i + 4) {
            match (i + 4..s.len()).find(|&j| s[j] == ':') {
                Some(j) => {
                    case += 1;
                    i = j + 1;
                    continue;
                }
                None => break,
            }
        }
        i += 1;
    }
    *c.entry("case").or_default() += case;
    *c.entry("try").or_default() += count_kw(&s, "try", '{');
    *c.entry("catch").or_default() += count_kw(&s, "catch", '(');
    *c.entry("label").or_default() += count_labels(&s);
    *c.entry("break_label").or_default() += count_jump_label(&s, "break");
    *c.entry("continue_label").or_default() += count_jump_label(&s, "continue");
    // "S"\s*\+|\+\s*"S"
    let mut plus = 0;
    let mut i = 0;
    while i < s.len() {
        if starts(&s, i, "\"S\"") {
            let p = skip_ws(&s, i + 3);
            if s.get(p) == Some(&'+') {
                plus += 1;
                i = p + 1;
                continue;
            }
        }
        if s[i] == '+' {
            let p = skip_ws(&s, i + 1);
            if starts(&s, p, "\"S\"") {
                plus += 1;
                i = p + 3;
                continue;
            }
        }
        i += 1;
    }
    *c.entry("str_plus").or_default() += plus;
    *c.entry("append").or_default() += (0..s.len())
        .filter(|&i| starts(&s, i, ".append") && s.get(skip_ws(&s, i + 7)) == Some(&'('))
        .count() as i64;
    // \?[^:;]*:
    let mut tern = 0;
    let mut i = 0;
    while i < s.len() {
        if s[i] == '?' {
            let mut j = i + 1;
            while j < s.len() && s[j] != ':' && s[j] != ';' {
                j += 1;
            }
            if j < s.len() && s[j] == ':' {
                tern += 1;
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    *c.entry("ternary").or_default() += tern;
    *c.entry("casts").or_default() += (0..s.len())
        .filter(|&i| {
            s[i] == '(' && {
                let p = skip_ws(&s, i + 1);
                ["byte", "short", "char", "int", "long"]
                    .iter()
                    .any(|t| starts(&s, p, t) && s.get(skip_ws(&s, p + t.len())) == Some(&')'))
            }
        })
        .count() as i64;
}

/// `code-quality ORIG DEC…`: a table of constructs per tree.
pub fn code_quality(roots: &[String]) -> String {
    let mut res = Vec::new();
    for r in roots {
        let mut c: HashMap<&'static str, i64> = HashMap::new();
        for k in CQ_KEYS {
            c.insert(k, 0);
        }
        for f in files_ending(Path::new(r), ".java") {
            if let Ok(t) = read_text(&f) {
                count_constructs(&t, &mut c);
            }
        }
        res.push((r, c));
    }
    let mut out = format!("{:<16}", "показатель");
    for (r, _) in &res {
        let t = r.trim_end_matches('/');
        let base = t.rsplit('/').next().unwrap_or(t);
        let _ = write!(out, "{:>16}", chars_take(base, 14));
    }
    out.push('\n');
    for k in CQ_KEYS {
        let _ = write!(out, "{k:<16}");
        for (_, c) in &res {
            let _ = write!(out, "{:>16}", c[k]);
        }
        out.push('\n');
    }
    out
}

// ───────────────────────── a jar's strings and the source version

/// The string constants of every class of a jar, unique, sorted.
pub fn jar_strings(path: &Path) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for (name, b) in jar_entries(path)? {
        if b.len() < 4 || b[0..4] != [0xCA, 0xFE, 0xBA, 0xBE] {
            continue;
        }
        let c = parse_class(&b).map_err(|e| format!("{name}: {e}"))?;
        out.extend(c.strings);
    }
    Ok(out)
}

/// `version-match JAR SRC…`: how many of the jar's strings (≥ 6 chars) the
/// Java sources of each tree contain.
pub fn version_match(jar: &Path, roots: &[String]) -> Result<String, String> {
    let strs: Vec<String> = jar_strings(jar)?
        .into_iter()
        .filter(|s| {
            s.chars().count() >= 6 && !s.contains('\n') && !s.contains('"') && !s.contains('\\')
        })
        .collect();
    let mut out = String::new();
    for r in roots {
        let mut text = Vec::new();
        for f in files_ending(Path::new(r), ".java") {
            if let Ok(t) = read_text(&f) {
                text.push(t);
            }
        }
        let text = text.join("\n");
        let (hit, miss): (Vec<&String>, Vec<&String>) =
            strs.iter().partition(|s| text.contains(s.as_str()));
        let ex: Vec<String> = miss.iter().take(6).map(|s| py_repr(s)).collect();
        let _ = writeln!(
            out,
            "{r}: {}/{} = {:.1}%  примеры промахов: [{}]",
            hit.len(),
            strs.len(),
            100.0 * hit.len() as f64 / strs.len().max(1) as f64,
            ex.join(", ")
        );
    }
    Ok(out)
}

/// Python's `repr` of a string (the common cases).
fn py_repr(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut o = String::new();
    o.push(q);
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if c == q => {
                o.push('\\');
                o.push(c);
            }
            c if (c as u32) < 0x20 || (0x7f..=0xa0).contains(&(c as u32)) || c == '\u{ad}' => {
                let _ = write!(o, "\\x{:02x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push(q);
    o
}

// ───────────────────────── an Antenna-style preprocessor

#[derive(Clone, Debug, PartialEq)]
enum PyV {
    None,
    Bool(bool),
    Int(i64),
    Str(String),
}

impl PyV {
    fn truthy(&self) -> bool {
        match self {
            PyV::None => false,
            PyV::Bool(b) => *b,
            PyV::Int(n) => *n != 0,
            PyV::Str(s) => !s.is_empty(),
        }
    }
    fn eq(&self, o: &PyV) -> bool {
        let num = |v: &PyV| match v {
            PyV::Bool(b) => Some(*b as i64),
            PyV::Int(n) => Some(*n),
            _ => None,
        };
        match (self, o) {
            (PyV::Str(a), PyV::Str(b)) => a == b,
            (PyV::None, PyV::None) => true,
            _ => matches!((num(self), num(o)), (Some(a), Some(b)) if a == b),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Int(i64),
    Str(String),
    Op(&'static str),
}

fn py_tokens(s: &str) -> Option<Vec<Tok>> {
    let c: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let x = c[i];
        if py_space(x) {
            i += 1;
        } else if x.is_alphabetic() || x == '_' {
            let st = i;
            while i < c.len() && is_word(c[i]) {
                i += 1;
            }
            out.push(Tok::Word(cs(&c, st, i)));
        } else if x.is_ascii_digit() {
            let st = i;
            while i < c.len() && c[i].is_ascii_digit() {
                i += 1;
            }
            if i < c.len() && is_word(c[i]) {
                return None;
            }
            let t = cs(&c, st, i);
            if t.len() > 1 && t.starts_with('0') && t.bytes().any(|b| b != b'0') {
                return None;
            }
            out.push(Tok::Int(t.parse().ok()?));
        } else if x == '"' || x == '\'' {
            let mut j = i + 1;
            let mut v = String::new();
            loop {
                match c.get(j) {
                    None | Some('\n') => return None,
                    Some(&y) if y == x => break,
                    Some('\\') => return None,
                    Some(&y) => v.push(y),
                }
                j += 1;
            }
            out.push(Tok::Str(v));
            i = j + 1;
        } else if starts(&c, i, "==") {
            out.push(Tok::Op("=="));
            i += 2;
        } else if starts(&c, i, "!=") {
            out.push(Tok::Op("!="));
            i += 2;
        } else if x == '(' {
            out.push(Tok::Op("("));
            i += 1;
        } else if x == ')' {
            out.push(Tok::Op(")"));
            i += 1;
        } else {
            return None;
        }
    }
    Some(out)
}

/// A tiny Python evaluator: `or`, `and`, `not`, `==`, `!=`, parentheses,
/// `True`/`False`/`None`, integers and strings. `None` = would raise.
fn py_eval(toks: &[Tok]) -> Option<PyV> {
    struct P<'a> {
        t: &'a [Tok],
        i: usize,
    }
    impl P<'_> {
        fn word(&self, w: &str) -> bool {
            matches!(self.t.get(self.i), Some(Tok::Word(x)) if x == w)
        }
        fn or(&mut self) -> Option<PyV> {
            let mut v = self.and()?;
            while self.word("or") {
                self.i += 1;
                let r = self.and()?;
                if !v.truthy() {
                    v = r;
                }
            }
            Some(v)
        }
        fn and(&mut self) -> Option<PyV> {
            let mut v = self.not()?;
            while self.word("and") {
                self.i += 1;
                let r = self.not()?;
                if v.truthy() {
                    v = r;
                }
            }
            Some(v)
        }
        fn not(&mut self) -> Option<PyV> {
            if self.word("not") {
                self.i += 1;
                return Some(PyV::Bool(!self.not()?.truthy()));
            }
            self.cmp()
        }
        fn cmp(&mut self) -> Option<PyV> {
            let first = self.atom()?;
            let mut res: Option<bool> = None;
            let mut left = first.clone();
            while let Some(Tok::Op(op)) = self.t.get(self.i) {
                let op = *op;
                if op != "==" && op != "!=" {
                    break;
                }
                self.i += 1;
                let right = self.atom()?;
                let r = left.eq(&right) == (op == "==");
                res = Some(res.unwrap_or(true) && r);
                left = right;
            }
            Some(match res {
                Some(b) => PyV::Bool(b),
                None => first,
            })
        }
        fn atom(&mut self) -> Option<PyV> {
            let t = self.t.get(self.i)?.clone();
            self.i += 1;
            match t {
                Tok::Word(w) => match w.as_str() {
                    "True" => Some(PyV::Bool(true)),
                    "False" => Some(PyV::Bool(false)),
                    "None" => Some(PyV::None),
                    _ => None,
                },
                Tok::Int(n) => Some(PyV::Int(n)),
                Tok::Str(s) => {
                    let mut s = s;
                    while let Some(Tok::Str(x)) = self.t.get(self.i) {
                        s.push_str(x);
                        self.i += 1;
                    }
                    Some(PyV::Str(s))
                }
                Tok::Op("(") => {
                    let v = self.or()?;
                    if self.t.get(self.i) != Some(&Tok::Op(")")) {
                        return None;
                    }
                    self.i += 1;
                    Some(v)
                }
                Tok::Op(_) => None,
            }
        }
    }
    let mut p = P { t: toks, i: 0 };
    let v = p.or()?;
    (p.i == toks.len()).then_some(v)
}

/// A `//#if` condition: `&&`/`||`/`!` and the symbols as booleans.
fn pp_eval(expr: &str, syms: &HashSet<String>) -> bool {
    let e = py_strip(expr).replace("&&", " and ").replace("||", " or ");
    let c: Vec<char> = e.chars().collect();
    let mut py = String::new();
    for (i, &x) in c.iter().enumerate() {
        if x == '!' && c.get(i + 1) != Some(&'=') {
            py.push_str(" not ");
        } else {
            py.push(x);
        }
    }
    let c: Vec<char> = py.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if c[i].is_ascii_alphabetic() || c[i] == '_' {
            let st = i;
            while i < c.len() && (c[i].is_ascii_alphanumeric() || c[i] == '_' || c[i] == '.') {
                i += 1;
            }
            let w = cs(&c, st, i);
            if ["and", "or", "not"].contains(&w.as_str()) {
                out.push_str(&w);
            } else {
                out.push_str(if syms.contains(&w) { "True" } else { "False" });
            }
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    py_tokens(&out)
        .and_then(|t| py_eval(&t))
        .is_some_and(|v| v.truthy())
}

const PP_DIRECTIVES: &[&str] = &[
    "ifdef", "ifndef", "if", "elifdef", "elifndef", "elif", "else", "endif", "define", "undefine",
];

fn first_word(arg: &str) -> String {
    py_split(arg)
        .first()
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// One file through the preprocessor: inactive lines commented out,
/// `//# code` of the active branch opened.
pub fn preprocess(text: &str, syms: &mut HashSet<String>) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut stack: Vec<(bool, bool, bool)> = Vec::new();
    let mut active = true;
    for line in text.split('\n') {
        let st = py_strip(line);
        let mut dir = None;
        if let Some(r) = st.strip_prefix("//#") {
            for d in PP_DIRECTIVES {
                if let Some(rest) = r.strip_prefix(d) {
                    if !rest.chars().next().is_some_and(is_word) {
                        dir = Some((*d, rest.trim_start_matches(py_space).to_string()));
                        break;
                    }
                }
            }
        }
        if let Some((d, arg)) = dir {
            match d {
                "ifdef" | "ifndef" | "if" => {
                    let w0 = first_word(&arg);
                    let c = match d {
                        "ifdef" => syms.contains(&w0),
                        "ifndef" => !syms.contains(&w0),
                        _ => pp_eval(&arg, syms),
                    };
                    stack.push((active, active && c, c));
                    active = active && c;
                }
                "elif" | "elifdef" | "elifndef" if !stack.is_empty() => {
                    let (pa, _, taken) = stack.pop().unwrap();
                    let c = if d == "elif" {
                        pp_eval(&arg, syms)
                    } else {
                        syms.contains(&first_word(&arg)) == (d == "elifdef")
                    };
                    let c = c && !taken;
                    stack.push((pa, pa && c, taken || c));
                    active = pa && c;
                }
                "else" if !stack.is_empty() => {
                    let (pa, _, taken) = stack.pop().unwrap();
                    stack.push((pa, pa && !taken, true));
                    active = pa && !taken;
                }
                "endif" if !stack.is_empty() => {
                    active = stack.pop().unwrap().0;
                }
                "define" if active => {
                    syms.insert(first_word(&arg));
                }
                "undefine" if active => {
                    syms.remove(&first_word(&arg));
                }
                _ => {}
            }
            out.push(format!("//{line}"));
            continue;
        }
        if active {
            let lead = line.len() - line.trim_start_matches(py_space).len();
            let r = &line[lead..];
            if r.starts_with("//#") && !r[3..].starts_with('#') {
                let mut rest = &r[3..];
                if let Some(c) = rest.chars().next().filter(|c| py_space(*c)) {
                    rest = &rest[c.len_utf8()..];
                }
                out.push(format!("{}{rest}", &line[..lead]));
            } else {
                out.push(line.to_string());
            }
        } else if !st.is_empty() && !st.starts_with("//") {
            out.push(format!("//{line}"));
        } else {
            out.push(line.to_string());
        }
    }
    out.join("\n")
}

const CP1251: [u16; 128] = [
    0x0402, 0x0403, 0x201A, 0x0453, 0x201E, 0x2026, 0x2020, 0x2021, 0x20AC, 0x2030, 0x0409, 0x2039,
    0x040A, 0x040C, 0x040B, 0x040F, 0x0452, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x0000, 0x2122, 0x0459, 0x203A, 0x045A, 0x045C, 0x045B, 0x045F, 0x00A0, 0x040E, 0x045E, 0x0408,
    0x00A4, 0x0490, 0x00A6, 0x00A7, 0x0401, 0x00A9, 0x0404, 0x00AB, 0x00AC, 0x00AD, 0x00AE, 0x0407,
    0x00B0, 0x00B1, 0x0406, 0x0456, 0x0491, 0x00B5, 0x00B6, 0x00B7, 0x0451, 0x2116, 0x0454, 0x00BB,
    0x0458, 0x0405, 0x0455, 0x0457, 0x0410, 0x0411, 0x0412, 0x0413, 0x0414, 0x0415, 0x0416, 0x0417,
    0x0418, 0x0419, 0x041A, 0x041B, 0x041C, 0x041D, 0x041E, 0x041F, 0x0420, 0x0421, 0x0422, 0x0423,
    0x0424, 0x0425, 0x0426, 0x0427, 0x0428, 0x0429, 0x042A, 0x042B, 0x042C, 0x042D, 0x042E, 0x042F,
    0x0430, 0x0431, 0x0432, 0x0433, 0x0434, 0x0435, 0x0436, 0x0437, 0x0438, 0x0439, 0x043A, 0x043B,
    0x043C, 0x043D, 0x043E, 0x043F, 0x0440, 0x0441, 0x0442, 0x0443, 0x0444, 0x0445, 0x0446, 0x0447,
    0x0448, 0x0449, 0x044A, 0x044B, 0x044C, 0x044D, 0x044E, 0x044F,
];

fn decode_cp1251(b: &[u8]) -> Result<String, String> {
    b.iter()
        .map(|&x| {
            if x < 0x80 {
                Ok(x as char)
            } else {
                match CP1251[(x - 0x80) as usize] {
                    0 => Err(format!("cp1251: undefined byte 0x{x:02x}")),
                    u => Ok(char::from_u32(u as u32).unwrap()),
                }
            }
        })
        .collect()
}

/// `antenna-pp SRC OUT SYMBOLS`: every `*.java` under SRC preprocessed into
/// OUT (UTF-8; a file that is not UTF-8 is read as CP1251).
pub fn antenna_pp(src: &Path, dst: &Path, symbols: &str) -> Result<(), String> {
    let syms: HashSet<String> = symbols
        .split(',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    for p in files_ending(src, ".java") {
        let rel = p.strip_prefix(src).map_err(|e| e.to_string())?;
        let q = dst.join(rel);
        if let Some(d) = q.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        let raw = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let t = match String::from_utf8(raw) {
            Ok(t) => t,
            Err(e) => decode_cp1251(e.as_bytes()).map_err(|x| format!("{}: {x}", p.display()))?,
        };
        let mut s = syms.clone();
        std::fs::write(&q, preprocess(&t, &mut s)).map_err(|e| format!("{}: {e}", q.display()))?;
    }
    Ok(())
}

/// `mpgram-lang EN_JSONC OUT_JAVA`: mpgram's `LangConstants` from its
/// English strings (keys in order, `_` left out).
pub fn mpgram_lang(jsonc: &str) -> Result<String, String> {
    let mut src = String::new();
    for s in py_lines(jsonc) {
        if py_strip(s).starts_with("//") {
            src.push('\n');
        } else if let Some(i) = s.find(" // ") {
            src.push_str(&s[..i]);
            src.push('\n');
        } else {
            src.push_str(s);
        }
    }
    let j = parse_json(&src)?;
    let keys: Vec<&str> = j
        .obj()
        .iter()
        .map(|(k, _)| k.as_str())
        .filter(|k| *k != "_")
        .collect();
    let mut out = String::from("public interface LangConstants {\n");
    for (i, k) in keys.iter().enumerate() {
        let _ = writeln!(out, "\tint L{k} = {};", i + 1);
    }
    let _ = write!(
        out,
        "\tint LLocaleStrings = {};\n\tint Lmpgram = 0;\n}}\n",
        keys.len() + 1
    );
    Ok(out)
}

// ───────────────────────── the JSON line of `[[grade]]`

/// The digits after the first place `pat` matches (`верно[^0-9]*(\d+)` with
/// `skip_non_digits`, else `pat(\d+)`).
fn number_after(t: &str, pat: &str, skip_non_digits: bool) -> Option<i64> {
    let mut from = 0;
    while let Some(i) = t[from..].find(pat) {
        let mut rest = &t[from + i + pat.len()..];
        if skip_non_digits {
            rest = rest.trim_start_matches(|c: char| !c.is_ascii_digit());
        }
        let d: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !d.is_empty() {
            return d.parse().ok();
        }
        from += i + pat.len();
    }
    None
}

/// `{"right": N, "wrong": M, "none": K}` from a metrics JSON (classes +
/// fields + methods) or from a grade's last line (ИТОГО …).
pub fn right_wrong(name: &str, text: &str) -> Option<String> {
    let (r, w, n) = if name.ends_with(".json") {
        let s = parse_json(text).ok()?.get("summary")?.clone();
        let (mut r, mut w, mut n) = (0, 0, 0);
        for k in ["classes", "fields", "methods"] {
            let x = s.get(k)?;
            r += x.n("exact") + x.n("close");
            w += x.n("miss");
            n += x.n("none");
        }
        (r, w, n)
    } else {
        let last = text.lines().last().unwrap_or("");
        let r = number_after(last, "верно", true)?;
        let w = number_after(last, "промах ", false)?;
        (r, w, number_after(last, "нет ", false).unwrap_or(0))
    };
    Some(format!("{{\"right\": {r}, \"wrong\": {w}, \"none\": {n}}}"))
}

// ───────────────────────── self-test: the grades must see spoils

const ST_MAP: &str = "class Screen /* was a */ { // auto: api 0.90 extends Canvas\n    Image image /* was b */; // auto: type 0.40 type Image\n    int count /* was c */; // auto: type 0.40 type int\n    void paint(Graphics g) /* was a */; // auto: api 0.90 overrides paint\n}\n";
const ST_TSV: &str = "class\ta\t-\t-\tGameScreen\thigh\tx\nfield\ta\tb\tLjavax/microedition/lcdui/Image;\tbackgroundImg\thigh\tx\nfield\ta\tc\tI\tcount\thigh\tx\n";

/// Spoils of a known case; each must change the grade. (caught, missed, log).
pub fn self_test() -> (u64, u64, String) {
    let base = twin(ST_TSV, ST_MAP, false).unwrap_or_default();
    let mut log = String::new();
    let (mut ok, mut blind) = (0u64, 0u64);
    let mut check = |what: &str, cond: bool| {
        let _ = writeln!(log, "{} {what}", if cond { "caught" } else { "BLIND" });
        if cond {
            ok += 1;
        } else {
            blind += 1;
        }
    };
    check(
        "base: 3 right",
        base.contains("ИТОГО 3: верно (точно+близко) 3, промах 0, нет 0"),
    );
    // a true name that shares nothing with the proposal
    let s = twin(&ST_TSV.replace("count", "velocity"), ST_MAP, false).unwrap_or_default();
    check("wrong truth → miss", s.contains("промах 1"));
    // the proposal falls back to the obfuscated name
    let s = twin(
        ST_TSV,
        &ST_MAP.replace("int count /* was c */", "int c /* was c */"),
        false,
    )
    .unwrap_or_default();
    check("obfuscated name → none", s.contains("нет 1"));
    // a generated name
    let s = twin(
        ST_TSV,
        &ST_MAP.replace("Image image", "Image b_1a2b3c4d"),
        false,
    )
    .unwrap_or_default();
    check("generated name → none", s.contains("нет 1"));
    check(
        "synonym img/image → close",
        grade(Some("image"), "backgroundImg", false) == "close",
    );
    check(
        "unrelated → miss",
        grade(Some("image"), "velocity", false) == "miss",
    );
    check(
        "getter prefix → exact",
        grade(Some("getCount"), "count", true) == "exact",
    );
    check("var3 → none", grade(Some("var3"), "count", false) == "none");
    // `ref`: the same names, the truth written as an outside rename map
    let (refs, _) = parse_ref_map(ST_REF);
    let n2 = |m: &str| ref_grade(&refs, &[], m, ST_REF_ARG, 0).text;
    check(
        "ref base: 3 right",
        n2(ST_MAP).contains(&ref_total_line(3, 3, 0, 0)),
    );
    check(
        "ref: wrong truth → miss",
        ref_grade(
            &parse_ref_map(&ST_REF.replace("=count", "=velocity")).0,
            &[],
            ST_MAP,
            ST_REF_ARG,
            0,
        )
        .text
        .contains(&ref_total_line(3, 2, 1, 0)),
    );
    check(
        "ref: obfuscated name → none",
        n2(&ST_MAP.replace("int count /* was c */", "int c /* was c */"))
            .contains(&ref_total_line(3, 2, 0, 1)),
    );
    check(
        "ref: other descriptor → no pair",
        n2(&ST_MAP.replace("int count /* was c */", "long count /* was c */"))
            .contains(&ref_total_line(3, 2, 0, 1)),
    );
    (ok, blind, log)
}

const ST_REF_ARG: &str = "self-test.ref";
const ST_REF: &str = "# self-test\nclass:a=GameScreen\na.b:Ljavax/microedition/lcdui/Image;=backgroundImg\na.c:I=count\n";

// ───────────────────────── ref: a names.map against a person's rename map

/// One line of an outside reference: the name a person gave an obfuscated
/// class, field or method.
#[derive(Clone, Debug, PartialEq)]
pub struct RefEntry {
    /// `class`, `field` or `method`.
    pub kind: &'static str,
    /// The obfuscated class, `/`-separated.
    pub owner: String,
    /// The obfuscated member (empty for a class).
    pub member: String,
    /// The member's JVM descriptor (empty for a class).
    pub desc: String,
    /// The person's name.
    pub name: String,
}

const REF_KINDS: [&str; 3] = ["class", "field", "method"];

fn is_java_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

/// An outside rename map, one name a line: `class:OBF=Name` and
/// `OWNER.member:DESCRIPTOR=Name` (a descriptor with `(` is a method's),
/// `#` starts a comment line. Constructors, static initialisers and lines
/// whose name is the obfuscated one are left out. Returns the entries and
/// the lines it could not read.
pub fn parse_ref_map(text: &str) -> (Vec<RefEntry>, Vec<String>) {
    let mut out = Vec::new();
    let mut bad = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let e = l.rsplit_once('=').and_then(|(key, name)| {
            let name = name.trim();
            let key = key.trim();
            if let Some(cls) = key.strip_prefix("class:") {
                let owner = cls.trim().replace('.', "/");
                let name = simple_name(name);
                return (is_java_name(name) && !owner.is_empty()).then(|| RefEntry {
                    kind: "class",
                    owner,
                    member: String::new(),
                    desc: String::new(),
                    name: name.to_string(),
                });
            }
            let (om, desc) = key.split_once(':')?;
            let (owner, member) = om.rsplit_once('.')?;
            let desc = desc.trim();
            if owner.is_empty() || member.is_empty() || desc.is_empty() || !is_java_name(name) {
                return None;
            }
            Some(RefEntry {
                kind: if desc.starts_with('(') {
                    "method"
                } else {
                    "field"
                },
                owner: owner.replace('.', "/"),
                member: member.to_string(),
                desc: desc.to_string(),
                name: name.to_string(),
            })
        });
        match e {
            Some(e) if e.member == "<init>" || e.member == "<clinit>" => {}
            Some(e) if e.kind != "class" && e.name == e.member => {}
            Some(e) if e.kind == "class" && e.name == simple_name(&e.owner.replace('/', ".")) => {}
            Some(e) => out.push(e),
            None => bad.push(line.to_string()),
        }
    }
    (out, bad)
}

/// One graded reference line.
#[derive(Clone, Debug, PartialEq)]
pub struct RefRow {
    pub entry: RefEntry,
    /// The guesser's name (`None`: the names.map has no such class or member).
    pub pred: Option<String>,
    /// The guess's source (`api`, `text`, `shape`…), `-` without one.
    pub src: String,
    /// `exact`, `close`, `miss` or `none`.
    pub grade: &'static str,
}

/// `desc_match`, and a `L<one>|<other>;` of a guess (a simple name several
/// mapped classes share) matches a jar descriptor naming any one of them.
fn ref_desc_match(p: &str, t: &str) -> bool {
    if !p.contains('|') {
        return desc_match(p, t);
    }
    let tp = desc_tokens(p, true);
    let tt = desc_tokens(t, false);
    tp.len() == tt.len()
        && tp.iter().zip(&tt).all(|(p, t)| {
            if !p.contains('|') {
                return desc_match(p, t);
            }
            let pd = p.trim_start_matches('[');
            let td = t.trim_start_matches('[');
            p.len() - pd.len() == t.len() - td.len()
                && td
                    .strip_prefix('L')
                    .and_then(|x| x.strip_suffix(';'))
                    .is_some_and(|c| {
                        pd.trim_start_matches('L')
                            .trim_end_matches(';')
                            .split('|')
                            .any(|k| k == c)
                    })
        })
}

/// Pairs every reference line with the names.map's guess and grades it.
/// A member renamed by Arlecchino's renamer is taken back to its jar name
/// through `rmap`; a member pairs only with one of a matching descriptor.
pub fn ref_rows(refs: &[RefEntry], rmap: &RenameMap, map_text: &str) -> Vec<RefRow> {
    let m = parse_map(map_text);
    // A class's full name (`p.Item`; the jar name's package when the line
    // has none) → its jar name; a simple name → every jar class that has
    // it, so two `Item`s of two packages never stand for each other.
    let mut full2was: HashMap<String, String> = HashMap::new();
    let mut simple2was: HashMap<String, Vec<String>> = HashMap::new();
    for c in &m {
        let was_dots = c.was.replace('/', ".");
        let was = was_dots.replace('.', "/");
        let full = match (c.name.contains('.'), was_dots.rsplit_once('.')) {
            (false, Some((pkg, _))) => format!("{pkg}.{}", c.name),
            _ => c.name.clone(),
        };
        full2was.insert(full, was.clone());
        let v = simple2was
            .entry(simple_name(&c.name).to_string())
            .or_default();
        if !v.contains(&was) {
            v.push(was);
        }
    }
    // A bare simple name several mapped classes share becomes
    // `L<one>|<other>;`: one of them (see `ref_desc_match`), never
    // java.lang's class of that name.
    let tdesc = |t: &str| -> String {
        let (t, dims) = bare_type(t);
        let d = match lookup(PRIM, &t) {
            Some(p) => p.to_string(),
            None => {
                let s = simple_name(&t);
                let user = if t.contains('.') {
                    full2was.get(&t).cloned()
                } else {
                    simple2was
                        .get(s)
                        .filter(|v| !v.is_empty())
                        .map(|v| v.join("|"))
                };
                if let Some(w) = user {
                    format!("L{w};")
                } else if let Some(j) = lookup(JL, s) {
                    format!("L{j};")
                } else {
                    format!("?{s}")
                }
            }
        };
        format!("{}{d}", "[".repeat(dims))
    };
    let unrename = |owner: &str, name: &str, dp: &str, is_m: bool| -> String {
        for ((o, n, d), old) in rmap {
            if o == owner && n == name && d.contains('(') == is_m && ref_desc_match(dp, d) {
                return old.clone();
            }
        }
        name.to_string()
    };
    // (kind, owner, jar name) → [(descriptor, guess, source)]
    type Guesses = HashMap<(&'static str, String, String), Vec<(String, String, String)>>;
    let mut got: Guesses = HashMap::new();
    for c in &m {
        let obf = c.was.replace('.', "/");
        got.entry(("class", obf.clone(), String::new()))
            .or_default()
            .push((
                String::new(),
                simple_name(&c.name).to_string(),
                c.src.clone(),
            ));
        for f in &c.fields {
            let d = tdesc(&f.ty);
            let old = unrename(&obf, &f.was, &d, false);
            got.entry(("field", obf.clone(), old)).or_default().push((
                d,
                f.name.clone(),
                f.src.clone(),
            ));
        }
        for mm in c.methods.iter().filter(|x| !x.ctor) {
            let ps: String = mm.params.iter().map(|(t, _)| tdesc(t)).collect();
            let d = format!("({ps}){}", tdesc(&mm.ret));
            let old = unrename(&obf, &mm.was, &d, true);
            got.entry(("method", obf.clone(), old)).or_default().push((
                d,
                mm.name.clone(),
                mm.src.clone(),
            ));
        }
    }
    refs.iter()
        .map(|e| {
            let hit = got
                .get(&(e.kind, e.owner.clone(), e.member.clone()))
                .and_then(|v| {
                    v.iter()
                        .find(|(d, _, _)| e.kind == "class" || ref_desc_match(d, &e.desc))
                });
            let (pred, src) = match hit {
                Some((_, p, s)) => (
                    Some(p.clone()),
                    if s.is_empty() { "-".into() } else { s.clone() },
                ),
                None => (None, "-".to_string()),
            };
            let unchanged = match (&pred, e.kind) {
                (Some(p), "class") => p == simple_name(&e.owner.replace('/', ".")),
                (Some(p), _) => *p == e.member,
                _ => false,
            };
            let g = if unchanged {
                "none"
            } else {
                grade(pred.as_deref(), &e.name, e.kind == "method")
            };
            RefRow {
                entry: e.clone(),
                pred,
                src,
                grade: g,
            }
        })
        .collect()
}

fn pct(a: i64, b: i64) -> f64 {
    if b == 0 {
        0.0
    } else {
        100.0 * a as f64 / b as f64
    }
}

/// The `ИТОГО` line of a `ref` grade (the self-test looks for it).
fn ref_total_line(total: i64, right: i64, miss: i64, none: i64) -> String {
    format!("ИТОГО {total}: верно (точно+близко) {right}, промах {miss}, нет {none}")
}

/// `ref`: every line of an outside rename map against a names.map. The
/// text: per kind the counts, the precision (right of the names it gave)
/// and the recall (right of the whole reference), the sources; with
/// `show` > 0 also that many lines of every grade (`usize::MAX`: all).
pub fn ref_grade(
    refs: &[RefEntry],
    rmap: &RenameMap,
    map_text: &str,
    ref_arg: &str,
    show: usize,
) -> Metrics {
    let rows = ref_rows(refs, rmap, map_text);
    let mut out = String::new();
    let _ = writeln!(out, "== ref {ref_arg}");
    let _ = writeln!(
        out,
        "{:<7} {:>6} {:>6} {:>6} {:>6} {:>6} {:>9} {:>9} {:>9}",
        "вид", "всего", "точно", "близко", "промах", "нет", "без пары", "точность", "полнота"
    );
    let mut summary = ObjB::default();
    let mut all = OC::default();
    let line = |out: &mut String, k: &str, c: &OC| {
        let (e, cl, mi, no) = (c.get("exact"), c.get("close"), c.get("miss"), c.get("none"));
        let tot = e + cl + mi + no;
        let _ = writeln!(
            out,
            "{:<7} {:>6} {:>6} {:>6} {:>6} {:>6} {:>9} {:>8.1}% {:>8.1}%",
            k,
            tot,
            e,
            cl,
            mi,
            no,
            c.get("unpaired"),
            pct(e + cl, e + cl + mi),
            pct(e + cl, tot)
        );
    };
    let jkind = |c: &OC| {
        let (e, cl, mi, no) = (c.get("exact"), c.get("close"), c.get("miss"), c.get("none"));
        let tot = e + cl + mi + no;
        let r1 = |x: f64| J::Float((x * 10.0).round() / 10.0);
        J::Obj(vec![
            ("total".into(), J::Int(tot)),
            ("exact".into(), J::Int(e)),
            ("close".into(), J::Int(cl)),
            ("miss".into(), J::Int(mi)),
            ("none".into(), J::Int(no)),
            ("unpaired".into(), J::Int(c.get("unpaired"))),
            ("precision".into(), r1(pct(e + cl, e + cl + mi))),
            ("precision_exact".into(), r1(pct(e, e + cl + mi))),
            ("recall".into(), r1(pct(e + cl, tot))),
        ])
    };
    for k in REF_KINDS {
        let mut c = OC::default();
        for r in rows.iter().filter(|r| r.entry.kind == k) {
            c.inc(r.grade);
            all.inc(r.grade);
            if r.pred.is_none() {
                c.inc("unpaired");
                all.inc("unpaired");
            }
        }
        line(&mut out, k, &c);
        summary.set(k.to_string(), jkind(&c));
    }
    line(&mut out, "всё", &all);
    summary.set("all".into(), jkind(&all));
    let (e, cl, mi, no) = (
        all.get("exact"),
        all.get("close"),
        all.get("miss"),
        all.get("none"),
    );
    out.push_str(&ref_total_line(e + cl + mi + no, e + cl, mi, no));
    out.push('\n');
    out.push_str("точность = верно / (верно + промах), полнота = верно / всего; без пары — нет в names.map\n");
    out.push_str("по источнику: вид источник: точно/близко/промах/нет\n");
    for k in REF_KINDS {
        let mut by: BTreeMap<&str, [i64; 4]> = BTreeMap::new();
        for r in rows
            .iter()
            .filter(|r| r.entry.kind == k && r.pred.is_some())
        {
            let i = ["exact", "close", "miss", "none"]
                .iter()
                .position(|g| *g == r.grade)
                .unwrap_or(3);
            by.entry(r.src.as_str()).or_default()[i] += 1;
        }
        let items: Vec<String> = by
            .iter()
            .map(|(s, v)| format!("{s} {}/{}/{}/{}", v[0], v[1], v[2], v[3]))
            .collect();
        let _ = writeln!(out, "  {k}: {}", items.join("; "));
    }
    if show > 0 {
        for g in ["miss", "none", "close", "exact"] {
            let sel: Vec<&RefRow> = rows.iter().filter(|r| r.grade == g).collect();
            if sel.is_empty() {
                continue;
            }
            let _ = writeln!(out, "-- {g}: {}", sel.len());
            for r in sel.iter().take(show) {
                let e = &r.entry;
                let wh = match e.kind {
                    "class" => e.owner.clone(),
                    _ => format!("{}.{}{}", e.owner, e.member, e.desc),
                };
                let _ = writeln!(
                    out,
                    "   {:<6} {:<40} {:<24} настоящее: {:<24} [{}]",
                    e.kind,
                    wh,
                    r.pred.as_deref().unwrap_or("—"),
                    e.name,
                    r.src
                );
            }
        }
    }
    let jrows = rows
        .iter()
        .map(|r| {
            let e = &r.entry;
            J::Obj(vec![
                ("kind".into(), J::Str(e.kind.into())),
                ("owner".into(), J::Str(e.owner.clone())),
                ("member".into(), J::Str(e.member.clone())),
                ("desc".into(), J::Str(e.desc.clone())),
                ("truth".into(), J::Str(e.name.clone())),
                (
                    "guess".into(),
                    r.pred.clone().map(J::Str).unwrap_or(J::Null),
                ),
                ("source".into(), J::Str(r.src.clone())),
                ("grade".into(), J::Str(r.grade.into())),
            ])
        })
        .collect();
    let json = J::Obj(vec![
        ("summary".into(), summary.done()),
        ("rows".into(), J::Arr(jrows)),
    ]);
    Metrics { text: out, json }
}

// ───────────────────────── the command

fn usage() -> &'static str {
    "brighella grade — the name guesser's grades and the corpus stand's tools
  metrics TRUTH.json DEC_DIR NAMES.map [--json OUT] [--label L] [--misses N] [--src S]
  truth MAPPING.txt CLASSES-DEBUG.jar OUT.json
  twin TWIN.tsv NAMES.map [--show]
  ewj METRIC-COMPARE.txt NAMES.map [--show]
  map TRUTH.map PRED.map [--show]
  ref REF.map NAMES.map [DEC_DIR] [--misses N | --show] [--json OUT]
                          (a person's rename map: class:OBF=Name, OWNER.member:DESC=Name;
                           DEC_DIR takes renamed members back through rename-map.txt)
  twin-truth TWIN.tsv OUT.json [low|medium|high]
  twin-map TWIN.tsv BASE.map OUT.map [low|medium|high] [--tag T]
  pack-texts PACKFILE
  corpus-sum BASE NEW [--study DIR]
  corpus-table LABEL [LABEL2] [--study DIR]
  code-quality ORIG_SRC DEC_DIR [DEC_DIR…]
  jar-strings JAR
  version-match JAR SRC_DIR [SRC_DIR…]
  antenna-pp SRC OUT SYMBOLS
  mpgram-lang EN_JSONC OUT_JAVA
  right-wrong FILE        (metrics .json or a grade's text: the [[grade]] JSON line)
  self-test               (spoils a known case; exit 1 when one goes unseen)
--study defaults to ~/build/jimm-study."
}

struct Args {
    pos: Vec<String>,
    opt: HashMap<String, String>,
    flags: HashSet<String>,
}

fn parse_args(args: &[String], with_value: &[&str]) -> Args {
    let mut a = Args {
        pos: vec![],
        opt: HashMap::new(),
        flags: HashSet::new(),
    };
    let mut i = 0;
    while i < args.len() {
        let x = &args[i];
        if let Some(name) = x.strip_prefix("--") {
            if let Some((k, v)) = name.split_once('=') {
                a.opt.insert(k.into(), v.into());
            } else if with_value.contains(&name) {
                a.opt
                    .insert(name.into(), args.get(i + 1).cloned().unwrap_or_default());
                i += 1;
            } else {
                a.flags.insert(name.into());
            }
        } else {
            a.pos.push(x.clone());
        }
        i += 1;
    }
    a
}

fn need(a: &Args, n: usize) -> Result<(), String> {
    if a.pos.len() < n {
        Err(usage().into())
    } else {
        Ok(())
    }
}

fn write_file(p: &str, s: &str) -> Result<(), String> {
    std::fs::write(p, s).map_err(|e| format!("{p}: {e}"))
}

fn run(args: &[String]) -> Result<i32, String> {
    let Some(sub) = args.first() else {
        return Err(usage().into());
    };
    let a = parse_args(&args[1..], &["json", "label", "misses", "src", "study"]);
    let study = expand(
        a.opt
            .get("study")
            .map(String::as_str)
            .unwrap_or("~/build/jimm-study"),
    );
    let p = |i: usize| a.pos[i].as_str();
    let show = a.flags.contains("show");
    match sub.as_str() {
        "metrics" => {
            need(&a, 3)?;
            let t =
                parse_json(&read_text(Path::new(p(0)))?).map_err(|e| format!("{}: {e}", p(0)))?;
            let rmap = read_rename_map(Path::new(p(1)));
            let map = read_text(Path::new(p(2)))?;
            let n = a
                .opt
                .get("misses")
                .map(|s| s.parse().unwrap_or(0))
                .unwrap_or(0);
            let empty = String::new();
            let m = metrics(
                &t,
                &rmap,
                &map,
                a.opt.get("label").unwrap_or(&empty),
                p(2),
                n,
                a.opt.get("src").unwrap_or(&empty),
            );
            print!("{}", m.text);
            if let Some(j) = a.opt.get("json") {
                write_file(j, &py_json(&m.json))?;
            }
        }
        "ref" => {
            need(&a, 2)?;
            let (refs, bad) = parse_ref_map(&read_text(Path::new(p(0)))?);
            for l in bad.iter().take(5) {
                eprintln!("grade ref: not a rename line: {l}");
            }
            if bad.len() > 5 {
                eprintln!("grade ref: {} unreadable lines in all", bad.len());
            }
            let rmap = a
                .pos
                .get(2)
                .map(|d| read_rename_map(Path::new(d)))
                .unwrap_or_default();
            let n = if show {
                usize::MAX
            } else {
                a.opt
                    .get("misses")
                    .map(|s| s.parse().unwrap_or(0))
                    .unwrap_or(0)
            };
            let m = ref_grade(&refs, &rmap, &read_text(Path::new(p(1)))?, p(0), n);
            print!("{}", m.text);
            if let Some(j) = a.opt.get("json") {
                write_file(j, &py_json(&m.json))?;
            }
        }
        "truth" => {
            need(&a, 3)?;
            let (j, line) = truth(&read_text(Path::new(p(0)))?, &jar_entries(Path::new(p(1)))?)?;
            write_file(p(2), &py_json(&j))?;
            println!("{line}");
        }
        "twin" => {
            need(&a, 2)?;
            print!(
                "{}",
                twin(
                    &read_text(Path::new(p(0)))?,
                    &read_text(Path::new(p(1)))?,
                    show
                )?
            );
        }
        "ewj" => {
            need(&a, 2)?;
            print!(
                "{}",
                ewj(
                    &read_text(Path::new(p(0)))?,
                    &read_text(Path::new(p(1)))?,
                    show
                )?
            );
        }
        "map" => {
            need(&a, 2)?;
            print!(
                "{}",
                map_grade(
                    &read_text(Path::new(p(0)))?,
                    &read_text(Path::new(p(1)))?,
                    show
                )
            );
        }
        "twin-truth" => {
            need(&a, 2)?;
            let lv = a.pos.get(2).map(String::as_str).unwrap_or("low");
            let (j, line) = twin_truth(&read_text(Path::new(p(0)))?, lv)?;
            write_file(p(1), &py_json(&j))?;
            println!("{line}");
        }
        "twin-map" => {
            // positionals TSV BASE OUT [confidence]; `--tag T` anywhere, its
            // value is not a positional
            let (plain, tag) = twin_map_args(&args[1..]);
            if plain.len() < 3 {
                return Err(usage().into());
            }
            let lv = plain.get(3).map(|s| s.as_str()).unwrap_or("medium");
            let tag = tag.unwrap_or("twin-data");
            let tsv = read_text(Path::new(plain[0]))?;
            let base = read_text(Path::new(plain[1]))?;
            match twin_map(&tsv, &base, lv, tag) {
                Ok((m, notes)) => {
                    write_file(plain[2], &m)?;
                    eprint!("{notes}");
                }
                Err(e) => {
                    eprintln!("{e}");
                    return Ok(1);
                }
            }
        }
        "pack-texts" => {
            need(&a, 1)?;
            let b = std::fs::read(p(0)).map_err(|e| format!("{}: {e}", p(0)))?;
            print!("{}", pack_texts(&b)?);
        }
        "corpus-sum" => {
            need(&a, 2)?;
            print!("{}", corpus_sum(&study.join("work/metrics"), p(0), p(1))?);
        }
        "corpus-table" => {
            need(&a, 1)?;
            print!("{}", corpus_table(&study, &a.pos)?);
        }
        "code-quality" => {
            need(&a, 1)?;
            print!("{}", code_quality(&a.pos));
        }
        "jar-strings" => {
            need(&a, 1)?;
            for s in jar_strings(Path::new(p(0)))? {
                println!("{}", s.replace('\n', "\\n"));
            }
        }
        "version-match" => {
            need(&a, 2)?;
            print!("{}", version_match(Path::new(p(0)), &a.pos[1..])?);
        }
        "antenna-pp" => {
            need(&a, 2)?;
            antenna_pp(
                Path::new(p(0)),
                Path::new(p(1)),
                a.pos.get(2).map(String::as_str).unwrap_or(""),
            )?;
        }
        "mpgram-lang" => {
            need(&a, 2)?;
            write_file(p(1), &mpgram_lang(&read_text(Path::new(p(0)))?)?)?;
        }
        "right-wrong" => {
            need(&a, 1)?;
            if let Some(l) = right_wrong(p(0), &read_text(Path::new(p(0)))?) {
                println!("{l}");
            }
        }
        "self-test" => {
            let (ok, blind, log) = self_test();
            print!("{log}");
            println!("self-test: {}", if blind == 0 { "OK" } else { "BLIND" });
            println!("{{\"right\": {ok}, \"wrong\": {blind}, \"none\": 0}}");
            return Ok(if blind == 0 { 0 } else { 1 });
        }
        "-h" | "--help" | "help" => println!("{}", usage()),
        _ => return Err(usage().into()),
    }
    Ok(0)
}

/// `brighella grade …`
pub fn main(args: &[String]) -> i32 {
    match run(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("brighella grade: {e}");
            2
        }
    }
}

// ───────────────────────── twin tools: truth, author map, VV texts

const CONF_ORDER: &[(&str, u8)] = &[("low", 0), ("medium", 1), ("high", 2)];

fn conf_level(c: &str) -> Result<u8, String> {
    lookup_u8(c).ok_or_else(|| format!("unknown confidence {c:?}"))
}

fn lookup_u8(c: &str) -> Option<u8> {
    CONF_ORDER.iter().find(|(a, _)| *a == c).map(|(_, b)| *b)
}

/// `twin-map`'s arguments: the positionals (TSV, BASE, OUT, an optional
/// confidence) and the value of `--tag`, which is never a positional.
fn twin_map_args(raw: &[String]) -> (Vec<&String>, Option<&str>) {
    let mut plain = Vec::new();
    let mut tag = None;
    let mut it = raw.iter();
    while let Some(x) = it.next() {
        if x == "--tag" {
            tag = it.next().map(String::as_str);
        } else if !x.starts_with("--") {
            plain.push(x);
        }
    }
    (plain, tag)
}

/// The 7 columns of a twin-map.tsv line (comments and blank lines: None).
fn tsv_rows(tsv: &str) -> Result<Vec<[String; 7]>, String> {
    let mut out = Vec::new();
    for line in py_lines(tsv) {
        if line.starts_with('#') || py_strip(line).is_empty() {
            continue;
        }
        let f: Vec<&str> = line.trim_end_matches('\n').split('\t').collect();
        let row: [String; 7] = f
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| format!("twin-map: not 7 columns: {line}"))?;
        out.push(row);
    }
    Ok(out)
}

/// `twin-truth TSV OUT [low|medium|high]`: a twin's names as a truth in the
/// `metrics` format (keys are the member renamer's names). (JSON, counts).
pub fn twin_truth(tsv: &str, minconf: &str) -> Result<(J, String), String> {
    let mut c = ObjB::default();
    let mut f = ObjB::default();
    let mut m = ObjB::default();
    for [kind, owner, member, desc, name, conf, _] in tsv_rows(tsv)? {
        if conf_level(&conf)? < conf_level(minconf)? {
            continue;
        }
        match kind.as_str() {
            "class" => c.set(owner, J::Str(name)),
            "field" => f.set(format!("{owner}.{member}:{desc}"), J::Str(name)),
            _ => m.set(
                format!("{owner}.{member}{desc}"),
                J::Obj(vec![("name".into(), J::Str(name))]),
            ),
        }
    }
    let line = format!("{} {} {}", c.v.len(), f.v.len(), m.v.len());
    Ok((
        J::Obj(vec![
            ("classes".into(), c.done()),
            ("fields".into(), f.done()),
            ("methods".into(), m.done()),
        ]),
        line,
    ))
}

/// `^(class|interface)\s+(\S+)\s*/\*\s*was\s+(\S+)\s*\*/` → (name, was).
fn map_class_was(s: &str) -> Option<(String, String)> {
    let kw = ["class", "interface"]
        .into_iter()
        .find(|k| s.starts_with(k))?;
    let c: Vec<char> = s.chars().collect();
    let ns = skip_ws(&c, kw.len());
    if ns == kw.len() {
        return None;
    }
    let r = run_end(&c, ns);
    for e in (ns + 1..=r).rev() {
        let p = skip_ws(&c, e);
        if starts(&c, p, "/*") {
            if let Some((_, w)) = was_at(&c, p) {
                return Some((cs(&c, ns, e), w));
            }
        }
    }
    None
}

/// `(IS[Lo;)V` → (["I", "S", "[Lo;"], "V").
fn split_desc(d: &str) -> Result<(Vec<String>, String), String> {
    let bad = || format!("bad descriptor {d:?}");
    let parts: Vec<&str> = d.get(1..).ok_or_else(bad)?.split(')').collect();
    let [ps, ret] = parts[..] else {
        return Err(bad());
    };
    let b = ps.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let mut j = i;
        while *b.get(j).ok_or_else(bad)? == b'[' {
            j += 1;
        }
        if b[j] == b'L' {
            j = j + ps[j..].find(';').ok_or_else(bad)?;
        }
        out.push(ps[i..j + 1].to_string());
        i = j + 1;
    }
    Ok((out, ret.to_string()))
}

/// `p.strip().rsplit(None, 1)` of each comma part of the parameter list.
fn param_parts(line: &str) -> Vec<Vec<String>> {
    let inner = line.split_once('(').map(|x| x.1).unwrap_or("");
    let inner = inner.split(')').next().unwrap_or("");
    inner
        .split(',')
        .filter(|p| !py_strip(p).is_empty())
        .map(|p| py_rsplit1(p).into_iter().map(String::from).collect())
        .collect()
}

/// `(?<![\w.])OLD(?=(\[\])*\s+\w)` replaced by `new`.
fn replace_type_name(head: &str, old: &str, new: &str) -> String {
    let c: Vec<char> = head.chars().collect();
    let o: Vec<char> = old.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if !o.is_empty()
            && c[i..].starts_with(&o)
            && (i == 0 || !(is_word(c[i - 1]) || c[i - 1] == '.'))
        {
            let mut j = i + o.len();
            while starts(&c, j, "[]") {
                j += 2;
            }
            let k = skip_ws(&c, j);
            if k > j && c.get(k).is_some_and(|x| is_word(*x)) {
                out.push_str(new);
                i += o.len();
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

/// `twin-map TSV BASE.map [low|medium|high] [--tag T]`: the person's names
/// of a twin written over a port-rust map (classes renamed in every type
/// too). (the new map, the notes for stderr).
pub fn twin_map(
    tsv: &str,
    base: &str,
    minconf: &str,
    tag: &str,
) -> Result<(String, String), String> {
    const PRIMS: &[(&str, &str)] = &[
        ("I", "int"),
        ("J", "long"),
        ("Z", "boolean"),
        ("V", "void"),
        ("B", "byte"),
        ("S", "short"),
        ("C", "char"),
        ("F", "float"),
        ("D", "double"),
    ];
    const JLS: &[(&str, &str)] = &[
        ("java/lang/String", "String"),
        ("java/lang/Object", "Object"),
        ("java/util/Vector", "Vector"),
        ("javax/microedition/lcdui/Image", "Image"),
        ("javax/microedition/lcdui/Graphics", "Graphics"),
    ];
    let mut lines: Vec<String> = base.split('\n').map(String::from).collect();
    let mut was2new: HashMap<String, String> = HashMap::new();
    for l in &lines {
        if let Some((n, w)) = map_class_was(py_strip(l)) {
            was2new.insert(w, n);
        }
    }
    let jtype = |t: &str| -> String {
        let dims = t.len() - t.trim_start_matches('[').len();
        let b = &t[dims..];
        let s = match lookup(PRIMS, b) {
            Some(p) => p.to_string(),
            None => {
                let c = b.get(1..b.len().saturating_sub(1)).unwrap_or("");
                lookup(JLS, c)
                    .map(String::from)
                    .or_else(|| was2new.get(c).cloned())
                    .unwrap_or_else(|| c.rsplit('/').next().unwrap_or(c).to_string())
            }
        };
        format!("{s}{}", "[]".repeat(dims))
    };
    let norm_t = |s: &str| -> String { s.chars().filter(|c| !py_space(*c)).collect() };
    let block = |lines: &[String], owner: &str| -> Result<(usize, usize), String> {
        for (i, l) in lines.iter().enumerate() {
            if map_class_was(py_strip(l)).is_some_and(|(_, w)| w == owner) {
                let mut j = i;
                while !lines
                    .get(j)
                    .ok_or("map: a class without its closing brace")?
                    .starts_with('}')
                {
                    j += 1;
                }
                return Ok((i, j));
            }
        }
        Err(format!("нет класса {owner}"))
    };
    let min = conf_level(minconf);
    let mut ent = Vec::new();
    for row in tsv_rows(tsv)? {
        if conf_level(&row[5])? >= min.clone()? {
            ent.push(row);
        }
    }
    let mut err = String::new();
    let mut miss = 0;
    // 1) methods and fields, the class names in types still the old ones
    for [kind, owner, member, desc, name, conf, _] in &ent {
        if kind == "class" {
            continue;
        }
        let (i, j) = block(&lines, owner).map_err(|e| format!("{err}{e}"))?;
        let mut hit = None;
        let mark = format!("/* was {member} */");
        for (k, line) in lines.iter().enumerate().take(j).skip(i + 1) {
            let s = py_strip(line);
            if !s.contains(&mark) {
                continue;
            }
            let head = s.split("/*").next().unwrap_or("");
            if kind == "field" && !head.contains('(') {
                hit = Some(k);
                break;
            }
            if kind == "method" && head.contains('(') {
                let (ps, _) = split_desc(desc)?;
                let got: Vec<String> = param_parts(head)
                    .into_iter()
                    .map(|g| g.first().cloned().unwrap_or_default())
                    .collect();
                let want: Vec<String> = ps.iter().map(|p| norm_t(&jtype(p))).collect();
                if got.iter().map(|g| norm_t(g)).collect::<Vec<_>>() == want {
                    hit = Some(k);
                    break;
                }
            }
        }
        if hit.is_none() {
            miss += 1;
            let _ = writeln!(
                err,
                "нет в карте, дописываю: {kind} {owner} {member} {desc} -> {name}"
            );
        }
        let note = format!(" // {tag}: {conf}");
        let new = if kind == "field" {
            let t = match hit {
                Some(h) => {
                    let s = py_strip(&lines[h]);
                    let left = s.split(" /*").next().unwrap_or("");
                    py_rsplit1(left)
                        .first()
                        .map(|x| x.to_string())
                        .unwrap_or_default()
                }
                None => jtype(desc),
            };
            format!("    {t} {name} /* was {member} */;{note}")
        } else {
            let (ps, ret) = split_desc(desc)?;
            let mut loc = String::new();
            let mut pn: Vec<String> = (0..ps.len()).map(|n| format!("var{}", n + 1)).collect();
            let rtype;
            if let Some(h) = hit {
                if let Some((ls, g)) = find_locals_whole(&lines[h]) {
                    let _ = ls;
                    loc = format!(" {g}");
                }
                let got = param_parts(&lines[h]);
                pn = got
                    .iter()
                    .map(|g| g.get(1).cloned().ok_or("map: a parameter without a name"))
                    .collect::<Result<_, _>>()?;
                let s = py_strip(&lines[h]);
                let pre = s.split_once('(').map(|x| x.0).unwrap_or(s);
                rtype = py_rsplit1(pre)
                    .first()
                    .map(|x| x.to_string())
                    .unwrap_or_default();
            } else {
                rtype = jtype(&ret);
            }
            let a = ps
                .iter()
                .zip(&pn)
                .map(|(t, n)| format!("{} {n}", jtype(t)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("    {rtype} {name}({a}) /* was {member} */;{loc}{note}")
        };
        match hit {
            Some(h) => lines[h] = new,
            None => lines.insert(j, new),
        }
    }
    // 2) classes: the header, and the class's name in the types of every line
    for [kind, owner, _, _, name, conf, _] in &ent {
        if kind != "class" {
            continue;
        }
        let (i, _) = block(&lines, owner).map_err(|e| format!("{err}{e}"))?;
        let s = py_strip(&lines[i]).to_string();
        let (old, _) = map_class_was(&s).unwrap_or_default();
        let kw = if s.starts_with("class") {
            "class"
        } else {
            "interface"
        };
        let c: Vec<char> = s.chars().collect();
        let ns = skip_ws(&c, kw.len());
        let mut h = format!("{kw} {name}{}", cs(&c, run_end(&c, ns), c.len()));
        if let Some(p) = h.find("// auto:") {
            let q = h[..p].trim_end_matches(py_space).len();
            h.truncate(q);
        }
        lines[i] = format!("{h} // {tag}: {conf}");
        if old != *name {
            for (k, line) in lines.iter_mut().enumerate() {
                if k == i || line.trim_start_matches(py_space).starts_with("//") {
                    continue;
                }
                let l = line.clone();
                let (head, rest) = match l.find("/*") {
                    Some(p) => (&l[..p], &l[p..]),
                    None => (l.as_str(), ""),
                };
                let lead = head.len() - head.trim_start_matches(py_space).len();
                let mut head = head.to_string();
                let after = &head[lead..];
                if let Some(r) = after.strip_prefix(old.as_str()) {
                    if r.trim_start_matches(py_space).starts_with('(') {
                        head = format!("{}{name}{r}", &head[..lead]);
                    }
                }
                *line = format!("{}{rest}", replace_type_name(&head, &old, name));
            }
        }
    }
    let _ = writeln!(
        err,
        "{} строк авторских имён, {miss} дописано без совпадения",
        ent.len()
    );
    Ok((lines.join("\n"), err))
}

/// `/\*\s*locals:[^*]*\*/` whole: (start, the match).
fn find_locals_whole(line: &str) -> Option<(usize, String)> {
    let c: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i + 1 < c.len() {
        if starts(&c, i, "/*") {
            let p = skip_ws(&c, i + 2);
            if starts(&c, p, "locals:") {
                let mut j = p + 7;
                while j < c.len() && c[j] != '*' {
                    j += 1;
                }
                if starts(&c, j, "*/") {
                    return Some((i, cs(&c, i, j + 2)));
                }
            }
        }
        i += 1;
    }
    None
}

/// Python's `str.isprintable()` (the categories a game's texts meet).
fn py_printable(c: char) -> bool {
    let u = c as u32;
    !(u < 0x20
        || (0x7f..=0xa0).contains(&u)
        || u == 0xad
        || (0x600..=0x605).contains(&u)
        || u == 0x61c
        || u == 0x6dd
        || u == 0x70f
        || u == 0x1680
        || u == 0x180e
        || (0x2000..=0x200f).contains(&u)
        || (0x2028..=0x202f).contains(&u)
        || (0x205f..=0x2064).contains(&u)
        || (0x2066..=0x206f).contains(&u)
        || u == 0x3000
        || (0xd800..=0xf8ff).contains(&u)
        || u == 0xfeff
        || (0xfff0..=0xfffb).contains(&u)
        || u == 0xfffe
        || u == 0xffff
        || (0xe0000..=0x10ffff).contains(&u))
}

/// Python's `repr` of a string.
fn py_repr_full(s: &str) -> String {
    let q = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut o = String::new();
    o.push(q);
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if c == q => {
                o.push('\\');
                o.push(c);
            }
            c if !py_printable(c) => {
                let u = c as u32;
                let _ = if u < 0x100 {
                    write!(o, "\\x{u:02x}")
                } else if u < 0x10000 {
                    write!(o, "\\u{u:04x}")
                } else {
                    write!(o, "\\U{u:08x}")
                };
            }
            c => o.push(c),
        }
    }
    o.push(q);
    o
}

/// `pack-texts PACKFILE`: the texts of Villagers' Village J2ME's PACKn
/// (index, Python repr), by index.
pub fn pack_texts(b: &[u8]) -> Result<String, String> {
    let u16_at = |p: usize| b.get(p..p + 2).map(|x| u16::from_be_bytes([x[0], x[1]]));
    let mut out: BTreeMap<i64, String> = BTreeMap::new();
    for chunk in 0..17usize {
        let off = u16_at(chunk * 2).ok_or("PACK: truncated chunk table")? as usize;
        let mut p = chunk * 2 + 2 + off;
        let Some(h) = b.get(p..p + 4) else {
            continue;
        };
        let first = i16::from_be_bytes([h[0], h[1]]) as i64;
        let cnt = i16::from_be_bytes([h[2], h[3]]) as i64;
        p += 4;
        for k in 0..cnt.max(0) {
            let n = u16_at(p).ok_or("PACK: truncated string")? as usize;
            let s = b.get(p + 2..(p + 2 + n).min(b.len())).unwrap_or(&[]);
            out.insert(first + k, String::from_utf8_lossy(s).into_owned());
            p += 2 + n;
        }
    }
    let mut t = String::new();
    for (k, s) in out {
        let _ = writeln!(t, "{k}\t{}", py_repr_full(&s));
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn twin_map_tag_value_is_not_the_confidence() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let a = v(&["t.tsv", "b.map", "o.map", "--tag", "T"]);
        let (plain, tag) = twin_map_args(&a);
        assert_eq!(plain.len(), 3);
        assert_eq!(tag, Some("T"));
        let a = v(&["t.tsv", "--tag", "T", "b.map", "o.map", "high"]);
        let (plain, tag) = twin_map_args(&a);
        assert_eq!(
            plain.iter().map(|s| s.as_str()).collect::<Vec<_>>(),
            ["t.tsv", "b.map", "o.map", "high"]
        );
        assert_eq!(tag, Some("T"));
    }

    #[test]
    fn a_name_is_exact_close_miss_or_none() {
        assert_eq!(grade(Some("getCount"), "count", true), "exact");
        assert_eq!(grade(Some("m_count2"), "count", false), "exact");
        assert_eq!(grade(Some("msgText"), "caption", false), "close"); // synonym
        assert_eq!(grade(Some("img"), "imageBuffer", false), "close"); // abbreviation
        assert_eq!(grade(Some("players"), "player", false), "close");
        assert_eq!(grade(Some("velocity"), "count", false), "miss");
        assert_eq!(grade(Some("a_1a2b3c4d"), "count", false), "none");
        assert_eq!(grade(Some("var3"), "count", false), "none");
        assert_eq!(grade(None, "count", false), "none");
        assert_eq!(grade(Some("id"), "uid", false), "close");
        assert!(!looks_generated("dx"));
        assert!(looks_generated("ab_1a2b3c4d_2"));
    }

    #[test]
    fn words_split_camel_case_acronyms_and_plurals() {
        assert_eq!(words("HTTPServerBoxes"), ["http", "server", "box"]);
        assert_eq!(words("get2Images_list"), ["get", "image", "list"]);
        assert_eq!(words("status"), ["status"]);
    }

    #[test]
    fn names_map_lines_are_read() {
        let m = parse_map(
            "// head\nclass Task /* was Cdo */ { // auto: api 0.90 implements Runnable\n    StreamConnection connection /* was a */; // auto: type 0.40 type X\n    void a(StringBuffer sb, Hashtable<String, Object> t) /* was b */; /* locals: var3=count, var4=data */ // auto: parameters and locals\n    Task(int x) /* was <init> */;\n}\n",
        );
        assert_eq!(m.len(), 1);
        let c = &m[0];
        assert_eq!(
            (c.name.as_str(), c.was.as_str(), c.src.as_str()),
            ("Task", "Cdo", "api")
        );
        assert_eq!(c.fields[0].was, "a");
        assert_eq!(c.fields[0].src, "type");
        let a = &c.methods[0];
        assert_eq!(
            (a.name.as_str(), a.was.as_str(), a.ret.as_str()),
            ("a", "b", "void")
        );
        assert_eq!(
            a.params[1],
            ("Hashtable<String, Object>".into(), "t".into())
        );
        assert_eq!(
            a.locals,
            vec![
                ("var3".into(), "count".into()),
                ("var4".into(), "data".into())
            ]
        );
        assert_eq!(a.src, "auto");
        assert!(c.methods[1].ctor);
        assert_eq!(c.methods[1].src, "manual");
    }

    #[test]
    fn descriptors_match_through_simple_names() {
        assert!(
            desc_match("(?Foo;I)V", "(Lpkg/Foo;I)V") || desc_match("(?FooI)V", "(Lpkg/Foo;I)V")
        );
        assert!(desc_match("[?Foo", "[Lpkg/Foo;"));
        assert!(!desc_match("?Foo", "[Lpkg/Foo;"));
        assert!(!desc_match("(I)V", "(J)V"));
        assert_eq!(desc_tokens("(I[Lx;J)V", false), ["I", "[Lx;", "J", "V"]);
    }

    #[test]
    fn metrics_grade_a_map_against_a_truth() {
        let t = parse_json(
            r#"{"classes": {"a": "pkg.GameScreen", "z": "pkg.Gone"},
                "fields": {"a.b:I": "count", "a.c:I": "velocity"},
                "methods": {"a.d(I)V": {"name": "setCount", "params": ["value"], "locals": ["i"]}}}"#,
        )
        .unwrap();
        let map = "class Screen /* was a */ { // auto: api 0.9 x\n    int count /* was b */; // auto: type 0.4 x\n    int size /* was c */; // auto: type 0.4 x\n    void setCount(int value) /* was d */; /* locals: var1=i */ // auto: shape 0.5 x\n}\n";
        let m = metrics(&t, &[], map, "t", "names.map", 5, "");
        let s = m.json.get("summary").unwrap();
        assert_eq!(s.get("fields").unwrap().n("exact"), 1);
        assert_eq!(s.get("fields").unwrap().n("miss"), 1);
        assert_eq!(s.get("classes").unwrap().n("close"), 1);
        assert_eq!(s.get("classes").unwrap().n("absent"), 1);
        assert_eq!(s.get("methods").unwrap().n("exact"), 1);
        assert_eq!(s.get("params").unwrap().n("exact"), 1);
        assert_eq!(s.get("locals").unwrap().n("exact"), 1);
        assert!(m.text.contains("-- fields:miss: первые 5"));
        assert!(m.text.contains("fields 1/2 = 50.0%"));
        assert_eq!(
            right_wrong("x.json", &py_json(&m.json)).unwrap(),
            r#"{"right": 3, "wrong": 1, "none": 0}"#
        );
    }

    #[test]
    fn the_renamer_map_leads_back_to_the_obfuscated_name() {
        let r = rename_line("a.b ()I -> b_9edcd17f\n").unwrap();
        assert_eq!(
            r,
            (("a".into(), "b_9edcd17f".into(), "()I".into()), "b".into())
        );
        assert!(rename_line("garbage\n").is_none());
    }

    #[test]
    fn a_proguard_mapping_and_debug_locals_make_the_truth() {
        let m = mapping_member("    12:34:void load(int,java.lang.String):56:78 -> b").unwrap();
        assert_eq!(
            m,
            (
                "void".into(),
                "load".into(),
                Some(vec!["int".into(), "java.lang.String".into()]),
                "b".into()
            )
        );
        let f = mapping_member("    int count -> a").unwrap();
        assert_eq!(f.2, None);
        let (cl, mem) =
            parse_mapping("pkg.Game -> a:\n    int count -> b\n    void run() -> c\n").unwrap();
        assert_eq!(cl, vec![("pkg.Game".to_string(), "a".to_string())]);
        assert_eq!(mem.len(), 2);
        assert_eq!(param_slots("(JI[D)V", false), [1, 3, 4]);
        let (j, line) = truth(
            "pkg.Game -> a:\n    int count -> b\n    void load$ab12() -> c\n",
            &[],
        )
        .unwrap();
        assert_eq!(line, "классов 1, полей 1, методов 1");
        let mm = j.get("methods").unwrap().get("a.c()V").unwrap();
        assert_eq!(mm.get("name"), Some(&J::Str("load".into())));
        assert_eq!(mm.get("changed_signature"), Some(&J::Bool(true)));
    }

    #[test]
    fn twin_ewj_and_map_grades_count_every_truth_line() {
        let (ok, blind, log) = self_test();
        assert_eq!(blind, 0, "{log}");
        assert!(ok >= 8);
        let map = "class Actor /* was d */ {\n    void update(int dt) /* was a */; // auto: shape 0.5 x\n}\n";
        let e = ewj(
            "d  (class)  | x -> CActor  [medium]\nd  a int  | x -> UpdatePosition [m]\n",
            map,
            true,
        )
        .unwrap();
        assert!(
            e.contains("ИТОГО 2: верно (точно+близко) 1, промах 1, нет 0"),
            "{e}"
        );
        let truth = "class Actor /* was d */ {\n    void move(int dt) /* was a */;\n    int hp /* was b */; // auto: type 0.4 x\n}\n";
        let g = map_grade(truth, map, false);
        assert!(g.contains("ИТОГО 1: верно 0, промах 1, нет 0"), "{g}");
        assert_eq!(
            right_wrong(
                "grade.txt",
                "x\nИТОГО 79: верно (точно+близко) 3, промах 8, нет 68\n"
            )
            .unwrap(),
            r#"{"right": 3, "wrong": 8, "none": 68}"#
        );
    }

    #[test]
    fn constructs_are_counted_outside_comments_and_strings() {
        let mut c = HashMap::new();
        let src = "class A {\n  // for (x)\n  void f() {\n outer:\n for (int i=0;;) { String s = \"a\" + \"for (\"; char q = ':'; int k = a ? 1 : (int) 2; break outer; }\n do { } while (x);\n switch (y) { case 1: case 2: break; default: }\n }\n}\n";
        count_constructs(src, &mut c);
        assert_eq!(c["for"], 1);
        assert_eq!(c["do"], 1);
        assert_eq!(c["while"], 0);
        assert_eq!(c["case"], 2);
        assert_eq!(c["label"], 1);
        assert_eq!(c["break_label"], 1);
        assert_eq!(c["str_plus"], 1);
        assert_eq!(c["ternary"], 1);
        assert_eq!(c["casts"], 1);
        assert_eq!(c["lines"], 8);
    }

    #[test]
    fn the_preprocessor_follows_the_active_branch() {
        let mut syms: HashSet<String> = ["MIDP2".to_string()].into();
        let t = "//#ifdef MIDP2\na();\n//#else\n//# b();\n//#endif\n//#if !MIDP2 || Device == \"x\"\nc();\n//#elif MIDP2 && !NOKIA\n//# d();\n//#endif";
        let o = preprocess(t, &mut syms);
        assert_eq!(
            o,
            "////#ifdef MIDP2\na();\n////#else\n//# b();\n////#endif\n////#if !MIDP2 || Device == \"x\"\n//c();\n////#elif MIDP2 && !NOKIA\nd();\n////#endif"
        );
        assert!(!pp_eval("\"\"!=\"\"", &syms));
        assert!(pp_eval("(MIDP2)", &syms));
        assert_eq!(decode_cp1251(&[0xC0, 0xFF]).unwrap(), "Ая");
        assert!(decode_cp1251(&[0x98]).is_err());
    }

    #[test]
    fn mpgram_constants_and_python_json_layout() {
        let j = mpgram_lang("{\n // c\n \"_\": 1,\n \"Hi\": \"a\", // note\n \"Bye\": \"b\"\n}\n")
            .unwrap();
        assert_eq!(j, "public interface LangConstants {\n\tint LHi = 1;\n\tint LBye = 2;\n\tint LLocaleStrings = 3;\n\tint Lmpgram = 0;\n}\n");
        let v = parse_json(r#"{"b": [1, "x\n"], "a": {}, "b": [true]}"#).unwrap();
        assert_eq!(py_json(&v), "{\n \"b\": [\n  true\n ],\n \"a\": {}\n}");
    }
}

#[cfg(test)]
mod twin_tool_tests {
    use super::*;

    const TSV: &str = "# kind\towner\tmember\tdesc\tname\tconf\tev\nclass\to\t-\t-\tVillager\thigh\tx\nfield\to\ta\tI\thealth\tmedium\tx\nmethod\to\tb\t(Lo;I)V\tsetAge\tlow\tx\n";

    #[test]
    fn a_twin_map_becomes_a_truth_from_a_confidence_up() {
        let (j, line) = twin_truth(TSV, "low").unwrap();
        assert_eq!(line, "1 1 1");
        assert_eq!(
            j.get("methods")
                .unwrap()
                .get("o.b(Lo;I)V")
                .unwrap()
                .get("name"),
            Some(&J::Str("setAge".into()))
        );
        let (_, line) = twin_truth(TSV, "medium").unwrap();
        assert_eq!(line, "1 1 0");
        assert!(twin_truth(TSV, "sure").is_err());
    }

    #[test]
    fn the_author_names_are_written_over_the_map() {
        let base = "class h /* was o */ { // auto: api 0.9 x\n    int x /* was a */; // auto: type 0.4 x\n    void b(h other, int n) /* was b */; /* locals: var3=i */ // auto: shape 0.5 x\n}\nclass k /* was q */ {\n    h owner /* was a */;\n    h[] all /* was b */;\n    h(int z) /* was <init> */;\n}\n";
        let (m, notes) = twin_map(TSV, base, "low", "twin-data").unwrap();
        assert!(
            m.contains("class Villager /* was o */ { // twin-data: high"),
            "{m}"
        );
        assert!(
            m.contains("    int health /* was a */; // twin-data: medium"),
            "{m}"
        );
        assert!(m.contains("    void setAge(Villager other, int n) /* was b */; /* locals: var3=i */ // twin-data: low"), "{m}");
        assert!(m.contains("    Villager owner /* was a */;"), "{m}");
        assert!(m.contains("    Villager[] all /* was b */;"), "{m}");
        assert!(m.contains("    Villager(int z) /* was <init> */;"), "{m}");
        assert!(notes.ends_with("3 строк авторских имён, 0 дописано без совпадения\n"));
        // a member missing from the map is added, a missing class stops
        let (m, notes) = twin_map("field\to\tzz\tS\tspeed\thigh\tx\n", base, "low", "t").unwrap();
        assert!(
            m.contains("    short speed /* was zz */; // t: high\n}"),
            "{m}"
        );
        assert!(notes.starts_with("нет в карте, дописываю: field o zz S -> speed\n"));
        assert_eq!(
            twin_map("class\tnope\t-\t-\tX\thigh\tx\n", base, "low", "t").unwrap_err(),
            "нет класса nope"
        );
        assert_eq!(
            split_desc("(IS[Lo;)V").unwrap(),
            (vec!["I".into(), "S".into(), "[Lo;".into()], "V".into())
        );
    }

    #[test]
    fn pack_texts_are_read_by_index_and_shown_as_python_repr() {
        // chunk table of 17 offsets; chunk 0 at 34: first=5, count=2
        let mut b = vec![0u8; 34];
        b[0..2].copy_from_slice(&32u16.to_be_bytes());
        for k in 1..17 {
            b[k * 2..k * 2 + 2].copy_from_slice(&0xffffu16.to_be_bytes());
        }
        b.extend_from_slice(&[0, 5, 0, 2]);
        for s in ["It's", "a\tb\u{a0}"] {
            b.extend_from_slice(&(s.len() as u16).to_be_bytes());
            b.extend_from_slice(s.as_bytes());
        }
        assert_eq!(pack_texts(&b).unwrap(), "5\t\"It's\"\n6\t'a\\tb\\xa0'\n");
    }

    // A made-up game: class q is a stage, r its tile.
    const REF_MAP: &str = "# a person's names\n\
        class:q=Stage\n\
        class:r=Tile\n\
        q.a:I=score\n\
        q.a:[Lr;=tiles\n\
        q.b:Z=paused\n\
        q.c:Ljava/lang/String;=title\n\
        q.a:(II)Lr;=tileAt\n\
        q.b:(Ljavax/microedition/lcdui/Graphics;)V=drawHud\n\
        q.d:J=lastFrameAt\n\
        q.<init>:()V=Stage\n\
        q.e:I=e\n\
        not a line\n";
    const REF_GUESS: &str = "class Board /* was q */ { // auto: api 0.90 extends Canvas\n\
        \x20   int scoreValue /* was a_00000001 */; // auto: text 0.70 \"Score\"\n\
        \x20   r[] tiles /* was a_00000002 */; // auto: type 0.40 type r[]\n\
        \x20   boolean flag /* was b */; // auto: shape 0.30 set and tested\n\
        \x20   String c /* was c */;\n\
        \x20   r getTile(int x, int y) /* was a */; // auto: shape 0.50 array lookup\n\
        \x20   void paintHud(Graphics g) /* was b */; // auto: api 0.80 draws\n\
        }\n\
        class r /* was r */ {\n\
        }\n";
    const REF_RENAMES: &[(&str, &str, &str, &str)] = &[
        ("q", "a", "I", "a_00000001"),
        ("q", "a", "[Lr;", "a_00000002"),
    ];

    fn ref_rmap() -> Vec<((String, String, String), String)> {
        REF_RENAMES
            .iter()
            .map(|(o, old, d, new)| {
                (
                    (o.to_string(), new.to_string(), d.to_string()),
                    old.to_string(),
                )
            })
            .collect()
    }

    #[test]
    fn a_ref_map_is_read_by_kind() {
        let (e, bad) = parse_ref_map(REF_MAP);
        assert_eq!(bad, ["not a line"]);
        // the constructor and the kept name `e` are left out
        assert_eq!(e.len(), 9);
        assert_eq!(e.iter().filter(|x| x.kind == "class").count(), 2);
        assert_eq!(e.iter().filter(|x| x.kind == "field").count(), 5);
        assert_eq!(e.iter().filter(|x| x.kind == "method").count(), 2);
        let t = e.iter().find(|x| x.name == "tileAt").unwrap();
        assert_eq!(
            (t.owner.as_str(), t.member.as_str(), t.desc.as_str()),
            ("q", "a", "(II)Lr;")
        );
        let (e, _) = parse_ref_map("class:com.x.q=com.x.Stage\n");
        assert_eq!(
            (e[0].owner.as_str(), e[0].name.as_str()),
            ("com/x/q", "Stage")
        );
    }

    #[test]
    fn ref_rows_pair_through_the_renamer_and_the_descriptor() {
        let (refs, _) = parse_ref_map(REF_MAP);
        let rows = ref_rows(&refs, &ref_rmap(), REF_GUESS);
        let g = |truth: &str| {
            let r = rows.iter().find(|r| r.entry.name == truth).unwrap();
            (r.pred.as_deref(), r.grade)
        };
        assert_eq!(g("Stage"), (Some("Board"), "miss"));
        assert_eq!(g("Tile"), (Some("r"), "none")); // the jar's own name kept
        assert_eq!(g("score"), (Some("scoreValue"), "close")); // a shared word
        assert_eq!(g("tiles"), (Some("tiles"), "exact")); // back through the renamer
        assert_eq!(g("paused"), (Some("flag"), "miss"));
        assert_eq!(g("title"), (Some("c"), "none")); // not renamed
        assert_eq!(g("tileAt"), (Some("getTile"), "close"));
        assert_eq!(g("drawHud"), (Some("paintHud"), "close"));
        assert_eq!(g("lastFrameAt"), (None, "none")); // not in the names.map
                                                      // without the renamer's map the two `a` fields find no pair
        let rows = ref_rows(&refs, &[], REF_GUESS);
        let r = rows.iter().find(|r| r.entry.name == "tiles").unwrap();
        assert_eq!(r.pred, None);
    }

    #[test]
    fn ref_grade_counts_precision_and_recall() {
        let (refs, _) = parse_ref_map(REF_MAP);
        let m = ref_grade(&refs, &ref_rmap(), REF_GUESS, "x.ref", 0);
        // 9 lines: exact 1, close 3, miss 2, none 3 (1 without a pair)
        assert!(m.text.contains(&ref_total_line(9, 4, 2, 3)), "{}", m.text);
        let all = m.json.get("summary").unwrap().get("all").unwrap();
        assert_eq!(all.get("unpaired"), Some(&J::Int(1)));
        assert_eq!(all.get("precision"), Some(&J::Float(66.7)));
        assert_eq!(all.get("recall"), Some(&J::Float(44.4)));
        let f = m.json.get("summary").unwrap().get("field").unwrap();
        assert_eq!(f.get("total"), Some(&J::Int(5)));
        assert_eq!(f.get("exact"), Some(&J::Int(1)));
        assert!(
            m.text
                .contains("  field: manual 0/0/0/1; shape 0/0/1/0; text 0/1/0/0; type 1/0/0/0"),
            "{}",
            m.text
        );
        // the listing names every miss with the person's name
        let m = ref_grade(&refs, &ref_rmap(), REF_GUESS, "x.ref", usize::MAX);
        assert!(m.text.contains("-- miss: 2"));
        assert!(m.text.contains("настоящее: paused"));
        let (ok, blind, log) = self_test();
        assert_eq!(blind, 0, "{log}");
        assert!(ok >= 12);
    }

    #[test]
    fn ref_rows_keep_two_classes_of_one_simple_name_apart() {
        // two `Item`s, one in package p and one in q; r takes either
        let refs =
            parse_ref_map("r.c:(Lp/a;)V=useFirst\nr.c:(Lq/a;)V=useSecond\nr.d:Lp/a;=firstItem\n").0;
        let guess = "class Item /* was p.a */ {\n}\n\
            class Item /* was q.a */ {\n}\n\
            class r /* was r */ {\n\
            \x20   p.Item firstItem /* was d */; // auto: type 0.40 type p.Item\n\
            \x20   void useFirst(p.Item it) /* was c */; // auto: api 0.80 x\n\
            \x20   void useSecond(q.Item it) /* was c */; // auto: api 0.80 x\n\
            }\n";
        let rows = ref_rows(&refs, &[], guess);
        let got: Vec<(&str, Option<&str>)> = rows
            .iter()
            .map(|r| (r.entry.name.as_str(), r.pred.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("useFirst", Some("useFirst")),
                ("useSecond", Some("useSecond")),
                ("firstItem", Some("firstItem")),
            ]
        );
        // a bare `Item` is one of the two: it pairs with the p one the line names
        let rows = ref_rows(
            &refs,
            &[],
            &guess.replace("p.Item firstItem", "Item firstItem"),
        );
        assert_eq!(rows[2].pred.as_deref(), Some("firstItem"));
    }

    #[test]
    fn an_ambiguous_simple_name_pairs_with_one_of_its_classes() {
        // two mapped classes called String (p.a and q.a): a bare `String`
        // is one of them, never java.lang.String
        let refs = parse_ref_map(
            "r.d:Lp/a;=title\n\
             r.c:(Lq/a;)V=useSecond\n\
             r.f:[Lq/a;=allSecond\n\
             r.e:Ljava/lang/String;=label\n\
             r.g:Lz/z;=other\n",
        )
        .0;
        let guess = "class String /* was p.a */ {\n}\n\
            class String /* was q.a */ {\n}\n\
            class r /* was r */ {\n\
            \x20   String title /* was d */; // auto: type 0.40 type String\n\
            \x20   String[] allSecond /* was f */; // auto: type 0.40 type String[]\n\
            \x20   String label /* was e */; // auto: type 0.40 type String\n\
            \x20   String other /* was g */; // auto: type 0.40 type String\n\
            \x20   void useSecond(String s) /* was c */; // auto: api 0.80 x\n\
            }\n";
        let rows = ref_rows(&refs, &[], guess);
        let got: Vec<(&str, Option<&str>)> = rows
            .iter()
            .map(|r| (r.entry.name.as_str(), r.pred.as_deref()))
            .collect();
        assert_eq!(
            got,
            [
                ("title", Some("title")),
                ("useSecond", Some("useSecond")),
                ("allSecond", Some("allSecond")),
                // control: not java.lang's String, not a third class
                ("label", None),
                ("other", None),
            ]
        );
        // control: with one mapped String the bare name is that class only
        let one = guess.replace("class String /* was q.a */ {\n}\n", "");
        let rows = ref_rows(&refs, &[], &one);
        assert_eq!(rows[0].pred.as_deref(), Some("title"));
        assert_eq!(rows[1].pred, None);
        assert!(ref_desc_match("(Lp/a|q/a;I)V", "(Lq/a;I)V"));
        assert!(!ref_desc_match("(Lp/a|q/a;I)V", "(Ljava/lang/String;I)V"));
        assert!(!ref_desc_match("[Lp/a|q/a;", "Lp/a;"));
    }
}
