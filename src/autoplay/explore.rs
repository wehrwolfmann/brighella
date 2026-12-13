//! Go-Explore: an archive of cells (the coarse readable state of the game,
//! see [`super::cells`]), each with the shortest known path of keys that
//! reaches it. A round chooses a cell — more often a cell of the frontier
//! (the best score), a cell chosen seldom, a cell a hint prefers —, goes back
//! to it (the executor replays its keys; the port does it once for all the
//! branches of the round), tries random branches of actions from there, and
//! keeps every new cell a sample of a branch reaches (or a known cell reached
//! by a shorter path or with a better score).
//!
//! Everything lives in the game's work folder and survives a restart:
//!
//! * `state.json` — the archive, the counters, the coverage (rewritten after
//!   every round, atomically);
//! * `nodes.jsonl` — the paths, append-only: a path node is its parent node,
//!   the tick it forks at and its own keys, so a cell's keys are the keys of
//!   its node's chain;
//! * `chapters/` — the start chapters and the chapters the player found
//!   (`pN.json`, checked by `arlecchino check-chapters`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::cells::{self, CellSpec, Names};
use super::config::{parse_hints, parse_keys, Ev, Game, Hints};
use super::exec::{Branch, Exec, Job, Sample};

// ─────────────────────────────────────────────────────────────────────────────
// Random choices of the player (the game itself is deterministic)
// ─────────────────────────────────────────────────────────────────────────────

/// splitmix64.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    pub fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    /// From `a` to `b`, both included.
    pub fn range(&mut self, a: i32, b: i32) -> i32 {
        if b <= a {
            return a;
        }
        a + (self.next() % ((b - a + 1) as u64)) as i32
    }
    pub fn pick_weighted(&mut self, w: &[f64]) -> usize {
        let total: f64 = w.iter().sum();
        if total <= 0.0 {
            return (self.next() % w.len().max(1) as u64) as usize;
        }
        let mut x = self.f() * total;
        for (i, wi) in w.iter().enumerate() {
            if x < *wi {
                return i;
            }
            x -= wi;
        }
        w.len() - 1
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Paths
// ─────────────────────────────────────────────────────────────────────────────

/// A path node: the keys from `fork` (absolute ticks) after the parent's keys
/// up to `fork`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    pub id: u64,
    pub parent: Option<u64>,
    pub fork: i32,
    /// Compact events: "TICK KEY p|r".
    pub ev: Vec<String>,
}

pub fn ev_compact(e: &Ev) -> String {
    format!(
        "{} {} {}",
        e.tick,
        e.key,
        if e.action == "press" { "p" } else { "r" }
    )
}

pub fn ev_parse(s: &str) -> Option<Ev> {
    let mut it = s.split(' ');
    let tick = it.next()?.parse().ok()?;
    let key = it.next()?.to_string();
    let action = match it.next()? {
        "p" => "press",
        _ => "release",
    }
    .to_string();
    Some(Ev { tick, key, action })
}

/// The append-only store of path nodes.
pub struct Paths {
    file: PathBuf,
    nodes: HashMap<u64, Node>,
    pub next: u64,
}

impl Paths {
    pub fn open(file: &Path) -> Paths {
        let mut nodes = HashMap::new();
        let mut next = 1;
        if let Ok(t) = std::fs::read_to_string(file) {
            for l in t.lines() {
                if let Ok(n) = serde_json::from_str::<Node>(l) {
                    next = next.max(n.id + 1);
                    nodes.insert(n.id, n);
                }
            }
        }
        Paths {
            file: file.to_path_buf(),
            nodes,
            next,
        }
    }

    pub fn add(&mut self, parent: Option<u64>, fork: i32, ev: &[Ev]) -> u64 {
        let n = Node {
            id: self.next,
            parent,
            fork,
            ev: ev.iter().map(ev_compact).collect(),
        };
        self.next += 1;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.file)
        {
            let _ = writeln!(f, "{}", serde_json::to_string(&n).unwrap_or_default());
        }
        let id = n.id;
        self.nodes.insert(id, n);
        id
    }

    /// The keys of a node's chain, up to (not including) tick `upto`.
    pub fn events(&self, node: Option<u64>, upto: i32) -> Vec<Ev> {
        let mut chain = vec![];
        let mut cur = node;
        while let Some(id) = cur {
            let Some(n) = self.nodes.get(&id) else { break };
            chain.push(n);
            cur = n.parent;
        }
        chain.reverse();
        let mut out = vec![];
        for (i, n) in chain.iter().enumerate() {
            let until = chain.get(i + 1).map(|c| c.fork).unwrap_or(upto).min(upto);
            out.retain(|e: &Ev| e.tick < n.fork);
            for e in n.ev.iter().filter_map(|s| ev_parse(s)) {
                if e.tick >= n.fork && e.tick < until {
                    out.push(e);
                }
            }
        }
        out.retain(|e| e.tick < upto);
        out
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// The keys held down at the end of `ev` (pressed and not released).
pub fn held(ev: &[Ev]) -> Vec<String> {
    let mut down: BTreeSet<String> = BTreeSet::new();
    for e in ev {
        if e.action == "press" {
            down.insert(e.key.clone());
        } else {
            down.remove(&e.key);
        }
    }
    down.into_iter().collect()
}

// ─────────────────────────────────────────────────────────────────────────────
// The archive
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CellRec {
    pub key: String,
    /// The path node and the tick the cell is reached at.
    pub node: Option<u64>,
    pub tick: i32,
    pub score: f64,
    pub fields: Vec<i64>,
    /// The values of the sample (in the order of `State::names`).
    pub values: Vec<i64>,
    pub frame: String,
    pub chosen: u32,
    pub seen: u32,
    pub found_round: u64,
    /// Coverage counters first hit on the way to it.
    pub cov_new: u32,
    /// The path no longer replays (a changed port): never chosen again.
    #[serde(default)]
    pub broken: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Witness {
    pub node: Option<u64>,
    pub tick: i32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub game: String,
    pub rounds: u64,
    pub branches: u64,
    pub ticks_run: u64,
    pub secs: f64,
    /// The names of `CellRec::values` (grows, never reorders).
    pub names: Vec<String>,
    pub cells: BTreeMap<String, CellRec>,
    pub best_score: f64,
    pub best_key: Option<String>,
    /// Round and wall time of the last new cell (stuck detection).
    pub last_new_round: u64,
    pub last_new_unix: u64,
    pub finale: Option<String>,
    /// Coverage: id → the path that hit it first.
    pub coverage: BTreeMap<u32, Witness>,
    pub rng: Option<Rng>,
    /// (round, cells, best score, coverage) every few rounds.
    pub history: Vec<(u64, usize, f64, usize)>,
    /// Prefix failures (a cell whose keys no longer replay).
    pub broken: u64,
    /// Root: the start of the chapter, the boot keys and where they end.
    pub root_node: Option<u64>,
    pub root_tick: i32,
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl State {
    pub fn load(path: &Path) -> Option<State> {
        let t = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&t).ok()
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(
            &tmp,
            serde_json::to_string(self).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }
}

/// The chosen cell's weight (before the hints).
pub fn weight(c: &CellRec, coverage_goal: bool) -> f64 {
    let mut w = 1.0 / ((c.chosen as f64) + 1.0).sqrt() + 0.5 / ((c.seen as f64) + 1.0).sqrt();
    if coverage_goal {
        w *= 1.0 + (c.cov_new as f64).sqrt();
    }
    w
}

/// Everything a round needs that does not change between rounds.
pub struct Setup {
    pub game: Game,
    pub spec: CellSpec,
    pub names: Names,
    pub header: Value,
    pub work: PathBuf,
}

/// The hints, compiled against the names (lines that do not compile are
/// reported, never fatal).
pub struct CompiledHints {
    pub prefer: Vec<(cells::Expr, f64)>,
    pub avoid: Vec<cells::Expr>,
    pub macros: Vec<(f64, String)>,
    pub raw: Hints,
    pub errors: Vec<String>,
}

pub fn compile_hints(h: Hints, names: &Names) -> CompiledHints {
    let mut errors: Vec<String> = h
        .bad
        .iter()
        .map(|l| format!("not understood: {l}"))
        .collect();
    let mut prefer = vec![];
    for (e, w) in &h.prefer {
        match cells::parse(e, names) {
            Ok(x) => prefer.push((x, *w)),
            Err(err) => errors.push(err),
        }
    }
    let mut avoid = vec![];
    for e in &h.avoid {
        match cells::parse(e, names) {
            Ok(x) => avoid.push(x),
            Err(err) => errors.push(err),
        }
    }
    CompiledHints {
        prefer,
        avoid,
        macros: h.macros.clone(),
        raw: h,
        errors,
    }
}

/// Chooses the cell of a round.
pub fn choose<'a>(
    st: &'a State,
    rng: &mut Rng,
    frontier: f64,
    band: f64,
    hints: &CompiledHints,
    coverage_goal: bool,
) -> Option<&'a CellRec> {
    let ok: Vec<&CellRec> = st
        .cells
        .values()
        .filter(|c| !c.broken)
        .filter(|c| hints.avoid.iter().all(|e| e.scalar(&c.values) == 0))
        .collect();
    if ok.is_empty() {
        return None;
    }
    let best = ok.iter().map(|c| c.score).fold(f64::MIN, f64::max);
    let pool: Vec<&CellRec> = if !coverage_goal && rng.f() < frontier {
        ok.iter()
            .copied()
            .filter(|c| c.score >= best - band)
            .collect()
    } else {
        ok
    };
    let w: Vec<f64> = pool
        .iter()
        .map(|c| {
            let mut w = weight(c, coverage_goal);
            for (e, k) in &hints.prefer {
                w *= 1.0 + k * (e.scalar(&c.values).max(0) as f64);
            }
            w
        })
        .collect();
    Some(pool[rng.pick_weighted(&w)])
}

/// A random branch: first the keys still held are released, then actions
/// (one of the action kinds or a hint's macro; the last one repeated with
/// chance `sticky`) until `len` ticks.
pub fn gen_branch(
    rng: &mut Rng,
    game: &Game,
    macros: &[(f64, String)],
    held_keys: &[String],
) -> Branch {
    let s = &game.search;
    let len = rng.range(s.branch_ticks[0], s.branch_ticks[1]);
    let mut ev: Vec<Ev> = held_keys
        .iter()
        .map(|k| Ev {
            tick: 0,
            key: k.clone(),
            action: "release".into(),
        })
        .collect();
    let mut t = if held_keys.is_empty() { 0 } else { 1 };
    let mut w: Vec<f64> = game.actions.iter().map(|a| a.weight).collect();
    w.extend(macros.iter().map(|m| m.0));
    let mut last: Option<usize> = None;
    while t < len {
        let i = match last {
            Some(l) if rng.f() < s.sticky => l,
            _ => rng.pick_weighted(&w),
        };
        last = Some(i);
        if i < game.actions.len() {
            let a = &game.actions[i];
            let key = &a.keys[(rng.next() % a.keys.len() as u64) as usize];
            let h = rng.range(a.hold[0], a.hold[1]).max(1);
            ev.push(Ev {
                tick: t,
                key: key.clone(),
                action: "press".into(),
            });
            ev.push(Ev {
                tick: t + h,
                key: key.clone(),
                action: "release".into(),
            });
            t += h + rng.range(s.gap[0], s.gap[1]).max(1);
        } else {
            let text = &macros[i - game.actions.len()].1;
            match parse_keys(text, t) {
                Ok((m, end)) => {
                    ev.extend(m);
                    t = end.max(t + 1);
                }
                Err(_) => t += 1,
            }
        }
    }
    ev.retain(|e| e.tick < len);
    // a press whose release fell past the end is released at the end
    for k in held(&ev) {
        ev.push(Ev {
            tick: len - 1,
            key: k,
            action: "release".into(),
        });
    }
    ev.sort_by_key(|e| e.tick);
    Branch {
        ticks: len,
        events: ev,
    }
}

/// What a round brought.
#[derive(Debug, Default)]
pub struct RoundResult {
    pub new_cells: usize,
    pub better: usize,
    pub new_cov: usize,
    pub finale: bool,
    pub secs: f64,
    pub prefix_failed: Option<String>,
}

/// One round: choose, branch, run, keep.
pub fn round(
    setup: &Setup,
    st: &mut State,
    paths: &mut Paths,
    exec: &mut dyn Exec,
    hints: &CompiledHints,
) -> Result<RoundResult, String> {
    let g = &setup.game;
    let coverage_goal = g.goal == "coverage";
    let mut rng = st.rng.clone().unwrap_or(Rng(g.search.seed ^ 0x5eed));
    let chosen = choose(
        st,
        &mut rng,
        g.search.frontier,
        g.search.frontier_band,
        hints,
        coverage_goal,
    )
    .cloned();
    let (node, fork, key) = match &chosen {
        Some(c) => (c.node, c.tick, Some(c.key.clone())),
        None => (st.root_node, st.root_tick, None),
    };
    let prefix = paths.events(node, fork);
    let held_keys = held(&prefix);
    let branches: Vec<Branch> = (0..g.search.branches)
        .map(|_| gen_branch(&mut rng, g, &hints.macros, &held_keys))
        .collect();
    st.rng = Some(rng);
    let job = Job {
        header: &setup.header,
        prefix: &prefix,
        fork,
        branches: &branches,
        sample_every: g.search.sample_every,
    };
    let out = exec.run(&job)?;
    let mut rr = RoundResult {
        secs: out.secs,
        prefix_failed: out.prefix_failed.clone(),
        ..Default::default()
    };
    st.rounds += 1;
    st.secs += out.secs;
    st.branches += branches.len() as u64;
    st.ticks_run += branches.iter().map(|b| b.ticks as u64).sum::<u64>();
    if let Some(k) = &key {
        if let Some(c) = st.cells.get_mut(k) {
            c.chosen += 1;
        }
    }
    // the prefix did not reach the fork: the cell's keys no longer replay
    let reached = out.samples.iter().any(|s| s.b == -1 && s.t == fork)
        || out.samples.iter().any(|s| s.b >= 0);
    if !reached {
        if let Some(k) = &key {
            if let Some(c) = st.cells.get_mut(k) {
                c.broken = true;
                st.broken += 1;
            }
        }
        return Ok(rr);
    }
    // one path node per branch, made when the branch gives the archive something
    let mut branch_node: HashMap<i32, u64> = HashMap::new();
    // coverage seen at the fork point is the prefix's
    for s in out.samples.iter().filter(|s| s.b == -1) {
        for id in &s.c {
            st.coverage
                .entry(*id)
                .or_insert(Witness { node, tick: s.t });
        }
    }
    let mut samples: Vec<&Sample> = out.samples.iter().filter(|s| s.b >= 0).collect();
    samples.sort_by_key(|s| (s.b, s.t));
    for s in samples {
        let cell = setup.spec.cell(&s.v, &s.p);
        let finale = setup.spec.is_finale(&s.v);
        let new_cov: Vec<u32> =
            s.c.iter()
                .copied()
                .filter(|id| !st.coverage.contains_key(id))
                .collect();
        let mut node_for = |paths: &mut Paths| -> u64 {
            *branch_node.entry(s.b).or_insert_with(|| {
                let b = &branches[s.b as usize];
                let abs: Vec<Ev> = b
                    .events
                    .iter()
                    .map(|e| Ev {
                        tick: e.tick + fork,
                        ..e.clone()
                    })
                    .collect();
                paths.add(node, fork, &abs)
            })
        };
        if !new_cov.is_empty() {
            let n = node_for(paths);
            for id in &new_cov {
                st.coverage.insert(
                    *id,
                    Witness {
                        node: Some(n),
                        tick: s.t,
                    },
                );
            }
            rr.new_cov += new_cov.len();
        }
        let key = if coverage_goal && !new_cov.is_empty() && !st.cells.contains_key(&cell.key) {
            cell.key.clone()
        } else {
            cell.key.clone()
        };
        let better = match st.cells.get(&key) {
            None => true,
            Some(old) => {
                cell.score > old.score
                    || (cell.score == old.score && s.t < old.tick && !old.broken)
                    || old.broken
            }
        };
        if let Some(old) = st.cells.get_mut(&key) {
            old.seen += 1;
        }
        if better {
            let n = node_for(paths);
            let (chosen_n, seen_n, found) = st
                .cells
                .get(&key)
                .map(|o| (o.chosen, o.seen, o.found_round))
                .unwrap_or((0, 0, st.rounds));
            let is_new = !st.cells.contains_key(&key);
            if is_new {
                rr.new_cells += 1;
                st.last_new_round = st.rounds;
                st.last_new_unix = now_unix();
            } else {
                rr.better += 1;
            }
            let rec = CellRec {
                key: key.clone(),
                node: Some(n),
                tick: s.t,
                score: cell.score,
                fields: cell.fields.clone(),
                values: s.v.clone(),
                frame: s.f.clone(),
                chosen: chosen_n,
                seen: seen_n,
                found_round: found,
                cov_new: new_cov.len() as u32,
                broken: false,
            };
            if cell.score > st.best_score || st.best_key.is_none() {
                st.best_score = cell.score;
                st.best_key = Some(key.clone());
            }
            st.cells.insert(key.clone(), rec);
        }
        if finale && st.finale.is_none() {
            // the shortest way to the end is kept under its own key
            let n = node_for(paths);
            let fk = format!("FINALE|{}", cell.key);
            st.cells.insert(
                fk.clone(),
                CellRec {
                    key: fk.clone(),
                    node: Some(n),
                    tick: s.t,
                    score: cell.score,
                    fields: cell.fields,
                    values: s.v.clone(),
                    frame: s.f.clone(),
                    chosen: 0,
                    seen: 0,
                    found_round: st.rounds,
                    cov_new: 0,
                    broken: false,
                },
            );
            st.finale = Some(fk);
            rr.finale = true;
        }
    }
    if st.rounds % 10 == 0 || rr.new_cells > 0 {
        st.history
            .push((st.rounds, st.cells.len(), st.best_score, st.coverage.len()));
        if st.history.len() > 2000 {
            st.history.drain(..1000);
        }
    }
    Ok(rr)
}

/// The hints file of a game (re-read every round), compiled.
pub fn load_hints(game: &Game, names: &Names) -> CompiledHints {
    let text = game
        .hints
        .as_ref()
        .and_then(|p| std::fs::read_to_string(super::config::expand(p)).ok())
        .unwrap_or_default();
    compile_hints(parse_hints(&text), names)
}

// ─────────────────────────────────────────────────────────────────────────────
// Stores
// ─────────────────────────────────────────────────────────────────────────────

fn b64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            T[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

/// A midp-rt record store file (`*.rms`) as a playthrough store.
pub fn read_store_file(b: &[u8]) -> Option<Value> {
    let mut at = 0usize;
    let mut take = |n: usize| -> Option<&[u8]> {
        let s = b.get(at..at + n)?;
        at += n;
        Some(s)
    };
    if take(6)? != b"MIDRMS" {
        return None;
    }
    take(3)?;
    let l = take(2)?;
    let len = u16::from_be_bytes([l[0], l[1]]) as usize;
    let name = String::from_utf8_lossy(take(len)?).into_owned();
    let lm = i64::from_be_bytes(take(8)?.try_into().ok()?);
    let version = i32::from_be_bytes(take(4)?.try_into().ok()?);
    take(5)?;
    let size = i32::from_be_bytes(take(4)?.try_into().ok()?);
    let mut recs = vec![];
    for _ in 0..size.max(0) {
        let id = i32::from_be_bytes(take(4)?.try_into().ok()?);
        take(4)?;
        let n = i32::from_be_bytes(take(4)?.try_into().ok()?).max(0) as usize;
        recs.push(json!({"id": id, "data": b64(take(n)?)}));
    }
    Some(json!({"name": name, "version": version, "last_modified": lm, "records": recs}))
}

/// The stores of a folder of `*.rms` files, by name.
pub fn stores_of_dir(dir: &Path) -> Value {
    let mut v: Vec<Value> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "rms"))
                .filter_map(|e| {
                    std::fs::read(e.path())
                        .ok()
                        .and_then(|b| read_store_file(&b))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Value::Array(v)
}

// ─────────────────────────────────────────────────────────────────────────────
// The start: the last chapter of the start folder
// ─────────────────────────────────────────────────────────────────────────────

/// The chapters `pN.json` of a folder, in order.
pub fn chapters_of(dir: &Path) -> Vec<(u32, PathBuf)> {
    let mut v: Vec<(u32, PathBuf)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    let k = n
                        .strip_prefix('p')?
                        .strip_suffix(".json")?
                        .parse::<u32>()
                        .ok()?;
                    Some((k, e.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// The header a new chapter starts with: the last start chapter's header,
/// with the stores it ended with (`pN.end-rms/`); no start — a fresh run of
/// the jar (no stores).
pub fn start_header(game: &Game, chapters: &Path) -> Result<(Value, u32), String> {
    let list = chapters_of(chapters);
    if let Some((n, last)) = list.last() {
        let t = std::fs::read_to_string(last).map_err(|e| format!("{}: {e}", last.display()))?;
        let mut h: Value =
            serde_json::from_str(&t).map_err(|e| format!("{}: {e}", last.display()))?;
        let end = last.with_file_name(format!("p{n}.end-rms"));
        if !end.is_dir() {
            return Err(format!(
                "{} has no end stores ({})",
                last.display(),
                end.display()
            ));
        }
        h["rms"] = json!({"manager": "file", "stores": stores_of_dir(&end)});
        h["version"] = json!(6);
        h["recorded_by"] = json!("brighella autoplay");
        h["meta"] = json!({"source": "brighella autoplay", "continues": format!("p{n}")});
        for k in ["events", "frames", "ticks"] {
            if let Some(o) = h.as_object_mut() {
                o.remove(k);
            }
        }
        return Ok((h, *n));
    }
    let jar = super::config::expand(&game.jar);
    let sha = sha256_file(&jar).unwrap_or_default();
    Ok((
        json!({
            "format": "midp-playthrough", "version": 6, "recorded_by": "brighella autoplay",
            "jar": jar.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
            "jar_sha256": sha, "midlet": midlet_class(&jar).unwrap_or_default(),
            "screen": {"width": game.screen[0], "height": game.screen[1], "resizable": true},
            "key_names": "midp-rt", "scheduler": "det-v1",
            "time": {"epoch_ms": 1199145600000i64, "clock_read_us": 1, "yield_us": 1000, "idle_tick_ms": 100},
            "env": {"microedition.locale": game.locale.clone().unwrap_or("en-US".into()), "text": GLYPHS},
            "idle_nudge_ms": 0, "seed": null,
            "meta": {"source": "brighella autoplay", "source_jar": jar.to_string_lossy()},
            "rms": {"manager": "file", "stores": []}
        }),
        0,
    ))
}

/// The glyph set id of midp-rt under det-v1 (what a fresh header names).
pub const GLYPHS: &str = "midp-glyphs-1/9606823b84a9c806";

/// The class of the first MIDlet of a jar's manifest (`MIDlet-1: name, icon, class`).
pub fn midlet_class(jar: &Path) -> Option<String> {
    let out = std::process::Command::new("unzip")
        .arg("-p")
        .arg(jar)
        .arg("META-INF/MANIFEST.MF")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout)
        .replace("\r\n ", "")
        .replace("\n ", "");
    text.lines()
        .find_map(|l| l.strip_prefix("MIDlet-1:"))
        .and_then(|v| v.rsplit(',').next())
        .map(|c| c.trim().to_string())
}

pub fn sha256_file(p: &Path) -> Option<String> {
    let out = std::process::Command::new("sha256sum")
        .arg(p)
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .map(String::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autoplay::config::{Action, Search};

    fn game() -> Game {
        Game {
            name: "T".into(),
            jar: "/t.jar".into(),
            mode: "port".into(),
            port_crate: Some("/p".into()),
            start: None,
            locale: None,
            screen: [240, 320],
            work: "/w".into(),
            midp_rt: None,
            hints: None,
            goal: "finale".into(),
            search: Search {
                branch_ticks: [50, 50],
                ..Default::default()
            },
            cells: Default::default(),
            actions: vec![Action {
                keys: vec!["NUM5".into(), "FIRE".into()],
                hold: [2, 4],
                weight: 1.0,
            }],
            boot: None,
            palm: None,
        }
    }

    #[test]
    fn the_rng_is_deterministic_and_in_range() {
        let mut a = Rng(7);
        let mut b = Rng(7);
        for _ in 0..100 {
            let x = a.range(3, 9);
            assert_eq!(x, b.range(3, 9));
            assert!((3..=9).contains(&x));
        }
        assert_eq!(a.pick_weighted(&[0.0, 1.0, 0.0]), 1);
    }

    #[test]
    fn a_branch_releases_held_keys_and_ends_with_nothing_held() {
        let mut r = Rng(1);
        let b = gen_branch(&mut r, &game(), &[], &["NUM4".into()]);
        assert_eq!(b.ticks, 50);
        assert_eq!(
            b.events[0],
            Ev {
                tick: 0,
                key: "NUM4".into(),
                action: "release".into()
            }
        );
        assert!(b.events.iter().all(|e| e.tick < 50));
        assert!(held(&b.events).is_empty());
        assert!(b.events.windows(2).all(|w| w[0].tick <= w[1].tick));
        // a macro of the hints is used
        let mut r = Rng(3);
        let mut g = game();
        g.actions[0].weight = 0.0;
        let b = gen_branch(&mut r, &g, &[(1.0, "SL w5 D".into())], &[]);
        assert!(b.events.iter().any(|e| e.key == "SOFT_LEFT"));
    }

    #[test]
    fn path_nodes_chain_their_keys() {
        let d = std::env::temp_dir().join(format!("brighella-paths-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("nodes.jsonl");
        let _ = std::fs::remove_file(&f);
        let e = |t, k: &str, a: &str| Ev {
            tick: t,
            key: k.into(),
            action: a.into(),
        };
        let mut p = Paths::open(&f);
        let a = p.add(
            None,
            0,
            &[
                e(0, "FIRE", "press"),
                e(2, "FIRE", "release"),
                e(30, "NUM5", "press"),
                e(40, "NUM5", "release"),
            ],
        );
        // forks at 20: the parent's keys from 20 on are not part of the child
        let b = p.add(
            Some(a),
            20,
            &[e(21, "NUM4", "press"), e(25, "NUM4", "release")],
        );
        assert_eq!(
            p.events(Some(b), 100),
            vec![
                e(0, "FIRE", "press"),
                e(2, "FIRE", "release"),
                e(21, "NUM4", "press"),
                e(25, "NUM4", "release")
            ]
        );
        assert_eq!(
            p.events(Some(b), 23),
            vec![
                e(0, "FIRE", "press"),
                e(2, "FIRE", "release"),
                e(21, "NUM4", "press")
            ]
        );
        // reopened from the file
        let q = Paths::open(&f);
        assert_eq!(q.events(Some(b), 100), p.events(Some(b), 100));
        assert_eq!(q.next, 3);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_store_file_is_read() {
        let b: Vec<u8> = [
            b"MIDRMS".as_slice(),
            &[3, 0, 0, 0, 7],
            b"RECSTR0",
            &[0, 0, 1, 0x17, 0x32, 0xa5, 0xd7, 0x88],
            &[0, 0, 0, 3],
            &[0, 0, 0, 0, 0],
            &[0, 0, 0, 1],
            &[0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 7, 0, 1, 0, 1, 0, 0, 0],
        ]
        .concat();
        let s = read_store_file(&b).unwrap();
        assert_eq!(s["name"], "RECSTR0");
        assert_eq!(s["version"], 3);
        assert_eq!(s["records"][0]["data"], "AAEAAQAAAA==");
    }
}
