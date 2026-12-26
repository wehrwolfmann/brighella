//! A small Rust lexer for `pre-review`: tells code from string literals and
//! comments, line by line, and finds the blocks of functions, loops and test
//! modules by their braces. Good enough for our sources, not a parser.

/// A string literal: where its opening quote is and what it holds.
#[derive(Debug, Clone)]
pub struct Lit {
    /// 0-based line of the opening quote.
    pub line: usize,
    /// Char index of the opening quote in its line.
    pub col: usize,
    pub text: String,
}

/// One source file, lexed.
#[derive(Debug, Default)]
pub struct Lexed {
    /// The lines as they are.
    pub raw: Vec<String>,
    /// Code only: string contents, char literals and comments are spaces
    /// (the quotes stay), so a pattern in a string or a comment is not code.
    pub code: Vec<String>,
    /// String contents only, everything else spaces.
    pub strs: Vec<String>,
    /// Code and string contents, comments blanked.
    pub clean: Vec<String>,
    pub lits: Vec<Lit>,
}

#[derive(PartialEq)]
enum St {
    Code,
    Line,
    Block(u32),
    Str(Option<usize>),
}

pub fn lex(src: &str) -> Lexed {
    let mut out = Lexed::default();
    let mut b = Bufs::default();
    let mut st = St::Code;
    let cs: Vec<char> = src.chars().collect();
    let mut line = 0usize;
    let mut lit: Option<Lit> = None;
    let mut i = 0;
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    while i < cs.len() {
        let c = cs[i];
        if c == '\n' {
            if st == St::Line {
                st = St::Code;
            }
            if let Some(l) = lit.as_mut() {
                l.text.push('\n');
            }
            b.flush(&mut out);
            line += 1;
            i += 1;
            continue;
        }
        let col = b.raw.chars().count();
        match st {
            St::Line => b.put(c, ' ', ' ', ' '),
            St::Block(d) => {
                if c == '*' && cs.get(i + 1) == Some(&'/') {
                    b.put(c, ' ', ' ', ' ');
                    i += 1;
                    let c2 = cs[i];
                    b.put(c2, ' ', ' ', ' ');
                    st = if d > 1 { St::Block(d - 1) } else { St::Code };
                } else if c == '/' && cs.get(i + 1) == Some(&'*') {
                    b.put(c, ' ', ' ', ' ');
                    i += 1;
                    b.put('*', ' ', ' ', ' ');
                    st = St::Block(d + 1);
                } else {
                    b.put(c, ' ', ' ', ' ');
                }
            }
            St::Str(hashes) => {
                let closes = c == '"'
                    && match hashes {
                        None => true,
                        Some(h) => (1..=h).all(|k| cs.get(i + k) == Some(&'#')),
                    };
                if closes {
                    b.put(c, '"', ' ', '"');
                    if let Some(h) = hashes {
                        for _ in 0..h {
                            i += 1;
                            b.put('#', '#', ' ', '#');
                        }
                    }
                    if let Some(l) = lit.take() {
                        out.lits.push(l);
                    }
                    st = St::Code;
                } else if c == '\\' && hashes.is_none() && i + 1 < cs.len() && cs[i + 1] != '\n' {
                    let n = cs[i + 1];
                    b.put(c, ' ', c, c);
                    if let Some(l) = lit.as_mut() {
                        l.text.push(c);
                        l.text.push(n);
                    }
                    i += 1;
                    b.put(n, ' ', n, n);
                } else {
                    b.put(c, ' ', c, c);
                    if let Some(l) = lit.as_mut() {
                        l.text.push(c);
                    }
                }
            }
            St::Code => {
                let prev_ident = i > 0 && ident(cs[i - 1]);
                if c == '/' && cs.get(i + 1) == Some(&'/') {
                    st = St::Line;
                    b.put(c, ' ', ' ', ' ');
                } else if c == '/' && cs.get(i + 1) == Some(&'*') {
                    st = St::Block(1);
                    b.put(c, ' ', ' ', ' ');
                    i += 1;
                    b.put('*', ' ', ' ', ' ');
                } else if c == '"' {
                    lit = Some(Lit {
                        line,
                        col,
                        text: String::new(),
                    });
                    b.put(c, '"', ' ', '"');
                    st = St::Str(None);
                } else if c == 'r'
                    && !prev_ident
                    && matches!(cs.get(i + 1), Some('"') | Some('#'))
                    && {
                        let mut k = i + 1;
                        while cs.get(k) == Some(&'#') {
                            k += 1;
                        }
                        cs.get(k) == Some(&'"')
                    }
                {
                    let mut h = 0;
                    b.put(c, 'r', ' ', 'r');
                    while cs.get(i + 1) == Some(&'#') {
                        i += 1;
                        h += 1;
                        b.put('#', '#', ' ', '#');
                    }
                    i += 1;
                    lit = Some(Lit {
                        line,
                        col: b.raw.chars().count(),
                        text: String::new(),
                    });
                    b.put('"', '"', ' ', '"');
                    st = St::Str(Some(h));
                } else if c == '\''
                    && (cs.get(i + 1) == Some(&'\\') || cs.get(i + 2) == Some(&'\''))
                {
                    // a char literal: blank it up to its closing quote
                    b.put(c, '\'', ' ', '\'');
                    let mut k = i + 1;
                    if cs.get(k) == Some(&'\\') {
                        k += 1;
                    }
                    k += 1;
                    while k < cs.len() && cs[k] != '\'' && cs[k] != '\n' {
                        k += 1;
                    }
                    for &ch in &cs[i + 1..k.min(cs.len())] {
                        b.put(ch, ' ', ch, ch);
                    }
                    i = k;
                    if i < cs.len() && cs[i] == '\'' {
                        b.put('\'', '\'', ' ', '\'');
                    } else {
                        continue;
                    }
                } else {
                    b.put(c, c, ' ', c);
                }
            }
        }
        i += 1;
    }
    if !b.raw.is_empty() || !src.ends_with('\n') {
        b.flush(&mut out);
    }
    out
}

#[derive(Default)]
struct Bufs {
    raw: String,
    code: String,
    strs: String,
    clean: String,
}

impl Bufs {
    /// One char of each buffer per source char.
    fn put(&mut self, c: char, k: char, s: char, cl: char) {
        self.raw.push(c);
        self.code.push(k);
        self.strs.push(s);
        self.clean.push(cl);
    }

    fn flush(&mut self, out: &mut Lexed) {
        out.raw.push(std::mem::take(&mut self.raw));
        out.code.push(std::mem::take(&mut self.code));
        out.strs.push(std::mem::take(&mut self.strs));
        out.clean.push(std::mem::take(&mut self.clean));
    }
}

/// The block (`{` … matching `}`, as 0-based lines) that starts at the
/// first `{` after `(line, col)` of the code, if no `;` comes first.
pub fn block_from(code: &[String], line: usize, col: usize) -> Option<(usize, usize)> {
    let mut depth = 0i32;
    let mut start = None;
    for (l, text) in code.iter().enumerate().skip(line) {
        for (k, ch) in text.chars().enumerate() {
            if l == line && k < col {
                continue;
            }
            match ch {
                ';' if start.is_none() => return None,
                '{' => {
                    if start.is_none() {
                        start = Some(l);
                    }
                    depth += 1;
                }
                '}' if start.is_some() => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((start.unwrap_or(l).min(line), l));
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn word_at(text: &str, w: &str) -> Option<usize> {
    let cs: Vec<char> = text.chars().collect();
    let wc: Vec<char> = w.chars().collect();
    let id = |c: char| c.is_alphanumeric() || c == '_';
    (0..cs.len().saturating_sub(wc.len() - 1)).find(|&k| {
        cs[k..].starts_with(&wc)
            && (k == 0 || !id(cs[k - 1]))
            && cs.get(k + wc.len()).is_none_or(|&c| !id(c))
    })
}

/// The bodies of the functions: `(header line, last line)`.
pub fn fn_spans(code: &[String]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (l, text) in code.iter().enumerate() {
        if let Some(k) = word_at(text, "fn") {
            let after: String = text.chars().skip(k + 2).collect();
            if after
                .trim_start()
                .starts_with(|c: char| c.is_alphabetic() || c == '_')
            {
                if let Some(s) = block_from(code, l, k) {
                    out.push((l, s.1));
                }
            }
        }
    }
    out
}

/// Loop bodies (`for`, `while`, `loop`, `.for_each(`): `(header, last line)`.
pub fn loop_spans(code: &[String]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (l, text) in code.iter().enumerate() {
        let k = ["for", "while", "loop"]
            .iter()
            .filter_map(|w| word_at(text, w))
            .min();
        if let Some(k) = k {
            if let Some(s) = block_from(code, l, k) {
                out.push((l, s.1));
            }
        } else if let Some(k) = text.find(".for_each(") {
            if let Some(s) = block_from(code, l, k) {
                out.push((l, s.1));
            }
        }
    }
    out
}

/// Test code: `#[cfg(test)]` modules and `#[test]` functions.
pub fn test_spans(code: &[String]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for (l, text) in code.iter().enumerate() {
        let t = text.trim();
        if t.starts_with("#[cfg(test)]") || t.starts_with("#[test]") {
            if let Some(s) = block_from(code, l, 0) {
                out.push((l, s.1));
            }
        }
    }
    out
}
