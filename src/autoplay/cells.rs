//! Cells: the coarse, readable state of a game the search keeps one
//! representative of, made from the probe's values with small expressions.
//!
//! An expression names probe values and works on them:
//!
//! ```text
//! game_screen::SCREEN_STATE        one value (the module may be left out when the name is unique)
//! O[0] >> 16 / 3                   postfix operators, left to right: >> << & | / % + - * == != < <= > >=
//! S{0..76:4} & 0xffff              a range of elements (`[i..j]` / `{i..j}`, end exclusive, `:step`)
//! sum: S{0..76:4} & 0xffff == 2    an aggregate of a range: sum, nz (non-zero count), max, min,
//!                                  bits (set bits: `bits: K[0..128] & 255`)
//! ```
//!
//! A range without an aggregate gives one value per element (a cell can hold
//! a whole vector, e.g. every quest's state).

use std::collections::HashMap;

/// A parsed expression.
#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub agg: Option<Agg>,
    /// Indices into the probe's names (resolved).
    pub idx: Vec<usize>,
    pub ops: Vec<(Op, i64)>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agg {
    Sum,
    Nz,
    Max,
    Min,
    /// The number of set bits (flag bytes: `bits: K[0..128] & 255`).
    Bits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Shr,
    Shl,
    And,
    Or,
    Div,
    Rem,
    Add,
    Sub,
    Mul,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// Resolves names (full `module::NAME[i]` or without the module when unique).
pub struct Names {
    full: HashMap<String, usize>,
    short: HashMap<String, Option<usize>>,
    pub list: Vec<String>,
}

impl Names {
    pub fn new(list: Vec<String>) -> Names {
        let mut full = HashMap::new();
        let mut short: HashMap<String, Option<usize>> = HashMap::new();
        for (i, n) in list.iter().enumerate() {
            full.insert(n.clone(), i);
            if let Some((_, s)) = n.rsplit_once("::") {
                short
                    .entry(s.to_string())
                    .and_modify(|e| *e = None)
                    .or_insert(Some(i));
            }
        }
        Names { full, short, list }
    }

    pub fn find(&self, n: &str) -> Result<usize, String> {
        if let Some(i) = self.full.get(n) {
            return Ok(*i);
        }
        match self.short.get(n) {
            Some(Some(i)) => Ok(*i),
            Some(None) => Err(format!("`{n}` is ambiguous: give its module (m::{n})")),
            None => Err(format!("the probe has no value `{n}`")),
        }
    }
}

fn parse_num(s: &str) -> Result<i64, String> {
    let s = s.trim();
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let v = match s.strip_prefix("0x") {
        Some(h) => i64::from_str_radix(h, 16),
        None => s.parse::<i64>(),
    }
    .map_err(|_| format!("not a number: `{s}`"))?;
    Ok(if neg { -v } else { v })
}

/// Parses `[agg:] NAME[range] (op num)*` against the probe's names.
pub fn parse(text: &str, names: &Names) -> Result<Expr, String> {
    let t = text.trim();
    let (agg, rest) = match t.split_once(':') {
        // `sum:`…; a name of the original's observer (`Cls.f:I`) is not an aggregate
        Some((a, r))
            if !r.starts_with(':')
                && !a.contains("::")
                && !a.contains(['[', '{', '.'])
                && !names
                    .full
                    .contains_key(t.split_whitespace().next().unwrap_or(t)) =>
        {
            let agg = match a.trim() {
                "sum" => Agg::Sum,
                "nz" => Agg::Nz,
                "max" => Agg::Max,
                "min" => Agg::Min,
                "bits" => Agg::Bits,
                other => return Err(format!("unknown aggregate `{other}` in `{t}`")),
            };
            (Some(agg), r.trim())
        }
        _ => (None, t),
    };
    let mut toks = rest.split_whitespace();
    let base = toks.next().ok_or(format!("empty expression `{t}`"))?;
    let idx = resolve(base, names)?;
    let mut ops = vec![];
    let rest: Vec<&str> = toks.collect();
    if rest.len() % 2 != 0 {
        return Err(format!("`{t}`: an operator without its number"));
    }
    for pair in rest.chunks(2) {
        let op = match pair[0] {
            ">>" => Op::Shr,
            "<<" => Op::Shl,
            "&" => Op::And,
            "|" => Op::Or,
            "/" => Op::Div,
            "%" => Op::Rem,
            "+" => Op::Add,
            "-" => Op::Sub,
            "*" => Op::Mul,
            "==" => Op::Eq,
            "!=" => Op::Ne,
            "<" => Op::Lt,
            "<=" => Op::Le,
            ">" => Op::Gt,
            ">=" => Op::Ge,
            o => return Err(format!("`{t}`: unknown operator `{o}`")),
        };
        let n = parse_num(pair[1])?;
        if matches!(op, Op::Div | Op::Rem) && n == 0 {
            return Err(format!("`{t}`: division by zero"));
        }
        ops.push((op, n));
    }
    Ok(Expr {
        agg,
        idx,
        ops,
        text: t.to_string(),
    })
}

/// `NAME`, `NAME[i]`, `NAME[i..j]`, `NAME{i..j:s}` → indices.
fn resolve(base: &str, names: &Names) -> Result<Vec<usize>, String> {
    let open = base.find(['[', '{']);
    let Some(o) = open else {
        return Ok(vec![names.find(base)?]);
    };
    let (name, br) = base.split_at(o);
    let (l, r) = if br.starts_with('[') {
        ('[', ']')
    } else {
        ('{', '}')
    };
    let inner = br
        .strip_prefix(l)
        .and_then(|x| x.strip_suffix(r))
        .ok_or(format!("`{base}`: unclosed {l}"))?;
    let Some((a, b)) = inner.split_once("..") else {
        return Ok(vec![
            names.find(&format!("{name}{l}{}{r}", parse_num(inner)?))?
        ]);
    };
    let (b, step) = match b.split_once(':') {
        Some((b, s)) => (b, parse_num(s)?),
        None => (b, 1),
    };
    let (a, b) = (parse_num(a)?, parse_num(b)?);
    if step <= 0 || b < a {
        return Err(format!("`{base}`: an empty range"));
    }
    let mut out = vec![];
    let mut i = a;
    while i < b {
        out.push(names.find(&format!("{name}{l}{i}{r}"))?);
        i += step;
    }
    Ok(out)
}

fn apply(mut x: i64, ops: &[(Op, i64)]) -> i64 {
    for &(op, n) in ops {
        x = match op {
            Op::Shr => x >> (n & 63),
            Op::Shl => x.wrapping_shl((n & 63) as u32),
            Op::And => x & n,
            Op::Or => x | n,
            Op::Div => x.div_euclid(n),
            Op::Rem => x.rem_euclid(n),
            Op::Add => x.wrapping_add(n),
            Op::Sub => x.wrapping_sub(n),
            Op::Mul => x.wrapping_mul(n),
            Op::Eq => (x == n) as i64,
            Op::Ne => (x != n) as i64,
            Op::Lt => (x < n) as i64,
            Op::Le => (x <= n) as i64,
            Op::Gt => (x > n) as i64,
            Op::Ge => (x >= n) as i64,
        };
    }
    x
}

impl Expr {
    /// The values of the expression on one sample (one per element of a range
    /// without an aggregate).
    pub fn eval(&self, v: &[i64]) -> Vec<i64> {
        let xs = self
            .idx
            .iter()
            .map(|&i| apply(v.get(i).copied().unwrap_or(0), &self.ops));
        match self.agg {
            None => xs.collect(),
            Some(Agg::Sum) => vec![xs.sum()],
            Some(Agg::Nz) => vec![xs.filter(|x| *x != 0).count() as i64],
            Some(Agg::Max) => vec![xs.max().unwrap_or(0)],
            Some(Agg::Min) => vec![xs.min().unwrap_or(0)],
            Some(Agg::Bits) => vec![xs.map(|x| x.count_ones() as i64).sum()],
        }
    }

    /// One number (the first value; a whole range is summed).
    pub fn scalar(&self, v: &[i64]) -> i64 {
        let e = self.eval(v);
        if e.len() == 1 {
            e[0]
        } else {
            e.iter().sum()
        }
    }
}

/// The cell of a sample: its key, the readable fields, the score.
#[derive(Clone, Debug, PartialEq)]
pub struct Cell {
    pub key: String,
    pub fields: Vec<i64>,
    pub score: f64,
}

/// How a game's samples become cells.
pub struct CellSpec {
    pub fields: Vec<Expr>,
    /// (expression, weight): the score of a cell, its progress.
    pub score: Vec<(Expr, f64)>,
    /// The screen picture as part of the key: cells of `thumb_cells` × … (0: none).
    pub thumb_div: u32,
    pub finale: Option<Expr>,
}

impl CellSpec {
    pub fn cell(&self, v: &[i64], thumb: &str) -> Cell {
        let mut fields = vec![];
        for e in &self.fields {
            fields.extend(e.eval(v));
        }
        let score = self.score.iter().map(|(e, w)| e.scalar(v) as f64 * w).sum();
        let mut key: String = fields
            .iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>()
            .join(",");
        if self.thumb_div > 0 && !thumb.is_empty() {
            key.push('|');
            key.push_str(&coarse_thumb(thumb, self.thumb_div));
        }
        Cell { key, fields, score }
    }

    pub fn is_finale(&self, v: &[i64]) -> bool {
        self.finale.as_ref().is_some_and(|e| e.scalar(v) != 0)
    }
}

/// The 30×40 picture (one hex digit of luminance per 8×8 pixels) cut to fewer
/// levels: `div` levels per digit (e.g. 4 → 4 brightness steps).
pub fn coarse_thumb(thumb: &str, div: u32) -> String {
    let step = (16 / div.clamp(1, 16)).max(1);
    // halve the resolution as well: 2×2 digits → one
    let digits: Vec<u32> = thumb.chars().filter_map(|c| c.to_digit(16)).collect();
    let w = 30usize;
    let h = digits.len() / w;
    let mut s = String::new();
    for y in (0..h.saturating_sub(1)).step_by(2) {
        for x in (0..w - 1).step_by(2) {
            let m = (digits[y * w + x]
                + digits[y * w + x + 1]
                + digits[(y + 1) * w + x]
                + digits[(y + 1) * w + x + 1])
                / 4;
            s.push(char::from_digit((m / step).min(15), 16).unwrap_or('f'));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Names {
        let mut l = vec![
            "g::SCREEN".to_string(),
            "g::O[0]".to_string(),
            "r::SCREEN".to_string(),
        ];
        for i in 0..8 {
            l.push(format!("g::S{{{i}}}"));
        }
        Names::new(l)
    }

    #[test]
    fn names_resolve_full_short_and_ambiguous() {
        let n = names();
        assert_eq!(n.find("g::SCREEN"), Ok(0));
        assert_eq!(n.find("O[0]"), Ok(1));
        assert!(n.find("SCREEN").unwrap_err().contains("ambiguous"));
        assert!(n.find("NOPE").is_err());
    }

    #[test]
    fn expressions_evaluate_ranges_operators_and_aggregates() {
        let n = names();
        // values: SCREEN=6, O[0]=(33<<16)|17, r::SCREEN=0, S = quest words
        let v = vec![6, (33 << 16) | 17, 0, 2 | (5 << 16), 0, 0, 0, 1, 0, 0, 0];
        assert_eq!(parse("O[0] >> 16 / 3", &n).unwrap().eval(&v), vec![11]);
        assert_eq!(parse("O[0] & 0xffff", &n).unwrap().eval(&v), vec![17]);
        assert_eq!(
            parse("S{0..8:4} & 0xffff", &n).unwrap().eval(&v),
            vec![2, 1]
        );
        assert_eq!(
            parse("sum: S{0..8:4} & 0xffff", &n).unwrap().eval(&v),
            vec![3]
        );
        assert_eq!(parse("nz: S{0..8}", &n).unwrap().eval(&v), vec![2]);
        assert_eq!(parse("bits: S{0..8} & 255", &n).unwrap().eval(&v), vec![2]);
        // the original's observer names carry a colon: `Cls.f:I` is a name, not `Cls.f` + aggregate
        let o = Names::new(vec!["b.w:Z".into(), "M.k:I".into()]);
        assert_eq!(parse("b.w:Z", &o).unwrap().eval(&[1, 7]), vec![1]);
        assert_eq!(parse("M.k:I / 2", &o).unwrap().eval(&[1, 7]), vec![3]);
        assert_eq!(parse("S{0} & 0xffff == 2", &n).unwrap().scalar(&v), 1);
        assert!(parse("O[0] >>", &n).is_err());
        assert!(parse("avg: S{0..8}", &n).is_err());
        assert!(parse("S{0..9}", &n).is_err());
    }

    #[test]
    fn a_cell_key_holds_the_fields_and_the_score_is_weighted() {
        let n = names();
        let spec = CellSpec {
            fields: vec![
                parse("g::SCREEN", &n).unwrap(),
                parse("S{0..8:4} & 0xffff", &n).unwrap(),
            ],
            score: vec![(parse("sum: S{0..8:4} & 0xffff", &n).unwrap(), 10.0)],
            thumb_div: 0,
            finale: Some(parse("S{4} & 0xffff == 2", &n).unwrap()),
        };
        let v = vec![6, 0, 0, 2, 0, 0, 0, 1, 0, 0, 0];
        let c = spec.cell(&v, "");
        assert_eq!(c.key, "6,2,1");
        assert_eq!(c.score, 30.0);
        assert!(!spec.is_finale(&v));
        let mut v2 = v.clone();
        v2[7] = 2;
        assert!(spec.is_finale(&v2));
    }

    #[test]
    fn the_picture_is_coarsened() {
        let t: String = std::iter::repeat_n('f', 30 * 40).collect();
        let c = coarse_thumb(&t, 4);
        assert_eq!(c.len(), 15 * 20);
        assert!(c.chars().all(|x| x == '3'));
    }
}
