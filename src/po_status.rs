//! `brighella po-status --dir PO_DIR [--pot FILE]` — the state of the
//! translations of a gettext catalog, by language, and the translations
//! that look wrong.
//!
//! For each `*.po` of the directory: all strings, translated, fuzzy,
//! untranslated (and, with `--pot`, the strings of the template the file
//! lacks or has beyond it: a catalog not merged since the template changed).
//! `msgfmt -c` runs as an outside check when it is installed.
//!
//! Suspicious entries, translated or fuzzy:
//!
//! * `placeholder` — `%s`, `%1`, `%n`, `{name}`, `{}` of the source missing
//!   in the translation or added to it (plural forms: a form may drop the
//!   number, never add a placeholder; all forms together keep every one);
//! * `tag` — markup tags (`<b>`, `</a>`) differ;
//! * `punctuation` — the source ends with `:`, `.`, `…`, `?` or `!` and the
//!   translation does not (or ends with another one; full-width forms count
//!   as the same), or a leading/trailing newline differs;
//! * `guess-far` — a fuzzy entry whose source moved far from the one its
//!   translation was made for (`#| msgid`, similarity of character pairs
//!   under 0.5): msgmerge's guess, not the old translation;
//! * `guess-copied` — a fuzzy translation that is word for word the
//!   translation of another string (msgmerge took a neighbour's);
//! * `nonsense` — the translation is the English source of another string
//!   («Allow» → «yellow», 25.12.2026), in a fuzzy entry, or in any entry of
//!   a language not written in Latin letters; or, there, Latin words that are
//!   not in the source.
//! * `length` — the translation is more than three times the source (plus 25
//!   characters: the text of another string, 25.12.2026 «Switch to SDDM…» →
//!   a whole sentence in de, es, fr), or under a quarter of it (cut off; not
//!   for Chinese, Japanese, Korean).
//!
//! The parser is our own (no gettext library). Before judging, the checks
//! run on a spoiled catalog of their own: a check that does not catch its
//! case makes the run BLIND (exit 2). Exit 1 when anything is suspicious or
//! msgfmt fails, 0 otherwise. `--json` for the whole report.

use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The line of its `msgid`.
    pub line: usize,
    pub ctxt: Option<String>,
    pub id: String,
    pub id_plural: Option<String>,
    /// `msgstr`, or `msgstr[0]`, `msgstr[1]`, … in order.
    pub strs: Vec<String>,
    pub flags: Vec<String>,
    /// `#| msgid`: the source the translation was made for.
    pub prev_id: Option<String>,
    pub obsolete: bool,
}

impl Entry {
    pub fn fuzzy(&self) -> bool {
        self.flags.iter().any(|f| f == "fuzzy")
    }
    pub fn is_header(&self) -> bool {
        self.id.is_empty() && self.ctxt.is_none()
    }
    pub fn has_translation(&self) -> bool {
        self.strs.iter().any(|s| !s.is_empty())
    }
    pub fn complete(&self) -> bool {
        !self.strs.is_empty() && self.strs.iter().all(|s| !s.is_empty())
    }
    fn key(&self) -> (Option<String>, String) {
        (self.ctxt.clone(), self.id.clone())
    }
}

/// The text of a C string literal (`"…"`), escapes resolved.
pub fn unquote(s: &str) -> Result<String, String> {
    let s = s.trim();
    let inner = s
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .ok_or_else(|| format!("not a quoted string: {s}"))?;
    // Octal escapes are bytes of the catalog's encoding (`\303\251` is «é» in
    // UTF-8): they are gathered as bytes and the whole read as UTF-8. Not
    // UTF-8 (a legacy charset) — each escaped byte stays one character.
    let mut bytes: Vec<u8> = Vec::with_capacity(inner.len());
    let mut out = String::with_capacity(inner.len());
    let mut it = inner.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            let mut b = [0u8; 4];
            bytes.extend_from_slice(c.encode_utf8(&mut b).as_bytes());
            continue;
        }
        let before = out.len();
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('a') => out.push('\x07'),
            Some('b') => out.push('\x08'),
            Some('f') => out.push('\x0c'),
            Some('v') => out.push('\x0b'),
            Some(d @ '0'..='7') => {
                let mut n = d.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    match it.peek().and_then(|c| c.to_digit(8)) {
                        Some(x) => {
                            n = n * 8 + x;
                            it.next();
                        }
                        None => break,
                    }
                }
                out.push(char::from_u32(n).unwrap_or('?'));
                bytes.push(u8::try_from(n).unwrap_or(b'?'));
                continue;
            }
            Some(o) => out.push(o),
            None => return Err("a lone backslash at the end of a string".into()),
        }
        bytes.extend_from_slice(&out.as_bytes()[before..]);
    }
    Ok(String::from_utf8(bytes).unwrap_or(out))
}

#[derive(Clone, Copy, PartialEq)]
enum Field {
    None,
    Ctxt,
    Id,
    Plural,
    Str(usize),
    PrevId,
    PrevOther,
}

/// The entries of a `.po` (or `.pot`) text, the header included.
pub fn parse(text: &str) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    let mut cur = Entry::default();
    let mut started = false; // cur has a msgid
    let mut field = Field::None;
    let flush = |cur: &mut Entry, started: &mut bool, out: &mut Vec<Entry>| {
        if *started {
            out.push(std::mem::take(cur));
        } else {
            // comments without an entry (a file's trailing notes) are dropped
            *cur = Entry::default();
        }
        *started = false;
    };
    for (n, raw) in text.lines().enumerate() {
        let lineno = n + 1;
        let err = |e: String| format!("line {lineno}: {e}");
        let mut line = raw.trim();
        let mut obsolete = false;
        if line.is_empty() {
            flush(&mut cur, &mut started, &mut out);
            field = Field::None;
            continue;
        }
        if let Some(r) = line.strip_prefix("#~") {
            obsolete = true;
            line = r.trim_start();
            if let Some(r) = line.strip_prefix('|') {
                // `#~|`: the previous source of an obsolete entry
                line = r;
                let _ = line;
                continue;
            }
        }
        if let Some(prev) = line.strip_prefix("#|") {
            if started && !cur.strs.is_empty() {
                flush(&mut cur, &mut started, &mut out);
            }
            let prev = prev.trim();
            if let Some(v) = prev.strip_prefix("msgid ") {
                cur.prev_id = Some(unquote(v).map_err(err)?);
                field = Field::PrevId;
            } else if prev.starts_with('"') {
                if field == Field::PrevId {
                    let s = unquote(prev).map_err(err)?;
                    cur.prev_id.get_or_insert_with(String::new).push_str(&s);
                }
            } else {
                field = Field::PrevOther;
            }
            continue;
        }
        if let Some(c) = line.strip_prefix('#') {
            if started && !cur.strs.is_empty() {
                flush(&mut cur, &mut started, &mut out);
            }
            if let Some(f) = c.strip_prefix(',') {
                cur.flags.extend(
                    f.split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty()),
                );
            }
            field = Field::None;
            continue;
        }
        if line.starts_with('"') {
            let s = unquote(line).map_err(err)?;
            match field {
                Field::Ctxt => cur.ctxt.get_or_insert_with(String::new).push_str(&s),
                Field::Id => cur.id.push_str(&s),
                Field::Plural => cur.id_plural.get_or_insert_with(String::new).push_str(&s),
                Field::Str(i) => cur.strs[i].push_str(&s),
                _ => return Err(err("a string continued without a keyword".into())),
            }
            continue;
        }
        let (kw, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let value = unquote(rest).map_err(err)?;
        match kw {
            "msgctxt" | "msgid" if started && !cur.strs.is_empty() => {
                flush(&mut cur, &mut started, &mut out);
            }
            _ => {}
        }
        match kw {
            "msgctxt" => {
                cur.ctxt = Some(value);
                field = Field::Ctxt;
            }
            "msgid" => {
                if started {
                    return Err(err("a second msgid without its msgstr".into()));
                }
                cur.id = value;
                cur.line = lineno;
                cur.obsolete = obsolete;
                started = true;
                field = Field::Id;
            }
            "msgid_plural" => {
                cur.id_plural = Some(value);
                field = Field::Plural;
            }
            "msgstr" => {
                cur.strs.push(value);
                field = Field::Str(cur.strs.len() - 1);
            }
            k if k.starts_with("msgstr[") => {
                let i: usize = k[7..]
                    .trim_end_matches(']')
                    .parse()
                    .map_err(|_| err(format!("bad keyword {k}")))?;
                if i != cur.strs.len() {
                    return Err(err(format!("{k} out of order")));
                }
                cur.strs.push(value);
                field = Field::Str(i);
            }
            other => return Err(err(format!("unknown keyword {other:?}"))),
        }
        if !started && kw != "msgctxt" {
            return Err(err(format!("{kw} before msgid")));
        }
    }
    flush(&mut cur, &mut started, &mut out);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Pieces compared between source and translation
// ---------------------------------------------------------------------------

/// The placeholders of a string, sorted: printf (`%s`, `%5.2f`, `%1$s`),
/// Qt (`%1`, `%L2`, `%n`), braces (`{}`, `{0}`, `{name}`, `{name:>8}`).
pub fn placeholders(s: &str) -> Vec<String> {
    let b: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            '%' => {
                if b.get(i + 1) == Some(&'%') {
                    i += 2;
                    continue;
                }
                if let Some((tok, len)) = percent_at(&b[i..]) {
                    out.push(tok);
                    i += len;
                    continue;
                }
            }
            '{' => {
                if b.get(i + 1) == Some(&'{') {
                    i += 2;
                    continue;
                }
                if let Some(end) = b[i + 1..].iter().position(|&c| c == '}') {
                    let inner: String = b[i + 1..i + 1 + end].iter().collect();
                    let name = inner.split(':').next().unwrap_or("");
                    let ok_name = name.is_empty()
                        || name.chars().all(|c| c.is_ascii_digit())
                        || (name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
                    if ok_name && !inner.contains(char::is_whitespace) {
                        out.push(format!("{{{inner}}}"));
                        i += end + 2;
                        continue;
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    out.sort();
    out
}

/// A `%` placeholder at the start of `b` (which begins with '%'): its text
/// and length.
fn percent_at(b: &[char]) -> Option<(String, usize)> {
    let mut j = 1;
    let digits = |j: &mut usize| {
        let s = *j;
        while b.get(*j).is_some_and(|c| c.is_ascii_digit()) {
            *j += 1;
        }
        *j - s
    };
    // Qt: %1 … %99, %L1; printf positional %1$s.
    let qt_start = if b.get(1) == Some(&'L') { 2 } else { 1 };
    let mut qt_fallback = None;
    let mut k = qt_start;
    if digits(&mut k) > 0 && b.get(qt_start) != Some(&'0') {
        let printf_precision =
            b.get(k) == Some(&'.') && b.get(k + 1).is_some_and(|c| c.is_ascii_digit());
        if b.get(k) == Some(&'$') && qt_start == 1 {
            j = k + 1;
        } else if printf_precision && qt_start == 1 {
            // `%5.2f`: a width, not Qt's %5 (unless no conversion follows)
            qt_fallback = Some((b[..k].iter().collect::<String>(), k));
        } else {
            return Some((b[..k].iter().collect(), k));
        }
    }
    if j == 1 && b.get(1) == Some(&'n') {
        return Some(("%n".into(), 2));
    }
    while b.get(j).is_some_and(|c| "-+0#'".contains(*c)) {
        j += 1;
    }
    if b.get(j) == Some(&'*') {
        j += 1;
    } else {
        digits(&mut j);
    }
    if b.get(j) == Some(&'.') {
        j += 1;
        if b.get(j) == Some(&'*') {
            j += 1;
        } else {
            digits(&mut j);
        }
    }
    for len in ["hh", "ll", "h", "l", "L", "q", "j", "z", "t"] {
        let l: Vec<char> = len.chars().collect();
        if b.len() >= j + l.len() && b[j..j + l.len()] == l[..] {
            j += l.len();
            break;
        }
    }
    match b.get(j) {
        Some(c) if "diouxXeEfFgGaAcsp".contains(*c) => Some((b[..=j].iter().collect(), j + 1)),
        _ => qt_fallback,
    }
}

/// The markup tags of a string (`<b>`, `</b>`, `<br/>`), names lowercased,
/// attributes left out, sorted.
pub fn tags(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(at) = rest.find('<') {
        let after = &rest[at + 1..];
        let (close, name_from) = match after.strip_prefix('/') {
            Some(r) => (true, r),
            None => (false, after),
        };
        let name: String = name_from
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        // Only the tags of HTML and Qt rich text: `<set name>`, `<desktop>` in
        // a usage line are words to translate.
        let starts_ok = MARKUP.contains(&name.to_lowercase().as_str());
        match after.find('>') {
            Some(end) if starts_ok && !after[..end].contains('<') => {
                let self_closing = after[..end].ends_with('/');
                out.push(format!(
                    "<{}{}{}>",
                    if close { "/" } else { "" },
                    name.to_lowercase(),
                    if self_closing { "/" } else { "" }
                ));
                rest = &after[end + 1..];
            }
            _ => rest = after,
        }
    }
    out.sort();
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    Colon,
    Stop,
    Ellipsis,
    Question,
    Bang,
}

fn ending(s: &str) -> Option<End> {
    let t = s
        .trim_end()
        .trim_end_matches(['"', '\'', '»', '“', '”', '’', '」', '』', ')', '）', '*']);
    if t.ends_with("...") || t.ends_with('…') {
        return Some(End::Ellipsis);
    }
    match t.chars().next_back()? {
        ':' | '：' => Some(End::Colon),
        '.' | '。' => Some(End::Stop),
        '?' | '？' | '؟' => Some(End::Question),
        '!' | '！' => Some(End::Bang),
        _ => None,
    }
}

fn end_word(e: Option<End>) -> &'static str {
    match e {
        Some(End::Colon) => "':'",
        Some(End::Stop) => "'.'",
        Some(End::Ellipsis) => "'…'",
        Some(End::Question) => "'?'",
        Some(End::Bang) => "'!'",
        None => "nothing",
    }
}

/// Similarity of two strings: the Dice coefficient of their character
/// pairs, lowercased (1 the same, 0 nothing in common).
pub fn similarity(a: &str, b: &str) -> f64 {
    let pairs = |s: &str| {
        let c: Vec<char> = s
            .to_lowercase()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let mut m: HashMap<(char, char), usize> = HashMap::new();
        for w in c.windows(2) {
            *m.entry((w[0], w[1])).or_default() += 1;
        }
        m
    };
    let (pa, pb) = (pairs(a), pairs(b));
    let (na, nb): (usize, usize) = (pa.values().sum(), pb.values().sum());
    if na + nb == 0 {
        return if a.trim().eq_ignore_ascii_case(b.trim()) {
            1.0
        } else {
            0.0
        };
    }
    let common: usize = pa
        .iter()
        .map(|(k, v)| (*v).min(pb.get(k).copied().unwrap_or(0)))
        .sum();
    2.0 * common as f64 / (na + nb) as f64
}

/// Placeholders that name their value (`%1`, `{name}`, `%2$s`, `%n`) may
/// come twice in a translation; the anonymous ones (`%s`, `{}`) are counted.
fn once_each(mut v: Vec<String>) -> Vec<String> {
    let named = |p: &str| {
        (p.starts_with('{') && p != "{}")
            || p.contains('$')
            || p == "%n"
            || (p.len() > 1 && p[1..].chars().all(|c| c.is_ascii_digit() || c == 'L'))
    };
    let mut seen = HashSet::new();
    v.retain(|p| !named(p) || seen.insert(p.clone()));
    v
}

/// Whether a translation ends with a short word and a full stop (`выкл.`,
/// `Préc.`, `пикс.`): an abbreviation, most likely, where the source has
/// none; a sentence ending in a short word is missed, the lesser evil.
fn ends_abbreviated(s: &str) -> bool {
    let t = s
        .trim_end()
        .trim_end_matches([')', '）', '"', '»', '”'])
        .trim_end_matches('.');
    let word: String = t.chars().rev().take_while(|c| c.is_alphabetic()).collect();
    let n = word.chars().count();
    (1..=7).contains(&n) && !t.ends_with(char::is_whitespace)
}

/// Whether an English source ends with `etc.`, `e.g.` and the like.
fn ends_english_abbreviation(s: &str) -> bool {
    let t = s.trim_end().to_lowercase();
    ["etc.", "e.g.", "i.e.", "approx.", "vs.", "incl.", "misc."]
        .iter()
        .any(|a| t.ends_with(a))
}

/// The tags of HTML and Qt rich text.
const MARKUP: &[&str] = &[
    "a",
    "b",
    "big",
    "blockquote",
    "br",
    "center",
    "code",
    "dd",
    "del",
    "div",
    "dl",
    "dt",
    "em",
    "font",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "li",
    "nobr",
    "ol",
    "p",
    "pre",
    "q",
    "qt",
    "s",
    "samp",
    "small",
    "span",
    "strike",
    "strong",
    "sub",
    "sup",
    "table",
    "td",
    "th",
    "tr",
    "tt",
    "u",
    "ul",
    "var",
];

/// The multiset difference `a − b`.
fn minus(a: &[String], b: &[String]) -> Vec<String> {
    let mut left: HashMap<&str, usize> = HashMap::new();
    for x in b {
        *left.entry(x).or_default() += 1;
    }
    let mut out = Vec::new();
    for x in a {
        match left.get_mut(x.as_str()) {
            Some(n) if *n > 0 => *n -= 1,
            _ => out.push(x.clone()),
        }
    }
    out
}

/// Placeholders that only count a number and that a plural form may drop.
fn is_number(p: &str) -> bool {
    matches!(
        p,
        "%n" | "%d" | "%i" | "%u" | "%ld" | "%lu" | "%zu" | "{n}" | "{count}" | "{}" | "{0}"
    ) || (p.starts_with('%') && p[1..].chars().all(|c| c.is_ascii_digit() || c == 'L'))
}

// ---------------------------------------------------------------------------
// Judging
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Issue {
    pub line: usize,
    /// placeholder, tag, punctuation, guess-far, guess-copied, nonsense.
    pub kind: &'static str,
    pub why: String,
    pub msgid: String,
    pub msgstr: String,
    pub fuzzy: bool,
}

/// A Latin letter, with diacritics too: Latin-1 and Extended A/B, Latin
/// Extended Additional (U+1E00–U+1EFF, most of Vietnamese) and Extended C–E.
fn is_latin_letter(c: char) -> bool {
    c.is_ascii_alphabetic()
        || matches!(
            c,
            'À'..='ɏ'
                | '\u{1e00}'..='\u{1eff}'
                | '\u{2c60}'..='\u{2c7f}'
                | '\u{a720}'..='\u{a7ff}'
                | '\u{ab30}'..='\u{ab6f}'
        )
}

fn latin_word_chars(s: &str) -> (usize, usize) {
    let mut latin = 0;
    let mut other = 0;
    for c in s.chars().filter(|c| c.is_alphabetic()) {
        if is_latin_letter(c) {
            latin += 1;
        } else {
            // letters beyond Latin and Latin-with-diacritics
            other += 1;
        }
    }
    (latin, other)
}

/// Whether the catalog is Chinese, Japanese or Korean: by the header's
/// `Language:`, else by the letters of all its translations (most of them
/// CJK).
pub fn is_cjk(entries: &[Entry]) -> bool {
    if let Some(h) = entries.iter().find(|e| e.is_header()) {
        let header = h.strs.first().map(String::as_str).unwrap_or("");
        if let Some(l) = header.lines().find_map(|l| l.strip_prefix("Language:")) {
            let l = l.trim().to_lowercase();
            if !l.is_empty() {
                return ["zh", "ja", "ko"].iter().any(|c| {
                    l == *c || l.starts_with(&format!("{c}_")) || l.starts_with(&format!("{c}-"))
                });
            }
        }
    }
    let (mut cjk, mut other) = (0usize, 0usize);
    for e in entries.iter().filter(|e| !e.is_header() && !e.obsolete) {
        for c in e
            .strs
            .iter()
            .flat_map(|s| s.chars())
            .filter(|c| c.is_alphabetic())
        {
            if matches!(c, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7af}')
            {
                cjk += 1;
            } else {
                other += 1;
            }
        }
    }
    cjk > other
}

/// Whether the language of these entries is written in other letters than
/// Latin (most letters of its translations).
pub fn non_latin(entries: &[Entry]) -> bool {
    let (mut l, mut o) = (0, 0);
    for e in entries.iter().filter(|e| !e.is_header() && !e.obsolete) {
        for s in &e.strs {
            let (a, b) = latin_word_chars(s);
            l += a;
            o += b;
        }
    }
    o > l
}

fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

fn short(s: &str) -> String {
    let one = s.replace('\n', "\\n");
    if one.chars().count() > 70 {
        format!("{}…", one.chars().take(70).collect::<String>())
    } else {
        one
    }
}

fn issue(e: &Entry, kind: &'static str, why: String, msgid: &str, msgstr: &str) -> Issue {
    Issue {
        line: e.line,
        kind,
        why,
        msgid: short(msgid),
        msgstr: short(msgstr),
        fuzzy: e.fuzzy(),
    }
}

/// Every suspicious entry of a catalog.
pub fn judge(entries: &[Entry]) -> Vec<Issue> {
    let live: Vec<&Entry> = entries
        .iter()
        .filter(|e| !e.is_header() && !e.obsolete)
        .collect();
    let nl = non_latin(entries);
    let cjk = is_cjk(entries);
    // English sources (lowercased) → their entry; translations of settled
    // entries → their source.
    let mut sources: HashMap<String, &str> = HashMap::new();
    let mut translations: HashMap<&str, &str> = HashMap::new();
    for e in &live {
        if e.id.chars().filter(|c| c.is_alphabetic()).count() >= 3 {
            sources.entry(e.id.trim().to_lowercase()).or_insert(&e.id);
        }
        if !e.fuzzy() && e.id_plural.is_none() {
            if let Some(s) = e.strs.first().filter(|s| !s.is_empty()) {
                translations.entry(s.as_str()).or_insert(&e.id);
            }
        }
    }
    let mut out = Vec::new();
    for e in live {
        if !e.has_translation() {
            continue;
        }
        let first = e
            .strs
            .iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_default();
        let push = |out: &mut Vec<Issue>, kind: &'static str, why: String| {
            out.push(issue(e, kind, why, &e.id, &first))
        };
        // placeholders
        let pid = once_each(placeholders(&e.id));
        match &e.id_plural {
            None => {
                let ps = once_each(placeholders(&e.strs[0]));
                let missing = minus(&pid, &ps);
                let extra = minus(&ps, &pid);
                if !missing.is_empty() || !extra.is_empty() {
                    let mut w = Vec::new();
                    if !missing.is_empty() {
                        w.push(format!("missing {}", missing.join(" ")));
                    }
                    if !extra.is_empty() {
                        w.push(format!("extra {}", extra.join(" ")));
                    }
                    push(&mut out, "placeholder", w.join(", "));
                }
            }
            Some(pl) => {
                let mut allowed = pid.clone();
                allowed.extend(placeholders(pl));
                let mut seen: HashSet<String> = HashSet::new();
                for (i, s) in e.strs.iter().enumerate().filter(|(_, s)| !s.is_empty()) {
                    let ps = placeholders(s);
                    let extra: Vec<String> = ps
                        .iter()
                        .filter(|p| !allowed.contains(p))
                        .cloned()
                        .collect();
                    if !extra.is_empty() {
                        push(
                            &mut out,
                            "placeholder",
                            format!("msgstr[{i}]: extra {}", extra.join(" ")),
                        );
                    }
                    // A form may drop the number, not a name.
                    let need: Vec<String> = placeholders(pl)
                        .into_iter()
                        .filter(|p| !is_number(p))
                        .collect();
                    let missing = minus(&need, &ps);
                    if !missing.is_empty() {
                        push(
                            &mut out,
                            "placeholder",
                            format!("msgstr[{i}]: missing {}", missing.join(" ")),
                        );
                    }
                    seen.extend(ps);
                }
                let lost: Vec<String> = allowed
                    .iter()
                    .filter(|p| !seen.contains(*p))
                    .cloned()
                    .collect::<HashSet<_>>()
                    .into_iter()
                    .collect();
                if !lost.is_empty() && e.complete() {
                    let mut lost = lost;
                    lost.sort();
                    push(
                        &mut out,
                        "placeholder",
                        format!("no form has {}", lost.join(" ")),
                    );
                }
            }
        }
        // Every nonempty form against its source: msgstr[0] against msgid,
        // the other forms against msgid_plural.
        let plural = e.id_plural.is_some();
        for (i, s) in e.strs.iter().enumerate().filter(|(_, s)| !s.is_empty()) {
            let src: &str = match &e.id_plural {
                Some(pl) if i > 0 => pl,
                _ => &e.id,
            };
            let at = if plural {
                format!("msgstr[{i}]: ")
            } else {
                String::new()
            };
            let push_form = |out: &mut Vec<Issue>, kind: &'static str, why: String| {
                out.push(issue(e, kind, format!("{at}{why}"), src, s))
            };
            // tags
            let tid = tags(src);
            let ts = tags(s);
            if tid != ts {
                let missing = minus(&tid, &ts);
                let extra = minus(&ts, &tid);
                let mut w = Vec::new();
                if !missing.is_empty() {
                    w.push(format!("missing {}", missing.join(" ")));
                }
                if !extra.is_empty() {
                    w.push(format!("extra {}", extra.join(" ")));
                }
                push_form(&mut out, "tag", w.join(", "));
            }
            // punctuation and newlines
            if src.ends_with('\n') != s.ends_with('\n')
                || src.starts_with('\n') != s.starts_with('\n')
            {
                push_form(
                    &mut out,
                    "punctuation",
                    "a leading or trailing newline differs".into(),
                );
            } else {
                let (a, b) = (ending(src), ending(s));
                let wordy = src.chars().any(char::is_alphanumeric);
                let abbreviation =
                    (a == Some(End::Stop) && b.is_none() && ends_english_abbreviation(src))
                        || (b == Some(End::Stop) && a.is_none() && ends_abbreviated(s));
                if a != b && (a.is_some() || b.is_some()) && wordy && !abbreviation {
                    push_form(
                        &mut out,
                        "punctuation",
                        format!(
                            "source ends with {}, translation with {}",
                            end_word(a),
                            end_word(b)
                        ),
                    );
                }
            }
            // length: a translation several times the source (another string's
            // text, 25.12.2026: «Switch to SDDM…» → a whole sentence), or a
            // small part of it (cut off; not judged for CJK, written densely)
            let (ls, lt) = (src.chars().count(), s.chars().count());
            if lt > 3 * ls + 25 || (!cjk && 4 * lt + 25 < ls) {
                push_form(
                    &mut out,
                    "length",
                    format!("{lt} characters for a source of {ls}"),
                );
            }
            // nonsense: the English of another string, or Latin words not in
            // the source
            if e.fuzzy() || nl {
                let t = s.trim().to_lowercase();
                let other = (t != src.trim().to_lowercase())
                    .then(|| sources.get(&t))
                    .flatten();
                if let Some(other) = other {
                    push_form(
                        &mut out,
                        "nonsense",
                        format!("the translation is the English source «{}»", short(other)),
                    );
                } else if nl {
                    let (latin, other) = latin_word_chars(s);
                    if latin > 0 && other == 0 {
                        let src_words: HashSet<String> = words(src).into_iter().collect();
                        let strange: Vec<String> = words(s)
                            .into_iter()
                            .filter(|w| {
                                w.chars().count() >= 3 && w.chars().any(|c| c.is_alphabetic())
                            })
                            .filter(|w| !src_words.contains(w))
                            .collect();
                        if !strange.is_empty() {
                            push_form(
                                &mut out,
                                "nonsense",
                                format!(
                                    "Latin letters only, words not in the source: {}",
                                    strange.join(" ")
                                ),
                            );
                        }
                    }
                }
            }
        }
        // msgmerge's guesses
        if e.fuzzy() {
            if let Some(prev) = &e.prev_id {
                let sim = similarity(&e.id, prev);
                if sim < 0.5 {
                    push(
                        &mut out,
                        "guess-far",
                        format!("translated for «{}» (similarity {sim:.2})", short(prev)),
                    );
                }
            }
            if let Some(other) = translations.get(first.as_str()) {
                if *other != e.id {
                    push(
                        &mut out,
                        "guess-copied",
                        format!("the same as the translation of «{}»", short(other)),
                    );
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The report
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Default)]
pub struct Lang {
    pub lang: String,
    pub file: String,
    pub total: usize,
    pub translated: usize,
    pub fuzzy: usize,
    pub untranslated: usize,
    pub obsolete: usize,
    /// `ok`, `N errors`, `not installed`, `not run`.
    pub msgfmt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub msgfmt_errors: Option<Vec<String>>,
    /// With `--pot`: strings of the template this file lacks / has beyond it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_in_po: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub not_in_pot: Option<usize>,
    pub suspicious: Vec<Issue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub fn stats(lang: &str, file: &str, entries: &[Entry]) -> Lang {
    let mut l = Lang {
        lang: lang.to_string(),
        file: file.to_string(),
        ..Lang::default()
    };
    for e in entries.iter().filter(|e| !e.is_header()) {
        if e.obsolete {
            l.obsolete += 1;
            continue;
        }
        l.total += 1;
        if e.fuzzy() && e.has_translation() {
            l.fuzzy += 1;
        } else if e.complete() {
            l.translated += 1;
        } else {
            l.untranslated += 1;
        }
    }
    l.suspicious = judge(entries);
    l
}

fn msgfmt(path: &Path) -> (String, Option<Vec<String>>) {
    let out = Command::new("msgfmt")
        .args(["-c", "-o", "/dev/null"])
        .arg(path)
        .output();
    match out {
        Err(_) => ("not installed".into(), None),
        Ok(o) if o.status.success() => ("ok".into(), None),
        Ok(o) => {
            let errs: Vec<String> = String::from_utf8_lossy(&o.stderr)
                .lines()
                .filter(|l| !l.contains("fatal errors") && !l.trim().is_empty())
                .map(String::from)
                .collect();
            (format!("{} errors", errs.len().max(1)), Some(errs))
        }
    }
}

/// The spoiled catalog of the control: each check must catch its case.
const CONTROL: &str = r#"msgid ""
msgstr ""
"Content-Type: text/plain; charset=UTF-8\n"

msgid "Yellow"
msgstr "Жёлтый"

msgid "Copy %1 to {dest}"
msgstr "Копировать %2 в {dest}"

msgid "<b>Bold</b> text"
msgstr "Жирный текст"

msgid "Name:"
msgstr "Имя"

#, fuzzy
#| msgid "Remove everything from the disk"
msgid "Allow"
msgstr "yellow"

#, fuzzy
msgid "Yellowish"
msgstr "Жёлтый"

msgid "Switch to SDDM…"
msgstr "Хотите темы экрана входа из магазина? Они работают только с SDDM, а у вас другой менеджер входа…"

msgid "Fine %s"
msgstr "Хорошо %s"
"#;

/// `Err` names the checks that did not catch their case.
pub fn control() -> Result<(), String> {
    let e = parse(CONTROL)?;
    let issues = judge(&e);
    let has = |line_id: &str, kind: &str| {
        issues
            .iter()
            .any(|i| i.msgid.starts_with(line_id) && i.kind == kind)
    };
    let mut blind = Vec::new();
    for (id, kind) in [
        ("Copy %1", "placeholder"),
        ("<b>Bold", "tag"),
        ("Name:", "punctuation"),
        ("Allow", "guess-far"),
        ("Allow", "nonsense"),
        ("Yellowish", "guess-copied"),
        ("Switch", "length"),
    ] {
        if !has(id, kind) {
            blind.push(format!("{kind} on «{id}»"));
        }
    }
    if issues.iter().any(|i| i.msgid.starts_with("Fine")) {
        blind.push("a sound entry was flagged".into());
    }
    if blind.is_empty() {
        Ok(())
    } else {
        Err(format!("the checks missed: {}", blind.join(", ")))
    }
}

pub struct Options {
    pub dir: PathBuf,
    pub pot: Option<PathBuf>,
    pub msgfmt: bool,
}

pub fn report(o: &Options) -> Result<Vec<Lang>, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(&o.dir)
        .map_err(|e| format!("{}: {e}", o.dir.display()))?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "po"))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(format!("{}: no .po files", o.dir.display()));
    }
    let pot_keys: Option<HashSet<(Option<String>, String)>> = match &o.pot {
        None => None,
        Some(p) => {
            let t = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
            let e = parse(&t).map_err(|e| format!("{}: {e}", p.display()))?;
            Some(
                e.iter()
                    .filter(|e| !e.is_header() && !e.obsolete)
                    .map(Entry::key)
                    .collect(),
            )
        }
    };
    let mut out = Vec::new();
    for f in files {
        let lang = f
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        let name = f.display().to_string();
        let text = match std::fs::read(&f) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => {
                out.push(Lang {
                    lang,
                    file: name,
                    error: Some(e.to_string()),
                    ..Lang::default()
                });
                continue;
            }
        };
        let entries = match parse(&text) {
            Ok(e) => e,
            Err(e) => {
                out.push(Lang {
                    lang,
                    file: name,
                    error: Some(e),
                    ..Lang::default()
                });
                continue;
            }
        };
        let mut l = stats(&lang, &name, &entries);
        if let Some(keys) = &pot_keys {
            let mine: HashSet<(Option<String>, String)> = entries
                .iter()
                .filter(|e| !e.is_header() && !e.obsolete)
                .map(Entry::key)
                .collect();
            l.not_in_po = Some(keys.difference(&mine).count());
            l.not_in_pot = Some(mine.difference(keys).count());
        }
        (l.msgfmt, l.msgfmt_errors) = if o.msgfmt {
            msgfmt(&f)
        } else {
            ("not run".into(), None)
        };
        out.push(l);
    }
    Ok(out)
}

fn pct(n: usize, of: usize) -> String {
    if of == 0 {
        "-".into()
    } else {
        format!("{:.1}%", n as f64 * 100.0 / of as f64)
    }
}

pub fn render(dir: &Path, langs: &[Lang], show: Option<usize>) -> String {
    let mut s = format!("po-status {} ({} languages)\n", dir.display(), langs.len());
    let pot = langs.iter().any(|l| l.not_in_po.is_some());
    s.push_str(&format!(
        "{:<8} {:>6} {:>17} {:>6} {:>12} {:>8} {:>10}  {:<10}{}\n",
        "LANG",
        "TOTAL",
        "TRANSLATED",
        "FUZZY",
        "UNTRANSLATED",
        "OBSOLETE",
        "SUSPICIOUS",
        "MSGFMT",
        if pot { "  NOT-IN-PO  NOT-IN-POT" } else { "" }
    ));
    for l in langs {
        if let Some(e) = &l.error {
            s.push_str(&format!("{:<8} ERROR {e}\n", l.lang));
            continue;
        }
        let tr = format!("{} ({})", l.translated, pct(l.translated, l.total));
        s.push_str(&format!(
            "{:<8} {:>6} {:>17} {:>6} {:>12} {:>8} {:>10}  {:<10}{}\n",
            l.lang,
            l.total,
            tr,
            l.fuzzy,
            l.untranslated,
            l.obsolete,
            l.suspicious.len(),
            l.msgfmt,
            if pot {
                format!(
                    "  {:>9}  {:>10}",
                    l.not_in_po.unwrap_or(0),
                    l.not_in_pot.unwrap_or(0)
                )
            } else {
                String::new()
            }
        ));
    }
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    for i in langs.iter().flat_map(|l| &l.suspicious) {
        *kinds.entry(i.kind).or_default() += 1;
    }
    if !kinds.is_empty() {
        let k: Vec<String> = kinds.iter().map(|(k, n)| format!("{k} {n}")).collect();
        s.push_str(&format!("suspicious by kind: {}\n", k.join(", ")));
    }
    for l in langs.iter().filter(|l| !l.suspicious.is_empty()) {
        s.push_str(&format!("\n{} ({}):\n", l.file, l.suspicious.len()));
        let n = show.unwrap_or(usize::MAX);
        for i in l.suspicious.iter().take(n) {
            s.push_str(&format!(
                "  {}:{:<6} {:<12} {}{}\n      «{}» → «{}»\n",
                l.lang,
                i.line,
                i.kind,
                if i.fuzzy { "(fuzzy) " } else { "" },
                i.why,
                i.msgid,
                i.msgstr
            ));
        }
        if l.suspicious.len() > n {
            s.push_str(&format!(
                "  … {} more (--show N, --show all)\n",
                l.suspicious.len() - n
            ));
        }
        if let Some(errs) = &l.msgfmt_errors {
            for e in errs.iter().take(5) {
                s.push_str(&format!("  msgfmt: {e}\n"));
            }
        }
    }
    s
}

const USAGE: &str =
    "usage: brighella po-status --dir PO_DIR [--pot FILE] [--json] [--show N|all] [--no-msgfmt]";

fn usage(why: &str) -> i32 {
    eprintln!("po-status: {why}\n{USAGE}\n(see docs/po-status.md)");
    2
}

/// `brighella po-status …`: the exit code.
pub fn main(args: &[String]) -> i32 {
    let mut dir = None;
    let mut pot = None;
    let mut json = false;
    let mut show = Some(20);
    let mut run_msgfmt = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (key, inline) = match a.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| it.next().cloned());
        match key {
            "--dir" => match value() {
                Some(v) => dir = Some(PathBuf::from(v)),
                None => return usage("--dir needs a directory"),
            },
            "--pot" => match value() {
                Some(v) => pot = Some(PathBuf::from(v)),
                None => return usage("--pot needs a file"),
            },
            "--show" => match value().as_deref() {
                Some("all") => show = None,
                Some(n) => match n.parse() {
                    Ok(n) => show = Some(n),
                    Err(_) => return usage("--show needs a number or all"),
                },
                None => return usage("--show needs a number or all"),
            },
            "--json" => json = true,
            "--no-msgfmt" => run_msgfmt = false,
            "-h" | "--help" => {
                println!("{USAGE}\n(see docs/po-status.md)");
                return 0;
            }
            other => return usage(&format!("unknown argument {other:?}")),
        }
    }
    let Some(dir) = dir else {
        return usage("--dir PO_DIR is required");
    };
    let control = control();
    if let Err(e) = &control {
        eprintln!("po-status: BLIND: {e}");
    }
    let langs = match report(&Options {
        dir: dir.clone(),
        pot: pot.clone(),
        msgfmt: run_msgfmt,
    }) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("po-status: {e}");
            return 2;
        }
    };
    let suspicious: usize = langs.iter().map(|l| l.suspicious.len()).sum();
    let broken = langs
        .iter()
        .any(|l| l.error.is_some() || l.msgfmt.ends_with("errors"));
    if json {
        let v = serde_json::json!({
            "dir": dir.display().to_string(),
            "pot": pot.map(|p| p.display().to_string()),
            "control": match &control { Ok(()) => "ok".to_string(), Err(e) => format!("BLIND: {e}") },
            "languages": langs,
            "suspicious": suspicious,
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        print!("{}", render(&dir, &langs, show));
    }
    if control.is_err() {
        2
    } else if suspicious > 0 || broken {
        1
    } else {
        0
    }
}

// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn one(po: &str) -> Vec<Issue> {
        judge(&parse(po).unwrap())
    }

    #[test]
    fn parses_continuations_plurals_context_and_obsolete() {
        let t = r#"# a comment
msgid ""
msgstr ""
"Plural-Forms: nplurals=3;\n"

#. TRANSLATORS: a note
#: src/a.rs:1
#, fuzzy, rust-format
#| msgid "Old "
#| "text"
msgctxt "menu"
msgid "New "
"text"
msgstr "Новый \"текст\"\n"

msgid "%n file"
msgid_plural "%n files"
msgstr[0] "%n файл"
msgstr[1] "%n файла"
msgstr[2] "%n файлов"

#~ msgid "Gone"
#~ msgstr "Ушло"
"#;
        let e = parse(t).unwrap();
        assert_eq!(e.len(), 4);
        assert!(e[0].is_header());
        assert_eq!(e[1].ctxt.as_deref(), Some("menu"));
        assert_eq!(e[1].id, "New text");
        assert_eq!(e[1].prev_id.as_deref(), Some("Old text"));
        assert_eq!(e[1].strs, vec!["Новый \"текст\"\n".to_string()]);
        assert!(e[1].fuzzy());
        assert_eq!(e[1].line, 12);
        assert_eq!(e[2].strs.len(), 3);
        assert!(e[3].obsolete);
        let l = stats("ru", "ru.po", &e);
        assert_eq!(
            (l.total, l.translated, l.fuzzy, l.untranslated, l.obsolete),
            (2, 1, 1, 0, 1)
        );
    }

    /// Codex on #61: `\303\251` is «é» in a UTF-8 catalog, not «Ã©».
    #[test]
    fn octal_escapes_are_utf8_bytes() {
        assert_eq!(
            unquote(r#""caf\303\251 \342\200\224 ok""#).unwrap(),
            "café — ok"
        );
        let e = parse("msgid \"Cafe\"\nmsgstr \"Caf\\303\\251\"\n").unwrap();
        assert_eq!(e[0].strs, ["Café"]);
        // plain escapes and letters around them are kept
        assert_eq!(unquote(r#""a\tb\101é""#).unwrap(), "a\tbAé");
        // bytes that are no UTF-8 (a legacy charset) stay one character each
        assert_eq!(unquote(r#""\351t\351""#).unwrap(), "\u{e9}t\u{e9}");
    }

    /// Codex on #61: Vietnamese letters (U+1E00–U+1EFF) are Latin, so a
    /// Vietnamese catalog is no non-Latin one and a brand left in ASCII is no
    /// nonsense.
    #[test]
    fn vietnamese_is_latin() {
        // Short strings heavy with U+1E00–U+1EFF letters: counted as non-Latin
        // they outnumber the ASCII ones and «Rex» was taken for nonsense.
        let po = "msgid \"Drive\"\nmsgstr \"Ổ đĩa\"\n\n\
                  msgid \"At\"\nmsgstr \"Ở\"\n\n\
                  msgid \"Yes\"\nmsgstr \"Ừ\"\n\n\
                  msgid \"Oh\"\nmsgstr \"Ồ\"\n\n\
                  msgid \"E\"\nmsgstr \"Ệ\"\n\n\
                  msgid \"Okay\"\nmsgstr \"Được\"\n\n\
                  msgid \"Help\"\nmsgstr \"Rex\"\n";
        let e = parse(po).unwrap();
        assert!(!non_latin(&e));
        let i = judge(&e);
        assert!(!i.iter().any(|i| i.kind == "nonsense"), "{i:?}");
        assert_eq!(latin_word_chars("ệ ở ữ"), (3, 0));
        assert_eq!(latin_word_chars("Файл"), (0, 4));
    }

    #[test]
    fn broken_files_are_refused() {
        assert!(parse("msgid \"a\"\nmsgid \"b\"\nmsgstr \"\"\n").is_err());
        assert!(parse("msgid \"a\nmsgstr \"\"\n").is_err());
        assert!(parse("msgid \"a\"\nmsgstr[1] \"x\"\n").is_err());
        assert!(parse("\"orphan\"\n").is_err());
    }

    #[test]
    fn placeholders_of_every_kind() {
        assert_eq!(placeholders("%1 of %2, %L3"), vec!["%1", "%2", "%L3"]);
        assert_eq!(
            placeholders("%s %5.2f %1$s %ld %%"),
            vec!["%1$s", "%5.2f", "%ld", "%s"]
        );
        assert_eq!(
            placeholders("{} {0} {name} {x:>8} {{lit}}"),
            vec!["{0}", "{name}", "{x:>8}", "{}"]
        );
        // Not placeholders: a percentage, braces with words.
        assert!(placeholders("100% done, {a b}, 50 %").is_empty());
        assert_eq!(placeholders("%n files"), vec!["%n"]);
        assert_eq!(placeholders("version %1.5"), vec!["%1"]);
    }

    #[test]
    fn spoiled_placeholders_are_caught() {
        // The control "can fail": each spoiled form must be named.
        let cases = [
            (
                "Copy %1 to %2",
                "Копировать %1 в %3",
                "missing %2, extra %3",
            ),
            (
                "Open {path}",
                "Открыть {paht}",
                "missing {path}, extra {paht}",
            ),
            ("Saved %s", "Сохранено", "missing %s"),
            ("Got %d items", "Получено %s", "missing %d, extra %s"),
        ];
        for (id, s, why) in cases {
            let po = format!("msgid \"{id}\"\nmsgstr \"{s}\"\n");
            let issues = one(&po);
            assert!(
                issues
                    .iter()
                    .any(|i| i.kind == "placeholder" && i.why == why),
                "{id} → {s}: {issues:?}"
            );
        }
        // Moved placeholders are fine.
        assert!(one("msgid \"%1 of %2\"\nmsgstr \"%2 из %1\"\n").is_empty());
    }

    #[test]
    fn plural_forms_may_drop_the_number_only() {
        let ok = "msgid \"%n file in {dir}\"\nmsgid_plural \"%n files in {dir}\"\nmsgstr[0] \"Один файл в {dir}\"\nmsgstr[1] \"%n файла в {dir}\"\nmsgstr[2] \"%n файлов в {dir}\"\n";
        assert!(one(ok).is_empty(), "{:?}", one(ok));
        let lost = ok.replace("файла в {dir}", "файла");
        let i = one(&lost);
        assert!(
            i.iter().any(|i| i.why == "msgstr[1]: missing {dir}"),
            "{i:?}"
        );
        let extra = ok.replace("Один файл", "%s файл");
        assert!(one(&extra).iter().any(|i| i.why == "msgstr[0]: extra %s"));
        let nowhere = ok
            .replace("%n файла", "файла")
            .replace("%n файлов", "файлов");
        assert!(
            one(&nowhere).iter().any(|i| i.why == "no form has %n"),
            "{:?}",
            one(&nowhere)
        );
    }

    #[test]
    fn tags_and_punctuation() {
        let i = one("msgid \"<b>Warning:</b> %1\"\nmsgstr \"Внимание: %1\"\n");
        assert!(
            i.iter()
                .any(|i| i.kind == "tag" && i.why == "missing </b> <b>"),
            "{i:?}"
        );
        assert!(one(
            "msgid \"<a href=\\\"x\\\">link</a>\"\nmsgstr \"<a href=\\\"y\\\">ссылка</a>\"\n"
        )
        .is_empty());
        let i = one("msgid \"Name:\"\nmsgstr \"Имя\"\n");
        assert_eq!(i[0].why, "source ends with ':', translation with nothing");
        let i = one("msgid \"Loading…\"\nmsgstr \"Загрузка.\"\n");
        assert_eq!(i[0].why, "source ends with '…', translation with '.'");
        // Equivalent endings: three dots, full width, closing quotes.
        assert!(one("msgid \"Loading...\"\nmsgstr \"Загрузка…\"\n").is_empty());
        assert!(one("msgid \"Name:\"\nmsgstr \"名称：\"\n").is_empty());
        assert!(one("msgid \"Delete “%1”?\"\nmsgstr \"Удалить «%1»?\"\n").is_empty());
        let i = one("msgid \"Line\\n\"\nmsgstr \"Строка\"\n");
        assert_eq!(i[0].kind, "punctuation");
    }

    #[test]
    fn msgmerge_guesses() {
        // 25.12.2026: «Allow» got the translation of «Yellow».
        let po = "msgid \"Yellow\"\nmsgstr \"Жёлтый\"\n\nmsgid \"yellow\"\nmsgstr \"жёлтый\"\n\n#, fuzzy\n#| msgid \"Yellow\"\nmsgid \"Allow\"\nmsgstr \"yellow\"\n";
        let i = one(po);
        assert!(
            i.iter().any(|i| i.kind == "nonsense" && i.msgid == "Allow"),
            "{i:?}"
        );
        // «Allow» and «Yellow» are near in letters (that is why msgmerge took
        // it): only the nonsense check catches it, not the distance.
        assert!(!i.iter().any(|i| i.kind == "guess-far"), "{i:?}");
        let far = "#, fuzzy\n#| msgid \"Remove everything from the disk\"\nmsgid \"Allow\"\nmsgstr \"Разрешить\"\n";
        assert!(
            one(far).iter().any(|i| i.kind == "guess-far"),
            "{:?}",
            one(far)
        );
        // A fuzzy entry close to its old source is a fair guess.
        let near = "#, fuzzy\n#| msgid \"Open the file\"\nmsgid \"Open the files\"\nmsgstr \"Открыть файл\"\n";
        assert!(one(near).is_empty(), "{:?}", one(near));
        // A fuzzy translation copied from a neighbour.
        let copied = "msgid \"Close\"\nmsgstr \"Закрыть\"\n\n#, fuzzy\nmsgid \"Clone\"\nmsgstr \"Закрыть\"\n";
        assert!(one(copied).iter().any(|i| i.kind == "guess-copied"));
        // In a Cyrillic catalog, English words not in the source.
        let latin = "msgid \"A long line\"\nmsgstr \"Большая длинная строка для подсчёта букв\"\n\nmsgid \"Wallpaper\"\nmsgstr \"Обои рабочего стола и заставки экрана\"\n\nmsgid \"Settings of KDE\"\nmsgstr \"window manager\"\n\nmsgid \"KDE Plasma\"\nmsgstr \"KDE Plasma\"\n";
        let i = one(latin);
        assert_eq!(i.len(), 1, "{i:?}");
        assert!(i[0].why.contains("window manager"), "{i:?}");
    }

    #[test]
    fn every_plural_form_is_checked() {
        // msgstr[1] loses the tag; msgstr[0] keeps it.
        let po = "msgid \"<b>%n</b> file\"\nmsgid_plural \"<b>%n</b> files\"\nmsgstr[0] \"<b>%n</b> файл\"\nmsgstr[1] \"%n файла\"\nmsgstr[2] \"<b>%n</b> файлов\"\n";
        let i = one(po);
        assert_eq!(i.len(), 1, "{i:?}");
        assert_eq!(i[0].kind, "tag");
        assert_eq!(i[0].why, "msgstr[1]: missing </b> <b>");
        // The ending of a middle form, too.
        let po = "msgid \"%n file:\"\nmsgid_plural \"%n files:\"\nmsgstr[0] \"%n файл:\"\nmsgstr[1] \"%n файла\"\nmsgstr[2] \"%n файлов:\"\n";
        let i = one(po);
        assert!(
            i.iter()
                .any(|i| i.kind == "punctuation" && i.why.starts_with("msgstr[1]:")),
            "{i:?}"
        );
    }

    #[test]
    fn cjk_is_seen_past_the_first_entries() {
        // 250 untranslated entries, then Chinese: short translations are
        // not \"cut off\".
        let mut po =
            String::from("msgid \"\"\nmsgstr \"Content-Type: text/plain; charset=UTF-8\\n\"\n\n");
        for k in 0..250 {
            po.push_str(&format!(
                "msgid \"Untranslated string number {k}\"\nmsgstr \"\"\n\n"
            ));
        }
        po.push_str("msgid \"The password was not accepted, nothing was changed on this computer, please try again later\"\nmsgstr \"密码未被接受，未作更改\"\n\nmsgid \"Open the folder with the downloaded wallpapers\"\nmsgstr \"打开壁纸文件夹\"\n");
        let e = parse(&po).unwrap();
        assert!(is_cjk(&e));
        assert!(judge(&e).is_empty(), "{:?}", judge(&e));
        // The header's Language decides when it is there.
        let e =
            parse("msgid \"\"\nmsgstr \"Language: ja\\n\"\n\nmsgid \"A\"\nmsgstr \"B\"\n").unwrap();
        assert!(is_cjk(&e));
        let e = parse("msgid \"\"\nmsgstr \"Language: de\\n\"\n\nmsgid \"A\"\nmsgstr \"漢字\"\n")
            .unwrap();
        assert!(!is_cjk(&e));
    }

    #[test]
    fn lengths_far_apart() {
        let long = "msgid \"Switch to SDDM…\"\nmsgstr \"Sie möchten Anmeldebildschirm-Designs aus dem Store? Diese funktionieren nur mit SDDM…\"\n";
        assert!(
            one(long).iter().any(|i| i.kind == "length"),
            "{:?}",
            one(long)
        );
        let cut = "msgid \"The password was not accepted, nothing was changed on this computer.\"\nmsgstr \"Пароль.\"\n";
        assert!(one(cut).iter().any(|i| i.kind == "length"));
        assert!(one("msgid \"Save\"\nmsgstr \"Speichern\"\n").is_empty());
    }

    #[test]
    fn similarity_is_sane() {
        assert!(similarity("Open the file", "Open the files") > 0.9);
        assert!(similarity("Allow", "Remove everything from the disk") < 0.3);
        assert_eq!(similarity("a", "a"), 1.0);
    }

    #[test]
    fn the_control_is_not_blind() {
        control().unwrap();
    }

    #[test]
    fn a_directory_with_a_template() {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-po-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("app.pot"), "msgid \"\"\nmsgstr \"\"\n\nmsgid \"One\"\nmsgstr \"\"\n\nmsgid \"Two %1\"\nmsgstr \"\"\n").unwrap();
        std::fs::write(
            d.join("de.po"),
            "msgid \"One\"\nmsgstr \"Eins\"\n\nmsgid \"Old\"\nmsgstr \"Alt\"\n",
        )
        .unwrap();
        std::fs::write(
            d.join("ru.po"),
            "msgid \"One\"\nmsgstr \"Один\"\n\nmsgid \"Two %1\"\nmsgstr \"Два %2\"\n",
        )
        .unwrap();
        let langs = report(&Options {
            dir: d.clone(),
            pot: Some(d.join("app.pot")),
            msgfmt: false,
        })
        .unwrap();
        assert_eq!(langs.len(), 2);
        assert_eq!(
            (
                langs[0].lang.as_str(),
                langs[0].not_in_po,
                langs[0].not_in_pot
            ),
            ("de", Some(1), Some(1))
        );
        assert_eq!(langs[1].suspicious.len(), 1);
        let text = render(&d, &langs, Some(5));
        assert!(
            text.contains("NOT-IN-PO") && text.contains("missing %1, extra %2"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
