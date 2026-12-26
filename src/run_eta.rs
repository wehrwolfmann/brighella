//! `brighella run-eta` — how long the scenarios of the robot take, from the
//! folders of earlier runs, and when a run that is going now will end.
//!
//! A run's folder holds a folder per scenario (`OUT/NAME/`, `NAME` may be
//! `group/name` as `--all` writes it) with `journal.txt`, whose lines start
//! with the scenario's own clock (`[  845.2s] …`), and `report.txt`, written
//! when the scenario is over. The last stamp of a finished scenario's journal
//! is its length (the start of the stand before the first line is not in it:
//! about a second). A scenario that is not over (no `report.txt`) is not
//! counted; a skipped one (`SKIPPED:`) counts with its few tenths of a
//! second, since the next run will most likely skip it again.
//!
//! `--history DIR…` names run folders (a folder with `out/` in it, or the
//! `out/` itself); `--live RUN.LOG` is the output of a `--all` run that is
//! going (`[15/224] NAME`, then `PASS NAME` / `FAIL NAME` / …): the run's own
//! finished scenarios count as history too. The forecast is the sum of the
//! medians of the scenarios still to come (those in history whose names sort
//! after the current one, as `--all` goes in name order; `--scenarios DIR`
//! names them exactly from the scenario files), a scenario never seen before
//! counted at the median of all, plus what the current one usually has left.
//! It is an estimate and says so: how many scenarios had no history, and the
//! worst case if each takes the longest time it ever took.
//!
//! Reading only.

use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

const USAGE: &str = "usage: brighella run-eta [--history DIR…] [--live RUN.LOG] [--live-out DIR] [--scenarios DIR]\n                \
[--slow SECS] [--table] [--json]";

static STAMP: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^\[\s*([0-9]+(?:\.[0-9]+)?)s\] ?(.*)$").unwrap());
static STARTED: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^\[([0-9]+)/([0-9]+)\] (\S.*)$").unwrap());

/// One finished scenario of one run.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Take {
    /// The run folder it is from.
    pub run: String,
    pub secs: f64,
    pub skipped: bool,
    /// Its word in that run's `run.log` (PASS, FAIL, …), when there is one.
    pub outcome: Option<String>,
}

/// What a journal says: its last stamp and whether the scenario skipped.
pub fn read_journal(text: &str) -> Option<(f64, bool)> {
    let mut last = None;
    let mut skipped = false;
    for l in text.lines() {
        if let Some(c) = STAMP.captures(l) {
            last = c[1].parse::<f64>().ok().or(last);
            if c[2].starts_with("SKIPPED:") {
                skipped = true;
            }
        }
    }
    last.map(|s| (s, skipped))
}

/// What the output of a `--all` run says so far.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct RunLog {
    /// The `N` of `[i/N]`.
    pub total: Option<usize>,
    /// Every scenario started, in order.
    pub started: Vec<String>,
    /// The word each finished one ended with.
    pub outcomes: BTreeMap<String, String>,
    /// The summary (`== All scenarios ==`) is there: the run is over.
    pub over: bool,
}

/// Every word `--all` can end a scenario with (as `scenario::outcome_word`).
fn outcome_words() -> Vec<&'static str> {
    [0, 1, 2, 3, 4, crate::scenario::SKIPPED_CODE, 255]
        .into_iter()
        .map(crate::scenario::outcome_word)
        .collect()
}

pub fn read_run_log(text: &str) -> RunLog {
    let words = outcome_words();
    let mut r = RunLog::default();
    for l in text.lines() {
        if let Some(c) = STARTED.captures(l) {
            r.total = c[2].parse().ok().or(r.total);
            r.started.push(c[3].trim_end().to_string());
            continue;
        }
        if l.trim() == "== All scenarios ==" {
            r.over = true;
            continue;
        }
        // `      WORD NAME`: the word is one of a known few, the name is the
        // rest of the line, and it must be a scenario that was started
        let t = l.trim_start();
        if l.len() == t.len() {
            continue;
        }
        for w in &words {
            if let Some(name) = t.strip_prefix(w).and_then(|n| n.strip_prefix(' ')) {
                let name = name.trim_end();
                if r.started.iter().any(|s| s == name) {
                    r.outcomes.insert(name.to_string(), w.to_string());
                }
                break;
            }
        }
    }
    r
}

/// The folder whose subfolders are the scenarios: `DIR/out` when there is
/// one, `DIR` otherwise.
pub fn out_of(dir: &Path) -> PathBuf {
    let o = dir.join("out");
    if o.is_dir() {
        o
    } else {
        dir.to_path_buf()
    }
}

/// Everything read from the run folders.
#[derive(Serialize, Debug, Default)]
pub struct History {
    pub runs: Vec<String>,
    pub takes: BTreeMap<String, Vec<Take>>,
    /// What was not read, and why (a symlink not followed, a folder that
    /// could not be listed, a journal with no stamp).
    pub notes: Vec<String>,
}

impl History {
    /// Adds the finished scenarios of one run folder. A folder already read
    /// (the same real path) is not read twice.
    pub fn add_run(&mut self, dir: &Path) -> Result<(), String> {
        let out = out_of(dir);
        let real = std::fs::canonicalize(&out).map_err(|e| format!("{}: {e}", out.display()))?;
        let key = real.display().to_string();
        if self.runs.contains(&key) {
            return Ok(());
        }
        self.runs.push(key.clone());
        // the words of its run.log, if it has one beside out/
        let words = match std::fs::read_to_string(real.parent().unwrap_or(&real).join("run.log")) {
            Ok(t) => read_run_log(&t).outcomes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                self.notes.push(format!("{key}/../run.log: {e}"));
                BTreeMap::new()
            }
        };
        // a scenario folder is at most two levels down (`group/name`); one
        // more for safety
        let mut stack = vec![(real.clone(), 0usize)];
        while let Some((d, depth)) = stack.pop() {
            let journal = d.join("journal.txt");
            if journal.is_file() {
                let name = d
                    .strip_prefix(&real)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if !d.join("report.txt").is_file() {
                    // not over (running now, or cut off): no length to learn
                    continue;
                }
                match std::fs::read_to_string(&journal) {
                    Ok(t) => match read_journal(&t) {
                        Some((secs, skipped)) => {
                            let outcome = words.get(&name).cloned();
                            self.takes.entry(name).or_default().push(Take {
                                run: key.clone(),
                                secs,
                                skipped,
                                outcome,
                            });
                        }
                        None => self
                            .notes
                            .push(format!("{}: no time stamp", journal.display())),
                    },
                    Err(e) => self.notes.push(format!("{}: {e}", journal.display())),
                }
                continue;
            }
            if depth >= 3 {
                continue;
            }
            let rd = match std::fs::read_dir(&d) {
                Ok(rd) => rd,
                Err(e) => {
                    self.notes.push(format!("{}: {e}", d.display()));
                    continue;
                }
            };
            for e in rd {
                let e = match e {
                    Ok(e) => e,
                    Err(err) => {
                        self.notes.push(format!("{}: {err}", d.display()));
                        continue;
                    }
                };
                match e.file_type() {
                    Ok(t) if t.is_dir() => stack.push((e.path(), depth + 1)),
                    Ok(t) if t.is_symlink() => self
                        .notes
                        .push(format!("{}: a symlink, not followed", e.path().display())),
                    Ok(_) => {}
                    Err(err) => self.notes.push(format!("{}: {err}", e.path().display())),
                }
            }
        }
        Ok(())
    }
}

/// The lengths of one scenario over every run that has it.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Stat {
    pub name: String,
    pub runs: usize,
    pub median: f64,
    pub max: f64,
    pub min: f64,
    pub skipped: usize,
    /// Takes whose run.log word was not PASS or SKIPPED.
    pub failed: usize,
}

pub fn median(v: &[f64]) -> Option<f64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_by(f64::total_cmp);
    let n = s.len();
    Some(if n % 2 == 1 {
        s[n / 2]
    } else {
        (s[n / 2 - 1] + s[n / 2]) / 2.0
    })
}

/// One row per scenario, the slowest (by median) first.
pub fn stats(h: &History) -> Vec<Stat> {
    let mut v: Vec<Stat> = h
        .takes
        .iter()
        .filter(|(_, t)| !t.is_empty())
        .map(|(name, t)| {
            let secs: Vec<f64> = t.iter().map(|x| x.secs).collect();
            Stat {
                name: name.clone(),
                runs: t.len(),
                median: median(&secs).unwrap_or(0.0),
                max: secs.iter().copied().fold(f64::MIN, f64::max),
                min: secs.iter().copied().fold(f64::MAX, f64::min),
                skipped: t.iter().filter(|x| x.skipped).count(),
                failed: t
                    .iter()
                    .filter(|x| {
                        x.outcome
                            .as_deref()
                            .is_some_and(|o| o != "PASS" && !o.starts_with("SKIPPED"))
                    })
                    .count(),
            }
        })
        .collect();
    v.sort_by(|a, b| b.median.total_cmp(&a.median).then(a.name.cmp(&b.name)));
    v
}

/// The current scenario of a run that is going.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Current {
    pub name: String,
    /// How long it has been running; `None` when its journal is not there
    /// yet (then nothing of it counts as done).
    pub elapsed: Option<f64>,
    pub median: Option<f64>,
    pub max: Option<f64>,
}

/// A scenario still to come and what it is counted at.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Left {
    /// `None`: a place `[i/N]` says is there whose name no history has.
    pub name: Option<String>,
    pub median: f64,
    pub max: f64,
    pub known: bool,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Forecast {
    pub done: usize,
    pub total: Option<usize>,
    pub over: bool,
    pub current: Option<Current>,
    pub left: Vec<Left>,
    /// The median of all scenario medians: the guess for an unknown one.
    pub unknown_guess: Option<f64>,
    /// Seconds still to go if each takes its median / its longest time.
    pub secs: Option<f64>,
    pub worst_secs: Option<f64>,
    /// How the names of the scenarios to come were found.
    pub names_from: String,
    pub notes: Vec<String>,
}

fn sort_key(name: &str) -> String {
    format!("{name}.toml")
}

/// The forecast for a run whose output is `log`, with `elapsed` of its
/// current scenario and the names of all its scenarios if they are known.
pub fn forecast(
    log: &RunLog,
    stats: &[Stat],
    elapsed: Option<f64>,
    all_names: Option<&[String]>,
) -> Forecast {
    let by: BTreeMap<&str, &Stat> = stats.iter().map(|s| (s.name.as_str(), s)).collect();
    let medians: Vec<f64> = stats.iter().map(|s| s.median).collect();
    let guess = median(&medians);
    // the worst case of an unknown one: the median of the longest times (the
    // longest of all would let one 20-minute scenario price every newcomer)
    let maxes: Vec<f64> = stats.iter().map(|s| s.max).collect();
    let guess_max = median(&maxes);
    let mut notes = Vec::new();
    let done = log.outcomes.len();
    let current = log
        .started
        .last()
        .filter(|n| !log.outcomes.contains_key(*n) && !log.over)
        .map(|n| Current {
            name: n.clone(),
            elapsed,
            median: by.get(n.as_str()).map(|s| s.median),
            max: by.get(n.as_str()).map(|s| s.max),
        });
    let seen: BTreeSet<&str> = log.started.iter().map(String::as_str).collect();
    // how many places are still to come after the current one
    let to_come = log.total.map(|t| t.saturating_sub(log.started.len()));
    let after = log.started.last().map(|n| sort_key(n)).unwrap_or_default();
    let (mut names, names_from): (Vec<String>, String) = match all_names {
        Some(all) => (
            all.iter()
                .filter(|n| !seen.contains(n.as_str()))
                .cloned()
                .collect(),
            "the scenario files".into(),
        ),
        None => (
            stats
                .iter()
                .map(|s| s.name.clone())
                .filter(|n| !seen.contains(n.as_str()) && sort_key(n) > after)
                .collect(),
            "earlier runs (names after the current one)".into(),
        ),
    };
    names.sort_by_key(|n| sort_key(n));
    if let Some(k) = to_come {
        if names.len() > k {
            notes.push(format!(
                "{} names from {names_from} for {k} places left: counted the first {k} in name order (the others are not in this run)",
                names.len()
            ));
            names.truncate(k);
        }
    }
    let mut left: Vec<Left> = Vec::new();
    for n in names {
        match by.get(n.as_str()) {
            Some(s) => left.push(Left {
                name: Some(n),
                median: s.median,
                max: s.max,
                known: true,
            }),
            None => left.push(Left {
                name: Some(n),
                median: guess.unwrap_or(0.0),
                max: guess_max.unwrap_or(0.0),
                known: false,
            }),
        }
    }
    if let Some(k) = to_come {
        for _ in left.len()..k {
            left.push(Left {
                name: None,
                median: guess.unwrap_or(0.0),
                max: guess_max.unwrap_or(0.0),
                known: false,
            });
        }
    } else if !log.over {
        notes.push(
            "run.log gives no total ([i/N]): only the scenarios earlier runs know are counted"
                .into(),
        );
    }
    let (mut secs, mut worst) = (None, None);
    if guess.is_some() || left.iter().all(|l| l.known) {
        let mut s: f64 = left.iter().map(|l| l.median).sum();
        let mut w: f64 = left.iter().map(|l| l.max).sum();
        if let Some(c) = &current {
            let m = c.median.or(guess).unwrap_or(0.0);
            let mx = c.max.or(guess_max).unwrap_or(0.0);
            let e = c.elapsed.unwrap_or(0.0);
            s += (m - e).max(0.0);
            w += (mx - e).max(0.0);
            if c.elapsed.is_none() {
                notes.push(format!("{}: no journal yet, counted whole", c.name));
            }
            if c.max.is_some_and(|mx| e > mx) {
                notes.push(format!(
                    "{} runs longer than it ever did ({} > {}): counted as ending now",
                    c.name,
                    dur(e),
                    dur(mx)
                ));
            }
        }
        secs = Some(s);
        worst = Some(w);
    } else {
        notes.push("no earlier run: nothing to estimate from".into());
    }
    Forecast {
        done,
        total: log.total,
        over: log.over,
        current,
        left,
        unknown_guess: guess,
        secs,
        worst_secs: worst,
        names_from,
        notes,
    }
}

/// `1 h 05 min`, `12 min 30 s`, `45 s`.
pub fn dur(secs: f64) -> String {
    let s = secs.round() as u64;
    if s >= 3600 {
        format!("{} h {:02} min", s / 3600, (s % 3600 + 30) / 60)
    } else if s >= 60 {
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        format!("{secs:.1} s")
    }
}

/// Local `HH:MM` (with `+N d` past midnight) `secs` from now.
pub fn local_at(secs: f64) -> String {
    // SAFETY: time(NULL) and localtime_r into zeroed structs.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let then = now + secs.round() as libc::time_t;
        let mut a: libc::tm = std::mem::zeroed();
        let mut b: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut a).is_null() || libc::localtime_r(&then, &mut b).is_null() {
            return "??:??".into();
        }
        let days = (then / 86400) - (now / 86400);
        let plus = if b.tm_yday != a.tm_yday || days > 0 {
            let d = if b.tm_year == a.tm_year {
                b.tm_yday - a.tm_yday
            } else {
                days as i32
            };
            format!(" (+{d} d)")
        } else {
            String::new()
        };
        format!("{:02}:{:02}{plus}", b.tm_hour, b.tm_min)
    }
}

/// How long the scenario whose journal is `journal` has been running: since
/// the file was made; its last stamp when the file system keeps no birth
/// time; `None` when there is no journal.
pub fn running_for(journal: &Path) -> Option<f64> {
    let meta = std::fs::metadata(journal).ok()?;
    if let Ok(born) = meta.created() {
        if let Ok(d) = std::time::SystemTime::now().duration_since(born) {
            return Some(d.as_secs_f64());
        }
    }
    let text = std::fs::read_to_string(journal).ok()?;
    read_journal(&text).map(|(s, _)| s)
}

/// The scenario names in a scenario folder (and one level down), as `--all`
/// names them.
pub fn scenario_names(dir: &Path) -> Result<Vec<String>, String> {
    let mut v = Vec::new();
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for e in rd {
        let e = e.map_err(|e| format!("{}: {e}", dir.display()))?;
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        // as `--all` does: a folder (or a link to one) is a group
        if e.path().is_dir() {
            let sub = std::fs::read_dir(e.path())
                .map_err(|err| format!("{}: {err}", e.path().display()))?;
            for f in sub {
                let f = f.map_err(|err| format!("{}: {err}", e.path().display()))?;
                if f.path().is_file() {
                    v.push(format!("{name}/{}", f.file_name().to_string_lossy()));
                }
            }
        } else {
            v.push(name);
        }
    }
    Ok(crate::scenario::scenario_files(v)
        .into_iter()
        .map(|n| n.trim_end_matches(".toml").to_string())
        .collect())
}

#[derive(Serialize, Debug)]
pub struct Report {
    pub history: Vec<String>,
    pub stats: Vec<Stat>,
    pub slow_secs: f64,
    pub slow: Vec<String>,
    pub live: Option<String>,
    pub forecast: Option<Forecast>,
    pub notes: Vec<String>,
}

pub fn render(r: &Report, table: bool) -> String {
    let mut o = format!(
        "run-eta: {} scenarios from {} run folders\n",
        r.stats.len(),
        r.history.len()
    );
    if table || r.forecast.is_none() {
        o.push_str(&format!(
            "  {:>10} {:>10} {:>4} {:>4} {:>4}  scenario\n",
            "median", "max", "runs", "skip", "fail"
        ));
        for s in &r.stats {
            o.push_str(&format!(
                "  {:>10} {:>10} {:>4} {:>4} {:>4}  {}\n",
                dur(s.median),
                dur(s.max),
                s.runs,
                s.skipped,
                s.failed,
                s.name
            ));
        }
    }
    let slow: Vec<&Stat> = r
        .stats
        .iter()
        .filter(|s| r.slow.contains(&s.name))
        .collect();
    o.push_str(&format!(
        "slow (median or max over {}): {}\n",
        dur(r.slow_secs),
        slow.len()
    ));
    for s in &slow {
        o.push_str(&format!(
            "  {}  median {}, max {} ({} runs)\n",
            s.name,
            dur(s.median),
            dur(s.max),
            s.runs
        ));
    }
    if let (Some(f), Some(live)) = (&r.forecast, &r.live) {
        o.push_str(&format!("\nlive run: {live}\n"));
        let total = f.total.map_or("?".to_string(), |t| t.to_string());
        if f.over {
            o.push_str(&format!(
                "  the run is over: {} of {total} scenarios ended\n",
                f.done
            ));
        } else {
            o.push_str(&format!("  {} of {total} scenarios ended\n", f.done));
            if let Some(c) = &f.current {
                let usual = match (c.median, c.max) {
                    (Some(m), Some(x)) => format!("usually {}, at most {}", dur(m), dur(x)),
                    _ => "never seen before".into(),
                };
                let el = c
                    .elapsed
                    .map_or("not started yet".into(), |e| format!("running {}", dur(e)));
                o.push_str(&format!("  now: {} ({el}; {usual})\n", c.name));
            }
            let known = f.left.iter().filter(|l| l.known).count();
            let unknown = f.left.len() - known;
            o.push_str(&format!(
                "  to come after it: {} — {known} with history (from {}), {unknown} without{}\n",
                f.left.len(),
                f.names_from,
                match f.unknown_guess {
                    Some(g) if unknown > 0 =>
                        format!(" (each counted at {}, the median of all)", dur(g)),
                    _ => String::new(),
                }
            ));
            let mut longest: Vec<&Left> = f.left.iter().filter(|l| l.known).collect();
            longest.sort_by(|a, b| b.median.total_cmp(&a.median));
            let shown = longest.len().min(5);
            if shown > 0 {
                o.push_str(&format!("  the longest of them ({shown} of {known}):\n"));
                for l in &longest[..shown] {
                    o.push_str(&format!(
                        "    {}  median {}, max {}\n",
                        l.name.as_deref().unwrap_or("?"),
                        dur(l.median),
                        dur(l.max)
                    ));
                }
            }
            match (f.secs, f.worst_secs) {
                (Some(s), Some(w)) => o.push_str(&format!(
                    "  estimate: about {} more, done about {}; if every one takes its longest time: {}, about {}\n",
                    dur(s),
                    local_at(s),
                    dur(w),
                    local_at(w)
                )),
                _ => o.push_str("  estimate: none\n"),
            }
            o.push_str(
                "  how sure: sums of medians from earlier runs; a scenario on the network or a VM can take several times its median (see max), and a few seconds of each start are not in the journals\n",
            );
        }
        for n in &f.notes {
            o.push_str(&format!("  note: {n}\n"));
        }
    }
    for n in &r.notes {
        o.push_str(&format!("  ! {n}\n"));
    }
    o
}

pub fn main(args: &[String]) -> i32 {
    let mut history: Vec<PathBuf> = Vec::new();
    let mut live: Option<PathBuf> = None;
    let mut live_out: Option<PathBuf> = None;
    let mut scenarios: Option<PathBuf> = None;
    let mut slow = 120.0f64;
    let (mut json, mut table) = (false, false);
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let value = |i: usize| args.get(i + 1).cloned();
        match a {
            "--history" => {
                let mut n = 0;
                while let Some(v) = args.get(i + 1).filter(|v| !v.starts_with("--")) {
                    history.push(PathBuf::from(v));
                    i += 1;
                    n += 1;
                }
                if n == 0 {
                    eprintln!("brighella run-eta: --history needs a folder\n{USAGE}");
                    return 2;
                }
            }
            "--live" | "--live-out" | "--scenarios" | "--slow" => {
                let Some(v) = value(i) else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                i += 1;
                match a {
                    "--live" => live = Some(PathBuf::from(v)),
                    "--live-out" => live_out = Some(PathBuf::from(v)),
                    "--scenarios" => scenarios = Some(PathBuf::from(v)),
                    _ => match v.parse::<f64>() {
                        Ok(s) if s >= 0.0 => slow = s,
                        _ => {
                            eprintln!("brighella run-eta: --slow {v}: not a number of seconds");
                            return 2;
                        }
                    },
                }
            }
            "--json" => json = true,
            "--table" => table = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("brighella run-eta: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
        i += 1;
    }
    if history.is_empty() && live.is_none() {
        eprintln!("brighella run-eta: give --history DIR… and/or --live RUN.LOG\n{USAGE}");
        return 2;
    }
    let mut h = History::default();
    let mut errors = Vec::new();
    // the live run's own out folder: its finished scenarios are history too
    let live_dir = live.as_ref().map(|l| {
        live_out.clone().unwrap_or_else(|| {
            l.parent()
                .map(|p| {
                    if p.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        p
                    }
                })
                .unwrap_or(Path::new("."))
                .join("out")
        })
    });
    for d in history.iter().chain(live_dir.iter()) {
        if let Err(e) = h.add_run(d) {
            errors.push(e);
        }
    }
    let st = stats(&h);
    let slow_names = st
        .iter()
        .filter(|s| s.median > slow || s.max > slow)
        .map(|s| s.name.clone())
        .collect();
    let mut fc = None;
    if let Some(l) = &live {
        let text = match std::fs::read_to_string(l) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("brighella run-eta: {}: {e}", l.display());
                return 1;
            }
        };
        let log = read_run_log(&text);
        let names = match &scenarios {
            Some(d) => match scenario_names(d) {
                Ok(v) => Some(v),
                Err(e) => {
                    eprintln!("brighella run-eta: {e}");
                    return 1;
                }
            },
            None => None,
        };
        let elapsed = match (log.started.last(), &live_dir) {
            (Some(n), Some(d)) => running_for(&out_of(d).join(n).join("journal.txt")),
            _ => None,
        };
        fc = Some(forecast(&log, &st, elapsed, names.as_deref()));
    }
    let mut notes = h.notes.clone();
    notes.extend(errors.iter().cloned());
    let r = Report {
        history: h.runs.clone(),
        stats: st,
        slow_secs: slow,
        slow: slow_names,
        live: live.map(|l| l.display().to_string()),
        forecast: fc,
        notes,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
    } else {
        print!("{}", render(&r, table));
    }
    if errors.is_empty() {
        0
    } else {
        1
    }
}
