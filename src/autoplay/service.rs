//! The command line of `brighella autoplay`, a turn of one game, the export
//! of a found path as a chapter (checked against the original), and the
//! service: the queue of games, turns with budgets, mains power only, a
//! restart that goes on where it stopped.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::build;
use super::cells::{self, CellSpec, Names};
use super::config::{expand, parse_keys, Ev, Game, Queue, Tools};
use super::exec::{self, Exec, OriginalExec, PortExec};
use super::explore::{self, Paths, Setup, State};
use super::lang::t;
use super::probe::Site;
use super::report::{self, Turn};
use super::sh;

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_term(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn catch_term() {
    // SAFETY: the handler only stores into an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_term as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_term as *const () as libc::sighandler_t);
    }
}

pub fn stopping() -> bool {
    STOP.load(Ordering::SeqCst)
}

const USAGE: &str = "usage: brighella autoplay build GAME.toml
       brighella autoplay run GAME.toml [--minutes N] [--rounds N]
       brighella autoplay export GAME.toml [--cell best|finale|KEY|milestones] [--max N] [--no-check]
       brighella autoplay edge-check GAME.toml [-o OUT]   (palm: the port against the etalons found)
       brighella autoplay witness GAME.toml --site ID
       brighella autoplay status [GAME.toml]
       brighella autoplay service [--once]
       brighella autoplay install-service
  every command takes [--queue FILE] (default ~/.config/brighella/autoplay-queue.toml: tools, service, games)";

fn opt<'a>(args: &'a [String], k: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == k)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

pub fn cli(args: &[String]) -> i32 {
    // the playthrough tools of the Palm original need no queue
    if let Some(c) = super::palm_record::cli(
        args.first().map(String::as_str).unwrap_or(""),
        &args[1.min(args.len())..],
    ) {
        return c;
    }
    let qpath = opt(args, "--queue")
        .map(expand)
        .unwrap_or_else(super::config::default_queue);
    let queue = if qpath.exists() {
        match Queue::load(&qpath) {
            Ok(q) => q,
            Err(e) => {
                eprintln!("autoplay: {e}");
                return 2;
            }
        }
    } else {
        Queue::default()
    };
    let cmd = args.first().map(String::as_str).unwrap_or("");
    let game_arg = args
        .get(1)
        .filter(|a| !a.starts_with("--"))
        .map(|a| expand(a));
    let r = match (cmd, game_arg) {
        ("build", Some(g)) => {
            Game::load(&g).and_then(|game| ensure_build(&game, &queue.tools, true).map(|_| 0))
        }
        ("run", Some(g)) => {
            catch_term();
            let minutes = opt(args, "--minutes")
                .and_then(|m| m.parse().ok())
                .unwrap_or(60u64);
            let rounds = opt(args, "--rounds")
                .and_then(|m| m.parse().ok())
                .unwrap_or(u64::MAX);
            Game::load(&g).and_then(|game| {
                turn(&game, &queue, Duration::from_secs(minutes * 60), rounds).map(|t| {
                    println!("{}", t.status);
                    0
                })
            })
        }
        ("export", Some(g)) => Game::load(&g).and_then(|game| {
            let which = opt(args, "--cell").unwrap_or("best").to_string();
            if game.mode == "palm" {
                let max = opt(args, "--max").and_then(|m| m.parse().ok()).unwrap_or(8);
                return super::palm::export_cli(&game, &queue, &which, max);
            }
            let mut p = prepare(&game, &queue.tools)?;
            let (line, verdict) = export(
                &mut p,
                &queue.tools,
                &which,
                !args.iter().any(|a| a == "--no-check"),
            )?;
            println!("{line}");
            Ok(if verdict.as_deref().is_none_or(|v| v == "OK") {
                0
            } else {
                3
            })
        }),
        ("edge-check", Some(g)) => Game::load(&g)
            .and_then(|game| super::palm::edge_check_cli(&game, &queue, opt(args, "-o"))),
        ("witness", Some(g)) => Game::load(&g).and_then(|game| {
            let id: u32 = opt(args, "--site")
                .and_then(|s| s.parse().ok())
                .ok_or("--site ID")?;
            let mut p = prepare(&game, &queue.tools)?;
            let f = witness(&mut p, &queue, id)?;
            println!("{}", f.display());
            Ok(0)
        }),
        ("status", g) => status(&queue, g.as_deref()).map(|_| 0),
        ("service", _) => {
            catch_term();
            service(&queue, &qpath, args.iter().any(|a| a == "--once")).map(|_| 0)
        }
        ("install-service", _) => install_service(&qpath).map(|_| 0),
        _ => {
            eprintln!("{USAGE}\n{}", super::palm_record::USAGE);
            return 2;
        }
    };
    match r {
        Ok(c) => c,
        Err(e) => {
            eprintln!("autoplay: {e}");
            1
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Preparing a game
// ─────────────────────────────────────────────────────────────────────────────

pub struct Prepared {
    pub setup: Setup,
    pub exec: Box<dyn Exec>,
    pub paths: Paths,
    pub st: State,
    pub sites: Vec<Site>,
    pub chapters: PathBuf,
    pub start_n: u32,
    pub explore_bin: Option<PathBuf>,
    pub res: PathBuf,
}

/// midp-rt for a game: its own, else the queue's.
fn midp_of(game: &Game, tools: &Tools) -> Option<PathBuf> {
    game.midp_rt
        .as_ref()
        .or(tools.midp_rt.as_ref())
        .map(|m| expand(m))
}

fn runner(t: &Tools) -> Vec<String> {
    t.runner
        .iter()
        .map(|r| expand(r).to_string_lossy().into_owned())
        .collect()
}

/// The explore build of the port: made when missing (or when `force`).
pub fn ensure_build(game: &Game, tools: &Tools, force: bool) -> Result<Option<PathBuf>, String> {
    if game.mode != "port" {
        return Ok(None);
    }
    let work = expand(&game.work).join("explore");
    let bin = work.join("explore");
    if bin.exists() && !force {
        return Ok(Some(bin));
    }
    let jrt = tools
        .jrt
        .as_ref()
        .map(|j| expand(j))
        .ok_or("[tools] jrt is needed (the jrt crate with the explore hooks)")?;
    let port = expand(game.port_crate.as_ref().unwrap());
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    println!("autoplay: building the explore build of {} …", game.name);
    let b = build::build(
        &port,
        &jrt,
        &work,
        &expand(&tools.cargo_target),
        &runner(tools),
    )?;
    println!(
        "autoplay: {} ({} statics in the probe, {} coverage sites)",
        b.bin.display(),
        b.names,
        b.sites.len()
    );
    Ok(Some(b.bin))
}

/// The jar's resources, unpacked once.
fn ensure_res(game: &Game) -> Result<PathBuf, String> {
    let res = expand(&game.work).join("res");
    if res.join(".done").exists() {
        return Ok(res);
    }
    std::fs::create_dir_all(&res).map_err(|e| e.to_string())?;
    let st = std::process::Command::new("unzip")
        .args(["-oq"])
        .arg(expand(&game.jar))
        .arg("-d")
        .arg(&res)
        .status()
        .map_err(|e| format!("unzip: {e}"))?;
    if !st.success() {
        return Err(format!("unzip {} failed", game.jar));
    }
    let _ = std::fs::write(res.join(".done"), "");
    Ok(res)
}

/// The start chapters copied into the work folder (once).
fn ensure_chapters(game: &Game) -> Result<PathBuf, String> {
    let dir = expand(&game.work).join("chapters");
    if dir.exists() {
        return Ok(dir);
    }
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    if let Some(s) = &game.start {
        let src = expand(s);
        for (n, f) in explore::chapters_of(&src) {
            std::fs::copy(&f, dir.join(format!("p{n}.json"))).map_err(|e| e.to_string())?;
            let end = src.join(format!("p{n}.end-rms"));
            if end.is_dir() {
                let d = dir.join(format!("p{n}.end-rms"));
                std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
                for e in std::fs::read_dir(&end)
                    .map_err(|e| e.to_string())?
                    .flatten()
                {
                    std::fs::copy(e.path(), d.join(e.file_name())).map_err(|e| e.to_string())?;
                }
            }
        }
    }
    Ok(dir)
}

/// The boot keys: a key text, or `chapter:N:TICK` (the keys of start chapter N
/// before TICK).
fn boot_keys(game: &Game, chapters: &Path) -> Result<(Vec<Ev>, i32), String> {
    let Some(b) = &game.boot else {
        return Ok((vec![], 0));
    };
    if let Some(rest) = b.keys.strip_prefix("chapter:") {
        let (n, t) = rest.split_once(':').ok_or("boot: chapter:N:TICK")?;
        let t: i32 = t.trim().parse().map_err(|_| "boot: chapter:N:TICK")?;
        let f = chapters.join(format!("p{}.json", n.trim()));
        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?,
        )
        .map_err(|e| e.to_string())?;
        let ev: Vec<Ev> = v["events"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| serde_json::from_value::<Ev>(e).ok())
            .filter(|e| e.tick < t)
            .collect();
        return Ok((ev, t));
    }
    parse_keys(&b.keys, 0)
}

/// The cell spec against `names`.
fn cell_spec(game: &Game, names: &Names) -> Result<CellSpec, String> {
    let fields = game
        .cells
        .fields
        .iter()
        .map(|e| cells::parse(e, names))
        .collect::<Result<Vec<_>, _>>()?;
    let score = game
        .cells
        .score
        .iter()
        .map(|s| cells::parse(&s.expr, names).map(|e| (e, s.weight)))
        .collect::<Result<Vec<_>, _>>()?;
    let finale = game
        .cells
        .finale
        .as_ref()
        .map(|e| cells::parse(e, names))
        .transpose()?;
    Ok(CellSpec {
        fields,
        score,
        thumb_div: game.cells.thumb_levels,
        finale,
    })
}

/// Every expression of the game file and the hints: the values it needs.
fn needed(game: &Game, full: &Names) -> Result<Vec<usize>, String> {
    let mut exprs: Vec<String> = game.cells.fields.clone();
    exprs.extend(game.cells.score.iter().map(|s| s.expr.clone()));
    exprs.extend(game.cells.finale.clone());
    exprs.extend(game.cells.show.iter().map(|s| s[1].clone()));
    let hints = game
        .hints
        .as_ref()
        .and_then(|p| std::fs::read_to_string(expand(p)).ok())
        .map(|t| super::config::parse_hints(&t))
        .unwrap_or_default();
    exprs.extend(hints.prefer.iter().map(|p| p.0.clone()));
    exprs.extend(hints.avoid.iter().cloned());
    let mut idx = vec![];
    for e in &exprs {
        match cells::parse(e, full) {
            Ok(x) => idx.extend(x.idx),
            Err(err)
                if game.cells.fields.contains(e)
                    || game.cells.score.iter().any(|s| &s.expr == e) =>
            {
                return Err(err)
            }
            Err(_) => {} // a hint or a shown value that does not resolve: reported later
        }
    }
    idx.sort();
    idx.dedup();
    Ok(idx)
}

pub fn prepare(game: &Game, tools: &Tools) -> Result<Prepared, String> {
    let work = expand(&game.work);
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let chapters = ensure_chapters(game)?;
    let (header, start_n) = explore::start_header(game, &chapters)?;
    let res = ensure_res(game)?;
    let bin = ensure_build(game, tools, false)?;
    let sites = build::read_sites(&work.join("explore/sites.tsv"));
    let mut auto_fields: Vec<String> = vec![];
    let (exec, names): (Box<dyn Exec>, Names) = if let Some(bin) = &bin {
        let full = Names::new(PortExec::all_names(bin, &res, &work.join("run"), &header)?);
        let select = needed(game, &full)?;
        let sel_names: Vec<String> = select.iter().map(|&i| full.list[i].clone()).collect();
        (
            Box::new(PortExec {
                bin: bin.clone(),
                res: res.clone(),
                dir: work.join("run"),
                runner: runner(tools),
                select,
                names: sel_names.clone(),
                branch_wall_ms: game.search.branch_wall_ms,
            }),
            Names::new(sel_names),
        )
    } else {
        let midp = midp_of(game, tools).ok_or("[tools] midp_rt is needed for mode \"original\"")?;
        let mut ox = OriginalExec {
            java: tools.java.clone(),
            midp_rt: midp,
            jar: expand(&game.jar),
            dir: work.join("run"),
            runner: runner(tools),
            names: vec![],
            tick_timeout_ms: 20_000,
        };
        let picked = original_names(game, &mut ox, &header, &chapters)?;
        if game.cells.fields.is_empty() {
            auto_fields = picked.clone();
        }
        // the end, the score and the report may name fields the baseline did not see change
        let mut names = picked;
        for e in referenced_exprs(game) {
            for n in observer_names_in(&e) {
                if !names.contains(&n) {
                    names.push(n);
                }
            }
        }
        ox.names = names.clone();
        (Box::new(ox), Names::new(names))
    };
    let mut game = game.clone();
    if game.mode == "original" && game.cells.fields.is_empty() {
        game.cells.fields = auto_fields;
    }
    let spec = cell_spec(&game, &names)?;
    let mut paths = Paths::open(&work.join("nodes.jsonl"));
    let mut st = State::load(&work.join("state.json")).unwrap_or_default();
    if st.names != names.list {
        if !st.cells.is_empty() {
            // the values asked for changed (the game file or the hints): old cells
            // keep their paths, their values are re-mapped by name (0 if new)
            let old = st.names.clone();
            for c in st.cells.values_mut() {
                c.values = names
                    .list
                    .iter()
                    .map(|n| {
                        old.iter()
                            .position(|o| o == n)
                            .and_then(|i| c.values.get(i).copied())
                            .unwrap_or(0)
                    })
                    .collect();
            }
        }
        st.names = names.list.clone();
    }
    if st.game.is_empty() {
        st.game = game.name.clone();
    }
    if st.root_node.is_none() && st.cells.is_empty() {
        let (boot, end) = boot_keys(&game, &chapters)?;
        st.root_node = Some(paths.add(None, 0, &boot));
        st.root_tick = end.max(1);
    }
    Ok(Prepared {
        setup: Setup {
            game,
            spec,
            names,
            header,
            work,
        },
        exec,
        paths,
        st,
        sites,
        chapters,
        start_n,
        explore_bin: bin,
        res,
    })
}

/// Mode `original`: the fields of the game that make cells. Given in the game
/// file (`[cells] fields`, observer names like `pkg.Cls.a:I`), or found by a
/// baseline run: the primitive fields that change seldom (no counters, no
/// timers) but do change.
/// The expressions of a game file that name values: the end, the score, the report.
fn referenced_exprs(game: &Game) -> Vec<String> {
    let mut v: Vec<String> = game.cells.finale.iter().cloned().collect();
    v.extend(game.cells.score.iter().map(|s| s.expr.clone()));
    v.extend(game.cells.show.iter().map(|s| s[1].clone()));
    v.extend(game.cells.fields.iter().cloned());
    v
}

/// The names of the original's observer (`Cls.field:T`) in an expression.
fn observer_names_in(e: &str) -> Vec<String> {
    e.split(|c: char| c.is_whitespace() || "[]{}()".contains(c))
        .filter(|t| t.contains('.') && t.contains(':') && !t.contains("::") && !t.ends_with(':'))
        .map(|t| t.to_string())
        .collect()
}

fn original_names(
    game: &Game,
    ox: &mut OriginalExec,
    header: &Value,
    chapters: &Path,
) -> Result<Vec<String>, String> {
    let cache = expand(&game.work).join("original-fields.json");
    if let Ok(t) = std::fs::read_to_string(&cache) {
        if let Ok(v) = serde_json::from_str::<Vec<String>>(&t) {
            if !v.is_empty() {
                return Ok(v);
            }
        }
    }
    if !game.cells.fields.is_empty() {
        let mut v: Vec<String> = vec![];
        for f in &game.cells.fields {
            let name = f
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_start_matches("sum:")
                .trim_start_matches("nz:");
            v.push(name.to_string());
        }
        return Ok(v);
    }
    let (boot, end) = boot_keys(game, chapters)?;
    let mut rng = explore::Rng(game.search.seed ^ 0xba5e);
    let mut ev = boot.clone();
    let mut t = end;
    for _ in 0..3 {
        let b = explore::gen_branch(&mut rng, game, &[], &explore::held(&ev));
        ev.extend(b.events.iter().map(|e| Ev {
            tick: e.tick + t,
            ..e.clone()
        }));
        t += b.ticks;
    }
    let play = exec::playthrough(header, &ev, t);
    let (_, obs, _) = ox.replay(&play, "baseline")?;
    let mut changes: std::collections::BTreeMap<String, (usize, std::collections::BTreeSet<i64>)> =
        Default::default();
    let mut lines = 0usize;
    for l in obs.lines() {
        let Ok(j) = serde_json::from_str::<Value>(l) else {
            continue;
        };
        let Some(m) = j["v"].as_object() else {
            continue;
        };
        lines += 1;
        for (k, v) in m {
            if k.ends_with(":J") {
                continue;
            }
            let e = changes.entry(k.clone()).or_default();
            e.0 += 1;
            e.1.insert(v.as_i64().unwrap_or(0));
        }
    }
    let mut pick: Vec<(usize, String)> = changes
        .into_iter()
        .filter(|(_, (n, vals))| *n >= 2 && *n * 20 <= lines.max(1) && vals.len() <= 12)
        .map(|(k, (n, _))| (n, k))
        .collect();
    pick.sort();
    let names: Vec<String> = pick.into_iter().take(24).map(|(_, k)| k).collect();
    if names.is_empty() {
        return Err("the baseline run of the original shows no slowly changing fields".into());
    }
    let _ = std::fs::write(
        &cache,
        serde_json::to_string_pretty(&names).unwrap_or_default(),
    );
    Ok(names)
}

// ─────────────────────────────────────────────────────────────────────────────
// A turn
// ─────────────────────────────────────────────────────────────────────────────

pub fn reports_dir(queue: &Queue, game: &Game) -> PathBuf {
    expand(&queue.service.reports).join(&game.name)
}

/// Plays `game` for `budget` (or `max_rounds`), saving after every round.
pub fn turn(game: &Game, queue: &Queue, budget: Duration, max_rounds: u64) -> Result<Turn, String> {
    if game.mode == "palm" {
        return super::palm::turn(game, queue, budget, max_rounds);
    }
    let mut p = prepare(game, &queue.tools)?;
    let t0 = Instant::now();
    let rep = reports_dir(queue, game);
    let mut tr = Turn {
        status: super::lang::status_searching(),
        ..Default::default()
    };
    let state_file = p.setup.work.join("state.json");
    let mut last_report = Instant::now() - Duration::from_secs(3600);
    let mut rounds = 0u64;
    while t0.elapsed() < budget && rounds < max_rounds && !stopping() {
        if queue.service.mains_only && !on_mains() {
            tr.status = t!(
                "stopped: the laptop is on battery",
                "остановлен: ноутбук от батареи"
            );
            break;
        }
        let hints = explore::load_hints(&p.setup.game, &p.setup.names);
        let r = explore::round(&p.setup, &mut p.st, &mut p.paths, p.exec.as_mut(), &hints)?;
        rounds += 1;
        tr.turn_new_cells += r.new_cells;
        p.st.save(&state_file)?;
        if let Some(f) = &r.prefix_failed {
            eprintln!("autoplay: round {}: {f}", p.st.rounds);
        }
        if rounds % 10 == 0 || r.new_cells > 0 && last_report.elapsed() > Duration::from_secs(120) {
            println!(
                "autoplay: {} round {} cells {} best {:.0} coverage {} ({:.1}s)",
                game.name,
                p.st.rounds,
                p.st.cells.len(),
                p.st.best_score,
                p.st.coverage.len(),
                r.secs
            );
        }
        if last_report.elapsed() > Duration::from_secs(300) {
            tr.turn_secs = t0.elapsed().as_secs_f64();
            tr.turn_rounds = rounds;
            tr.stuck_minutes = (explore::now_unix().saturating_sub(p.st.last_new_unix)) / 60;
            write_reports(&p, &rep, &tr)?;
            last_report = Instant::now();
        }
        if r.finale {
            tr.status = t!("FINALE FOUND", "ФИНАЛ НАЙДЕН");
            break;
        }
    }
    if stopping() {
        tr.status = t!("stopped (signal)", "остановлен (сигнал)");
    } else if tr.status == super::lang::status_searching() {
        tr.status = t!(
            "turn over (budget {} min)",
            "заход окончен (бюджет {} мин)",
            budget.as_secs() / 60
        );
    }
    tr.turn_secs = t0.elapsed().as_secs_f64();
    tr.turn_rounds = rounds;
    tr.stuck_minutes = (explore::now_unix().saturating_sub(p.st.last_new_unix)) / 60;
    // the found path as a chapter, checked against the original
    if !stopping() && p.st.cells.len() > 1 {
        let which = if p.st.finale.is_some() {
            "finale"
        } else {
            "best"
        };
        match export(&mut p, &queue.tools, which, true) {
            Ok((line, _)) => {
                tr.chapters.push(line.clone());
                tr.check = Some(line);
            }
            Err(e) => tr.check = Some(t!("chapter not recorded: {e}", "глава не записана: {e}")),
        }
        if p.setup.game.goal == "coverage" || !p.sites.is_empty() {
            let _ = regress_records(&mut p, queue, &rep);
        }
    }
    write_reports(&p, &rep, &tr)?;
    Ok(tr)
}

fn write_reports(p: &Prepared, rep: &Path, tr: &Turn) -> Result<(), String> {
    let hints = explore::load_hints(&p.setup.game, &p.setup.names);
    report::write_progress(
        rep,
        &p.setup.game,
        &p.st,
        &p.setup.names,
        &hints,
        &p.sites,
        tr,
    )?;
    if !p.sites.is_empty() {
        report::write_coverage(rep, &p.setup.game.name, &p.st, &p.sites)?;
    }
    Ok(())
}

pub fn on_mains() -> bool {
    let Ok(rd) = std::fs::read_dir("/sys/class/power_supply") else {
        return true;
    };
    let mut any_mains = false;
    for e in rd.flatten() {
        let p = e.path();
        if std::fs::read_to_string(p.join("type"))
            .map(|t| t.trim() == "Mains")
            .unwrap_or(false)
        {
            any_mains = true;
            if std::fs::read_to_string(p.join("online"))
                .map(|t| t.trim() == "1")
                .unwrap_or(false)
            {
                return true;
            }
        }
    }
    !any_mains
}

// ─────────────────────────────────────────────────────────────────────────────
// Chapters
// ─────────────────────────────────────────────────────────────────────────────

/// The frame hashes of a playthrough on the explore build (port) or midp-rt.
fn hashes_of(
    p: &mut Prepared,
    tools: &Tools,
    play: &Value,
    tag: &str,
) -> Result<Vec<String>, String> {
    if let Some(bin) = &p.explore_bin {
        let d = p.setup.work.join("export");
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        let f = d.join(format!("{tag}.json"));
        std::fs::write(&f, play.to_string()).map_err(|e| e.to_string())?;
        let h = d.join(format!("{tag}.hashes.json"));
        let mut argv = runner(tools);
        argv.extend([
            bin.to_string_lossy().into_owned(),
            "--playthrough".into(),
            f.to_string_lossy().into_owned(),
            "--res-dir".into(),
            p.res.to_string_lossy().into_owned(),
            "--hashes-out".into(),
            h.to_string_lossy().into_owned(),
        ]);
        sh::run_logged(
            &argv,
            None,
            &[],
            &d.join(format!("{tag}.log")),
            Duration::from_secs(1800),
        );
        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(&h).map_err(|e| format!("{}: {e}", h.display()))?,
        )
        .map_err(|e| e.to_string())?;
        return Ok(exec::expand_frames(&v));
    }
    let midp = midp_of(&p.setup.game, tools).ok_or("[tools] midp_rt")?;
    let ox = OriginalExec {
        java: tools.java.clone(),
        midp_rt: midp,
        jar: expand(&p.setup.game.jar),
        dir: p.setup.work.join("export"),
        runner: runner(tools),
        names: vec![],
        tick_timeout_ms: 30_000,
    };
    Ok(ox.replay(play, tag)?.0)
}

/// Run-length frames of a playthrough.
fn frames_json(h: &[String]) -> Value {
    let mut out = vec![];
    let mut prev: Option<&String> = None;
    for (i, x) in h.iter().enumerate() {
        if Some(x) != prev {
            out.push(json!({"tick": i, "sha256": x}));
            prev = Some(x);
        }
    }
    Value::Array(out)
}

/// A complete playthrough of a cell's path (from the start stores).
fn path_playthrough(
    p: &mut Prepared,
    tools: &Tools,
    node: Option<u64>,
    tick: i32,
    tag: &str,
) -> Result<Value, String> {
    let ev = p.paths.events(node, tick);
    let ticks = tick + 30;
    let mut play = exec::playthrough(&p.setup.header, &ev, ticks);
    let h = hashes_of(p, tools, &play, tag)?;
    if (h.len() as i32) < ticks {
        return Err(format!(
            "the run of the path stopped at tick {} of {ticks}",
            h.len()
        ));
    }
    play["frames"] = frames_json(&h);
    play["meta"]["found_by"] = json!("brighella autoplay");
    Ok(play)
}

/// Writes the path of a cell (`best`, `finale` or a key) as the next chapter
/// in `work/draft/` (beside copies of the start chapters) and, with `check`,
/// runs `arlecchino check-chapters --from N` on it: the original must replay
/// it frame for frame. A chapter that matches is kept in `<work>/chapters/`
/// with its end stores, ready for `arlecchino run --chapters`.
pub fn export(
    p: &mut Prepared,
    tools: &Tools,
    which: &str,
    check: bool,
) -> Result<(String, Option<String>), String> {
    let key = match which {
        "best" => p.st.best_key.clone(),
        "finale" => p.st.finale.clone(),
        k => Some(k.to_string()),
    }
    .ok_or(format!("no `{which}` cell yet"))?;
    let c =
        p.st.cells
            .get(&key)
            .cloned()
            .ok_or(format!("no cell `{key}`"))?;
    let n = p.start_n + 1;
    let play = path_playthrough(p, tools, c.node, c.tick, &format!("p{n}"))?;
    let draft = p.setup.work.join("draft");
    let _ = std::fs::remove_dir_all(&draft);
    std::fs::create_dir_all(&draft).map_err(|e| e.to_string())?;
    for (k, f) in explore::chapters_of(&p.chapters) {
        let _ = std::fs::copy(&f, draft.join(format!("p{k}.json")));
        let end = p.chapters.join(format!("p{k}.end-rms"));
        if end.is_dir() {
            let d = draft.join(format!("p{k}.end-rms"));
            let _ = std::fs::create_dir_all(&d);
            for e in std::fs::read_dir(&end)
                .map_err(|e| e.to_string())?
                .flatten()
            {
                let _ = std::fs::copy(e.path(), d.join(e.file_name()));
            }
        }
    }
    let file = draft.join(format!("p{n}.json"));
    std::fs::write(&file, serde_json::to_string(&play).unwrap_or_default())
        .map_err(|e| e.to_string())?;
    let mut line = t!(
        "p{n}.json: cell score {:.0}, {} ticks, {} keys ({})",
        "p{n}.json: ячейка счёт {:.0}, {} тиков, {} клавиш ({})",
        c.score,
        c.tick + 30,
        play["events"].as_array().map(|a| a.len()).unwrap_or(0),
        file.display()
    );
    if !check {
        return Ok((line, None));
    }
    let midp =
        midp_of(&p.setup.game, tools).ok_or("[tools] midp_rt is needed to check a chapter")?;
    let out = p.setup.work.join(format!("check-p{n}"));
    let _ = std::fs::remove_dir_all(&out);
    let mut argv = runner(tools);
    argv.extend([
        expand(&tools.arlecchino).to_string_lossy().into_owned(),
        "check-chapters".into(),
        draft.to_string_lossy().into_owned(),
        "--jar".into(),
        expand(&p.setup.game.jar).to_string_lossy().into_owned(),
        "--midp-rt".into(),
        midp.to_string_lossy().into_owned(),
        // from the chapter before: its replayed end stores check the chain
        "--from".into(),
        n.saturating_sub(1).max(1).to_string(),
        "-o".into(),
        out.to_string_lossy().into_owned(),
    ]);
    if let Some(bin) = &p.explore_bin {
        argv.extend(["--port-bin".into(), format!("explore={}", bin.display())]);
    }
    let _ = std::fs::create_dir_all(&out);
    let code = sh::run_logged(
        &argv,
        None,
        &[],
        &p.setup.work.join(format!("check-p{n}.log")),
        Duration::from_secs(3600),
    );
    let summary: Value = std::fs::read_to_string(out.join("summary.json"))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    let verdict = summary["verdict"].as_str().unwrap_or("FAILED").to_string();
    let row = summary["chapters"]
        .as_array()
        .and_then(|a| a.last())
        .cloned()
        .unwrap_or(Value::Null);
    line.push_str(&t!(
        "; check-chapters: {verdict} (exit {code:?}): original {}, chain {}, port {}",
        "; check-chapters: {verdict} (exit {code:?}): оригинал {}, цепочка {}, порт {}",
        row["replay"].as_str().unwrap_or("?"),
        row["chain"].as_str().unwrap_or("?"),
        row["ports"].to_string()
    ));
    if verdict == "OK" {
        let keep = p.setup.work.join("found");
        let _ = std::fs::create_dir_all(&keep);
        let _ = std::fs::copy(&file, keep.join(format!("p{n}.json")));
        let end = out.join(format!("p{n}/replay/end-rms"));
        let d = keep.join(format!("p{n}.end-rms"));
        let _ = std::fs::remove_dir_all(&d);
        if end.is_dir() {
            let _ = std::fs::create_dir_all(&d);
            for e in std::fs::read_dir(&end)
                .map_err(|e| e.to_string())?
                .flatten()
            {
                let _ = std::fs::copy(e.path(), d.join(e.file_name()));
            }
        }
    }
    Ok((line, Some(verdict)))
}

/// A playthrough that reaches coverage site `id` (the first path that hit it).
pub fn witness(p: &mut Prepared, queue: &Queue, id: u32) -> Result<PathBuf, String> {
    let w =
        p.st.coverage
            .get(&id)
            .cloned()
            .ok_or(format!("site {id} was never reached"))?;
    let play = path_playthrough(
        p,
        &queue.tools,
        w.node,
        w.tick.max(1),
        &format!("site-{id}"),
    )?;
    let dir = reports_dir(queue, &p.setup.game).join(super::lang::recordings_dir());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let f = dir.join(format!("site-{id}.json"));
    std::fs::write(&f, serde_json::to_string(&play).unwrap_or_default())
        .map_err(|e| e.to_string())?;
    Ok(f)
}

/// The regression set: playthroughs (version 6, from the start stores) that
/// reach the untranslated places the game really runs, and the paths of the
/// cells that brought the most new code; each replays on its own
/// (`arlecchino replay`, `port-check`, a `j2me-check` corpus entry).
fn regress_records(p: &mut Prepared, queue: &Queue, rep: &Path) -> Result<usize, String> {
    let dir = rep.join(super::lang::recordings_dir());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut n = 0;
    let todo: Vec<u32> = p
        .sites
        .iter()
        .filter(|s| s.todo && p.st.coverage.contains_key(&s.id))
        .map(|s| s.id)
        .collect();
    for id in todo.into_iter().take(20) {
        if !dir.join(format!("site-{id}.json")).exists() && witness(p, queue, id).is_ok() {
            n += 1;
        }
    }
    let mut top: Vec<(u32, String, Option<u64>, i32)> =
        p.st.cells
            .values()
            .filter(|c| c.cov_new > 0)
            .map(|c| (c.cov_new, c.key.clone(), c.node, c.tick))
            .collect();
    top.sort_by_key(|t| std::cmp::Reverse(t.0));
    for (i, (_, _, node, tick)) in top.into_iter().take(5).enumerate() {
        let f = dir.join(format!("cov-top{}.json", i + 1));
        if let Ok(play) =
            path_playthrough(p, &queue.tools, node, tick, &format!("cov-top{}", i + 1))
        {
            let _ = std::fs::write(&f, serde_json::to_string(&play).unwrap_or_default());
            n += 1;
        }
    }
    Ok(n)
}

// ─────────────────────────────────────────────────────────────────────────────
// Status and the service
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct GameTurns {
    factor: f64,
    turns: u64,
    done: bool,
    last_cells: usize,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ServiceState {
    next: usize,
    games: std::collections::BTreeMap<String, GameTurns>,
}

fn service_state_file() -> PathBuf {
    expand("~/build/autoplay/service.json")
}

fn status(queue: &Queue, game: Option<&Path>) -> Result<(), String> {
    let games: Vec<PathBuf> = match game {
        Some(g) => vec![g.to_path_buf()],
        None => queue
            .games
            .iter()
            .filter_map(|e| e.config.as_ref().map(|c| expand(c)))
            .collect(),
    };
    for g in games {
        let game = Game::load(&g)?;
        let st = State::load(&expand(&game.work).join("state.json")).unwrap_or_default();
        println!(
            "{}: rounds {} cells {} best {:.0} coverage {} finale {}",
            game.name,
            st.rounds,
            st.cells.len(),
            st.best_score,
            st.coverage.len(),
            if st.finale.is_some() { "FOUND" } else { "no" }
        );
    }
    for e in &queue.games {
        if let (Some(n), Some(s)) = (&e.name, &e.skip) {
            println!("{n}: skipped — {s}");
        }
    }
    Ok(())
}

/// The service: the games of the queue in turns, forever (until SIGTERM).
fn service(queue0: &Queue, qpath: &Path, once: bool) -> Result<(), String> {
    let sf = service_state_file();
    let mut ss: ServiceState = std::fs::read_to_string(&sf)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    while !stopping() {
        let queue = Queue::load(qpath).unwrap_or_else(|_| queue0.clone());
        if queue.service.mains_only && !on_mains() {
            println!("autoplay service: on battery, waiting");
            sleep_unless_stopped(Duration::from_secs(120));
            continue;
        }
        let playable: Vec<PathBuf> = queue
            .games
            .iter()
            .filter(|e| e.skip.is_none())
            .filter_map(|e| e.config.as_ref().map(|c| expand(c)))
            .collect();
        for e in queue.games.iter().filter(|e| e.skip.is_some()) {
            let name = e.name.clone().unwrap_or_default();
            let dir = expand(&queue.service.reports).join(&name);
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(
                dir.join(super::lang::progress_md()),
                t!(
                    "# Autoplay: {name}\n\nSkipped: {}.\n",
                    "# Автоигрок: {name}\n\nПропущена: {}.\n",
                    e.skip.as_deref().unwrap_or("")
                ),
            );
        }
        let mut games = vec![];
        for g in &playable {
            match Game::load(g) {
                Ok(game) => games.push(game),
                Err(e) => eprintln!("autoplay service: {e}"),
            }
        }
        let open: Vec<usize> = (0..games.len())
            .filter(|&i| !ss.games.get(&games[i].name).is_some_and(|t| t.done))
            .collect();
        if open.is_empty() {
            println!("autoplay service: every game of the queue is done");
            if once {
                break;
            }
            sleep_unless_stopped(Duration::from_secs(3600));
            continue;
        }
        let pick = open[ss.next % open.len()];
        ss.next = ss.next.wrapping_add(1);
        let game = &games[pick];
        let gt = ss
            .games
            .entry(game.name.clone())
            .or_insert(GameTurns {
                factor: 1.0,
                ..Default::default()
            })
            .clone();
        let budget = Duration::from_secs(
            (queue.service.turn_minutes as f64 * gt.factor.max(1.0) * 60.0) as u64,
        );
        println!(
            "autoplay service: {} for {} min",
            game.name,
            budget.as_secs() / 60
        );
        let before = State::load(&expand(&game.work).join("state.json"))
            .map(|s| s.cells.len())
            .unwrap_or(0);
        let r = turn(game, &queue, budget, u64::MAX);
        let st = State::load(&expand(&game.work).join("state.json")).unwrap_or_default();
        let e = ss.games.get_mut(&game.name).unwrap();
        e.turns += 1;
        match r {
            Ok(_) => {
                let stuck_min = explore::now_unix().saturating_sub(st.last_new_unix) / 60;
                e.factor = if stuck_min >= queue.service.stuck_minutes || st.cells.len() == before {
                    (e.factor * queue.service.stuck_budget_factor).min(8.0)
                } else {
                    1.0
                };
                e.done = st.finale.is_some() && game.goal == "finale";
                e.last_cells = st.cells.len();
            }
            Err(err) => {
                eprintln!("autoplay service: {}: {err}", game.name);
                e.factor = (e.factor * 2.0).min(8.0);
            }
        }
        let _ = std::fs::create_dir_all(sf.parent().unwrap());
        let _ = std::fs::write(&sf, serde_json::to_string_pretty(&ss).unwrap_or_default());
        if once {
            break;
        }
    }
    Ok(())
}

fn sleep_unless_stopped(d: Duration) {
    let t = Instant::now();
    while t.elapsed() < d && !stopping() {
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// The unit text of the service.
pub fn unit_text(bin: &Path, qpath: &Path) -> String {
    format!(
        "[Unit]
Description=Brighella autoplay: plays the J2ME games of the queue to their end
After=default.target

[Service]
Type=simple
# the slice of the heavy work: low CPU/IO weight, and rexon-build-awake keeps
# the laptop awake while it is busy (on mains only)
Slice=rexon-build.slice
Nice=15
CPUWeight=10
IOWeight=10
MemoryHigh=3G
MemoryMax=4G
Environment=PULSE_SERVER=none ALSA_CONFIG_PATH=/dev/null SDL_AUDIODRIVER=dummy
ExecStart={} autoplay service --queue {}
Restart=on-failure
RestartSec=300
KillSignal=SIGTERM
TimeoutStopSec=120

[Install]
WantedBy=default.target
",
        bin.display(),
        qpath.display()
    )
}

/// Installs the binary as `~/.local/bin/brighella-autoplay` and the unit
/// (not enabled, not started).
fn install_service(qpath: &Path) -> Result<(), String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let bin = expand("~/.local/bin/brighella-autoplay");
    std::fs::copy(&me, &bin).map_err(|e| format!("{}: {e}", bin.display()))?;
    let unit = expand("~/.config/systemd/user/brighella-autoplay.service");
    std::fs::write(&unit, unit_text(&bin, qpath))
        .map_err(|e| format!("{}: {e}", unit.display()))?;
    let _ = std::process::Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .status();
    println!("installed {} and {}", bin.display(), unit.display());
    println!(
        "start now and at every login: systemctl --user enable --now brighella-autoplay.service"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_runs_the_service_in_the_heavy_slice() {
        let t = unit_text(Path::new("/b"), Path::new("/q.toml"));
        assert!(t.contains("ExecStart=/b autoplay service --queue /q.toml"));
        assert!(t.contains("Slice=rexon-build.slice"));
        assert!(t.contains("Restart=on-failure"));
    }

    #[test]
    fn frames_are_run_length() {
        let h: Vec<String> = ["a", "a", "b", "b", "a"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            frames_json(&h),
            json!([{"tick": 0, "sha256": "a"}, {"tick": 2, "sha256": "b"}, {"tick": 4, "sha256": "a"}])
        );
    }
}

#[cfg(test)]
mod observer_tests {
    #[test]
    fn observer_names_are_found_in_expressions() {
        assert_eq!(super::observer_names_in("n.g:B == 1"), vec!["n.g:B"]);
        assert_eq!(super::observer_names_in("sum: a.b:I / 2"), vec!["a.b:I"]);
        assert!(super::observer_names_in("game_progress::K[0]").is_empty());
    }
}
