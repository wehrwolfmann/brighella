//! `brighella deps-diet [--repo DIR] [--timings FILE | --build [-- ARGS…]]
//! [--top N] [--no-metadata] [--json]`: where the dependencies of a Cargo
//! project (a package or a workspace) can be cut.
//!
//! * **Unused**: a dependency declared in a `Cargo.toml` of the workspace
//!   whose crate name never appears in the Rust files of that package as a
//!   path (`name::`), a `use name` or an `extern crate name`. The name used in
//!   code is the key of the table (a `package = "…"` rename), else the library
//!   name of the dependency (from `cargo metadata`, else guessed from the
//!   package name). Build dependencies are looked for in the build script,
//!   the others everywhere else in the package (`src/`, `tests/`, `benches/`,
//!   `examples/`, other targets); comment lines are not code. A normal
//!   dependency found only in the build script, or only in `tests/`,
//!   `benches/`, `examples/`, is a hint to move it. A dependency whose name
//!   another, used dependency starts with (`cxx` next to `cxx-qt`) is likely
//!   needed by that one's macros: it is reported, marked `check`. The lists
//!   `[package.metadata.cargo-machete] ignored` and
//!   `[package.metadata.deps-diet] ignored` silence a name.
//! * **Duplicates**: a package in two or more versions in `Cargo.lock`, and
//!   for every version who depends on it and one shortest chain from a
//!   workspace member.
//! * **Heavy**: for every direct dependency the packages it brings
//!   (transitively, itself counted) and the packages that would leave
//!   `Cargo.lock` without it (no other way reaches them). With `cargo
//!   metadata` also those of them built on this machine (the lock lists every
//!   platform). With a `cargo build --timings` report (`--timings FILE`, the
//!   HTML of `target/cargo-timings/`, or JSON lines of `--timings=json`) the
//!   build time of the packages that would leave, and the slowest units.
//!   `--build` runs the build itself (through `heavy-run` when on `PATH`);
//!   without it nothing is built.
//! * **Default features**: a direct dependency with its default features on
//!   (no `default-features = false`) that has some — a hint only, with the
//!   other packages that turn the defaults on anyway (then there is nothing
//!   to win).
//!
//! Reading only: `cargo metadata --offline --locked` never writes the lock.
//!
//! Exit codes: 0 — no findings; 3 — an unused dependency or a duplicate
//! package; 1 — the project could not be read; 2 — bad arguments.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;

use regex::Regex;
use serde_json::{json, Value};

// ───────────────────────────── Cargo.lock ─────────────────────────────

/// One `[[package]]` of `Cargo.lock`.
#[derive(Clone, Debug, PartialEq)]
pub struct LockPkg {
    pub name: String,
    pub version: String,
    /// `registry+…`, `git+…`; `None` for a path package.
    pub source: Option<String>,
    /// Indices of the packages it depends on.
    pub deps: Vec<usize>,
}

impl LockPkg {
    pub fn id(&self) -> String {
        format!("{}@{}", self.name, self.version)
    }
}

/// The packages of a `Cargo.lock`, their dependencies resolved to indices.
#[derive(Clone, Debug, Default)]
pub struct Lock {
    pub pkgs: Vec<LockPkg>,
}

impl Lock {
    /// Reads the text of a `Cargo.lock` (format 3 or 4: dependencies as
    /// `name`, `name version` or `name version (source)`).
    pub fn parse(text: &str) -> Result<Lock, String> {
        let table: toml::Table = text
            .parse()
            .map_err(|e| format!("Cargo.lock: not valid TOML: {e}"))?;
        let list = match table.get("package") {
            Some(toml::Value::Array(a)) => a.clone(),
            None => Vec::new(),
            Some(_) => return Err("Cargo.lock: `package` is not a list".into()),
        };
        let mut pkgs = Vec::new();
        let mut raw_deps = Vec::new();
        for p in &list {
            let s = |k: &str| p.get(k).and_then(|v| v.as_str()).map(str::to_string);
            let (Some(name), Some(version)) = (s("name"), s("version")) else {
                return Err("Cargo.lock: a package without name or version".into());
            };
            pkgs.push(LockPkg {
                name,
                version,
                source: s("source"),
                deps: Vec::new(),
            });
            raw_deps.push(
                p.get("dependencies")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|d| d.as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            );
        }
        let mut lock = Lock { pkgs };
        for (i, deps) in raw_deps.iter().enumerate() {
            let mut out = Vec::new();
            for d in deps {
                match lock.find_spec(d) {
                    Some(j) => out.push(j),
                    None => {
                        return Err(format!(
                            "Cargo.lock: {} depends on {d:?}, which is not in the lock",
                            lock.pkgs[i].id()
                        ))
                    }
                }
            }
            lock.pkgs[i].deps = out;
        }
        Ok(lock)
    }

    /// The package a dependency entry of the lock names.
    fn find_spec(&self, spec: &str) -> Option<usize> {
        let mut parts = spec.splitn(3, ' ');
        let name = parts.next()?;
        let version = parts.next();
        let source = parts
            .next()
            .map(|s| s.trim_start_matches('(').trim_end_matches(')'));
        // A git source is `git+URL?rev=X#COMMIT` in the package, without
        // `#COMMIT` in the entries that name it.
        let base = |s: &str| s.split('#').next().unwrap_or_default().to_string();
        self.pkgs.iter().position(|p| {
            p.name == name
                && version.is_none_or(|v| p.version == v)
                && source.is_none_or(|s| p.source.as_deref().map(base) == Some(base(s)))
        })
    }

    /// Indices of the packages named `name`.
    pub fn named(&self, name: &str) -> Vec<usize> {
        (0..self.pkgs.len())
            .filter(|&i| self.pkgs[i].name == name)
            .collect()
    }

    /// Everything reachable from `roots`, the edge `skip` (from, to) not taken.
    pub fn reach(&self, roots: &[usize], skip: Option<(usize, usize)>) -> BTreeSet<usize> {
        let mut seen = BTreeSet::new();
        let mut q: VecDeque<usize> = roots.iter().copied().collect();
        while let Some(i) = q.pop_front() {
            if !seen.insert(i) {
                continue;
            }
            for &j in &self.pkgs[i].deps {
                if skip != Some((i, j)) && !seen.contains(&j) {
                    q.push_back(j);
                }
            }
        }
        seen
    }

    /// Who depends on each package.
    pub fn dependents(&self) -> Vec<Vec<usize>> {
        let mut rev = vec![Vec::new(); self.pkgs.len()];
        for (i, p) in self.pkgs.iter().enumerate() {
            for &j in &p.deps {
                if !rev[j].contains(&i) {
                    rev[j].push(i);
                }
            }
        }
        rev
    }

    /// One shortest chain from any of `roots` to `target`, root first.
    pub fn chain(&self, roots: &[usize], target: usize) -> Vec<usize> {
        let mut prev: HashMap<usize, usize> = HashMap::new();
        let mut seen: BTreeSet<usize> = roots.iter().copied().collect();
        let mut q: VecDeque<usize> = roots.iter().copied().collect();
        while let Some(i) = q.pop_front() {
            if i == target {
                let mut path = vec![i];
                let mut at = i;
                while let Some(&p) = prev.get(&at) {
                    path.push(p);
                    at = p;
                }
                path.reverse();
                return path;
            }
            for &j in &self.pkgs[i].deps {
                if seen.insert(j) {
                    prev.insert(j, i);
                    q.push_back(j);
                }
            }
        }
        Vec::new()
    }
}

// ───────────────────────────── Cargo.toml ─────────────────────────────

/// Which table a dependency is declared in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Normal,
    Dev,
    Build,
}

impl Kind {
    pub fn table(self) -> &'static str {
        match self {
            Kind::Normal => "dependencies",
            Kind::Dev => "dev-dependencies",
            Kind::Build => "build-dependencies",
        }
    }
}

/// One dependency line of a member's `Cargo.toml`.
#[derive(Clone, Debug, PartialEq)]
pub struct DepDecl {
    /// The key of the table: the name the code uses (with `-` as `_`) when
    /// `package` renames it.
    pub key: String,
    /// The package it is (`package = "…"`, else the key).
    pub package: String,
    pub kind: Kind,
    /// `[target.'cfg(…)'.dependencies]`.
    pub target: Option<String>,
    pub optional: bool,
    pub default_features: bool,
    pub path: Option<String>,
    /// The version requirement (`"0.2"`, `version = "…"`).
    pub version: Option<String>,
    /// `git = "…"`.
    pub git: Option<String>,
}

impl DepDecl {
    pub fn renamed(&self) -> bool {
        self.key != self.package
    }
}

/// A package of the workspace.
#[derive(Clone, Debug)]
pub struct Member {
    pub name: String,
    pub version: String,
    pub dir: PathBuf,
    pub deps: Vec<DepDecl>,
    /// The build script, if any.
    pub build: Option<PathBuf>,
    /// Names the package's metadata says to leave alone.
    pub ignored: Vec<String>,
}

fn read_toml(path: &Path) -> Result<toml::Table, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    text.parse()
        .map_err(|e| format!("{}: not valid TOML: {e}", path.display()))
}

/// `*` and `?` in one path component.
fn wildcard(pat: &str, s: &str) -> bool {
    fn go(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => go(&p[1..], s) || (!s.is_empty() && go(p, &s[1..])),
            (Some(b'?'), Some(_)) => go(&p[1..], &s[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &s[1..]),
            _ => false,
        }
    }
    go(pat.as_bytes(), s.as_bytes())
}

/// The directories a `members` pattern stands for (relative to `root`).
fn expand_member(root: &Path, pat: &str) -> Vec<PathBuf> {
    let mut dirs = vec![root.to_path_buf()];
    for comp in pat.split('/').filter(|c| !c.is_empty() && *c != ".") {
        let mut next = Vec::new();
        for d in &dirs {
            if comp.contains('*') || comp.contains('?') {
                let mut found: Vec<PathBuf> = std::fs::read_dir(d)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| e.path().is_dir())
                    .filter(|e| wildcard(comp, &e.file_name().to_string_lossy()))
                    .map(|e| e.path())
                    .collect();
                found.sort();
                next.extend(found);
            } else {
                next.push(d.join(comp));
            }
        }
        dirs = next;
    }
    dirs.into_iter()
        .filter(|d| d.join("Cargo.toml").is_file())
        .collect()
}

fn str_list(v: Option<&toml::Value>) -> Vec<String> {
    v.and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// The dependency tables of one manifest table (`[dependencies]` and
/// friends, with their old `_` spellings).
fn dep_tables(t: &toml::Table, target: Option<&str>, ws: &toml::Table, out: &mut Vec<DepDecl>) {
    for (names, kind) in [
        (&["dependencies"][..], Kind::Normal),
        (&["dev-dependencies", "dev_dependencies"][..], Kind::Dev),
        (
            &["build-dependencies", "build_dependencies"][..],
            Kind::Build,
        ),
    ] {
        for n in names {
            let Some(deps) = t.get(*n).and_then(|v| v.as_table()) else {
                continue;
            };
            for (key, v) in deps {
                out.push(dep_decl(key, v, kind, target, ws));
            }
        }
    }
}

fn dep_decl(
    key: &str,
    v: &toml::Value,
    kind: Kind,
    target: Option<&str>,
    ws: &toml::Table,
) -> DepDecl {
    let mut d = DepDecl {
        key: key.to_string(),
        package: key.to_string(),
        kind,
        target: target.map(str::to_string),
        optional: false,
        default_features: true,
        path: None,
        version: v.as_str().map(str::to_string),
        git: None,
    };
    let Some(t) = v.as_table() else {
        return d;
    };
    let get_bool = |t: &toml::Table, k: &str, k2: &str| {
        t.get(k).or_else(|| t.get(k2)).and_then(|v| v.as_bool())
    };
    let get_str = |t: &toml::Table, k: &str| t.get(k).and_then(|v| v.as_str()).map(str::to_string);
    // `workspace = true`: package, path, version, git and default-features
    // come from `[workspace.dependencies]`.
    if t.get("workspace").and_then(|v| v.as_bool()) == Some(true) {
        match ws.get(key) {
            Some(toml::Value::String(v)) => d.version = Some(v.clone()),
            Some(toml::Value::Table(wt)) => {
                if let Some(p) = get_str(wt, "package") {
                    d.package = p;
                }
                d.path = get_str(wt, "path");
                d.version = get_str(wt, "version");
                d.git = get_str(wt, "git");
                if get_bool(wt, "default-features", "default_features") == Some(false) {
                    d.default_features = false;
                }
            }
            _ => {}
        }
    }
    if let Some(p) = get_str(t, "package") {
        d.package = p;
    }
    if let Some(p) = get_str(t, "path") {
        d.path = Some(p);
    }
    if let Some(p) = get_str(t, "version") {
        d.version = Some(p);
    }
    if let Some(p) = get_str(t, "git") {
        d.git = Some(p);
    }
    d.optional = t.get("optional").and_then(|v| v.as_bool()) == Some(true);
    if get_bool(t, "default-features", "default_features") == Some(false) {
        d.default_features = false;
    }
    d
}

/// Does `version` satisfy the requirement `req` (`1.2`, `^0.3.1`, `~1.2`,
/// `=1.0.0`, `>=1, <2`)? Caret rules for a bare or `^` requirement; the
/// others only by their leading numbers, which is enough to tell two
/// versions of one package apart.
pub fn req_matches(req: &str, version: &str) -> bool {
    let nums = |s: &str| -> Vec<u64> {
        s.split(['.', '-', '+'])
            .map_while(|p| p.trim().parse().ok())
            .collect()
    };
    let v = nums(version);
    req.split(',').all(|part| {
        let part = part.trim();
        let (op, rest) = match part.find(|c: char| c.is_ascii_digit()) {
            Some(i) => (part[..i].trim(), &part[i..]),
            None => return true, // `*`
        };
        let r = nums(rest);
        let prefix = |n: usize| v.len() >= n && v[..n] == r[..n];
        match op {
            "" | "^" => {
                // Up to the first non-zero component (or every one given).
                let sig = r.iter().position(|&x| x != 0).map_or(r.len(), |i| i + 1);
                prefix(sig.min(r.len())) && v >= r
            }
            "~" => prefix(r.len().min(2)) && v >= r,
            "=" => prefix(r.len()),
            ">=" => v >= r,
            ">" => v > r,
            "<" => v < r,
            "<=" => v <= r || prefix(r.len()),
            _ => true,
        }
    })
}

/// The package of `Cargo.lock` that the declaration `d` of the member at
/// `mx` resolved to: among the member's edges to a package of that name,
/// the one its path, git source or version requirement names (two
/// declarations of one package in two versions get one edge each).
pub fn lock_dep_for(lock: &Lock, mx: usize, d: &DepDecl) -> Option<usize> {
    let cands: Vec<usize> = lock.pkgs[mx]
        .deps
        .iter()
        .copied()
        .filter(|&j| lock.pkgs[j].name == d.package)
        .collect();
    if cands.len() <= 1 {
        return cands.first().copied();
    }
    let fits = |j: usize| {
        let p = &lock.pkgs[j];
        if d.path.is_some() {
            return p.source.is_none();
        }
        if let Some(g) = &d.git {
            return p
                .source
                .as_deref()
                .is_some_and(|s| s.starts_with(&format!("git+{g}")));
        }
        p.source.as_deref().is_some_and(|s| !s.starts_with("git+"))
            && d.version
                .as_deref()
                .is_none_or(|r| req_matches(r, &p.version))
    };
    cands
        .iter()
        .copied()
        .find(|&j| fits(j))
        .or(cands.first().copied())
}
/// Reads the member at `dir`.
pub fn read_member(dir: &Path, ws_deps: &toml::Table) -> Result<Member, String> {
    let t = read_toml(&dir.join("Cargo.toml"))?;
    let pkg = t
        .get("package")
        .and_then(|v| v.as_table())
        .ok_or_else(|| format!("{}: no [package]", dir.join("Cargo.toml").display()))?;
    let name = pkg
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let version = pkg
        .get("version")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_default();
    let mut deps = Vec::new();
    dep_tables(&t, None, ws_deps, &mut deps);
    if let Some(targets) = t.get("target").and_then(|v| v.as_table()) {
        for (cfg, tt) in targets {
            if let Some(tt) = tt.as_table() {
                dep_tables(tt, Some(cfg), ws_deps, &mut deps);
            }
        }
    }
    let build = match pkg.get("build") {
        Some(toml::Value::String(s)) => Some(dir.join(s)),
        Some(toml::Value::Boolean(false)) => None,
        _ => Some(dir.join("build.rs")).filter(|p| p.is_file()),
    };
    let meta = pkg.get("metadata").and_then(|v| v.as_table());
    let mut ignored = Vec::new();
    for k in ["cargo-machete", "deps-diet"] {
        ignored.extend(str_list(
            meta.and_then(|m| m.get(k))
                .and_then(|v| v.as_table())
                .and_then(|t| t.get("ignored")),
        ));
    }
    Ok(Member {
        name,
        version,
        dir: dir.to_path_buf(),
        deps,
        build,
        ignored,
    })
}

/// The members of the project at `root` (a workspace or a single package).
pub fn read_members(root: &Path) -> Result<Vec<Member>, String> {
    let t = read_toml(&root.join("Cargo.toml"))?;
    let ws = t.get("workspace").and_then(|v| v.as_table());
    let ws_deps = ws
        .and_then(|w| w.get("dependencies"))
        .and_then(|v| v.as_table())
        .cloned()
        .unwrap_or_default();
    let mut dirs = Vec::new();
    if t.get("package").is_some() {
        dirs.push(root.to_path_buf());
    }
    if let Some(w) = ws {
        let exclude: Vec<PathBuf> = str_list(w.get("exclude"))
            .iter()
            .map(|e| root.join(e))
            .collect();
        for pat in str_list(w.get("members")) {
            for d in expand_member(root, &pat) {
                if !exclude.contains(&d) && !dirs.contains(&d) {
                    dirs.push(d);
                }
            }
        }
    }
    if dirs.is_empty() {
        return Err(format!(
            "{}: neither [package] nor workspace members",
            root.join("Cargo.toml").display()
        ));
    }
    dirs.iter().map(|d| read_member(d, &ws_deps)).collect()
}

// ───────────────────────────── cargo metadata ─────────────────────────────

/// What `cargo metadata` adds: library names, default features, who turns
/// the defaults on, the packages built for this machine.
#[derive(Clone, Debug, Default)]
pub struct Meta {
    /// `name@version` → the name of its library target.
    pub lib_names: HashMap<String, String>,
    /// `name@version` → its `default` feature list (absent: no `default`).
    pub defaults: HashMap<String, Vec<String>>,
    /// package name → the packages that depend on it with default features.
    pub default_users: HashMap<String, BTreeSet<String>>,
    /// `name@version` of the packages built for the host.
    pub built: BTreeSet<String>,
}

/// Reads the JSON of `cargo metadata --format-version 1`.
pub fn parse_meta(v: &Value) -> Meta {
    let mut m = Meta::default();
    let mut id_to_key: HashMap<String, String> = HashMap::new();
    // (package id, its name, a dependency it wants with default features)
    let mut wants_defaults: Vec<(String, String, String)> = Vec::new();
    for p in v["packages"].as_array().into_iter().flatten() {
        let (Some(name), Some(ver)) = (p["name"].as_str(), p["version"].as_str()) else {
            continue;
        };
        let key = format!("{name}@{ver}");
        if let Some(id) = p["id"].as_str() {
            id_to_key.insert(id.to_string(), key.clone());
        }
        for t in p["targets"].as_array().into_iter().flatten() {
            let kinds: Vec<&str> = t["kind"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|k| k.as_str())
                .collect();
            if kinds.iter().any(|k| {
                matches!(
                    *k,
                    "lib" | "rlib" | "dylib" | "proc-macro" | "cdylib" | "staticlib"
                )
            }) {
                if let Some(n) = t["name"].as_str() {
                    m.lib_names.insert(key.clone(), n.replace('-', "_"));
                }
            }
        }
        if let Some(d) = p["features"]["default"].as_array() {
            m.defaults.insert(
                key.clone(),
                d.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect(),
            );
        }
        if let Some(id) = p["id"].as_str() {
            for d in p["dependencies"].as_array().into_iter().flatten() {
                if d["uses_default_features"].as_bool() == Some(true)
                    && d["kind"].as_str() != Some("dev")
                {
                    if let Some(dn) = d["name"].as_str() {
                        wants_defaults.push((id.to_string(), name.to_string(), dn.to_string()));
                    }
                }
            }
        }
    }
    // Only the edges the resolved graph has: an optional dependency nobody
    // turned on asks for defaults in the manifest, yet is not built.
    let mut active: BTreeSet<(String, String)> = BTreeSet::new();
    for n in v["resolve"]["nodes"].as_array().into_iter().flatten() {
        let Some(id) = n["id"].as_str() else {
            continue;
        };
        if let Some(k) = id_to_key.get(id) {
            m.built.insert(k.clone());
        }
        for d in n["deps"].as_array().into_iter().flatten() {
            if let Some(dep_name) = d["pkg"]
                .as_str()
                .and_then(|p| id_to_key.get(p))
                .and_then(|k| k.rsplit_once('@'))
                .map(|(n, _)| n.to_string())
            {
                active.insert((id.to_string(), dep_name));
            }
        }
    }
    for (id, user, dep) in wants_defaults {
        if active.contains(&(id, dep.clone())) {
            m.default_users.entry(dep).or_default().insert(user);
        }
    }
    m
}

/// `cargo metadata` for the host, offline and without touching the lock.
pub fn run_meta(root: &Path) -> Result<Meta, String> {
    let host = Command::new("rustc")
        .arg("-vV")
        .output()
        .ok()
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .find_map(|l| l.strip_prefix("host: ").map(str::to_string))
        });
    let mut c = Command::new("cargo");
    c.args(["metadata", "--format-version", "1", "--offline", "--locked"])
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"));
    if let Some(h) = &host {
        c.args(["--filter-platform", h]);
    }
    let o = c.output().map_err(|e| format!("cargo metadata: {e}"))?;
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr);
        let last = err
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or("failed");
        return Err(format!("cargo metadata: {}", last.trim()));
    }
    let v: Value = serde_json::from_slice(&o.stdout).map_err(|e| format!("cargo metadata: {e}"))?;
    Ok(parse_meta(&v))
}

// ───────────────────────────── code search ─────────────────────────────

/// The Rust files of a package: everything under its folder except
/// `target/`, hidden folders and nested packages.
pub fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if name.starts_with('.') || name == "target" || p.join("Cargo.toml").is_file() {
                    continue;
                }
                stack.push(p);
            } else if name.ends_with(".rs") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// The text without comment lines (`//…`, doc comments included).
pub fn code_only(text: &str) -> String {
    text.lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The names a text uses as crates: every `name::` (`#[name::attr]`,
/// `name::f()`, `{name::x}`), `use name` and `extern crate name`.
pub fn crate_names(text: &str) -> BTreeSet<String> {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"\b([A-Za-z_][A-Za-z0-9_]*)\s*::|\b(?:use|crate)\s+(?:::)?([A-Za-z_][A-Za-z0-9_]*)\b",
        )
        .expect("a valid pattern")
    });
    re.captures_iter(text)
        .filter_map(|c| c.get(1).or_else(|| c.get(2)))
        .map(|m| m.as_str().to_string())
        .collect()
}

/// Where a dependency was found in a package.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Found {
    /// In the build script.
    pub build: bool,
    /// In `src/` or another target that is not a test, bench or example.
    pub main: bool,
    /// In `tests/`, `benches/` or `examples/`.
    pub aux: bool,
}

/// The crate names the Rust files of a member use, split: the build
/// script(s), `tests/`+`benches/`+`examples/`, everything else.
#[derive(Clone, Debug, Default)]
pub struct Sources {
    pub build: BTreeSet<String>,
    pub main: BTreeSet<String>,
    pub aux: BTreeSet<String>,
}

pub fn sources(m: &Member) -> Sources {
    let mut s = Sources::default();
    let build_dir = m.build.as_ref().and_then(|b| {
        // A build script in a folder of its own (`build/main.rs`) takes the folder.
        let parent = b.parent()?;
        (parent != m.dir).then(|| parent.to_path_buf())
    });
    for f in rust_files(&m.dir) {
        let Ok(text) = std::fs::read_to_string(&f) else {
            continue;
        };
        let names = crate_names(&code_only(&text));
        let rel = f.strip_prefix(&m.dir).unwrap_or(&f);
        let first = rel
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .unwrap_or_default();
        if Some(&f) == m.build.as_ref() || build_dir.as_ref().is_some_and(|d| f.starts_with(d)) {
            s.build.extend(names);
        } else if matches!(first.as_str(), "tests" | "benches" | "examples") {
            s.aux.extend(names);
        } else {
            s.main.extend(names);
        }
    }
    s
}

/// The names the code may use for `d`.
pub fn code_names(d: &DepDecl, lib_name: Option<&str>) -> Vec<String> {
    if d.renamed() {
        return vec![d.key.replace('-', "_")];
    }
    let mut v = Vec::new();
    if let Some(l) = lib_name {
        v.push(l.to_string());
    }
    for n in [d.package.replace('-', "_"), d.package.replace('-', "")] {
        if !v.contains(&n) {
            v.push(n);
        }
    }
    v
}

pub fn find_in(s: &Sources, names: &[String]) -> Found {
    let any = |set: &BTreeSet<String>| names.iter().any(|n| set.contains(n));
    Found {
        build: any(&s.build),
        main: any(&s.main),
        aux: any(&s.aux),
    }
}

// ───────────────────────────── the report ─────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct Unused {
    pub member: String,
    pub dep: String,
    pub kind: Kind,
    /// `likely` or `check` (another dependency's macros may need it).
    pub confidence: &'static str,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Move {
    pub member: String,
    pub dep: String,
    pub to: Kind,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DupVersion {
    pub version: String,
    pub dependents: Vec<String>,
    /// From a workspace member to this version.
    pub chain: Vec<String>,
    /// Built on this machine (`None`: no cargo metadata to say).
    pub built: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Dup {
    pub name: String,
    pub versions: Vec<DupVersion>,
}

impl Dup {
    /// Two or more of its versions are built on this machine (every version
    /// counts when there is no cargo metadata to say). The others differ
    /// only in the lock: the copies of other platforms.
    pub fn built_twice(&self) -> bool {
        self.versions
            .iter()
            .filter(|v| v.built != Some(false))
            .count()
            >= 2
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Heavy {
    pub member: String,
    pub dep: String,
    pub version: String,
    pub kind: Kind,
    /// Packages it brings, itself counted.
    pub reach: usize,
    /// Packages that leave the lock without it.
    pub exclusive: usize,
    /// Of those, built on this machine (with cargo metadata).
    pub exclusive_built: Option<usize>,
    /// The build time of the packages that would leave (with a timings report).
    pub exclusive_secs: Option<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DefaultHint {
    pub member: String,
    pub dep: String,
    pub defaults: Vec<String>,
    /// Other packages that turn the defaults on anyway.
    pub also_by: Vec<String>,
}

/// One unit of a `cargo build --timings` report.
#[derive(Clone, Debug, PartialEq)]
pub struct Unit {
    pub name: String,
    pub version: String,
    pub target: String,
    pub secs: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Timings {
    pub units: Vec<Unit>,
    /// The wall time of the whole build, if the report says it.
    pub total_secs: Option<f64>,
}

impl Timings {
    /// Build seconds per `name@version` (every unit of the package summed).
    pub fn per_package(&self) -> HashMap<String, f64> {
        let mut m = HashMap::new();
        for u in &self.units {
            *m.entry(format!("{}@{}", u.name, u.version)).or_insert(0.0) += u.secs;
        }
        m
    }
}

/// Reads a timings report: the HTML of `cargo build --timings` (its
/// `UNIT_DATA` array) or JSON lines of `--timings=json` (`timing-info`).
pub fn parse_timings(text: &str) -> Result<Timings, String> {
    let mut t = Timings::default();
    if let Some(at) = text.find("UNIT_DATA") {
        let rest = &text[at..];
        let open = rest
            .find('[')
            .ok_or("timings: UNIT_DATA without an array")?;
        let body = &rest[open..];
        let mut de = serde_json::Deserializer::from_str(body).into_iter::<Value>();
        let arr = match de.next() {
            Some(Ok(v)) => v,
            _ => return Err("timings: UNIT_DATA is not JSON".into()),
        };
        for u in arr.as_array().into_iter().flatten() {
            t.units.push(Unit {
                name: u["name"].as_str().unwrap_or_default().to_string(),
                version: u["version"].as_str().unwrap_or_default().to_string(),
                target: u["target"].as_str().unwrap_or_default().trim().to_string(),
                secs: u["duration"].as_f64().unwrap_or(0.0),
            });
        }
        // "<td>Total time:</td><td>123.4s (2m 3.4s)</td>"
        if let Some(p) = text.find("Total time:") {
            let after = &text[p..];
            if let Some(td) = after.find("<td>") {
                let num: String = after[td + 4..]
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.')
                    .collect();
                t.total_secs = num.parse().ok();
            }
        }
        return Ok(t);
    }
    let mut any = false;
    for l in text.lines().filter(|l| l.trim_start().starts_with('{')) {
        let Ok(v) = serde_json::from_str::<Value>(l) else {
            continue;
        };
        if v["reason"].as_str() != Some("timing-info") {
            continue;
        }
        any = true;
        let id = v["package_id"].as_str().unwrap_or_default();
        let (name, version) = package_id_name_version(id);
        t.units.push(Unit {
            name,
            version,
            target: v["target"]["name"].as_str().unwrap_or_default().to_string(),
            secs: v["duration"].as_f64().unwrap_or(0.0),
        });
    }
    if !any {
        return Err("timings: neither UNIT_DATA (HTML) nor timing-info lines (JSON)".into());
    }
    Ok(t)
}

/// `registry+…#name@1.2.3`, `path+file:///x/name#1.2.3` or the old
/// `name 1.2.3 (source)`.
fn package_id_name_version(id: &str) -> (String, String) {
    if let Some((left, frag)) = id.rsplit_once('#') {
        if let Some((n, v)) = frag.split_once('@') {
            return (n.to_string(), v.to_string());
        }
        let n = left.rsplit('/').next().unwrap_or_default();
        return (n.to_string(), frag.to_string());
    }
    let mut p = id.split(' ');
    (
        p.next().unwrap_or_default().to_string(),
        p.next().unwrap_or_default().to_string(),
    )
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub root: PathBuf,
    pub total: usize,
    pub external: usize,
    pub built_total: Option<usize>,
    pub meta_note: Option<String>,
    pub unused: Vec<Unused>,
    pub moves: Vec<Move>,
    pub dups: Vec<Dup>,
    pub heavy: Vec<Heavy>,
    pub defaults: Vec<DefaultHint>,
    pub timings: Option<Timings>,
}

impl Report {
    pub fn findings(&self) -> usize {
        self.unused.len() + self.dups.iter().filter(|d| d.built_twice()).count()
    }
}

/// Puts the report together from what was read.
pub fn analyse(
    root: &Path,
    members: &[Member],
    lock: &Lock,
    meta: Option<&Meta>,
    timings: Option<Timings>,
) -> Report {
    let mut r = Report {
        root: root.to_path_buf(),
        total: lock.pkgs.len(),
        external: lock.pkgs.iter().filter(|p| p.source.is_some()).count(),
        built_total: meta.map(|m| m.built.len()),
        timings,
        ..Report::default()
    };
    let member_idx: Vec<Option<usize>> = members
        .iter()
        .map(|m| {
            lock.pkgs
                .iter()
                .position(|p| {
                    p.source.is_none()
                        && p.name == m.name
                        && (m.version.is_empty() || p.version == m.version)
                })
                .or_else(|| {
                    lock.pkgs
                        .iter()
                        .position(|p| p.source.is_none() && p.name == m.name)
                })
        })
        .collect();
    let roots: Vec<usize> = member_idx.iter().flatten().copied().collect();
    let member_names: BTreeSet<&str> = members.iter().map(|m| m.name.as_str()).collect();

    // Unused and misplaced.
    for (mi, m) in members.iter().enumerate() {
        let src = sources(m);
        let mut used_names: Vec<String> = Vec::new();
        let mut unused_here: Vec<(DepDecl, Vec<String>)> = Vec::new();
        for d in &m.deps {
            let lib = meta.and_then(|mt| {
                let idx = member_idx[mi]?;
                let dep_i = lock_dep_for(lock, idx, d)?;
                mt.lib_names.get(&lock.pkgs[dep_i].id()).cloned()
            });
            let names = code_names(d, lib.as_deref());
            let f = find_in(&src, &names);
            let used = match d.kind {
                Kind::Build => f.build,
                Kind::Dev => f.main || f.aux,
                Kind::Normal => f.main,
            };
            if used {
                used_names.push(d.package.clone());
                continue;
            }
            if d.kind == Kind::Normal && f.build {
                // Moved to the build script's table alone, tests that use
                // it too would no longer build: both tables then.
                let why = if f.aux {
                    "used only in the build script and in tests/, benches/ or examples/: \
                     declare it in both [build-dependencies] and [dev-dependencies]"
                } else {
                    "used only in the build script"
                };
                r.moves.push(Move {
                    member: m.name.clone(),
                    dep: d.key.clone(),
                    to: Kind::Build,
                    why: why.into(),
                });
                continue;
            }
            if d.kind == Kind::Normal && f.aux {
                r.moves.push(Move {
                    member: m.name.clone(),
                    dep: d.key.clone(),
                    to: Kind::Dev,
                    why: "used only in tests/, benches/ or examples/".into(),
                });
                continue;
            }
            if m.ignored.iter().any(|i| *i == d.key || *i == d.package) {
                continue;
            }
            unused_here.push((d.clone(), names));
        }
        for (d, names) in unused_here {
            let companion = used_names.iter().find(|u| {
                let u = u.replace('_', "-");
                let p = d.package.replace('_', "-");
                u != p && u.starts_with(&format!("{p}-"))
            });
            let (confidence, note) = match companion {
                Some(c) => (
                    "check",
                    format!("not named in code, but {c} is used: its macros may need it"),
                ),
                None => (
                    "likely",
                    format!("none of {} found in the code", names.join(", ")),
                ),
            };
            r.unused.push(Unused {
                member: m.name.clone(),
                dep: d.key.clone(),
                kind: d.kind,
                confidence,
                note,
            });
        }
    }

    // Duplicates.
    let rev = lock.dependents();
    let mut by_name: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, p) in lock.pkgs.iter().enumerate() {
        by_name.entry(p.name.as_str()).or_default().push(i);
    }
    for (name, idx) in by_name {
        let versions: BTreeSet<&str> = idx.iter().map(|&i| lock.pkgs[i].version.as_str()).collect();
        if versions.len() < 2 {
            continue;
        }
        let mut idx = idx.clone();
        idx.sort_by(|&a, &b| cmp_version(&lock.pkgs[a].version, &lock.pkgs[b].version));
        r.dups.push(Dup {
            name: name.to_string(),
            versions: idx
                .iter()
                .map(|&i| {
                    let mut dependents: Vec<String> =
                        rev[i].iter().map(|&j| lock.pkgs[j].id()).collect();
                    dependents.sort();
                    DupVersion {
                        version: lock.pkgs[i].version.clone(),
                        dependents,
                        chain: lock
                            .chain(&roots, i)
                            .iter()
                            .map(|&j| lock.pkgs[j].id())
                            .collect(),
                        built: meta.map(|mt| mt.built.contains(&lock.pkgs[i].id())),
                    }
                })
                .collect(),
        });
    }

    // Heavy.
    let all = lock.reach(&roots, None);
    let per_pkg = r.timings.as_ref().map(|t| t.per_package());
    for (mi, m) in members.iter().enumerate() {
        let Some(mx) = member_idx[mi] else {
            continue;
        };
        let mut seen = BTreeSet::new();
        for d in &m.deps {
            if member_names.contains(d.package.as_str()) {
                continue;
            }
            let Some(di) = lock_dep_for(lock, mx, d) else {
                continue;
            };
            if !seen.insert(di) {
                continue;
            }
            let reach = lock.reach(&[di], None).len();
            let without = lock.reach(&roots, Some((mx, di)));
            let gone: Vec<usize> = all.difference(&without).copied().collect();
            r.heavy.push(Heavy {
                member: m.name.clone(),
                dep: d.package.clone(),
                version: lock.pkgs[di].version.clone(),
                kind: d.kind,
                reach,
                exclusive: gone.len(),
                exclusive_built: meta.map(|mt| {
                    gone.iter()
                        .filter(|&&g| mt.built.contains(&lock.pkgs[g].id()))
                        .count()
                }),
                exclusive_secs: per_pkg.as_ref().and_then(|pp| {
                    // None when the report built none of them (another
                    // command's packages): 0 would claim they cost nothing.
                    let secs: Vec<f64> = gone
                        .iter()
                        .filter_map(|&g| pp.get(&lock.pkgs[g].id()).copied())
                        .collect();
                    (!secs.is_empty()).then(|| secs.iter().fold(0.0, |a, b| a + b))
                }),
            });
        }
    }
    r.heavy.sort_by(|a, b| {
        b.exclusive
            .cmp(&a.exclusive)
            .then(b.reach.cmp(&a.reach))
            .then(a.dep.cmp(&b.dep))
    });

    // Default features.
    if let Some(mt) = meta {
        for (mi, m) in members.iter().enumerate() {
            let Some(mx) = member_idx[mi] else {
                continue;
            };
            for d in m
                .deps
                .iter()
                .filter(|d| d.default_features && d.kind != Kind::Dev)
            {
                if member_names.contains(d.package.as_str()) {
                    continue;
                }
                let Some(di) = lock_dep_for(lock, mx, d) else {
                    continue;
                };
                let Some(defs) = mt.defaults.get(&lock.pkgs[di].id()) else {
                    continue;
                };
                if defs.is_empty() {
                    continue;
                }
                let also_by: Vec<String> = mt
                    .default_users
                    .get(&d.package)
                    .into_iter()
                    .flatten()
                    .filter(|u| **u != m.name)
                    .cloned()
                    .collect();
                if r.defaults
                    .iter()
                    .any(|h| h.member == m.name && h.dep == d.key)
                {
                    continue;
                }
                r.defaults.push(DefaultHint {
                    member: m.name.clone(),
                    dep: d.key.clone(),
                    defaults: defs.clone(),
                    also_by,
                });
            }
        }
    }
    r
}

/// Versions compared by their numbers (`1.10.0` after `1.9.0`).
pub fn cmp_version(a: &str, b: &str) -> std::cmp::Ordering {
    let nums = |s: &str| -> Vec<u64> {
        s.split(['.', '-', '+'])
            .map(|p| p.parse().unwrap_or(0))
            .collect()
    };
    nums(a).cmp(&nums(b)).then(a.cmp(b))
}

// ───────────────────────────── output ─────────────────────────────

pub fn to_json(r: &Report, top: usize) -> Value {
    json!({
        "root": r.root.display().to_string(),
        "packages": { "in_lock": r.total, "external": r.external, "built_here": r.built_total },
        "metadata": r.meta_note.clone().map_or(json!(true), |n| json!(n)),
        "findings": r.findings(),
        "unused": r.unused.iter().map(|u| json!({
            "member": u.member, "dependency": u.dep, "table": u.kind.table(),
            "confidence": u.confidence, "note": u.note,
        })).collect::<Vec<_>>(),
        "moves": r.moves.iter().map(|m| json!({
            "member": m.member, "dependency": m.dep, "to": m.to.table(), "why": m.why,
        })).collect::<Vec<_>>(),
        "duplicates": r.dups.iter().map(|d| json!({
            "name": d.name, "built_twice": d.built_twice(),
            "versions": d.versions.iter().map(|v| json!({
                "version": v.version, "dependents": v.dependents, "chain": v.chain, "built": v.built,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "heavy": r.heavy.iter().take(top).map(|h| json!({
            "member": h.member, "dependency": h.dep, "version": h.version,
            "table": h.kind.table(), "reach": h.reach, "exclusive": h.exclusive,
            "exclusive_built": h.exclusive_built, "exclusive_secs": h.exclusive_secs,
        })).collect::<Vec<_>>(),
        "default_features": r.defaults.iter().map(|d| json!({
            "member": d.member, "dependency": d.dep, "defaults": d.defaults, "also_by": d.also_by,
        })).collect::<Vec<_>>(),
        "timings": r.timings.as_ref().map(|t| {
            let mut u: Vec<&Unit> = t.units.iter().collect();
            u.sort_by(|a, b| b.secs.total_cmp(&a.secs));
            json!({
                "total_secs": t.total_secs,
                "units_secs": t.units.iter().map(|u| u.secs).sum::<f64>(),
                "slowest": u.iter().take(top).map(|u| json!({
                    "package": format!("{}@{}", u.name, u.version), "target": u.target, "secs": u.secs,
                })).collect::<Vec<_>>(),
            })
        }),
    })
}

/// The first `n` items and how many more.
fn short_list(items: &[String], n: usize) -> String {
    if items.len() <= n {
        return items.join(", ");
    }
    format!("{} and {} more", items[..n].join(", "), items.len() - n)
}

pub fn to_text(r: &Report, top: usize) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    let _ = write!(
        s,
        "deps-diet {}\npackages in Cargo.lock: {} ({} external)",
        r.root.display(),
        r.total,
        r.external
    );
    match r.built_total {
        Some(b) => {
            let _ = writeln!(s, ", built on this machine: {b}");
        }
        None => s.push('\n'),
    }
    if let Some(n) = &r.meta_note {
        let _ = writeln!(
            s,
            "note: {n}; library names guessed, no default-feature hints"
        );
    }
    let _ = writeln!(s, "\nUNUSED ({})", r.unused.len());
    for u in &r.unused {
        let _ = writeln!(
            s,
            "  {:<7} {:<24} {:<20} [{}] {}",
            u.confidence,
            u.member,
            u.dep,
            u.kind.table(),
            u.note
        );
    }
    if !r.moves.is_empty() {
        let _ = writeln!(s, "\nMISPLACED ({}) — hints", r.moves.len());
        for m in &r.moves {
            let _ = writeln!(
                s,
                "  {:<24} {:<20} → [{}]: {}",
                m.member,
                m.dep,
                m.to.table(),
                m.why
            );
        }
    }
    let (twice, lock_only): (Vec<&Dup>, Vec<&Dup>) = r.dups.iter().partition(|d| d.built_twice());
    let _ = writeln!(s, "\nDUPLICATES ({})", twice.len());
    for d in &twice {
        let vs: Vec<&str> = d.versions.iter().map(|v| v.version.as_str()).collect();
        let _ = writeln!(s, "  {} {}", d.name, vs.join(" / "));
        for v in &d.versions {
            let other = if v.built == Some(false) {
                " (not built here)"
            } else {
                ""
            };
            let _ = writeln!(
                s,
                "    {:<12} ← {}{other}",
                v.version,
                short_list(&v.dependents, 8)
            );
            if v.chain.len() > 2 {
                let _ = writeln!(s, "    {:<12}   via {}", "", v.chain.join(" → "));
            }
        }
    }
    if !lock_only.is_empty() {
        let names: Vec<String> = lock_only.iter().map(|d| d.name.clone()).collect();
        let _ = writeln!(
            s,
            "  in the lock only (one version built here, the others for other platforms): {}",
            names.join(", ")
        );
    }
    let _ = writeln!(
        s,
        "\nHEAVY (top {} of {} direct dependencies; reach = packages it brings, gone = leave the lock without it)",
        top.min(r.heavy.len()),
        r.heavy.len()
    );
    let _ = writeln!(
        s,
        "  {:<24} {:<28} {:>6} {:>6} {:>10} {:>9}",
        "member", "dependency", "reach", "gone", "gone built", "gone secs"
    );
    for h in r.heavy.iter().take(top) {
        let _ = writeln!(
            s,
            "  {:<24} {:<28} {:>6} {:>6} {:>10} {:>9}",
            h.member,
            format!("{}@{}", h.dep, h.version),
            h.reach,
            h.exclusive,
            h.exclusive_built.map_or("-".into(), |b| b.to_string()),
            h.exclusive_secs.map_or("-".into(), |t| format!("{t:.1}"))
        );
    }
    if let Some(t) = &r.timings {
        let units: f64 = t.units.iter().map(|u| u.secs).sum();
        let _ = writeln!(
            s,
            "\nBUILD TIME: {} units, {:.1} s of unit time{}",
            t.units.len(),
            units,
            t.total_secs
                .map_or(String::new(), |w| format!(", {w:.1} s wall"))
        );
        let mut u: Vec<&Unit> = t.units.iter().collect();
        u.sort_by(|a, b| b.secs.total_cmp(&a.secs));
        for x in u.iter().take(top) {
            let _ = writeln!(
                s,
                "  {:>7.1} s  {}@{} {}",
                x.secs, x.name, x.version, x.target
            );
        }
    }
    if !r.defaults.is_empty() {
        let _ = writeln!(
            s,
            "\nDEFAULT FEATURES ON ({}) — hints: `default-features = false` if none is needed",
            r.defaults.len()
        );
        for d in &r.defaults {
            let also = if d.also_by.is_empty() {
                "only here".to_string()
            } else {
                format!("also on by {} — nothing to win", short_list(&d.also_by, 6))
            };
            let _ = writeln!(
                s,
                "  {:<24} {:<20} [{}] {}",
                d.member,
                d.dep,
                d.defaults.join(", "),
                also
            );
        }
    }
    let _ = writeln!(
        s,
        "\ndeps-diet: {} unused, {} duplicated packages",
        r.unused.len(),
        twice.len()
    );
    s
}

// ───────────────────────────── main ─────────────────────────────

const USAGE: &str = "usage: brighella deps-diet [--repo DIR] [--timings FILE | --build [-- CARGO_BUILD_ARGS…]] [--top N] [--no-metadata] [--json]";

/// Runs `cargo build --timings ARGS` in `root` (through heavy-run when it is
/// on `PATH`) and returns the report it wrote.
fn build_timings(root: &Path, extra: &[String]) -> Result<PathBuf, String> {
    let heavy = std::env::var_os("PATH").and_then(|p| {
        std::env::split_paths(&p)
            .map(|d| d.join("heavy-run"))
            .find(|p| p.is_file())
    });
    let mut c = match &heavy {
        Some(h) => {
            let mut c = Command::new(h);
            c.arg("cargo");
            c
        }
        None => Command::new("cargo"),
    };
    c.arg("build")
        .arg("--timings")
        .args(extra)
        .current_dir(root);
    // A second early: file times are whole seconds on some file systems.
    let started = std::time::SystemTime::now() - std::time::Duration::from_secs(1);
    let st = c.status().map_err(|e| format!("cargo build: {e}"))?;
    if !st.success() {
        return Err(format!("cargo build --timings: {st}"));
    }
    fresh_report(
        &timings_path(root, extra, std::env::var_os("CARGO_TARGET_DIR")),
        started,
    )
}

/// Where `cargo build --timings ARGS` in `root` writes its report: under
/// the `--target-dir` of ARGS, else `CARGO_TARGET_DIR`, else `root/target`
/// (a relative folder is taken from `root`, as cargo does).
pub fn timings_path(root: &Path, extra: &[String], env: Option<std::ffi::OsString>) -> PathBuf {
    let mut dir: Option<PathBuf> = env.map(PathBuf::from);
    let mut it = extra.iter();
    while let Some(a) = it.next() {
        if a == "--" {
            break;
        }
        if a == "--target-dir" {
            if let Some(v) = it.next() {
                dir = Some(PathBuf::from(v));
            }
        } else if let Some(v) = a.strip_prefix("--target-dir=") {
            dir = Some(PathBuf::from(v));
        }
    }
    root.join(dir.unwrap_or_else(|| PathBuf::from("target")))
        .join("cargo-timings")
        .join("cargo-timing.html")
}

/// The report at `f` if this build wrote it (not older than `started`): an
/// old report of another build must not pass for this one.
pub fn fresh_report(f: &Path, started: std::time::SystemTime) -> Result<PathBuf, String> {
    match std::fs::metadata(f).and_then(|m| m.modified()) {
        Ok(t) if t >= started => Ok(f.to_path_buf()),
        Ok(_) => Err(format!(
            "cargo build --timings wrote no new report: {} is from an earlier build",
            f.display()
        )),
        Err(_) => Err(format!("cargo build --timings wrote no {}", f.display())),
    }
}

pub fn main(args: &[String]) -> i32 {
    let mut root = PathBuf::from(".");
    let mut timings_file: Option<PathBuf> = None;
    let mut build: Option<Vec<String>> = None;
    let mut top = 15usize;
    let mut json_out = false;
    let mut no_meta = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--repo" | "--timings" | "--top" => {
                let Some(v) = it.next() else {
                    eprintln!("deps-diet: {a} needs a value\n{USAGE}");
                    return 2;
                };
                match a.as_str() {
                    "--repo" => root = crate::j2me::expand(v),
                    "--timings" => timings_file = Some(crate::j2me::expand(v)),
                    _ => match v.parse() {
                        Ok(n) if n > 0 => top = n,
                        _ => {
                            eprintln!("deps-diet: --top needs a positive number\n{USAGE}");
                            return 2;
                        }
                    },
                }
            }
            "--build" => {
                let rest: Vec<String> = it.by_ref().cloned().collect();
                let rest = match rest.first().map(String::as_str) {
                    Some("--") => rest[1..].to_vec(),
                    Some(other) => {
                        eprintln!("deps-diet: after --build only `-- CARGO_BUILD_ARGS…`, not {other}\n{USAGE}");
                        return 2;
                    }
                    None => Vec::new(),
                };
                build = Some(rest);
            }
            "--json" => json_out = true,
            "--no-metadata" => no_meta = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("deps-diet: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    if timings_file.is_some() && build.is_some() {
        eprintln!("deps-diet: --timings and --build together: one report at a time\n{USAGE}");
        return 2;
    }
    if root.is_file() {
        root = root.parent().map(Path::to_path_buf).unwrap_or_default();
    }
    match run(&root, timings_file, build, no_meta) {
        Ok(r) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&to_json(&r, top)).unwrap_or_default()
                );
            } else {
                print!("{}", to_text(&r, top));
            }
            if r.findings() > 0 {
                3
            } else {
                0
            }
        }
        Err(e) => {
            eprintln!("deps-diet: {e}");
            1
        }
    }
}

fn run(
    root: &Path,
    timings_file: Option<PathBuf>,
    build: Option<Vec<String>>,
    no_meta: bool,
) -> Result<Report, String> {
    let members = read_members(root)?;
    let lock_path = root.join("Cargo.lock");
    let lock_text = std::fs::read_to_string(&lock_path).map_err(|e| {
        format!(
            "{}: {e} (run `cargo generate-lockfile` first)",
            lock_path.display()
        )
    })?;
    let lock = Lock::parse(&lock_text)?;
    let (meta, note) = if no_meta {
        (
            None,
            Some("cargo metadata not asked for (--no-metadata)".to_string()),
        )
    } else {
        match run_meta(root) {
            Ok(m) => (Some(m), None),
            Err(e) => (None, Some(e)),
        }
    };
    let timings_file = match build {
        Some(extra) => Some(build_timings(root, &extra)?),
        None => timings_file,
    };
    let timings = match timings_file {
        Some(f) => {
            let text = std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
            Some(parse_timings(&text)?)
        }
        None => None,
    };
    let mut r = analyse(root, &members, &lock, meta.as_ref(), timings);
    r.meta_note = note;
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = r#"
version = 4

[[package]]
name = "app"
version = "0.1.0"
dependencies = [
 "big",
 "small",
 "dup 2.0.0",
]

[[package]]
name = "core"
version = "0.1.0"
dependencies = [
 "dup 1.0.0",
 "small",
]

[[package]]
name = "big"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "leaf-a",
 "leaf-b",
 "small",
]

[[package]]
name = "small"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "leaf-a"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "leaf-b"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "dup"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "dup"
version = "2.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
dependencies = [
 "leaf-a",
]
"#;

    #[test]
    fn the_lock_reads_with_its_edges() {
        let l = Lock::parse(LOCK).unwrap();
        assert_eq!(l.pkgs.len(), 8);
        let app = l.named("app")[0];
        let names: Vec<String> = l.pkgs[app].deps.iter().map(|&j| l.pkgs[j].id()).collect();
        assert_eq!(names, ["big@1.0.0", "small@1.0.0", "dup@2.0.0"]);
        assert!(Lock::parse(
            "[[package]]\nname = \"a\"\nversion = \"1\"\ndependencies = [\"nope\"]\n"
        )
        .unwrap_err()
        .contains("nope"));
        assert!(Lock::parse("not toml [").is_err());
        let git = "[[package]]\nname = \"a\"\nversion = \"1.0.0\"\n\
                   dependencies = [\"swf 0.3.0 (git+https://x/r?rev=abc)\"]\n\n\
                   [[package]]\nname = \"swf\"\nversion = \"0.3.0\"\nsource = \"git+https://x/r?rev=abc#abcdef\"\n\n\
                   [[package]]\nname = \"swf\"\nversion = \"0.3.0\"\nsource = \"registry+https://y\"\n";
        let g = Lock::parse(git).unwrap();
        assert_eq!(g.pkgs[0].deps, [1]);
    }

    #[test]
    fn reach_chain_and_exclusive() {
        let l = Lock::parse(LOCK).unwrap();
        let app = l.named("app")[0];
        let core = l.named("core")[0];
        let big = l.named("big")[0];
        assert_eq!(l.reach(&[big], None).len(), 4);
        let all = l.reach(&[app, core], None);
        let without = l.reach(&[app, core], Some((app, big)));
        let gone: BTreeSet<String> = all.difference(&without).map(|&i| l.pkgs[i].id()).collect();
        // leaf-a stays: dup 2.0.0 brings it too; small stays: core uses it.
        assert_eq!(
            gone,
            BTreeSet::from(["big@1.0.0".to_string(), "leaf-b@1.0.0".to_string()])
        );
        let d1 = l.pkgs.iter().position(|p| p.id() == "dup@1.0.0").unwrap();
        let c: Vec<String> = l
            .chain(&[app, core], d1)
            .iter()
            .map(|&i| l.pkgs[i].id())
            .collect();
        assert_eq!(c, ["core@0.1.0", "dup@1.0.0"]);
    }

    #[test]
    fn two_aliases_of_one_package_get_an_edge_each() {
        let lock = Lock::parse(
            "[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n\
             dependencies = [\"dup 0.1.0\", \"dup 0.2.0\"]\n\n\
             [[package]]\nname = \"dup\"\nversion = \"0.1.0\"\nsource = \"registry+r\"\n\n\
             [[package]]\nname = \"dup\"\nversion = \"0.2.0\"\nsource = \"registry+r\"\n",
        )
        .unwrap();
        let manifest: toml::Table = "[dependencies]\n\
             dup = \"0.2\"\n\
             old-dup = { package = \"dup\", version = \"0.1\" }\n"
            .parse()
            .unwrap();
        let mut deps = Vec::new();
        dep_tables(&manifest, None, &toml::Table::new(), &mut deps);
        let by = |k: &str| deps.iter().find(|d| d.key == k).unwrap().clone();
        assert_eq!(
            lock.pkgs[lock_dep_for(&lock, 0, &by("dup")).unwrap()].version,
            "0.2.0"
        );
        assert_eq!(
            lock.pkgs[lock_dep_for(&lock, 0, &by("old-dup")).unwrap()].version,
            "0.1.0"
        );
        let m = Member {
            name: "app".into(),
            version: "0.1.0".into(),
            dir: PathBuf::from("/nonexistent/deps-diet"),
            deps,
            build: None,
            ignored: Vec::new(),
        };
        let r = analyse(Path::new("."), &[m], &lock, None, None);
        let mut heavy: Vec<String> = r
            .heavy
            .iter()
            .map(|h| format!("{}@{}", h.dep, h.version))
            .collect();
        heavy.sort();
        assert_eq!(heavy, ["dup@0.1.0", "dup@0.2.0"]);
    }

    #[test]
    fn version_requirements() {
        assert!(req_matches("0.2", "0.2.7"));
        assert!(!req_matches("0.2", "0.1.0"));
        assert!(!req_matches("0.2", "0.3.0"));
        assert!(req_matches("^1.2", "1.9.0"));
        assert!(!req_matches("1.2", "2.0.0"));
        assert!(!req_matches("1.2", "1.1.0"));
        assert!(req_matches("=0.1.0", "0.1.0"));
        assert!(req_matches(">=1, <2", "1.5.0"));
        assert!(!req_matches(">=1, <2", "2.0.0"));
        assert!(req_matches("*", "9.0.0"));
    }

    #[test]
    fn defaults_count_only_for_edges_the_resolved_graph_has() {
        let v: Value = serde_json::from_str(
            r#"{
              "packages": [
                {"name": "feat", "version": "1.0.0", "id": "feat-id", "targets": [],
                 "features": {"default": ["x"]}, "dependencies": []},
                {"name": "on", "version": "1.0.0", "id": "on-id", "targets": [], "features": {},
                 "dependencies": [{"name": "feat", "kind": null, "uses_default_features": true}]},
                {"name": "off", "version": "1.0.0", "id": "off-id", "targets": [], "features": {},
                 "dependencies": [{"name": "feat", "kind": null, "optional": true, "uses_default_features": true}]}
              ],
              "resolve": {"nodes": [
                {"id": "feat-id", "deps": []},
                {"id": "on-id", "deps": [{"name": "feat", "pkg": "feat-id"}]},
                {"id": "off-id", "deps": []}
              ]}
            }"#,
        )
        .unwrap();
        let m = parse_meta(&v);
        // `off` declares feat as an optional dependency nobody turned on.
        assert_eq!(m.default_users["feat"].iter().collect::<Vec<_>>(), ["on"]);
        assert_eq!(m.built.len(), 3);
    }

    #[test]
    fn the_timings_report_is_looked_for_where_the_build_writes_it() {
        let root = Path::new("/w");
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let tail = Path::new("cargo-timings/cargo-timing.html");
        assert_eq!(
            timings_path(root, &[], None),
            root.join("target").join(tail)
        );
        assert_eq!(
            timings_path(root, &[], Some("/env-t".into())),
            Path::new("/env-t").join(tail)
        );
        assert_eq!(
            timings_path(
                root,
                &s(&["--release", "--target-dir", "t2"]),
                Some("/env-t".into())
            ),
            root.join("t2").join(tail)
        );
        assert_eq!(
            timings_path(root, &s(&["--target-dir=/abs"]), None),
            Path::new("/abs").join(tail)
        );
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-tmp")
            .join(format!("deps-diet-fresh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("cargo-timing.html");
        std::fs::write(&f, "old").unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        assert!(fresh_report(&f, later)
            .unwrap_err()
            .contains("earlier build"));
        let earlier = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        assert_eq!(fresh_report(&f, earlier).unwrap(), f);
        assert!(fresh_report(&dir.join("none.html"), earlier)
            .unwrap_err()
            .contains("wrote no"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_duplicate_counts_when_two_versions_are_built_here() {
        let v = |version: &str, built: Option<bool>| DupVersion {
            version: version.into(),
            dependents: Vec::new(),
            chain: Vec::new(),
            built,
        };
        let d = |vs: Vec<DupVersion>| Dup {
            name: "windows-sys".into(),
            versions: vs,
        };
        assert!(d(vec![v("0.52.0", None), v("0.59.0", None)]).built_twice());
        assert!(d(vec![v("0.52.0", Some(true)), v("0.59.0", Some(true))]).built_twice());
        assert!(!d(vec![v("0.52.0", Some(false)), v("0.59.0", Some(true))]).built_twice());
        assert!(!d(vec![v("0.52.0", Some(false)), v("0.59.0", Some(false))]).built_twice());
    }

    #[test]
    fn versions_compare_by_number() {
        use std::cmp::Ordering::*;
        assert_eq!(cmp_version("1.10.0", "1.9.3"), Greater);
        assert_eq!(cmp_version("0.2.0", "0.2.0"), Equal);
        assert_eq!(cmp_version("0.1.9", "0.2.0"), Less);
    }

    #[test]
    fn usage_is_a_path_a_use_or_an_extern_crate() {
        let has = |t: &str| crate_names(t).contains("serde_json");
        for yes in [
            "let v = serde_json::json!({});",
            "use serde_json;",
            "use ::serde_json::Value;",
            "extern crate serde_json;",
            "#[derive(serde_json :: X)]",
            "pub use serde_json as sj;",
        ] {
            assert!(has(yes), "{yes}");
        }
        for no in [
            "my_serde_json::x()",
            "let serde_json = 1;",
            "\"serde_json\"",
            "x.serde_json",
        ] {
            assert!(!has(no), "{no}");
        }
        let n = crate_names("use a::{b::c, d};\n#[tokio::main]\nfn f() { x::y::z(); }");
        assert_eq!(
            n.into_iter().collect::<Vec<_>>(),
            ["a", "b", "tokio", "x", "y"]
        );
        assert_eq!(
            code_only("// serde_json::x\n  /// serde_json::y\nfoo"),
            "foo"
        );
    }

    #[test]
    fn code_names_follow_renames_and_lib_names() {
        let mut d = dep_decl(
            "md-5",
            &toml::Value::String("0.10".into()),
            Kind::Normal,
            None,
            &toml::Table::new(),
        );
        assert_eq!(code_names(&d, None), ["md_5", "md5"]);
        assert_eq!(code_names(&d, Some("md5")), ["md5", "md_5"]);
        d.key = "hash".into();
        assert_eq!(code_names(&d, Some("md5")), ["hash"]);
    }

    #[test]
    fn dep_tables_read_every_form() {
        let t: toml::Table = r#"
[dependencies]
a = "1"
b = { version = "1", default-features = false, optional = true }
c = { package = "real-c", version = "1" }
w = { workspace = true }
[dev-dependencies]
d = "1"
[build-dependencies]
e = { path = "../e" }
[target.'cfg(unix)'.dependencies]
f = "1"
"#
        .parse()
        .unwrap();
        let ws: toml::Table =
            "w = { version = \"1\", package = \"real-w\", default-features = false }"
                .parse()
                .unwrap();
        let mut out = Vec::new();
        dep_tables(&t, None, &ws, &mut out);
        if let Some(tt) = t["target"].as_table() {
            for (cfg, x) in tt {
                dep_tables(x.as_table().unwrap(), Some(cfg), &ws, &mut out);
            }
        }
        let by = |k: &str| out.iter().find(|d| d.key == k).unwrap().clone();
        assert!(!by("b").default_features && by("b").optional);
        assert_eq!(by("c").package, "real-c");
        assert!(by("c").renamed());
        assert_eq!(by("w").package, "real-w");
        assert!(!by("w").default_features);
        assert_eq!(by("d").kind, Kind::Dev);
        assert_eq!(by("e").kind, Kind::Build);
        assert_eq!(by("e").path.as_deref(), Some("../e"));
        assert_eq!(by("f").target.as_deref(), Some("cfg(unix)"));
    }

    #[test]
    fn wildcards_match_one_component() {
        assert!(wildcard("crates-*", "crates-a"));
        assert!(wildcard("*", "x"));
        assert!(wildcard("a?c", "abc"));
        assert!(!wildcard("a*", "ba"));
    }

    #[test]
    fn timings_read_from_html_and_json_lines() {
        let html = r#"<table><tr><td>Total time:</td><td>12.5s</td></tr></table>
<script>
const UNIT_DATA = [
  {"i":0,"name":"big","version":"1.0.0","mode":"todo","target":" build script","start":0.0,"duration":1.5},
  {"i":1,"name":"big","version":"1.0.0","mode":"todo","target":"","start":1.5,"duration":4.0},
  {"i":2,"name":"leaf-b","version":"1.0.0","mode":"todo","target":"","start":0.0,"duration":2.0}
];
const CONCURRENCY_DATA = [];
</script>"#;
        let t = parse_timings(html).unwrap();
        assert_eq!(t.units.len(), 3);
        assert_eq!(t.total_secs, Some(12.5));
        assert_eq!(t.per_package()["big@1.0.0"], 5.5);
        assert_eq!(t.units[0].target, "build script");
        let jl = "{\"reason\":\"timing-info\",\"package_id\":\"registry+https://github.com/rust-lang/crates.io-index#big@1.0.0\",\"target\":{\"name\":\"big\"},\"duration\":3.25}\n\
                  {\"reason\":\"compiler-artifact\"}\n\
                  {\"reason\":\"timing-info\",\"package_id\":\"path+file:///w/app#0.1.0\",\"target\":{\"name\":\"app\"},\"duration\":1.0}\n";
        let t = parse_timings(jl).unwrap();
        assert_eq!(t.units[0].name, "big");
        assert_eq!(t.units[1].name, "app");
        assert_eq!(t.units[1].version, "0.1.0");
        assert!(parse_timings("<html>nothing</html>").is_err());
        assert_eq!(
            package_id_name_version("big 1.0.0 (registry+x)"),
            ("big".into(), "1.0.0".into())
        );
    }
}
