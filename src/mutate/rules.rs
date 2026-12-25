//! What `mutate` changes: the code bytes of a Rust file, the lines a diff
//! added, the mutation rules and the even choice among their mutants.
//!
//! Everything here is text in, text out: no git, no cargo. A "mutant" is one
//! replacement of a byte range of one file at one place by one rule.

use std::collections::{BTreeMap, BTreeSet};

/// One mutant: replace `start..end` of `file` (its text at the head) by `to`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mutant {
    /// Path of the file in the repository (`src/…`).
    pub file: String,
    /// 1-based line and column of the place reported.
    pub line: usize,
    pub col: usize,
    /// The rule's name (see [`RULES`]).
    pub rule: &'static str,
    /// Byte range of the file text replaced.
    pub start: usize,
    pub end: usize,
    /// What was there and what goes there.
    pub from: String,
    pub to: String,
}

impl Mutant {
    /// The file text with this mutant applied.
    pub fn apply(&self, text: &str) -> String {
        let mut s = String::with_capacity(text.len() + self.to.len());
        s.push_str(&text[..self.start]);
        s.push_str(&self.to);
        s.push_str(&text[self.end..]);
        s
    }
}

/// The rules, by name, with what they do (for `--help` and the docs).
pub const RULES: &[(&str, &str)] = &[
    ("eq", "`==` ↔ `!=`"),
    (
        "cmp",
        "` < ` ↔ ` >= `, ` > ` ↔ ` <= ` (spaced, as rustfmt writes them)",
    ),
    ("logic", "` && ` ↔ ` || `"),
    ("not", "`!cond` → `cond`"),
    ("bool", "`true` ↔ `false`"),
    (
        "early-return",
        "`if COND { … return Err(…) / bail!(…) … }` → `if false { … }`",
    ),
    ("none", "`Some(x)` → `None` where it is returned"),
    ("one", "`+ 1` ↔ `- 1`, `+= 1` ↔ `-= 1`"),
    ("is-empty", "`x.is_empty()` → `!x.is_empty()`"),
];

fn ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

// ---------------------------------------------------------------- code bytes

/// Which bytes of `src` are code: not inside a comment, a string or a char
/// literal. Mutants only ever touch code bytes.
pub fn code_mask(src: &str) -> Vec<bool> {
    let b = src.as_bytes();
    let n = b.len();
    let mut m = vec![true; n];
    let off = |m: &mut Vec<bool>, from: usize, to: usize| {
        for x in &mut m[from..to.min(n)] {
            *x = false;
        }
    };
    let mut i = 0;
    while i < n {
        let c = b[i];
        let prev_ident = i > 0 && ident(b[i - 1]);
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            let j = b[i..].iter().position(|&x| x == b'\n').map_or(n, |p| i + p);
            off(&mut m, i, j);
            i = j;
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let (mut j, mut depth) = (i + 2, 1);
            while j < n && depth > 0 {
                if b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
                    depth += 1;
                    j += 2;
                } else if b[j] == b'*' && b.get(j + 1) == Some(&b'/') {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            off(&mut m, i, j);
            i = j;
        } else if matches!(c, b'r' | b'b' | b'c') && !prev_ident && raw_start(b, i).is_some() {
            let (quote, hashes) = raw_start(b, i).unwrap();
            let mut j = quote + 1;
            let end = loop {
                if j >= n {
                    break n;
                }
                if b[j] == b'"'
                    && b[j + 1..]
                        .iter()
                        .take(hashes)
                        .filter(|&&x| x == b'#')
                        .count()
                        == hashes
                {
                    break j + 1 + hashes;
                }
                j += 1;
            };
            off(&mut m, i, end);
            i = end;
        } else if c == b'"' {
            let mut j = i + 1;
            while j < n && b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            let end = (j + 1).min(n);
            off(&mut m, i, end);
            i = end;
        } else if c == b'\'' {
            match char_literal_end(src, i) {
                Some(end) => {
                    off(&mut m, i, end);
                    i = end;
                }
                None => i += 1, // a lifetime or a label
            }
        } else {
            i += 1;
        }
    }
    m
}

/// At `i` a raw string starts (`r"`, `r#"`, `br"`, `cr#"` …): where its opening
/// quote is and how many `#` it has.
fn raw_start(b: &[u8], i: usize) -> Option<(usize, usize)> {
    let mut j = i;
    if b[j] == b'b' || b[j] == b'c' {
        j += 1;
    }
    if b.get(j) != Some(&b'r') {
        return None;
    }
    j += 1;
    let mut hashes = 0;
    while b.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    (b.get(j) == Some(&b'"')).then_some((j, hashes))
}

/// At `i` (a `'`) a char literal starts: the byte after its closing `'`.
fn char_literal_end(src: &str, i: usize) -> Option<usize> {
    let b = src.as_bytes();
    if b.get(i + 1) == Some(&b'\\') {
        // '\n', '\'', '\u{1F600}'
        let from = if b.get(i + 2) == Some(&b'\'') {
            i + 3
        } else {
            i + 2
        };
        let p = b
            .get(from..)?
            .iter()
            .position(|&x| x == b'\'' || x == b'\n')?;
        return (b[from + p] == b'\'').then_some(from + p + 1);
    }
    let ch = src.get(i + 1..)?.chars().next()?;
    let after = i + 1 + ch.len_utf8();
    (ch != '\'' && b.get(after) == Some(&b'\'')).then_some(after + 1)
}

/// The byte ranges of items under `#[cfg(test)]` (a test module, a test-only
/// function or impl): from the attribute to the item's closing `}` or `;`.
pub fn test_only_ranges(src: &str, mask: &[bool]) -> Vec<(usize, usize)> {
    let b = src.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(p) = src[from..].find("#[cfg(test)]") {
        let at = from + p;
        from = at + 1;
        if !mask[at] {
            continue;
        }
        let mut j = at + "#[cfg(test)]".len();
        let mut depth = 0i32;
        let end = loop {
            if j >= b.len() {
                break None;
            }
            if mask[j] {
                match b[j] {
                    b'(' | b'[' => depth += 1,
                    b')' | b']' => depth -= 1,
                    b';' if depth == 0 => break Some(j + 1),
                    b'{' if depth == 0 => break matching(b, mask, j).map(|e| e + 1),
                    _ => {}
                }
            }
            j += 1;
        };
        if let Some(e) = end {
            out.push((at, e));
            from = e;
        }
    }
    out
}

/// The `}` (or `)`, `]`) that closes the bracket at `open`, counting code
/// bytes only.
fn matching(b: &[u8], mask: &[bool], open: usize) -> Option<usize> {
    let (o, c) = match b[open] {
        b'{' => (b'{', b'}'),
        b'(' => (b'(', b')'),
        b'[' => (b'[', b']'),
        _ => return None,
    };
    let mut depth = 0;
    for (j, &x) in b.iter().enumerate().skip(open) {
        if !mask[j] {
            continue;
        }
        if x == o {
            depth += 1;
        } else if x == c {
            depth -= 1;
            if depth == 0 {
                return Some(j);
            }
        }
    }
    None
}

/// Whether the module file `path` is declared `#[cfg(test)] mod NAME;` in
/// `parent` (the text of the file that declares it).
pub fn declared_test_only(parent: &str, name: &str) -> bool {
    let mask = code_mask(parent);
    test_only_ranges(parent, &mask).iter().any(|&(s, e)| {
        let item = &parent[s..e];
        item.trim_end().ends_with(';')
            && item
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .collect::<Vec<_>>()
                .windows(2)
                .any(|w| w[0] == "mod" && w[1] == name)
    })
}

/// The files that could declare the module `path` (`src/a/b.rs`,
/// `src/a/b/mod.rs`), and its name.
pub fn parents_of(path: &str) -> Option<(String, Vec<String>)> {
    let (dir, file) = path.rsplit_once('/')?;
    let (name, dir) = if file == "mod.rs" {
        let (pdir, name) = dir.rsplit_once('/')?;
        (name.to_string(), pdir.to_string())
    } else {
        (file.strip_suffix(".rs")?.to_string(), dir.to_string())
    };
    let mut cands = vec![format!("{dir}.rs"), format!("{dir}/mod.rs")];
    cands.push(format!("{dir}/lib.rs"));
    cands.push(format!("{dir}/main.rs"));
    Some((name, cands))
}

/// Whether a changed `.rs` path is library or binary code worth mutating:
/// under a `src/` folder, not in `tests/`, `benches/`, `examples/`, not a
/// file named `tests.rs` / `test_support.rs` (by convention test-only).
pub fn is_source_path(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let Some(file) = parts.last() else {
        return false;
    };
    file.ends_with(".rs")
        && parts[..parts.len() - 1].contains(&"src")
        && !parts
            .iter()
            .any(|p| matches!(*p, "tests" | "benches" | "examples"))
        && !matches!(*file, "tests.rs" | "test_support.rs")
}

// ---------------------------------------------------------------- the diff

/// The lines a `git diff -U0` added, per file (1-based line numbers of the
/// new side).
pub fn added_lines(diff: &str) -> BTreeMap<String, BTreeSet<usize>> {
    let mut out: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut file: Option<String> = None;
    for l in diff.lines() {
        if let Some(p) = l.strip_prefix("+++ ") {
            file = p.strip_prefix("b/").map(str::to_string);
        } else if let Some(h) = l.strip_prefix("@@ ") {
            let Some(f) = &file else { continue };
            let Some(new) = h.split(' ').find_map(|w| w.strip_prefix('+')) else {
                continue;
            };
            let (start, count) = match new.split_once(',') {
                Some((s, c)) => (s.parse().unwrap_or(0), c.parse().unwrap_or(0)),
                None => (new.parse().unwrap_or(0), 1),
            };
            let set = out.entry(f.clone()).or_default();
            set.extend(start..start + count);
        }
    }
    out.retain(|_, v| !v.is_empty());
    out
}

// ---------------------------------------------------------------- the rules

/// A file prepared for the rules.
struct Text<'a> {
    src: &'a str,
    b: &'a [u8],
    mask: Vec<bool>,
    /// Byte offset where each line starts (index 0 = line 1).
    starts: Vec<usize>,
}

impl<'a> Text<'a> {
    fn new(src: &'a str) -> Self {
        let mut starts = vec![0];
        starts.extend(
            src.bytes()
                .enumerate()
                .filter(|&(_, c)| c == b'\n')
                .map(|(i, _)| i + 1),
        );
        Text {
            src,
            b: src.as_bytes(),
            mask: code_mask(src),
            starts,
        }
    }
    fn line_of(&self, at: usize) -> usize {
        self.starts.partition_point(|&s| s <= at)
    }
    fn line_range(&self, line: usize) -> (usize, usize) {
        let s = self.starts[line - 1];
        let e = self
            .starts
            .get(line)
            .map_or(self.b.len(), |&n| n.saturating_sub(1));
        (s, e)
    }
    fn code(&self, from: usize, to: usize) -> bool {
        to <= self.b.len() && self.mask[from..to].iter().all(|&x| x)
    }
    fn at(&self, i: usize) -> u8 {
        self.b.get(i).copied().unwrap_or(b'\n')
    }
    /// The last code byte before `i` that is not white space.
    fn prev_solid(&self, i: usize) -> Option<(usize, u8)> {
        (0..i)
            .rev()
            .find(|&j| self.mask[j] && !self.b[j].is_ascii_whitespace())
            .map(|j| (j, self.b[j]))
    }
    fn next_solid(&self, i: usize) -> Option<u8> {
        (i..self.b.len())
            .find(|&j| self.mask[j] && !self.b[j].is_ascii_whitespace())
            .map(|j| self.b[j])
    }
    /// The word that ends at `end` (exclusive).
    fn word_before(&self, end: usize) -> &str {
        let mut s = end;
        while s > 0 && ident(self.b[s - 1]) {
            s -= 1;
        }
        &self.src[s..end]
    }
    fn word_at(&self, i: usize, w: &str) -> bool {
        self.b[i..].starts_with(w.as_bytes())
            && (i == 0 || !ident(self.b[i - 1]))
            && !ident(self.at(i + w.len()))
            && self.code(i, i + w.len())
    }
}

/// The left side of a binary operator ends here: a value, not an operator
/// or an opening bracket (`x - 1`, not `= -1`; `a || b`, not `= || b`).
fn ends_a_value(t: &Text, op: usize) -> bool {
    match t.prev_solid(op) {
        Some((j, c)) if ident(c) => !matches!(
            t.word_before(j + 1),
            "move" | "return" | "in" | "if" | "while" | "match" | "else" | "let" | "mut"
        ),
        Some((_, c)) => matches!(c, b')' | b']' | b'?' | b'"' | b'\''),
        None => false,
    }
}

/// Every mutant of `src` whose place lies on one of `lines` (1-based), by
/// every rule; outside `#[cfg(test)]` items. Sorted by place, no repeats.
pub fn mutants(file: &str, src: &str, lines: &BTreeSet<usize>) -> Vec<Mutant> {
    let t = Text::new(src);
    let test_only = test_only_ranges(src, &t.mask);
    let in_test = |at: usize| test_only.iter().any(|&(s, e)| s <= at && at < e);
    let mut out: Vec<Mutant> = Vec::new();
    let mut push = |rule: &'static str, start: usize, end: usize, to: String, at: usize| {
        if in_test(at) {
            return;
        }
        let line = t.line_of(at);
        let col = at - t.starts[line - 1] + 1;
        out.push(Mutant {
            file: file.to_string(),
            line,
            col,
            rule,
            start,
            end,
            from: src[start..end].to_string(),
            to,
        });
    };
    for &line in lines {
        if line == 0 || line > t.starts.len() {
            continue;
        }
        let (ls, le) = t.line_range(line);
        for i in ls..le {
            if !t.mask[i] {
                continue;
            }
            let c = t.b[i];
            let next = t.at(i + 1);
            let prev = if i > 0 { t.b[i - 1] } else { b'\n' };
            // == and !=
            if (c == b'=' || c == b'!')
                && next == b'='
                && t.at(i + 2) != b'='
                && !(c == b'=' && matches!(prev, b'=' | b'!' | b'<' | b'>'))
                && t.code(i, i + 2)
            {
                let to = if c == b'=' { "!=" } else { "==" };
                push("eq", i, i + 2, to.into(), i);
            }
            // spaced comparisons
            if prev == b' ' && (c == b'<' || c == b'>') {
                // < ↔ >=, > ↔ <= (each way)
                let (len, to) = match (c, next) {
                    (b'<', b' ') => (1, ">="),
                    (b'<', b'=') => (2, ">"),
                    (b'>', b' ') => (1, "<="),
                    (b'>', b'=') => (2, "<"),
                    _ => (0, ""),
                };
                if len > 0 && t.at(i + len) == b' ' && t.code(i, i + len) {
                    push("cmp", i, i + len, to.into(), i);
                }
            }
            // && and ||
            if prev == b' '
                && ((c == b'&' && next == b'&') || (c == b'|' && next == b'|'))
                && t.at(i + 2) == b' '
                && t.code(i, i + 2)
                && ends_a_value(&t, i)
            {
                let to = if c == b'&' { "||" } else { "&&" };
                push("logic", i, i + 2, to.into(), i);
            }
            // !cond
            if c == b'!'
                && next != b'='
                && (ident(next) || next == b'(')
                && !ident(prev)
                && !matches!(prev, b')' | b']' | b'!' | b'#')
            {
                push("not", i, i + 1, String::new(), i);
            }
            // true / false
            for (w, to) in [("true", "false"), ("false", "true")] {
                if c == w.as_bytes()[0] && t.word_at(i, w) && prev != b'.' && prev != b'#' {
                    push("bool", i, i + w.len(), to.into(), i);
                }
            }
            // + 1 / - 1 / += 1 / -= 1
            if prev == b' ' && (c == b'+' || c == b'-') {
                let eq = next == b'=';
                let one = i + 1 + usize::from(eq) + 1;
                if t.at(one - 1) == b' '
                    && t.at(one) == b'1'
                    && !ident(t.at(one + 1))
                    && t.at(one + 1) != b'.'
                    && (eq || ends_a_value(&t, i))
                    && t.code(i, one + 1)
                {
                    let len = 1 + usize::from(eq);
                    let to = match (c, eq) {
                        (b'+', false) => "-",
                        (b'-', false) => "+",
                        (b'+', true) => "-=",
                        _ => "+=",
                    };
                    push("one", i, i + len, to.into(), i);
                }
            }
            // x.is_empty() → !x.is_empty()
            if c == b'.' && t.b[i..].starts_with(b".is_empty()") && t.code(i, i + 11) {
                if let Some(s) = receiver_start(&t, i) {
                    if s > 0 && t.b[s - 1] == b'!' {
                        // already negated: the `not` rule covers it
                    } else {
                        push("is-empty", s, s, "!".into(), i);
                    }
                }
            }
            // Some(x) returned → None
            if c == b'S' && t.word_at(i, "Some") && next_is(&t, i + 4, b'(') {
                if let Some(close) = matching(t.b, &t.mask, i + 4) {
                    let returned = t.word_before(t.prev_solid(i).map_or(0, |(j, _)| j + 1))
                        == "return"
                        || (t
                            .prev_solid(i)
                            .is_none_or(|(_, p)| matches!(p, b'{' | b';' | b'}'))
                            && t.next_solid(close + 1) == Some(b'}'));
                    if returned {
                        push("none", i, close + 1, "None".into(), i);
                    }
                }
            }
        }
        // early return: an `if` on this line, or a `return Err`/`bail!` on
        // this line inside an `if` block
        for i in ls..le {
            if t.word_at(i, "if") {
                if let Some(m) = early_return(&t, i) {
                    push("early-return", m.0, m.1, "false".into(), i);
                }
            }
        }
    }
    // an added `return Err(…)` / `bail!` whose `if` line itself was not added
    for &line in lines {
        if line == 0 || line > t.starts.len() {
            continue;
        }
        let (ls, le) = t.line_range(line);
        let text = &src[ls..le];
        let has_exit = ["return Err", "bail!"]
            .iter()
            .any(|w| text.find(w).is_some_and(|p| t.mask[ls + p]));
        if !has_exit {
            continue;
        }
        if let Some(if_at) = enclosing_if(&t, ls) {
            if !lines.contains(&t.line_of(if_at)) {
                if let Some(m) = early_return(&t, if_at) {
                    push("early-return", m.0, m.1, "false".into(), if_at);
                }
            }
        }
    }
    out.sort_by(|a, b| (a.line, a.col, a.rule, a.start).cmp(&(b.line, b.col, b.rule, b.start)));
    out.dedup_by(|a, b| a.start == b.start && a.end == b.end && a.to == b.to);
    // `!x.is_empty()` minus the `!` and the `not` rule's are the same text
    let mut seen = BTreeSet::new();
    out.retain(|m| seen.insert(m.apply(src)));
    out
}

fn next_is(t: &Text, i: usize, c: u8) -> bool {
    t.at(i) == c && t.code(i, i + 1)
}

/// Where the receiver of `.is_empty()` at `dot` starts: back over a chain
/// of names, `.`, `::`, `?` and closed brackets.
fn receiver_start(t: &Text, dot: usize) -> Option<usize> {
    let mut j = dot;
    while j > 0 {
        let c = t.b[j - 1];
        if !t.mask[j - 1] {
            break;
        }
        if ident(c) || c == b'.' || c == b':' || c == b'?' {
            j -= 1;
        } else if matches!(c, b')' | b']') {
            let open = if c == b')' { b'(' } else { b'[' };
            let mut depth = 0;
            let mut k = j - 1;
            loop {
                if t.mask[k] {
                    if t.b[k] == c {
                        depth += 1;
                    } else if t.b[k] == open {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                }
                if k == 0 {
                    return None;
                }
                k -= 1;
            }
            j = k;
        } else {
            break;
        }
    }
    (j < dot && ident(t.b[j])).then_some(j)
}

/// The `if` at `at`: when its block leaves early with an error (`return
/// Err`, `bail!`) at its own level, the byte range of the condition.
fn early_return(t: &Text, at: usize) -> Option<(usize, usize)> {
    let cond_start = at + 3;
    if t.src[cond_start..].starts_with("let ") {
        return None;
    }
    let mut depth = 0i32;
    let mut j = cond_start;
    let brace = loop {
        if j >= t.b.len() {
            return None;
        }
        if t.mask[j] {
            match t.b[j] {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b'{' if depth == 0 => break j,
                b'{' => depth += 1,
                b'}' if depth == 0 => return None,
                b'}' => depth -= 1,
                b';' if depth == 0 => return None,
                _ => {}
            }
        }
        j += 1;
    };
    let close = matching(t.b, &t.mask, brace)?;
    // the exit must be at the block's own level, not in a nested closure
    let mut depth = 0;
    let mut exits = false;
    for k in brace + 1..close {
        if !t.mask[k] {
            continue;
        }
        match t.b[k] {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ if depth == 0 && (t.word_at(k, "return") || t.b[k..].starts_with(b"bail!")) => {
                let rest = t.src[k..].trim_start_matches("return").trim_start();
                if rest.starts_with("Err") || t.b[k..].starts_with(b"bail!") {
                    exits = true;
                }
            }
            _ => {}
        }
    }
    let (mut s, mut e) = (cond_start, brace);
    while s < e && t.b[s].is_ascii_whitespace() {
        s += 1;
    }
    while e > s && t.b[e - 1].is_ascii_whitespace() {
        e -= 1;
    }
    (exits && s < e && &t.src[s..e] != "false").then_some((s, e))
}

/// The `if` whose block directly holds the byte `at`.
fn enclosing_if(t: &Text, at: usize) -> Option<usize> {
    // the opening brace of the innermost block around `at`
    let mut depth = 0;
    let mut j = at;
    let brace = loop {
        if j == 0 {
            return None;
        }
        j -= 1;
        if !t.mask[j] {
            continue;
        }
        match t.b[j] {
            b'}' => depth += 1,
            b'{' if depth == 0 => break j,
            b'{' => depth -= 1,
            _ => {}
        }
    };
    // back from the brace to the `if` of this statement
    let mut k = brace;
    let mut depth = 0;
    while k > 0 {
        k -= 1;
        if !t.mask[k] {
            continue;
        }
        match t.b[k] {
            b')' | b']' => depth += 1,
            b'(' | b'[' => depth -= 1,
            b';' | b'{' | b'}' if depth == 0 => return None,
            _ if depth == 0 && t.word_at(k, "if") => return Some(k),
            _ => {}
        }
    }
    None
}

// ---------------------------------------------------------------- the choice

/// At most `max` of `all`, chosen the same way every time and spread evenly:
/// the files share the budget in turn, and inside a file the chosen ones
/// are evenly spaced. Sorted by file and place.
pub fn pick(all: Vec<Mutant>, max: usize) -> Vec<Mutant> {
    let mut by_file: BTreeMap<String, Vec<Mutant>> = BTreeMap::new();
    for m in all {
        by_file.entry(m.file.clone()).or_default().push(m);
    }
    let sizes: Vec<usize> = by_file.values().map(Vec::len).collect();
    let mut quota = vec![0usize; sizes.len()];
    let mut left = max;
    while left > 0 {
        let mut gave = false;
        for (q, &n) in quota.iter_mut().zip(&sizes) {
            if left > 0 && *q < n {
                *q += 1;
                left -= 1;
                gave = true;
            }
        }
        if !gave {
            break;
        }
    }
    let mut out = Vec::new();
    for (ms, q) in by_file.into_values().zip(quota) {
        let n = ms.len();
        let chosen: BTreeSet<usize> = (0..q).map(|k| k * n / q.max(1)).collect();
        out.extend(
            ms.into_iter()
                .enumerate()
                .filter(|(i, _)| chosen.contains(i))
                .map(|(_, m)| m),
        );
    }
    out
}
