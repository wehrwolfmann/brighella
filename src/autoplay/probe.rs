//! The explore build of a port: a copy of the crate `port-rust` wrote, with a
//! **state probe** (every primitive static of the game, read without side
//! effects) and **coverage counters** (one per translated method and per
//! branch block), and a binary `explore` that registers both with `jrt` and
//! runs `trace`'s command line (`--probe-out`, `--branches`, see Arlecchino's
//! `jrt/src/api/explore.rs`).
//!
//! Both are made from the generated source alone, so they follow the port
//! when it is generated again: the probe from the `thread_local!` statics
//! (`pub static NAME: std::cell::RefCell<T> = …;`), the counters from the
//! shapes `port-rust` writes (a method starts at column 0 after its
//! `/// Java …` comment; a branch block is a line ending in `{` that starts
//! with `if`, `} else`, `while`, `loop` or is a `match` arm).

use std::fmt::Write as _;

/// A static the probe reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Static {
    /// `module::NAME`.
    pub path: String,
    pub ty: Ty,
}

/// What the probe can read of a static.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ty {
    /// `i32`, `i64`, `i16`, `i8`, `u16`, `bool`.
    Scalar,
    /// `JArr<prim>`: its elements (up to [`ARRAY_ELEMS`]), its length and a hash.
    Array,
    /// `JArr<JArr<…prim>>`: a hash of every element, and the length.
    Nested(u32),
    /// `JRef<crate::m::T>` (a game object held by a static): the primitive
    /// fields of `T` (and its arrays of them) are read through it.
    Ref(String),
    /// A field of the object a `Ref` static holds: `path` is `m::S.field`,
    /// the inner kind is the field's.
    Field(Box<Ty>),
}

/// Elements of a one-dimensional array the probe lists one by one.
pub const ARRAY_ELEMS: usize = 160;

/// Leaves of a nested array the probe lists one by one (flattened, row by row).
pub const NESTED_LEAVES: usize = 512;

const PRIMS: [&str; 6] = ["i32", "i64", "i16", "i8", "u16", "bool"];

/// The statics of one module's source.
pub fn statics_of(module: &str, src: &str) -> Vec<Static> {
    let mut out = vec![];
    for line in src.lines() {
        let l = line.trim();
        let Some(rest) = l.strip_prefix("pub static ") else {
            continue;
        };
        let Some((name, rest)) = rest.split_once(':') else {
            continue;
        };
        let Some(ty) = rest
            .trim()
            .strip_prefix("std::cell::RefCell<")
            .and_then(|r| r.split_once("> = "))
            .map(|(t, _)| t.trim())
        else {
            continue;
        };
        let name = name.trim();
        if let Some(t) = ty
            .strip_prefix("jrt::JRef<crate::")
            .and_then(|t| t.strip_suffix('>'))
        {
            out.push(Static {
                path: format!("{module}::{name}"),
                ty: Ty::Ref(t.to_string()),
            });
            continue;
        }
        let kind = if PRIMS.contains(&ty) {
            Ty::Scalar
        } else {
            let mut t = ty;
            let mut depth = 0;
            while let Some(inner) = t
                .strip_prefix("jrt::JArr<")
                .and_then(|r| r.strip_suffix('>'))
            {
                t = inner;
                depth += 1;
            }
            if depth == 0 || !PRIMS.contains(&t) {
                continue;
            }
            if depth == 1 {
                Ty::Array
            } else {
                Ty::Nested(depth)
            }
        };
        out.push(Static {
            path: format!("{module}::{name}"),
            ty: kind,
        });
    }
    out
}

/// The kind of a type the probe reads (None: not readable).
fn kind_of(ty: &str) -> Option<Ty> {
    if PRIMS.contains(&ty) {
        return Some(Ty::Scalar);
    }
    let mut t = ty;
    let mut depth = 0;
    while let Some(inner) = t
        .strip_prefix("jrt::JArr<")
        .and_then(|r| r.strip_suffix('>'))
    {
        t = inner;
        depth += 1;
    }
    match depth {
        _ if !PRIMS.contains(&t) => None,
        0 => None,
        1 => Some(Ty::Array),
        d => Some(Ty::Nested(d)),
    }
}

/// The readable fields of the structs of one module's source: (struct, field, kind).
pub fn struct_fields(module: &str, src: &str) -> Vec<(String, String, Ty)> {
    let mut out = vec![];
    let mut cur: Option<String> = None;
    for line in src.lines() {
        if let Some(rest) = line.strip_prefix("pub struct ") {
            if let Some(n) = rest.strip_suffix(" {") {
                cur = Some(format!("{module}::{n}"));
            }
            continue;
        }
        if line == "}" {
            cur = None;
            continue;
        }
        let Some(st) = &cur else { continue };
        let Some(rest) = line.trim().strip_prefix("pub ") else {
            continue;
        };
        let Some((f, ty)) = rest.split_once(':') else {
            continue;
        };
        let ty = ty.trim().trim_end_matches(',');
        if let Some(k) = kind_of(ty) {
            out.push((st.clone(), f.trim().to_string(), k));
        }
    }
    out
}

/// `Ref` statics replaced by the readable fields of the objects they hold.
pub fn expand_refs(statics: Vec<Static>, fields: &[(String, String, Ty)]) -> Vec<Static> {
    let mut out = vec![];
    for s in statics {
        match &s.ty {
            Ty::Ref(t) => {
                for (st, f, k) in fields.iter().filter(|(st, _, _)| st == t) {
                    let _ = st;
                    out.push(Static {
                        path: format!("{}.{f}", s.path),
                        ty: Ty::Field(Box::new(k.clone())),
                    });
                }
            }
            _ => out.push(s),
        }
    }
    out
}

/// `src/probe.rs` of the explore build: `names()` and `values()` for
/// `jrt::api::set_probe`. Names: `m::S` (a scalar), `m::S[i]` (an element),
/// `m::S#len`, `m::S#hash`.
pub fn probe_source(statics: &[Static]) -> String {
    let mut names = String::new();
    let mut vals = String::new();
    for s in statics {
        let p = &s.path;
        if let Ty::Field(k) = &s.ty {
            let (st, f) = p.rsplit_once('.').unwrap_or((p, ""));
            let o = format!("crate::{st}.with(|c| c.borrow().clone())");
            match **k {
                Ty::Scalar => {
                    let _ = writeln!(names, "    v.push(\"{p}\".into());");
                    let _ = writeln!(vals, "    {{ let o = {o}; v.push(if o.is_null() {{ 0 }} else {{ o.rd(|x| x.{f} as i64) }}); }}");
                }
                Ty::Array => {
                    let _ = writeln!(
                        names,
                        "    v.push(\"{p}#len\".into()); v.push(\"{p}#hash\".into());\n    for i in 0..{ARRAY_ELEMS} {{ v.push(format!(\"{p}[{{i}}]\")); }}"
                    );
                    let _ = writeln!(vals, "    {{ let o = {o}; let a = if o.is_null() {{ Default::default() }} else {{ o.rd(|x| x.{f}.clone()) }}; arr(v, &a); }}");
                }
                _ => {
                    let _ = writeln!(
                        names,
                        "    v.push(\"{p}#len\".into()); v.push(\"{p}#hash\".into());"
                    );
                    let _ = writeln!(vals, "    {{ let o = {o}; let a = if o.is_null() {{ Default::default() }} else {{ o.rd(|x| x.{f}.clone()) }}; v.push(if a.is_null() {{ -1 }} else {{ a.len() as i64 }}); v.push(Deep::deep(&a, 0xcbf29ce484222325) as i64); }}");
                }
            }
            continue;
        }
        let r = format!("crate::{p}");
        match s.ty {
            Ty::Scalar => {
                let _ = writeln!(names, "    v.push(\"{p}\".into());");
                let _ = writeln!(vals, "    v.push({r}.with(|c| *c.borrow() as i64));");
            }
            Ty::Array => {
                let _ = writeln!(
                    names,
                    "    v.push(\"{p}#len\".into()); v.push(\"{p}#hash\".into());\n    for i in 0..{ARRAY_ELEMS} {{ v.push(format!(\"{p}[{{i}}]\")); }}"
                );
                let _ = writeln!(vals, "    arr(v, &{r}.with(|c| c.borrow().clone()));");
            }
            Ty::Ref(_) | Ty::Field(_) => {}
            Ty::Nested(_) => {
                let _ = writeln!(
                    names,
                    "    v.push(\"{p}#len\".into()); v.push(\"{p}#hash\".into());\n    for i in 0..{NESTED_LEAVES} {{ v.push(format!(\"{p}{{{{{{i}}}}}}\")); }}"
                );
                let _ = writeln!(
                    vals,
                    "    {{ let a = {r}.with(|c| c.borrow().clone()); v.push(if a.is_null() {{ -1 }} else {{ a.len() as i64 }}); v.push(Deep::deep(&a, 0xcbf29ce484222325) as i64); let mut l = Vec::new(); Deep::leaves(&a, &mut l); l.resize({NESTED_LEAVES}, 0); v.extend(l); }}"
                );
            }
        }
    }
    format!(
        r#"//! Written by `brighella autoplay build`: the game's primitive statics.
#![allow(clippy::all, unused)]

pub fn names() -> Vec<String> {{
    let mut v: Vec<String> = Vec::new();
{names}    v
}}

pub fn values(v: &mut Vec<i64>) {{
{vals}}}

trait Prim: Copy {{ fn i(self) -> i64; }}
impl Prim for i32 {{ fn i(self) -> i64 {{ self as i64 }} }}
impl Prim for i64 {{ fn i(self) -> i64 {{ self }} }}
impl Prim for i16 {{ fn i(self) -> i64 {{ self as i64 }} }}
impl Prim for i8 {{ fn i(self) -> i64 {{ self as i64 }} }}
impl Prim for u16 {{ fn i(self) -> i64 {{ self as i64 }} }}
impl Prim for bool {{ fn i(self) -> i64 {{ self as i64 }} }}

fn mix(h: u64, x: i64) -> u64 {{ (h ^ (x as u64)).wrapping_mul(0x100000001b3) }}

trait Deep {{ fn deep(&self, h: u64) -> u64; fn leaves(&self, out: &mut Vec<i64>); }}
impl<T: Prim + Default> Deep for jrt::JArr<T> {{
    fn deep(&self, h: u64) -> u64 {{
        if self.is_null() {{ return mix(h, -1); }}
        self.with(|s| s.iter().fold(mix(h, s.len() as i64), |h, x| mix(h, x.i())))
    }}
    fn leaves(&self, out: &mut Vec<i64>) {{
        if self.is_null() || out.len() >= {NESTED_LEAVES} {{ return; }}
        self.with(|s| for x in s {{ if out.len() < {NESTED_LEAVES} {{ out.push(x.i()); }} }})
    }}
}}
impl<T: Clone + Default> Deep for jrt::JArr<jrt::JArr<T>> where jrt::JArr<T>: Deep {{
    fn deep(&self, h: u64) -> u64 {{
        if self.is_null() {{ return mix(h, -1); }}
        self.with(|s| s.iter().fold(mix(h, s.len() as i64), |h, x| x.deep(h)))
    }}
    fn leaves(&self, out: &mut Vec<i64>) {{
        if self.is_null() {{ return; }}
        self.with(|s| for x in s {{ x.leaves(out); }})
    }}
}}

fn arr<T: Prim + Default>(v: &mut Vec<i64>, a: &jrt::JArr<T>) {{
    if a.is_null() {{
        v.push(-1); v.push(0);
        v.extend(std::iter::repeat(0).take({ARRAY_ELEMS}));
        return;
    }}
    a.with(|s| {{
        v.push(s.len() as i64);
        v.push(s.iter().fold(0xcbf29ce484222325u64, |h, x| mix(h, x.i())) as i64);
        for i in 0..{ARRAY_ELEMS} {{ v.push(s.get(i).map(|x| x.i()).unwrap_or(0)); }}
    }});
}}
"#
    )
}

/// A coverage site: where a counter was put.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    pub id: u32,
    /// `module::method`.
    pub method: String,
    /// `method` (its entry) or `branch` (a block inside it).
    pub kind: &'static str,
    /// The Java line `port-rust` noted for the method (`(line N)`), if any.
    pub java_line: Option<u32>,
    /// 1-based line of the generated source.
    pub rust_line: usize,
    /// The method body calls `todo_ai!` / a `jrt` stub on this line.
    pub todo: bool,
}

/// Puts a counter `jrt::api::cov_hit(ID)` into every method and branch block
/// of a module's source; ids go on from `next`.
pub fn instrument(module: &str, src: &str, next: &mut u32, sites: &mut Vec<Site>) -> String {
    let mut out = String::with_capacity(src.len() + src.len() / 8);
    let mut method: Option<String> = None;
    let mut java_line: Option<u32> = None;
    let mut doc_line: Option<u32> = None;
    for (i, line) in src.lines().enumerate() {
        out.push_str(line);
        out.push('\n');
        if let Some(rest) = line.strip_prefix("/// Java `") {
            doc_line = rest
                .split("(line ")
                .nth(1)
                .and_then(|r| r.split(')').next())
                .and_then(|n| n.parse().ok());
            continue;
        }
        let is_fn = (line.starts_with("pub fn ") || line.starts_with("fn "))
            && line.ends_with('{')
            && !line.contains("->  {");
        if is_fn {
            let name = line
                .trim_start_matches("pub ")
                .trim_start_matches("fn ")
                .split(['(', '<'])
                .next()
                .unwrap_or("")
                .to_string();
            java_line = doc_line.take();
            method = Some(format!("{module}::{name}"));
            push_site(
                &mut out,
                next,
                sites,
                &method,
                "method",
                java_line,
                i + 1,
                line,
            );
            continue;
        }
        if line == "}" {
            method = None;
            continue;
        }
        if method.is_none() || !line.ends_with('{') || !line.starts_with("    ") {
            continue;
        }
        let t = line.trim_start();
        let branch = t.starts_with("if ")
            || t.starts_with("} else")
            || t.starts_with("while ")
            || t.starts_with("loop ")
            || t == "loop {"
            || (t.ends_with("=> {") && !t.contains("=> {{"));
        if branch && !t.contains("|| {") && !t.starts_with("let ") {
            push_site(
                &mut out,
                next,
                sites,
                &method,
                "branch",
                java_line,
                i + 1,
                line,
            );
        }
    }
    // mark the sites whose method reaches an untranslated construct
    let todo_lines: Vec<usize> = src
        .lines()
        .enumerate()
        .filter(|(_, l)| l.contains("todo_ai!") || l.contains("jrt::todo"))
        .map(|(i, _)| i + 1)
        .collect();
    for t in todo_lines {
        if let Some(s) = sites
            .iter_mut()
            .rev()
            .find(|s| s.rust_line <= t && s.method.starts_with(&format!("{module}::")))
        {
            s.todo = true;
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn push_site(
    out: &mut String,
    next: &mut u32,
    sites: &mut Vec<Site>,
    method: &Option<String>,
    kind: &'static str,
    java_line: Option<u32>,
    rust_line: usize,
    line: &str,
) {
    let indent = line.len() - line.trim_start().len() + 4;
    let _ = writeln!(out, "{}jrt::api::cov_hit({});", " ".repeat(indent), *next);
    sites.push(Site {
        id: *next,
        method: method.clone().unwrap_or_default(),
        kind,
        java_line,
        rust_line,
        todo: false,
    });
    *next += 1;
}

/// `src/bin/explore.rs` of the explore build.
pub fn explore_main(crate_lib: &str) -> String {
    format!(
        "//! Written by `brighella autoplay build`.\nfn main() {{\n    jrt::api::set_probe({crate_lib}::probe::names, {crate_lib}::probe::values);\n    jrt::api::run_cli({crate_lib}::static_init_all, {crate_lib}::new_midlet);\n}}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"
thread_local! {
    /// Java `static int H`.
    pub static SCREEN_STATE: std::cell::RefCell<i32> = std::cell::RefCell::new((-1));
    pub static FLAG: std::cell::RefCell<bool> = std::cell::RefCell::new(false);
    pub static XS: std::cell::RefCell<jrt::JArr<i16>> = std::cell::RefCell::new(Default::default());
    pub static MAP: std::cell::RefCell<jrt::JArr<jrt::JArr<i8>>> = std::cell::RefCell::new(Default::default());
    pub static NAMES: std::cell::RefCell<jrt::JArr<jrt::JStr>> = std::cell::RefCell::new(Default::default());
    pub static THREAD: std::cell::RefCell<jrt::api::Thread> = std::cell::RefCell::new(Default::default());
}

/// Java `a(int)void` (line 120).
pub fn step(this: &jrt::JRef<Game>, mut var1: i32) {
    if var1 > 0 {
        var1 = 1;
    } else {
        match var1 {
            0 => {
                jrt::todo_ai!("x");
            }
            _ => {}
        }
    }
}
"#;

    #[test]
    fn statics_of_primitive_types_and_arrays_of_them_are_read() {
        let s = statics_of("game", SRC);
        assert_eq!(
            s,
            vec![
                Static {
                    path: "game::SCREEN_STATE".into(),
                    ty: Ty::Scalar
                },
                Static {
                    path: "game::FLAG".into(),
                    ty: Ty::Scalar
                },
                Static {
                    path: "game::XS".into(),
                    ty: Ty::Array
                },
                Static {
                    path: "game::MAP".into(),
                    ty: Ty::Nested(2)
                },
            ]
        );
        let p = probe_source(&s);
        assert!(p.contains("crate::game::SCREEN_STATE.with"));
        assert!(p.contains("arr(v, &crate::game::XS.with"));
        assert!(p.contains("\"game::MAP#hash\""));
    }

    #[test]
    fn objects_held_by_statics_are_read_field_by_field() {
        let src = "#[derive(Default)]\npub struct Game {\n    pub screen: jrt::JRef<crate::c::C>,\n    pub state: i32,\n    pub heroes_unlocked: bool,\n    pub xs: jrt::JArr<i8>,\n    pub name: jrt::JStr,\n}\nthread_local! {\n    pub static INSTANCE: std::cell::RefCell<jrt::JRef<crate::game::Game>> = std::cell::RefCell::new(Default::default());\n}\n";
        let f = struct_fields("game", src);
        assert_eq!(
            f.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(),
            vec!["state", "heroes_unlocked", "xs"]
        );
        let s = expand_refs(statics_of("game", src), &f);
        assert_eq!(
            s.iter().map(|x| x.path.as_str()).collect::<Vec<_>>(),
            vec![
                "game::INSTANCE.state",
                "game::INSTANCE.heroes_unlocked",
                "game::INSTANCE.xs"
            ]
        );
        let p = probe_source(&s);
        assert!(p.contains("crate::game::INSTANCE.with(|c| c.borrow().clone())"));
        assert!(p.contains("o.rd(|x| x.heroes_unlocked as i64)"));
    }

    #[test]
    fn counters_go_into_methods_and_branch_blocks() {
        let mut next = 7;
        let mut sites = vec![];
        let out = instrument("game", SRC, &mut next, &mut sites);
        let kinds: Vec<_> = sites.iter().map(|s| (s.id, s.kind)).collect();
        // `_ => {}` closes on its own line: no block to count
        assert_eq!(
            kinds,
            vec![(7, "method"), (8, "branch"), (9, "branch"), (10, "branch")]
        );
        assert_eq!(next, 11);
        assert!(sites
            .iter()
            .all(|s| s.method == "game::step" && s.java_line == Some(120)));
        assert!(out.contains(
            "pub fn step(this: &jrt::JRef<Game>, mut var1: i32) {\n    jrt::api::cov_hit(7);\n"
        ));
        assert!(out.contains("    if var1 > 0 {\n        jrt::api::cov_hit(8);\n"));
        // the arm that reaches todo_ai! is marked (the last site at or before it)
        assert!(sites.iter().find(|s| s.id == 10).unwrap().todo);
    }
}
