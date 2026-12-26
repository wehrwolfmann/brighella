//! `pascal-twins` suites: programs of our own in Pascal, compiled by the
//! MIDletPascal compiler on this machine and recognised by Arlecchino
//! (`arlecchino pascal-check --json`), checked against what each source says
//! it must give.
//!
//! A twin is a small `.pas` / `.mpsrc` with `expect:` comments:
//!
//! ```pascal
//! program t08twice;
//! { expect: version 3.x; function twice result-slot 1; builtin random }
//! { expect: method R booleans 1 }
//! { mode: -m2 }
//! ```
//!
//! An `expect:` comment whose first word is one of the checks below is a list
//! of checks separated by `;`; any other `expect:` comment is a note (the
//! compiler templates a program exercises, as the fixtures of Arlecchino
//! write them) and is only counted:
//!
//! * `version V` — the compiler version Arlecchino names (`3.x`, `2.0x`);
//! * `pascal` / `not-pascal [WHY]` — recognised or not (WHY: a part of the
//!   reason given); every source is expected to be recognised unless it says
//!   `not-pascal`;
//! * `role CLASS ROLE` — `program`, `midlet`, `unit`, `record`, `runtime`,
//!   `library`;
//! * `function NAME [result-slot N]`, `procedure NAME` — a method of the
//!   program or a unit (NAME or `CLASS.NAME`, case ignored) of that kind;
//! * `method NAME COUNTER N` — a counter of the method (`booleans`, `nots`,
//!   `string-copies`, `element-stores`, `endless-loops`) equal to N, or at
//!   least N when written `N+`;
//! * `builtin NAME [N]` — the built-in function inlined somewhere (N times).
//!
//! `{ mode: … }` gives the compiler options of this source (`-m1`, `-m2`,
//! `-r0`), instead of the suite's `mode` (default `-m1`). Units a program
//! `uses` are found among the suite's sources by their `unit NAME;` line and
//! compiled first, into the same folder.
//!
//! Each source: the preprocessor (`{$I}`), the compiler with the step's time
//! limit, the runtime classes (`libs`, as the IDE packs them) next to the
//! class files, `pascal-check --json`, the checks. A source with no checks is
//! a SKIP (it proves nothing), not compiled.
//!
//! **It can fail:** after the first source that passes, its class files are
//! spoiled twice — an `iinc` (javac's, never the compiler's) in place of an
//! instruction of `M.R`, and `M` moved into a package — and each spoiled copy
//! must not be recognised, for that reason; and its checks with the version
//! turned to the other one must fail. Otherwise the suite is BLIND.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value as J;

use crate::j2me::{expand, Runner, StepEnd};
use crate::j2me_suite::{subst, Suite};

/// One line of the summary: what, verdict, detail.
pub type Line = (String, String, String);

/// A check of an `expect:` comment.
#[derive(Clone, Debug, PartialEq)]
pub enum Expect {
    Pascal,
    NotPascal(Option<String>),
    Version(String),
    Role {
        class: String,
        role: String,
    },
    Kind {
        method: String,
        kind: String,
        slot: Option<u64>,
    },
    Count {
        method: String,
        counter: String,
        n: u64,
        at_least: bool,
    },
    Builtin {
        name: String,
        n: Option<u64>,
    },
}

const KEYWORDS: &[&str] = &[
    "version",
    "pascal",
    "not-pascal",
    "role",
    "function",
    "procedure",
    "method",
    "builtin",
];
const COUNTERS: &[&str] = &[
    "booleans",
    "nots",
    "string-copies",
    "element-stores",
    "endless-loops",
];

impl std::fmt::Display for Expect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Expect::Pascal => write!(f, "pascal"),
            Expect::NotPascal(None) => write!(f, "not-pascal"),
            Expect::NotPascal(Some(w)) => write!(f, "not-pascal {w}"),
            Expect::Version(v) => write!(f, "version {v}"),
            Expect::Role { class, role } => write!(f, "role {class} {role}"),
            Expect::Kind { method, kind, slot } => {
                write!(f, "{kind} {method}")?;
                match slot {
                    Some(n) => write!(f, " result-slot {n}"),
                    None => Ok(()),
                }
            }
            Expect::Count {
                method,
                counter,
                n,
                at_least,
            } => write!(
                f,
                "method {method} {counter} {n}{}",
                if *at_least { "+" } else { "" }
            ),
            Expect::Builtin { name, n } => match n {
                Some(n) => write!(f, "builtin {name} {n}"),
                None => write!(f, "builtin {name}"),
            },
        }
    }
}

fn number(w: Option<&&str>) -> Result<u64, String> {
    w.ok_or("a number is missing")?
        .parse()
        .map_err(|_| format!("{} is no number", w.unwrap()))
}

/// One check (`version 3.x`, `role R_0 record`, …).
pub fn parse_check(item: &str) -> Result<Expect, String> {
    let w: Vec<&str> = item.split_whitespace().collect();
    let arg = |i: usize, what: &str| {
        w.get(i)
            .map(|s| s.to_string())
            .ok_or_else(|| format!("\"{item}\": {what} is missing"))
    };
    let e = match w.first().copied().unwrap_or("") {
        "version" if w.len() == 2 => Expect::Version(arg(1, "the version")?),
        "pascal" if w.len() == 1 => Expect::Pascal,
        "not-pascal" => Expect::NotPascal((w.len() > 1).then(|| w[1..].join(" "))),
        "role" if w.len() == 3 => Expect::Role {
            class: arg(1, "the class")?,
            role: arg(2, "the role")?,
        },
        k @ ("function" | "procedure") if w.len() == 2 => Expect::Kind {
            method: arg(1, "the name")?,
            kind: k.into(),
            slot: None,
        },
        "function" if w.len() == 4 && w[2] == "result-slot" => Expect::Kind {
            method: arg(1, "the name")?,
            kind: "function".into(),
            slot: Some(number(w.get(3)).map_err(|e| format!("\"{item}\": {e}"))?),
        },
        "method" if w.len() == 4 && COUNTERS.contains(&w[2]) => {
            let (n, at_least) = match w[3].strip_suffix('+') {
                Some(n) => (n, true),
                None => (w[3], false),
            };
            Expect::Count {
                method: arg(1, "the name")?,
                counter: w[2].into(),
                n: number(Some(&n)).map_err(|e| format!("\"{item}\": {e}"))?,
                at_least,
            }
        }
        "builtin" if w.len() == 2 || w.len() == 3 => Expect::Builtin {
            name: arg(1, "the name")?,
            n: match w.get(2) {
                Some(_) => Some(number(w.get(2)).map_err(|e| format!("\"{item}\": {e}"))?),
                None => None,
            },
        },
        _ => {
            return Err(format!(
                "\"{item}\": not a check (version V, pascal, not-pascal [WHY], role CLASS ROLE, \
                 function NAME [result-slot N], procedure NAME, method NAME COUNTER N[+], builtin NAME [N])"
            ))
        }
    };
    Ok(e)
}

/// What a source says about itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Twin {
    pub checks: Vec<Expect>,
    /// `expect:` comments that are notes, not checks.
    pub notes: usize,
    /// `{ mode: … }`: the compiler options of this source.
    pub mode: Option<String>,
    /// Checks that do not parse (a FAIL of the source).
    pub errors: Vec<String>,
    /// Is it a unit (`unit NAME;`), and its name.
    pub unit: Option<String>,
    /// The units it uses.
    pub uses: Vec<String>,
}

/// The text of a directive in a comment on this line (`{ key: … }`,
/// `(* key: … *)`, `// key: …`).
fn directive<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let i = line.find(key)?;
    let before = &line[..i];
    if !(before.contains('{') || before.contains("(*") || before.contains("//")) {
        return None;
    }
    let rest = &line[i + key.len()..];
    let end = [rest.find('}'), rest.find("*)")]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(rest.len());
    Some(rest[..end].trim())
}

/// The program text without comments (for `unit` and `uses`).
fn code_only(text: &str) -> String {
    let (mut out, mut it) = (String::new(), text.chars().peekable());
    while let Some(c) = it.next() {
        match c {
            '{' => {
                for d in it.by_ref() {
                    if d == '}' {
                        break;
                    }
                }
                out.push(' ');
            }
            '(' if it.peek() == Some(&'*') => {
                it.next();
                let mut prev = ' ';
                for d in it.by_ref() {
                    if prev == '*' && d == ')' {
                        break;
                    }
                    prev = d;
                }
                out.push(' ');
            }
            '/' if it.peek() == Some(&'/') => {
                for d in it.by_ref() {
                    if d == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            '\'' => {
                out.push(' ');
                for d in it.by_ref() {
                    if d == '\'' {
                        break;
                    }
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// Reads the `expect:` and `mode:` comments, the `unit` and `uses` lines.
pub fn parse_twin(text: &str) -> Twin {
    let mut t = Twin::default();
    for line in text.lines() {
        if let Some(e) = directive(line, "expect:") {
            let first = e.split_whitespace().next().unwrap_or("");
            if KEYWORDS.contains(&first) {
                for item in e.split(';').map(str::trim).filter(|i| !i.is_empty()) {
                    match parse_check(item) {
                        Ok(c) => t.checks.push(c),
                        Err(w) => t.errors.push(w),
                    }
                }
            } else {
                t.notes += 1;
            }
        }
        if t.mode.is_none() {
            t.mode = directive(line, "mode:").map(str::to_string);
        }
    }
    let code = code_only(text).to_lowercase();
    let words: Vec<&str> = code
        .split(|c: char| c.is_whitespace() || c == ';' || c == ',')
        .filter(|w| !w.is_empty())
        .collect();
    if words.first() == Some(&"unit") {
        t.unit = words.get(1).map(|s| s.to_string());
    }
    for stmt in code.split(';') {
        let s = stmt.trim();
        if let Some(rest) = s.strip_prefix("uses") {
            if rest.starts_with(char::is_whitespace) {
                t.uses.extend(
                    rest.split(',')
                        .map(|u| u.trim().to_string())
                        .filter(|u| !u.is_empty()),
                );
            }
        }
    }
    t
}

/// A method of the verdict by `NAME` or `CLASS.NAME` (case ignored).
fn find_method<'a>(v: &'a J, name: &str) -> Option<&'a J> {
    let (class, name) = match name.rsplit_once('.') {
        Some((c, n)) => (Some(c), n),
        None => (None, name),
    };
    v["methods"].as_array()?.iter().find(|m| {
        m["name"]
            .as_str()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
            && class.is_none_or(|c| {
                m["class"]
                    .as_str()
                    .is_some_and(|k| k.eq_ignore_ascii_case(c))
            })
    })
}

fn show(v: &J) -> String {
    match v {
        J::Null => "none".into(),
        J::String(s) => s.clone(),
        v => v.to_string(),
    }
}

/// One check against a verdict of `pascal-check --json`: Err says what it
/// got instead.
pub fn check(e: &Expect, v: &J) -> Result<(), String> {
    let pascal = v["pascal"].as_bool().unwrap_or(false);
    let why = v["why"].as_str().unwrap_or("");
    match e {
        Expect::Pascal if pascal => Ok(()),
        Expect::Pascal => Err(format!("not recognised: {why}")),
        Expect::NotPascal(_) if pascal => Err("recognised as MIDletPascal".into()),
        Expect::NotPascal(Some(w)) if !why.contains(w.as_str()) => {
            Err(format!("not recognised, but because \"{why}\""))
        }
        Expect::NotPascal(_) => Ok(()),
        Expect::Version(want) => match v["version"].as_str() {
            Some(got) if got == want => Ok(()),
            got => Err(format!("version {}", got.unwrap_or("none"))),
        },
        Expect::Role { class, role } => match v["classes"][class.as_str()].as_str() {
            Some(got) if got == role => Ok(()),
            Some(got) => Err(format!("{class} is a {got}")),
            None => Err(format!("no class {class} with a role")),
        },
        Expect::Kind { method, kind, slot } => {
            let m = find_method(v, method).ok_or(format!("no method {method}"))?;
            let got = show(&m["kind"]);
            if got != *kind {
                return Err(format!("{method} is a {got}"));
            }
            match slot {
                Some(n) if m["result_slot"].as_u64() != Some(*n) => {
                    Err(format!("result slot {}", show(&m["result_slot"])))
                }
                _ => Ok(()),
            }
        }
        Expect::Count {
            method,
            counter,
            n,
            at_least,
        } => {
            let m = find_method(v, method).ok_or(format!("no method {method}"))?;
            let got = m[counter.replace('-', "_")].as_u64();
            match got {
                Some(g) if g == *n || (*at_least && g > *n) => Ok(()),
                g => Err(format!(
                    "{counter} {}",
                    g.map_or("none".into(), |g| g.to_string())
                )),
            }
        }
        Expect::Builtin { name, n } => {
            let total: u64 = v["methods"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|m| m["builtins"][name.as_str()].as_u64())
                .sum();
            match n {
                None if total > 0 => Ok(()),
                Some(n) if total == *n => Ok(()),
                _ => Err(format!("{name} inlined {total} times")),
            }
        }
    }
}

/// All the checks of a source (and the implied `pascal`): Ok(summary) or
/// Err(every check that failed, with what it got).
pub fn judge(checks: &[Expect], v: &J) -> Result<String, String> {
    let mut all: Vec<Expect> = Vec::new();
    if !checks.iter().any(|c| matches!(c, Expect::NotPascal(_))) {
        all.push(Expect::Pascal);
    }
    all.extend(checks.iter().cloned());
    let failed: Vec<String> = all
        .iter()
        .filter_map(|c| check(c, v).err().map(|w| format!("{c}: {w}")))
        .collect();
    if failed.is_empty() {
        Ok(format!("{} checks", checks.len()))
    } else {
        Err(failed.join("; "))
    }
}

/// The checks with their version turned to the other one (`3.x` ↔ `2.0x`;
/// a version added when there is none): they must fail on the same verdict.
pub fn wrong_version(checks: &[Expect], v: &J) -> Vec<Expect> {
    let got = v["version"].as_str().unwrap_or("3.x");
    let other = if got == "2.0x" { "3.x" } else { "2.0x" };
    let mut out: Vec<Expect> = checks
        .iter()
        .filter(|c| !matches!(c, Expect::Version(_)))
        .cloned()
        .collect();
    out.push(Expect::Version(other.into()));
    out
}

// ── class files: the two spoils ─────────────────────────────────────────────

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn u(&mut self, n: usize) -> Result<u32, String> {
        let s = self
            .b
            .get(self.at..self.at + n)
            .ok_or("the class file ends early")?;
        self.at += n;
        Ok(s.iter().fold(0, |a, x| (a << 8) | u32::from(*x)))
    }
    fn skip(&mut self, n: usize) -> Result<(), String> {
        if self.at + n > self.b.len() {
            return Err("the class file ends early".into());
        }
        self.at += n;
        Ok(())
    }
}

/// Utf8 constants by index: where their bytes start and end.
type Utf8At = BTreeMap<u32, (usize, usize)>;

/// A spoil of a class file.
type Spoil = fn(&[u8]) -> Result<Vec<u8>, String>;

/// The constant pool: where each Utf8 entry's bytes are (start, end), by
/// index, and where the pool ends.
fn constant_pool(b: &[u8]) -> Result<(Utf8At, usize), String> {
    let mut r = Reader { b, at: 0 };
    if r.u(4)? != 0xCAFE_BABE {
        return Err("not a class file".into());
    }
    r.skip(4)?;
    let count = r.u(2)?;
    let mut utf8 = BTreeMap::new();
    let mut i = 1;
    while i < count {
        let tag = r.u(1)?;
        match tag {
            1 => {
                let n = r.u(2)? as usize;
                utf8.insert(i, (r.at, r.at + n));
                r.skip(n)?;
            }
            7 | 8 | 16 | 19 | 20 => r.skip(2)?,
            15 => r.skip(3)?,
            3 | 4 | 9 | 10 | 11 | 12 | 17 | 18 => r.skip(4)?,
            5 | 6 => {
                r.skip(8)?;
                i += 1;
            }
            t => return Err(format!("constant pool tag {t}")),
        }
        i += 1;
    }
    Ok((utf8, r.at))
}

/// The length of the instruction at `pc` (None: not an instruction).
fn insn_len(code: &[u8], pc: usize) -> Option<usize> {
    let op = *code.get(pc)?;
    let pad = |pc: usize| (4 - (pc + 1) % 4) % 4;
    let word = |at: usize| -> Option<i64> {
        let s = code.get(at..at + 4)?;
        Some(i64::from(i32::from_be_bytes([s[0], s[1], s[2], s[3]])))
    };
    Some(match op {
        0x10 | 0x12 | 0x15..=0x19 | 0x36..=0x3a | 0xa9 | 0xbc => 2,
        0x11
        | 0x13
        | 0x14
        | 0x84
        | 0x99..=0xa8
        | 0xb2..=0xb8
        | 0xbb
        | 0xbd
        | 0xc0
        | 0xc1
        | 0xc6
        | 0xc7 => 3,
        0xc5 => 4,
        0xb9 | 0xba | 0xc8 | 0xc9 => 5,
        0xc4 => {
            if *code.get(pc + 1)? == 0x84 {
                6
            } else {
                4
            }
        }
        0xaa => {
            let at = pc + 1 + pad(pc);
            let (lo, hi) = (word(at + 4)?, word(at + 8)?);
            1 + pad(pc) + 12 + 4 * usize::try_from(hi - lo + 1).ok()?
        }
        0xab => {
            let at = pc + 1 + pad(pc);
            1 + pad(pc) + 8 + 8 * usize::try_from(word(at + 4)?).ok()?
        }
        0xca..=0xff => return None,
        _ => 1,
    })
}

/// Puts `iinc 0 0` (an instruction javac writes and MIDletPascal never does)
/// in place of the first three-byte instruction of `METHOD` that is not a
/// branch; the length of the code does not change.
pub fn spoil_iinc(b: &[u8], method: &str) -> Result<Vec<u8>, String> {
    let (utf8, end) = constant_pool(b)?;
    let name_of = |i: u32| utf8.get(&i).map(|(s, e)| &b[*s..*e]);
    let mut r = Reader { b, at: end };
    r.skip(6)?;
    let n = r.u(2)? as usize;
    r.skip(2 * n)?;
    let skip_attrs = |r: &mut Reader| -> Result<(), String> {
        for _ in 0..r.u(2)? {
            r.skip(2)?;
            let len = r.u(4)? as usize;
            r.skip(len)?;
        }
        Ok(())
    };
    for _ in 0..r.u(2)? {
        r.skip(6)?;
        skip_attrs(&mut r)?;
    }
    for _ in 0..r.u(2)? {
        r.skip(2)?;
        let name = r.u(2)?;
        r.skip(2)?;
        let mine = name_of(name) == Some(method.as_bytes());
        for _ in 0..r.u(2)? {
            let attr = r.u(2)?;
            let len = r.u(4)? as usize;
            let start = r.at;
            if mine && name_of(attr) == Some(b"Code".as_slice()) {
                r.skip(4)?;
                let clen = r.u(4)? as usize;
                let code = b.get(r.at..r.at + clen).ok_or("the code ends early")?;
                let mut pc = 0;
                while pc < code.len() {
                    let l = insn_len(code, pc).ok_or(format!("no instruction at {pc}"))?;
                    if l == 3 && !matches!(code[pc], 0x99..=0xa8 | 0xc6 | 0xc7) {
                        let mut out = b.to_vec();
                        let at = r.at + pc;
                        out[at..at + 3].copy_from_slice(&[0x84, 0, 0]);
                        return Ok(out);
                    }
                    pc += l;
                }
                return Err(format!("{method}: no three-byte instruction to replace"));
            }
            r.at = start;
            r.skip(len)?;
        }
    }
    Err(format!("no method {method} with code"))
}

/// Moves class `NAME` of the default package into package `twins` (every
/// Utf8 constant that is exactly `NAME` becomes `twins/NAME`); nothing in a
/// class file points at the bytes of its constant pool, so the rest stays.
pub fn spoil_package(b: &[u8], name: &str) -> Result<Vec<u8>, String> {
    let (utf8, end) = constant_pool(b)?;
    let new = format!("twins/{name}");
    let mut out = b[..10].to_vec();
    let mut at = 10;
    let mut changed = 0;
    for (s, e) in utf8.values() {
        out.extend_from_slice(&b[at..*s - 2]);
        if &b[*s..*e] == name.as_bytes() {
            out.extend_from_slice(&(new.len() as u16).to_be_bytes());
            out.extend_from_slice(new.as_bytes());
            changed += 1;
        } else {
            out.extend_from_slice(&b[*s - 2..*e]);
        }
        at = *e;
    }
    out.extend_from_slice(&b[at..end]);
    out.extend_from_slice(&b[end..]);
    if changed == 0 {
        return Err(format!("no constant {name}"));
    }
    Ok(out)
}

// ── the suite ───────────────────────────────────────────────────────────────

/// A path of the suite, made absolute: the compiler runs in its class
/// folder, where a relative `-s`, `-o` or `-l` would point elsewhere.
fn path_of(v: &str, vars: &BTreeMap<&str, String>) -> PathBuf {
    absolute(expand(&subst(v, vars)))
}

fn absolute(p: PathBuf) -> PathBuf {
    if p.as_os_str().is_empty() {
        return p;
    }
    std::path::absolute(&p).unwrap_or(p)
}

/// A tool: a bare name is looked up in `PATH`, a path is made absolute.
fn tool_of(v: &str, vars: &BTreeMap<&str, String>) -> String {
    let p = expand(&subst(v, vars));
    if p.to_string_lossy().contains('/') {
        absolute(p)
    } else {
        p
    }
    .to_string_lossy()
    .into_owned()
}

fn is_source(p: &Path) -> bool {
    p.extension()
        .and_then(|x| x.to_str())
        .is_some_and(|x| x.eq_ignore_ascii_case("pas") || x.eq_ignore_ascii_case("mpsrc"))
}

/// The suite's sources: a folder stands for its `*.pas` and `*.mpsrc`, a
/// file name with `*` for the files of its folder it matches (sorted).
pub fn sources_of(globs: &[String], vars: &BTreeMap<&str, String>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for g in globs {
        let p = path_of(g, vars);
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
        let mut v: Vec<PathBuf> = if p.is_dir() {
            std::fs::read_dir(&p)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|f| f.is_file() && is_source(f))
                .collect()
        } else if let Some(pat) = name.filter(|n| n.contains('*')) {
            let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
            std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|f| {
                    f.is_file()
                        && f.file_name().is_some_and(|n| {
                            crate::vm_stand::glob_match(&pat, &n.to_string_lossy())
                        })
                })
                .collect()
        } else {
            vec![p]
        };
        v.sort();
        out.extend(v);
    }
    out
}

pub fn validate(s: &Suite) -> Result<(), String> {
    for (v, k) in [(&s.compiler, "compiler"), (&s.libs, "libs")] {
        if v.as_deref().unwrap_or("").is_empty() {
            return Err(format!("suite {}: pascal-twins needs {k}", s.name));
        }
    }
    if s.sources.is_empty() {
        return Err(format!("suite {}: pascal-twins needs sources", s.name));
    }
    Ok(())
}

fn ended(e: &StepEnd) -> String {
    if e.timed_out {
        format!("timed out after {:.0} s", e.secs)
    } else {
        format!("exit {:?}", e.code)
    }
}

/// The compiler's first error line (`[Pascal Error] …`), else its last line.
fn first_error(log: &str) -> String {
    log.lines()
        .find(|l| l.contains("Error]"))
        .or_else(|| log.lines().rev().find(|l| !l.trim().is_empty()))
        .unwrap_or("")
        .trim()
        .to_string()
}

struct Ctx<'a> {
    s: &'a Suite,
    r: &'a Runner,
    vars: &'a BTreeMap<&'a str, String>,
    compiler: String,
    preprocessor: Option<String>,
    libs: PathBuf,
    /// unit name → its source
    units: BTreeMap<String, PathBuf>,
}

impl Ctx<'_> {
    /// The source through the preprocessor (or copied) into `out`.
    fn preprocess(&self, src: &Path, out: &Path, log: &Path) -> Result<String, String> {
        match &self.preprocessor {
            Some(pp) => {
                let argv = vec![
                    pp.clone(),
                    src.to_string_lossy().into_owned(),
                    out.to_string_lossy().into_owned(),
                ];
                let e = self.r.run(&argv, None, &[], log);
                if !e.ok() {
                    return Err(format!("preprocessor: {}; {}", ended(&e), log.display()));
                }
            }
            None => {
                std::fs::copy(src, out).map_err(|e| format!("{}: {e}", src.display()))?;
            }
        }
        std::fs::read_to_string(out).map_err(|e| format!("{}: {e}", out.display()))
    }

    /// The source through the preprocessor into `DIR/src/STEM.mpsrc`: its
    /// stem, that file and its text.
    fn prepare(&self, src: &Path, dir: &Path) -> Result<Prepared, String> {
        let stem = src
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ppdir = dir.join("src");
        let _ = std::fs::create_dir_all(&ppdir);
        let out = ppdir.join(format!("{stem}.mpsrc"));
        let text = self.preprocess(src, &out, &dir.join(format!("pp-{stem}.log")))?;
        Ok(Prepared { stem, out, text })
    }

    /// Preprocesses and compiles one source (a program or a unit) into
    /// `classes`; its twin as read after the preprocessor.
    fn compile(
        &self,
        src: &Path,
        dir: &Path,
        classes: &Path,
        mode: Option<&str>,
    ) -> Result<Twin, String> {
        let p = self.prepare(src, dir)?;
        self.compile_prepared(&p, dir, classes, mode)
    }

    /// Compiles a source already through the preprocessor.
    fn compile_prepared(
        &self,
        p: &Prepared,
        dir: &Path,
        classes: &Path,
        mode: Option<&str>,
    ) -> Result<Twin, String> {
        let Prepared { stem, out, text } = p;
        let twin = parse_twin(text);
        let mode = twin
            .mode
            .clone()
            .or_else(|| mode.map(str::to_string))
            .or_else(|| self.s.mode.clone())
            .unwrap_or_else(|| "-m1".into());
        let libs = self.libs.to_string_lossy();
        let mut argv = vec![
            self.compiler.clone(),
            format!("-s{}", out.display()),
            format!("-o{}", classes.display()),
            format!("-l{libs}"),
            format!("-p{libs}"),
        ];
        argv.extend(mode.split_whitespace().map(str::to_string));
        let log = dir.join(format!("mpc-{stem}.log"));
        let e = self.r.run(&argv, Some(classes), &[], &log);
        if !e.ok() {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            return Err(format!(
                "compile {stem}: {}: {}; {}",
                ended(&e),
                first_error(&text),
                log.display()
            ));
        }
        Ok(Twin {
            mode: Some(mode),
            ..twin
        })
    }

    /// The units `uses` names, deepest first, each once. A unit's own
    /// `uses` is read after the preprocessor too (an `{$I …}` may hold it).
    fn units_of(
        &self,
        twin: &Twin,
        dir: &Path,
        seen: &mut BTreeSet<String>,
        out: &mut Vec<PathBuf>,
    ) -> Result<(), String> {
        for u in &twin.uses {
            if !seen.insert(u.clone()) {
                continue;
            }
            if let Some(p) = self.units.get(u) {
                let t = parse_twin(&self.prepare(p, dir)?.text);
                self.units_of(&t, dir, seen, out)?;
                out.push(p.clone());
            }
        }
        Ok(())
    }

    /// `pascal-check --json` on a folder of class files: the verdict of it.
    fn recognise(&self, classes: &Path, json: &Path, log: &Path) -> Result<J, String> {
        let _ = std::fs::remove_file(json);
        let argv = vec![
            self.vars["arlecchino"].clone(),
            "pascal-check".into(),
            classes.to_string_lossy().into_owned(),
            "--json".into(),
            json.to_string_lossy().into_owned(),
        ];
        let e = self.r.run(&argv, None, &[], log);
        if !e.ok() {
            return Err(format!("pascal-check: {}; {}", ended(&e), log.display()));
        }
        let text = std::fs::read_to_string(json).map_err(|e| format!("{}: {e}", json.display()))?;
        let v: J = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", json.display()))?;
        v.as_array()
            .and_then(|a| a.first())
            .cloned()
            .ok_or(format!("{}: no verdict", json.display()))
    }
}

/// Copies the runtime classes (`*.class` of `libs`) next to the program's,
/// as the IDE packs them, without replacing any the compiler wrote.
fn add_runtime(libs: &Path, classes: &Path) {
    for e in std::fs::read_dir(libs).into_iter().flatten().flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "class") {
            let to = classes.join(e.file_name());
            if !to.exists() {
                let _ = std::fs::copy(&p, &to);
            }
        }
    }
}

fn copy_dir(from: &Path, to: &Path) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(to);
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for e in std::fs::read_dir(from).into_iter().flatten().flatten() {
        if e.path().is_file() {
            std::fs::copy(e.path(), to.join(e.file_name()))
                .map_err(|x| format!("{}: {x}", e.path().display()))?;
        }
    }
    Ok(())
}

/// A source through the preprocessor.
struct Prepared {
    stem: String,
    out: PathBuf,
    text: String,
}

/// A source that passed: its key, class files, checks and verdict.
struct Passed {
    key: String,
    classes: PathBuf,
    checks: Vec<Expect>,
    verdict: J,
}

/// Runs a `pascal-twins` suite: a line per source and the three controls.
pub(crate) fn run(s: &Suite, r: &Runner, dir: &Path, vars: &BTreeMap<&str, String>) -> Vec<Line> {
    let work = s
        .work
        .as_deref()
        .map(|w| path_of(w, vars))
        .unwrap_or_else(|| absolute(dir.to_path_buf()));
    let sources = sources_of(&s.sources, vars);
    if sources.is_empty() {
        return vec![("sources".into(), "FAILED".into(), "no source found".into())];
    }
    let mut units = BTreeMap::new();
    let mut lines: Vec<Line> = Vec::new();
    for p in &sources {
        match std::fs::read_to_string(p) {
            Ok(text) => {
                if let Some(u) = parse_twin(&text).unit {
                    units.insert(u, p.clone());
                }
            }
            // An unreadable source is not an empty one: if it is a unit, the
            // programs that use it are compiled without it.
            Err(e) => lines.push((
                "units".into(),
                "FAILED".into(),
                format!(
                    "{}: {e} — if it is a unit, the programs that use it are compiled without it",
                    p.display()
                ),
            )),
        }
    }
    let ctx = Ctx {
        s,
        r,
        vars,
        compiler: tool_of(s.compiler.as_deref().unwrap_or(""), vars),
        preprocessor: s.preprocessor.as_deref().map(|p| tool_of(p, vars)),
        libs: path_of(s.libs.as_deref().unwrap_or(""), vars),
        units,
    };
    let mut first: Option<Passed> = None;
    let mut keys = BTreeSet::new();
    for src in &sources {
        let mut key = src
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        while !keys.insert(key.clone()) {
            key.push('_');
        }
        let line = |verdict: &str, detail: String| (key.clone(), verdict.to_string(), detail);
        let raw = match std::fs::read_to_string(src) {
            Ok(t) => t,
            Err(e) => {
                lines.push(line("FAIL", format!("{}: {e}", src.display())));
                continue;
            }
        };
        let pre = parse_twin(&raw);
        // a unit without checks of its own is compiled with the programs that use it
        if pre.checks.is_empty() && pre.errors.is_empty() && !raw.contains("{$I") {
            let what = if pre.unit.is_some() {
                "a unit"
            } else {
                "a source"
            };
            lines.push(line(
                "SKIP",
                format!("{what} with no checks ({} notes)", pre.notes),
            ));
            continue;
        }
        let sdir = work.join(&key);
        let classes = sdir.join("classes");
        let _ = std::fs::remove_dir_all(&sdir);
        let _ = std::fs::create_dir_all(&classes);
        // the units it uses as the compiler will see it: after the
        // preprocessor (a `uses` may come from an `{$I …}`)
        let compiled = ctx.prepare(src, &sdir).and_then(|p| {
            let seen = parse_twin(&p.text);
            // the units go through the preprocessor in a folder of their own:
            // one named like the program must not overwrite its prepared file
            let udir = sdir.join("units");
            let mut deps = Vec::new();
            ctx.units_of(&seen, &udir, &mut BTreeSet::new(), &mut deps)?;
            for u in &deps {
                ctx.compile(u, &udir, &classes, seen.mode.as_deref())?;
            }
            ctx.compile_prepared(&p, &sdir, &classes, None)
        });
        let twin = match compiled {
            Ok(t) => t,
            Err(w) => {
                lines.push(line("FAIL", w));
                continue;
            }
        };
        if !twin.errors.is_empty() {
            lines.push(line("FAIL", format!("expect: {}", twin.errors.join("; "))));
            continue;
        }
        if twin.checks.is_empty() {
            lines.push(line("SKIP", format!("no checks ({} notes)", twin.notes)));
            continue;
        }
        add_runtime(&ctx.libs, &classes);
        let v = match ctx.recognise(&classes, &sdir.join("check.json"), &sdir.join("check.log")) {
            Ok(v) => v,
            Err(w) => {
                lines.push(line("FAIL", w));
                continue;
            }
        };
        let mode = twin.mode.clone().unwrap_or_default();
        match judge(&twin.checks, &v) {
            Ok(d) => {
                let version = v["version"].as_str().unwrap_or("-");
                lines.push(line("OK", format!("{mode}: {version}, {d}")));
                let expects_pascal = !twin
                    .checks
                    .iter()
                    .any(|c| matches!(c, Expect::NotPascal(_)));
                if first.is_none() && expects_pascal {
                    first = Some(Passed {
                        key: key.clone(),
                        classes: classes.clone(),
                        checks: twin.checks.clone(),
                        verdict: v,
                    });
                }
            }
            Err(w) => lines.push(line("FAIL", format!("{mode}: {w}"))),
        }
    }
    lines.extend(controls(&ctx, first.as_ref(), &work));
    lines
}

/// The three controls on the first source that passed.
fn controls(ctx: &Ctx, p: Option<&Passed>, work: &Path) -> Vec<Line> {
    let names = [
        "an iinc in M.R is not the compiler's",
        "M in a package is no program",
        "a wrong version fails",
    ];
    let Some(p) = p else {
        return names
            .iter()
            .map(|n| {
                (
                    format!("can-fail: {n}"),
                    "BLIND".into(),
                    "no source passed to spoil".into(),
                )
            })
            .collect();
    };
    let mut out = Vec::new();
    let spoils: [(&str, Spoil, &str); 2] = [
        ("iinc", |b| spoil_iinc(b, "R"), "javac's code"),
        ("package", |b| spoil_package(b, "M"), "no class M"),
    ];
    for (i, (tag, spoil, because)) in spoils.iter().enumerate() {
        let what = format!("can-fail: {} ({})", names[i], p.key);
        let cdir = work.join(format!("control-{tag}"));
        let classes = cdir.join("classes");
        let m = classes.join("M.class");
        let spoiled = copy_dir(&p.classes, &classes)
            .and_then(|_| std::fs::read(&m).map_err(|e| format!("{}: {e}", m.display())))
            .and_then(|b| spoil(&b))
            .and_then(|b| std::fs::write(&m, b).map_err(|e| format!("{}: {e}", m.display())));
        let v = spoiled.and_then(|_| {
            ctx.recognise(&classes, &cdir.join("check.json"), &cdir.join("check.log"))
        });
        let want = Expect::NotPascal(Some(because.to_string()));
        let (verdict, detail) = match v {
            Err(w) => ("BLIND", w),
            Ok(v) => match check(&want, &v) {
                Ok(()) => (
                    "OK",
                    format!("caught — {}", v["why"].as_str().unwrap_or("")),
                ),
                Err(w) => ("BLIND", format!("{w}; {}", cdir.display())),
            },
        };
        out.push((what, verdict.into(), detail));
    }
    let wrong = wrong_version(&p.checks, &p.verdict);
    let what = format!("can-fail: {} ({})", names[2], p.key);
    out.push(match judge(&wrong, &p.verdict) {
        Err(w) => (what, "OK".into(), format!("caught — {w}")),
        Ok(_) => (what, "BLIND".into(), "the wrong version passed".into()),
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::j2me::quiet_env;
    use std::time::Duration;

    fn verdict() -> J {
        serde_json::json!({
            "path": "x", "pascal": true, "version": "3.x",
            "classes": {"FW": "midlet", "M": "program", "R_0": "record"},
            "methods": [
                {"class": "M", "name": "twice", "kind": "function", "result_slot": 2,
                 "booleans": 1, "nots": 0, "string_copies": 0, "element_stores": 0,
                 "endless_loops": 0, "builtins": {}},
                {"class": "M", "name": "R", "kind": "main block", "result_slot": null,
                 "booleans": 3, "nots": 0, "string_copies": 2, "element_stores": 0,
                 "endless_loops": 0, "builtins": {"random": 2}}
            ]
        })
    }

    #[test]
    fn expect_comments_are_checks_or_notes() {
        let t = parse_twin(
            "program t;\n{ expect: for-to (if_icmplt), while }\n\
             { expect: version 3.x; role R_0 record; function twice result-slot 2 }\n\
             (* expect: builtin random 2; method R booleans 2+ *)\n\
             // expect: procedure inc1\n{ mode: -m2 -r0 }\n\
             { expect: not-pascal no class FW }\n{ expect: role M }\n\
             uses uone, utwo;\nbegin end.\n",
        );
        assert_eq!(t.notes, 1);
        assert_eq!(t.mode.as_deref(), Some("-m2 -r0"));
        assert_eq!(t.uses, vec!["uone", "utwo"]);
        assert_eq!(t.unit, None);
        assert_eq!(
            t.checks,
            vec![
                Expect::Version("3.x".into()),
                Expect::Role {
                    class: "R_0".into(),
                    role: "record".into()
                },
                Expect::Kind {
                    method: "twice".into(),
                    kind: "function".into(),
                    slot: Some(2)
                },
                Expect::Builtin {
                    name: "random".into(),
                    n: Some(2)
                },
                Expect::Count {
                    method: "R".into(),
                    counter: "booleans".into(),
                    n: 2,
                    at_least: true
                },
                Expect::Kind {
                    method: "inc1".into(),
                    kind: "procedure".into(),
                    slot: None
                },
                Expect::NotPascal(Some("no class FW".into())),
            ]
        );
        assert_eq!(t.errors.len(), 1, "{:?}", t.errors);
        let u = parse_twin("unit uone;\n{ expect: class uone, globals }\ninterface\n");
        assert_eq!((u.unit.as_deref(), u.notes), (Some("uone"), 1));
        // `expect:` outside a comment is code, a string is no `uses`
        let c = parse_twin("s := 'uses x; expect: version 2.0x';\n");
        assert!(c.checks.is_empty() && c.uses.is_empty());
    }

    #[test]
    fn checks_are_held_against_the_verdict() {
        let v = verdict();
        let ok = |s: &str| check(&parse_check(s).unwrap(), &v);
        assert!(ok("version 3.x").is_ok());
        assert_eq!(ok("version 2.0x"), Err("version 3.x".into()));
        assert!(ok("role R_0 record").is_ok());
        assert_eq!(ok("role M unit"), Err("M is a program".into()));
        assert!(ok("function TWICE result-slot 2").is_ok());
        assert!(ok("function M.twice").is_ok());
        assert_eq!(
            ok("function twice result-slot 1"),
            Err("result slot 2".into())
        );
        assert_eq!(ok("procedure twice"), Err("twice is a function".into()));
        assert!(ok("method R booleans 3").is_ok());
        assert!(ok("method R string-copies 1+").is_ok());
        assert_eq!(ok("method R booleans 2"), Err("booleans 3".into()));
        assert!(ok("builtin random").is_ok() && ok("builtin random 2").is_ok());
        assert!(ok("builtin delay").is_err());
        assert!(ok("not-pascal").is_err());
        let no = serde_json::json!({"pascal": false, "why": "no class FW"});
        assert!(check(&parse_check("not-pascal no class").unwrap(), &no).is_ok());
        assert!(check(&parse_check("not-pascal javac").unwrap(), &no).is_err());
        // every source is expected to be recognised unless it says otherwise
        assert!(judge(&[Expect::Version("3.x".into())], &no).is_err());
        assert!(judge(&[Expect::Version("3.x".into())], &v).is_ok());
        let w = judge(&wrong_version(&[Expect::Version("3.x".into())], &v), &v);
        assert_eq!(w, Err("version 2.0x: version 3.x".into()));
    }

    /// A class `M` with one method `R()V`: `sipush 258; pop; return`.
    fn tiny_class() -> Vec<u8> {
        let mut b = vec![0xCA, 0xFE, 0xBA, 0xBE, 0, 0, 0, 46, 0, 8];
        let utf = |b: &mut Vec<u8>, s: &str| {
            b.push(1);
            b.extend_from_slice(&(s.len() as u16).to_be_bytes());
            b.extend_from_slice(s.as_bytes());
        };
        utf(&mut b, "M"); // 1
        b.extend_from_slice(&[7, 0, 1]); // 2 class M
        utf(&mut b, "java/lang/Object"); // 3
        b.extend_from_slice(&[7, 0, 3]); // 4
        utf(&mut b, "R"); // 5
        utf(&mut b, "()V"); // 6
        utf(&mut b, "Code"); // 7
        b.extend_from_slice(&[0, 0x21, 0, 2, 0, 4, 0, 0, 0, 0, 0, 1]);
        b.extend_from_slice(&[0, 9, 0, 5, 0, 6, 0, 1, 0, 7, 0, 0, 0, 17]);
        b.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 5, 0x11, 1, 2, 0x57, 0xb1, 0, 0, 0, 0]);
        b.extend_from_slice(&[0, 0]);
        b
    }

    #[test]
    fn class_files_are_spoiled_in_place() {
        let b = tiny_class();
        let i = spoil_iinc(&b, "R").unwrap();
        assert_eq!(i.len(), b.len());
        let at = b.windows(3).position(|w| w == [0x11, 1, 2]).unwrap();
        assert_eq!(&i[at..at + 3], &[0x84, 0, 0]);
        assert!(spoil_iinc(&b, "nope").is_err());
        let p = spoil_package(&b, "M").unwrap();
        assert_eq!(p.len(), b.len() + "twins/".len());
        assert!(p.windows(7).any(|w| w == b"twins/M"));
        // still a class file: the method is found after the longer pool
        assert!(spoil_iinc(&p, "R").is_ok());
        assert!(spoil_package(&b, "Q").is_err());
        assert!(constant_pool(b"nope").is_err());
    }

    struct Fake {
        root: PathBuf,
        r: Runner,
    }

    /// A compiler that copies `tiny.class` to `-o` as `M.class` (and fails on
    /// a source holding `BROKEN`), and a pascal-check that writes
    /// `verdict.json` unless the class is spoiled (`SPOIL_BLIND` set: it
    /// never sees a spoil). The compiler logs each run as one line of
    /// `mpc.args`, its arguments split by tabs (a path may hold a space).
    fn fake(name: &str, blind: bool) -> Fake {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("twins-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for d in ["src", "libs", "work"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        std::fs::write(root.join("tiny.class"), tiny_class()).unwrap();
        std::fs::write(root.join("libs/FW.class"), b"fw").unwrap();
        let script = |p: &str, body: &str| {
            let f = root.join(p);
            std::fs::write(&f, format!("#!/bin/sh\n{body}")).unwrap();
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        script(
            "mpc",
            "src=${1#-s}; out=${2#-o}\n{ printf '%s' \"$1\"; shift; printf '\\t%s' \"$@\"; echo; } >> \"$(dirname \"$0\")/mpc.args\"\n\
             if grep -q BROKEN \"$src\"; then echo \"[Pascal Error] x.pas(3): E429 nope\"; exit 2; fi\n\
             cp \"$(dirname \"$0\")/tiny.class\" \"$out/M.class\"\n",
        );
        script(
            "arl",
            &format!(
                "m=\"$2/M.class\"; root=\"$(dirname \"$0\")\"\n\
                 test -f \"$2/FW.class\" || {{ echo '[{{\"pascal\":false,\"why\":\"no class FW\"}}]' > \"$4\"; exit 0; }}\n\
                 if [ {blind} = 0 ] && grep -q 'twins/M' \"$m\"; then\n\
                   echo '[{{\"pascal\":false,\"why\":\"no class M in the default package\"}}]' > \"$4\"\n\
                 elif [ {blind} = 0 ] && od -An -v -tx1 \"$m\" | tr -d ' \\n' | grep -q 840000; then\n\
                   echo '[{{\"pascal\":false,\"why\":\"the program has javac'\\''s code (iinc)\"}}]' > \"$4\"\n\
                 else cp \"$root/verdict.json\" \"$4\"; fi\n",
                blind = u8::from(blind)
            ),
        );
        std::fs::write(
            root.join("verdict.json"),
            serde_json::to_string(&serde_json::json!([verdict()])).unwrap(),
        )
        .unwrap();
        let r = Runner {
            env: quiet_env(&root.join("work")),
            timeout: Duration::from_secs(30),
        };
        Fake { root, r }
    }

    impl Fake {
        fn src(&self, name: &str, text: &str) {
            std::fs::write(self.root.join("src").join(name), text).unwrap();
        }
        fn run(&self) -> Vec<Line> {
            let s = Suite {
                name: "pt".into(),
                kind: "pascal-twins".into(),
                compiler: Some(self.root.join("mpc").to_string_lossy().into_owned()),
                libs: Some(self.root.join("libs").to_string_lossy().into_owned()),
                sources: vec![self.root.join("src").to_string_lossy().into_owned()],
                ..Default::default()
            };
            assert!(validate(&s).is_ok());
            let mut vars = BTreeMap::new();
            vars.insert(
                "arlecchino",
                self.root.join("arl").to_string_lossy().into_owned(),
            );
            run(&s, &self.r, &self.root.join("work"), &vars)
        }
    }

    fn verdict_of<'a>(lines: &'a [Line], what: &str) -> &'a str {
        &lines
            .iter()
            .find(|l| l.0.starts_with(what))
            .unwrap_or_else(|| panic!("no {what} in {lines:?}"))
            .1
    }

    #[test]
    fn an_unreadable_source_is_not_an_empty_unit() {
        let f = fake("unreadable", false);
        f.src(
            "a_good.pas",
            "program a;\n{ expect: version 3.x }\nbegin end.\n",
        );
        // not UTF-8: it cannot be read as text
        std::fs::write(f.root.join("src/u_lib.pas"), b"unit u;\n\xff\xfe\n").unwrap();
        let lines = f.run();
        let u = lines
            .iter()
            .find(|l| l.0 == "units")
            .unwrap_or_else(|| panic!("no units line in {lines:?}"));
        assert_eq!(u.1, "FAILED", "{lines:?}");
        assert!(u.2.contains("u_lib.pas"), "{}", u.2);
        let _ = std::fs::remove_dir_all(&f.root);
    }

    #[test]
    fn twins_match_diverge_and_fail_to_compile() {
        let f = fake("run", false);
        f.src(
            "a_good.pas",
            "program a;\n{ expect: version 3.x; function twice result-slot 2; builtin random }\nbegin end.\n",
        );
        f.src(
            "b_wrong.pas",
            "program b;\n{ expect: version 2.0x; role M program }\nbegin end.\n",
        );
        f.src(
            "c_broken.mpsrc",
            "program c;\n{ expect: version 3.x }\nBROKEN\n",
        );
        f.src(
            "d_notes.pas",
            "program d;\n{ expect: for-to (if_icmplt) }\n",
        );
        f.src(
            "e_mode.pas",
            "program e;\n{ mode: -m2 }\n{ expect: pascal }\n",
        );
        f.src("f_bad.pas", "program f;\n{ expect: version }\n");
        f.src("readme.txt", "not a source");
        let lines = f.run();
        assert_eq!(verdict_of(&lines, "a_good"), "OK", "{lines:?}");
        assert_eq!(verdict_of(&lines, "b_wrong"), "FAIL");
        let b = lines.iter().find(|l| l.0 == "b_wrong").unwrap();
        assert!(b.2.contains("version 2.0x: version 3.x"), "{}", b.2);
        let c = lines.iter().find(|l| l.0 == "c_broken").unwrap();
        assert_eq!(c.1, "FAIL");
        assert!(c.2.contains("E429 nope"), "{}", c.2);
        assert_eq!(verdict_of(&lines, "d_notes"), "SKIP");
        assert_eq!(verdict_of(&lines, "e_mode"), "OK");
        assert_eq!(verdict_of(&lines, "f_bad"), "FAIL");
        assert!(!lines.iter().any(|l| l.0 == "readme"));
        let args = std::fs::read_to_string(f.root.join("mpc.args")).unwrap();
        assert!(
            args.lines()
                .any(|l| l.contains("e_mode") && l.ends_with("\t-m2")),
            "{args}"
        );
        assert!(
            args.lines()
                .any(|l| l.contains("a_good") && l.ends_with("\t-m1")),
            "{args}"
        );
        // the three controls, on a_good
        for c in [
            "can-fail: an iinc",
            "can-fail: M in a package",
            "can-fail: a wrong version",
        ] {
            assert_eq!(verdict_of(&lines, c), "OK", "{c}: {lines:?}");
        }
    }

    #[test]
    fn a_check_that_sees_no_spoil_is_blind() {
        let f = fake("blind", true);
        f.src("a.pas", "program a;\n{ expect: version 3.x }\nbegin end.\n");
        let lines = f.run();
        assert_eq!(verdict_of(&lines, "a"), "OK");
        assert_eq!(verdict_of(&lines, "can-fail: an iinc"), "BLIND");
        assert_eq!(verdict_of(&lines, "can-fail: M in a package"), "BLIND");
        assert_eq!(verdict_of(&lines, "can-fail: a wrong version"), "OK");
        // nothing passed: nothing to spoil, every control is blind
        let g = fake("none", false);
        g.src(
            "b.pas",
            "program b;\n{ expect: version 2.0x }\nbegin end.\n",
        );
        let lines = g.run();
        assert_eq!(verdict_of(&lines, "b"), "FAIL");
        assert_eq!(verdict_of(&lines, "can-fail: a wrong version"), "BLIND");
    }

    #[test]
    fn units_are_found_by_their_name_and_compiled_first() {
        let f = fake("units", false);
        f.src(
            "uone.mpsrc",
            "unit uone;\n{ expect: class uone }\ninterface\n",
        );
        f.src(
            "p.pas",
            "program p;\n{ expect: version 3.x }\nuses uone;\nbegin end.\n",
        );
        let lines = f.run();
        assert_eq!(verdict_of(&lines, "uone"), "SKIP");
        assert_eq!(verdict_of(&lines, "p"), "OK");
        let args = std::fs::read_to_string(f.root.join("mpc.args")).unwrap();
        let order: Vec<&str> = args.lines().collect();
        assert!(
            order[0].contains("/uone.mpsrc") && order[1].contains("/p.mpsrc"),
            "{args}"
        );
    }

    /// The suite's paths given relative to our working directory: the
    /// compiler, run in its class folder, still finds `-s`, `-o` and `-l`.
    #[test]
    fn relative_suite_paths_still_compile() {
        let f = fake("relative", false);
        f.src("a.pas", "program a;\n{ expect: version 3.x }\nbegin end.\n");
        let cwd = std::env::current_dir().unwrap();
        let rel = |p: &str| {
            let abs = f.root.join(p);
            abs.strip_prefix(&cwd)
                .unwrap_or_else(|_| panic!("{} is not under {}", abs.display(), cwd.display()))
                .to_string_lossy()
                .into_owned()
        };
        let s = Suite {
            name: "pt".into(),
            kind: "pascal-twins".into(),
            compiler: Some(rel("mpc")),
            libs: Some(rel("libs")),
            work: Some(rel("work/rel")),
            sources: vec![rel("src")],
            ..Default::default()
        };
        let mut vars = BTreeMap::new();
        vars.insert(
            "arlecchino",
            f.root.join("arl").to_string_lossy().into_owned(),
        );
        let lines = run(&s, &f.r, Path::new(&rel("work")), &vars);
        assert_eq!(verdict_of(&lines, "a"), "OK", "{lines:?}");
        let args = std::fs::read_to_string(f.root.join("mpc.args")).unwrap();
        for a in args
            .lines()
            .flat_map(|l| l.split('\t'))
            .filter(|a| a.starts_with('-') && a.len() > 2)
        {
            if matches!(&a[..2], "-s" | "-o" | "-l" | "-p") {
                assert!(a[2..].starts_with('/'), "{a} in {args}");
            }
        }
    }

    /// A `uses` that comes from an `{$I …}` include: the unit is found
    /// after the preprocessor and compiled before the program.
    #[test]
    fn a_unit_used_from_an_include_is_compiled_first() {
        let f = fake("include", false);
        let pp = f.root.join("pp");
        std::fs::write(
            &pp,
            "#!/bin/sh\nsrc=$1; out=$2; d=$(dirname \"$src\")\n: > \"$out\"\n\
             while IFS= read -r l; do\n  case \"$l\" in\n\
             \x20   '{$I '*'}') f=${l#'{$I '}; f=${f%'}'}; cat \"$d/$f\" >> \"$out\" ;;\n\
             \x20   *) printf '%s\\n' \"$l\" >> \"$out\" ;;\n  esac\ndone < \"$src\"\n",
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&pp, std::fs::Permissions::from_mode(0o755)).unwrap();
        f.src("uone.mpsrc", "unit uone;\ninterface\n");
        f.src("uses.inc", "uses uone;\n");
        f.src(
            "p.pas",
            "program p;\n{ expect: version 3.x }\n{$I uses.inc}\nbegin end.\n",
        );
        let s = Suite {
            name: "pt".into(),
            kind: "pascal-twins".into(),
            compiler: Some(f.root.join("mpc").to_string_lossy().into_owned()),
            preprocessor: Some(pp.to_string_lossy().into_owned()),
            libs: Some(f.root.join("libs").to_string_lossy().into_owned()),
            sources: vec![f.root.join("src").to_string_lossy().into_owned()],
            ..Default::default()
        };
        let mut vars = BTreeMap::new();
        vars.insert(
            "arlecchino",
            f.root.join("arl").to_string_lossy().into_owned(),
        );
        let lines = run(&s, &f.r, &f.root.join("work"), &vars);
        assert_eq!(verdict_of(&lines, "p"), "OK", "{lines:?}");
        let args = std::fs::read_to_string(f.root.join("mpc.args")).unwrap();
        let order: Vec<&str> = args.lines().collect();
        assert_eq!(order.len(), 2, "{args}");
        assert!(
            order[0].contains("/uone.mpsrc") && order[1].contains("/p.mpsrc"),
            "{args}"
        );
    }

    /// A unit whose file is named like the program (from another source
    /// folder): preparing it must not overwrite the program's prepared text.
    #[test]
    fn a_unit_named_like_the_program_keeps_the_program_text() {
        let f = fake("same-stem", false);
        std::fs::create_dir_all(f.root.join("src2")).unwrap();
        std::fs::write(f.root.join("src2/p.mpsrc"), "unit uone;\ninterface\n").unwrap();
        f.src(
            "p.pas",
            "program p;\n{ expect: version 3.x }\nuses uone;\nbegin end.\n",
        );
        let s = Suite {
            name: "pt".into(),
            kind: "pascal-twins".into(),
            compiler: Some(f.root.join("mpc").to_string_lossy().into_owned()),
            libs: Some(f.root.join("libs").to_string_lossy().into_owned()),
            sources: vec![
                f.root.join("src/p.pas").to_string_lossy().into_owned(),
                f.root.join("src2").to_string_lossy().into_owned(),
            ],
            ..Default::default()
        };
        let mut vars = BTreeMap::new();
        vars.insert(
            "arlecchino",
            f.root.join("arl").to_string_lossy().into_owned(),
        );
        let lines = run(&s, &f.r, &f.root.join("work"), &vars);
        assert_eq!(verdict_of(&lines, "p"), "OK", "{lines:?}");
        let args = std::fs::read_to_string(f.root.join("mpc.args")).unwrap();
        let order: Vec<&str> = args.lines().collect();
        assert_eq!(order.len(), 2, "{args}");
        // the program's compile got the program's text, not the unit's
        let src = order[1]
            .split('\t')
            .find_map(|a| a.strip_prefix("-s"))
            .unwrap();
        let text = std::fs::read_to_string(src).unwrap();
        assert!(text.starts_with("program p;"), "{src}: {text}");
    }
}
