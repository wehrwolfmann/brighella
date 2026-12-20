//! `j2me-check --suite`: the checks of Arlecchino's runtimes that are not a
//! game's port — each a `[[suite]]` of the corpus file, repeated by the robot
//! the same way every time instead of by hand:
//!
//! * **cargo-test** — a named test of Arlecchino's source (`cargo test --test
//!   TEST -- FILTER`): a fixture MIDlet run in midp-rt and in its port (the
//!   length of sounds, the player events). Passes when at least one test ran
//!   and passed and none was skipped (a skipped fixture — no Java, no midp-rt —
//!   proves nothing).
//! * **replay-list** — recordings replayed with the midp-rt under test (a list
//!   of `name<TAB>ticks<TAB>playthrough<TAB>jar`, as the MMAPI corpus): a change
//!   of the runtime must leave every recording replaying. A recording that
//!   fails is replayed again with a baseline midp-rt (the main branch's): one
//!   that fails there too is an old failure (a stalled recording), only a new
//!   one is a divergence.
//! * **wine-media** — the Windows build under Wine (a private prefix): `media
//!   selftest` must pass through the DLLs next to `arlecchino.exe`, and `media
//!   convert` of every sample must give the same WAV bytes as the Linux build.
//!
//! * **command** — any command (`argv`, after `setup` commands) with what it
//!   must give: an exit code, lines that must and must not be in its output,
//!   and numbers read from the output with their bounds (`[[suite.metric]]`:
//!   the share of named fields, the frames matched — a number that falls is
//!   a regression).
//! * **midp-rt-fresh** — the reference midp-rt is the current build of
//!   Arlecchino's tree: the same bytes as `midp-rt/build/midp-rt.jar`, and
//!   that build no older than its sources.
//!
//! **A check that cannot fail proves nothing.** Every suite can carry
//! `[[suite.control]]`s: the same check on a spoiled input (a stale runtime, a
//! changed hash, a missing DLL), which must come out FAILED — for the reason
//! named in `because` — or the check is BLIND. A replay-list spoils one frame
//! hash of its first recording that replays and requires the replay to fail;
//! a wine-media run hides the DLLs next to `arlecchino.exe` and requires the
//! self-test to fail. A control that is not caught is a failure of the suite.
//!
//! Every run is silent (null ALSA device, no audio server) and has the step's
//! time limit; Wine's own server is waited for (`wineserver -w`), never killed.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::j2me::{expand, quiet_env, Config, Runner, StepEnd};

/// A `[[suite]]` of the corpus file.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    pub name: String,
    /// `cargo-test`, `replay-list`, `wine-media`, `command` or `midp-rt-fresh`.
    pub kind: String,
    /// The tools of this suite, instead of `[tools]` (a checkout under test).
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub midp_rt: Option<String>,
    #[serde(default)]
    pub arlecchino: Option<String>,
    /// cargo-test: the test target (`--test`) and the name filter.
    #[serde(default)]
    pub test: Option<String>,
    #[serde(default)]
    pub filter: Option<String>,
    /// replay-list: the list file, the baseline midp-rt, the longest recording.
    #[serde(default)]
    pub list: Option<String>,
    #[serde(default)]
    pub baseline_midp_rt: Option<String>,
    #[serde(default)]
    pub max_ticks: Option<u64>,
    /// wine-media: `arlecchino.exe` (its DLLs next to it), the Wine prefix, the
    /// sounds to convert.
    #[serde(default)]
    pub exe: Option<String>,
    #[serde(default)]
    pub prefix: Option<String>,
    #[serde(default)]
    pub samples: Vec<String>,
    /// cargo-test: the package (`-p`); `test = "lib"` runs the library's
    /// unit tests (`--lib`).
    #[serde(default)]
    pub package: Option<String>,
    /// command: what runs and what it must give (see [`Probe`]).
    #[serde(default)]
    pub setup: Vec<Vec<String>>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub expect_exit: Option<i32>,
    #[serde(default)]
    pub expect: Vec<String>,
    #[serde(default)]
    pub reject: Vec<String>,
    #[serde(default, rename = "metric")]
    pub metrics: Vec<Metric>,
    /// The step's time limit, seconds (default: `[check] timeout_s`).
    #[serde(default)]
    pub timeout_s: Option<u64>,
    /// replay-list: spoil a recording to prove the replay can fail (default on).
    #[serde(default)]
    pub spoil: Option<bool>,
    /// Negative controls: the check on a spoiled input must fail.
    #[serde(default, rename = "control")]
    pub controls: Vec<Control>,
}

/// A number read from a command's output: the first number after `after`
/// (`%` and spaces skipped), which must stay within `min`..=`max`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Metric {
    pub name: String,
    pub after: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
}

/// A negative control of a suite: the check's own judgement on a spoiled
/// input. It must come out FAILED (and its output must hold every `because`
/// line, so it failed for the right reason) — otherwise the check is blind.
/// A command suite's control runs the suite's `argv` unless it has its own,
/// after its own `setup`, with its `env` on top of the suite's.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub what: String,
    #[serde(default)]
    pub setup: Vec<Vec<String>>,
    #[serde(default)]
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The judgement: the suite's unless given here.
    #[serde(default)]
    pub expect_exit: Option<i32>,
    #[serde(default)]
    pub expect: Vec<String>,
    #[serde(default)]
    pub reject: Vec<String>,
    #[serde(default, rename = "metric")]
    pub metrics: Vec<Metric>,
    #[serde(default)]
    pub because: Vec<String>,
    /// A recording to spoil (one frame hash changed, see [`spoil_recording`]):
    /// the copy is `{spoiled}` in this control's arguments.
    #[serde(default)]
    pub spoil: Option<String>,
    /// The spoiled run must end within this many seconds (a stale runtime is
    /// refused before anything starts).
    #[serde(default)]
    pub within_s: Option<f64>,
}

/// What a run must give: the exit code, lines in its output, numbers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Judge {
    pub exit: i32,
    pub expect: Vec<String>,
    pub reject: Vec<String>,
    pub metrics: Vec<Metric>,
}

/// A metric's reading: its value (None: not in the output) and whether it is
/// within its bounds.
pub fn read_metric(m: &Metric, log: &str) -> (Option<f64>, bool) {
    let v = log.find(&m.after).and_then(|i| {
        let rest = log[i + m.after.len()..].trim_start_matches([' ', '\t', ':', '=']);
        let n: String = rest
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
            .collect();
        n.parse::<f64>().ok()
    });
    let ok = v.is_some_and(|v| m.min.is_none_or(|lo| v >= lo) && m.max.is_none_or(|hi| v <= hi));
    (v, ok)
}

impl Judge {
    /// The verdict on one run: Ok(detail) or Err(the first reason it failed).
    pub fn judge(&self, code: Option<i32>, log: &str) -> Result<String, String> {
        if code != Some(self.exit) {
            return Err(format!("exit {code:?}, wanted {}", self.exit));
        }
        if let Some(e) = self.expect.iter().find(|e| !log.contains(e.as_str())) {
            return Err(format!("no \"{e}\" in the output"));
        }
        if let Some(r) = self.reject.iter().find(|r| log.contains(r.as_str())) {
            return Err(format!("\"{r}\" in the output"));
        }
        let mut got = Vec::new();
        for m in &self.metrics {
            match read_metric(m, log) {
                (Some(v), true) => got.push(format!("{} {v}", m.name)),
                (Some(v), false) => {
                    return Err(format!(
                        "{} {v} out of {}..{}",
                        m.name,
                        m.min.map_or("".into(), |x| x.to_string()),
                        m.max.map_or("".into(), |x| x.to_string())
                    ))
                }
                (None, _) => return Err(format!("{}: no \"{}\" in the output", m.name, m.after)),
            }
        }
        Ok(got.join(", "))
    }
}

/// A control's verdict: caught (the spoiled run failed, for the reason
/// named), or BLIND with why.
pub fn control_verdict(
    judged: &Result<String, String>,
    log: &str,
    because: &[String],
    secs: f64,
    within_s: Option<f64>,
) -> Result<String, String> {
    let why = match judged {
        Ok(_) => return Err("the spoiled input passed the check".into()),
        Err(w) => w.clone(),
    };
    if let Some(b) = because.iter().find(|b| !log.contains(b.as_str())) {
        return Err(format!("failed ({why}) but not because \"{b}\""));
    }
    if let Some(w) = within_s {
        if secs > w {
            return Err(format!("failed only after {secs:.0} s (> {w} s)"));
        }
    }
    Ok(format!("caught — {why}"))
}

/// `{arlecchino}`, `{midp_rt}`, `{source}`, `{jrt}`, `{work}` in an argument,
/// and a leading `~/`.
pub fn subst(arg: &str, vars: &BTreeMap<&str, String>) -> String {
    let mut a = arg.to_string();
    for (k, v) in vars {
        a = a.replace(&format!("{{{k}}}"), v);
    }
    if a.starts_with("~/") {
        a = expand(&a).to_string_lossy().into_owned();
    }
    a
}

/// Spoils one frame hash of a recording (the middle frame of its list): the
/// spoiled copy must not replay. `None`: a recording without frames.
pub fn spoil_recording(text: &str) -> Option<String> {
    let mut v: serde_json::Value = serde_json::from_str(text).ok()?;
    let frames = v.get_mut("frames")?.as_array_mut()?;
    if frames.is_empty() {
        return None;
    }
    let k = frames.len() / 2;
    let h = frames[k].get_mut("sha256")?;
    let old = h.as_str()?.to_string();
    let first = if old.starts_with('0') { "1" } else { "0" };
    *h = serde_json::Value::String(format!("{first}{}", &old[1..]));
    Some(v.to_string())
}

impl Suite {
    pub fn validate(&self) -> Result<(), String> {
        let need = |v: &Option<String>, k: &str| {
            if v.as_deref().unwrap_or("").is_empty() {
                Err(format!("suite {}: {} needs {k}", self.name, self.kind))
            } else {
                Ok(())
            }
        };
        match self.kind.as_str() {
            "cargo-test" => need(&self.test, "test"),
            "replay-list" => need(&self.list, "list"),
            "wine-media" => {
                need(&self.exe, "exe")?;
                need(&self.prefix, "prefix")
            }
            "command" if self.argv.is_empty() => {
                Err(format!("suite {}: command needs argv", self.name))
            }
            "command" => Ok(()),
            "midp-rt-fresh" => Ok(()),
            k => Err(format!(
                "suite {}: unknown kind {k} (cargo-test, replay-list, wine-media, command, midp-rt-fresh)",
                self.name
            )),
        }?;
        match self.controls.iter().find(|c| c.what.is_empty()) {
            Some(_) => Err(format!("suite {}: a control needs what", self.name)),
            None => Ok(()),
        }
    }

    /// What this suite's runs must give.
    pub fn judge(&self) -> Judge {
        Judge {
            exit: self.expect_exit.unwrap_or(0),
            expect: self.expect.clone(),
            reject: self.reject.clone(),
            metrics: self.metrics.clone(),
        }
    }
}

impl Control {
    /// The suite's judgement with this control's own parts in place of it.
    pub fn judge(&self, suite: &Judge) -> Judge {
        Judge {
            exit: self.expect_exit.unwrap_or(suite.exit),
            expect: if self.expect.is_empty() {
                suite.expect.clone()
            } else {
                self.expect.clone()
            },
            reject: if self.reject.is_empty() {
                suite.reject.clone()
            } else {
                self.reject.clone()
            },
            metrics: if self.metrics.is_empty() {
                suite.metrics.clone()
            } else {
                self.metrics.clone()
            },
        }
    }
}

/// What `cargo test` printed: tests passed, failed, and fixtures skipped.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CargoTests {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
}

impl CargoTests {
    pub fn ok(&self) -> bool {
        self.passed > 0 && self.failed == 0 && self.skipped == 0
    }
}

fn count_before(line: &str, word: &str) -> usize {
    line.split(';')
        .filter_map(|p| p.trim().strip_suffix(word))
        .filter_map(|n| n.trim().rsplit(" ").next()?.parse::<usize>().ok())
        .sum()
}

/// Sums the `test result:` lines; a line `SKIP: …` (Arlecchino's tests say so
/// when Java or midp-rt is missing) counts as a skip.
pub fn parse_cargo_test(log: &str) -> CargoTests {
    let mut t = CargoTests::default();
    for l in log.lines() {
        if let Some(r) = l.strip_prefix("test result: ") {
            t.passed += count_before(r, "passed");
            t.failed += count_before(r, "failed");
        } else if l.starts_with("SKIP: ") {
            t.skipped += 1;
        }
    }
    t
}

/// A line of a replay list.
#[derive(Clone, Debug, PartialEq)]
pub struct ListEntry {
    pub name: String,
    pub ticks: u64,
    pub playthrough: String,
    pub jar: String,
}

pub fn parse_list(text: &str) -> Vec<ListEntry> {
    text.lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            Some(ListEntry {
                name: f.first()?.to_string(),
                ticks: f.get(1)?.trim().parse().ok()?,
                playthrough: f.get(2)?.to_string(),
                jar: f.get(3)?.to_string(),
            })
        })
        .collect()
}

/// The verdict of one recording: replays (OK), fails with the baseline too
/// (OLD), fails only with the runtime under test (NEW — a divergence).
pub fn replay_verdict(new: bool, baseline: Option<bool>) -> &'static str {
    match (new, baseline) {
        (true, _) => "OK",
        (false, Some(false)) => "OLD",
        _ => "NEW",
    }
}

/// One line of the summary.
struct Row {
    suite: String,
    what: String,
    verdict: String,
    detail: String,
}

/// Runs the suites (all, or those named); 0 — all passed, 3 — a failure,
/// 1 — nothing ran.
pub fn run(cfg: &Config, only: &[String], out: Option<&Path>) -> Result<i32, String> {
    let suites: Vec<&Suite> = cfg
        .suites
        .iter()
        .filter(|s| only.is_empty() || only.contains(&s.name))
        .collect();
    if suites.is_empty() {
        return Err("no [[suite]] to run (see docs/robot.md, \"Suites\")".into());
    }
    for s in &suites {
        s.validate()?;
    }
    let work = out
        .map(Path::to_path_buf)
        .unwrap_or_else(|| expand(&cfg.check.work).join("suite"));
    std::fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let mut rows = Vec::new();
    for s in suites {
        let dir = work.join(&s.name);
        let _ = std::fs::create_dir_all(&dir);
        let mut env = quiet_env(&work);
        let vars = vars_of(cfg, s, &dir);
        env.extend(s.env.iter().map(|(k, v)| (k.clone(), subst(v, &vars))));
        let r = Runner {
            env,
            timeout: Duration::from_secs(s.timeout_s.unwrap_or(cfg.check.timeout_s)),
        };
        match s.kind.as_str() {
            "cargo-test" => rows.push(cargo_test(cfg, s, &r, &dir)),
            "replay-list" => rows.extend(replay_list(cfg, s, &r, &dir)?),
            "command" => rows.push(command(s, &r, &dir, &vars)),
            "midp-rt-fresh" => rows.extend(midp_rt_fresh(cfg, s, &dir)),
            _ => rows.extend(wine_media(cfg, s, &r, &dir)),
        }
        rows.extend(controls(s, &r, &dir, &vars));
    }
    let mut md = String::from(
        "# j2me-check --suite\n\n| suite | what | verdict | detail |\n|---|---|---|---|\n",
    );
    for row in &rows {
        let _ = writeln!(
            md,
            "| {} | {} | {} | {} |",
            row.suite,
            row.what,
            row.verdict,
            row.detail.replace('|', "\\|")
        );
    }
    let bad = rows
        .iter()
        .filter(|r| !matches!(r.verdict.as_str(), "OK" | "OLD" | "SKIP"))
        .count();
    let caught = rows
        .iter()
        .filter(|r| r.what.starts_with("can-fail: ") && r.verdict == "OK")
        .count();
    let _ = writeln!(
        md,
        "\n{} checks, {} failed; {} negative controls caught",
        rows.len(),
        bad,
        caught
    );
    let path = work.join("summary.md");
    std::fs::write(&path, &md).map_err(|e| format!("{}: {e}", path.display()))?;
    print!("{md}");
    println!("summary: {}", path.display());
    Ok(if rows.is_empty() {
        1
    } else if bad > 0 {
        3
    } else {
        0
    })
}

/// The suite's own tool, else the corpus's.
fn pick(own: &Option<String>, common: &Option<String>) -> Option<String> {
    own.clone().or_else(|| common.clone())
}

fn tool(v: &Option<String>, default: &str) -> String {
    v.as_deref()
        .map(|p| expand(p).to_string_lossy().into_owned())
        .unwrap_or_else(|| default.to_string())
}

fn ended(e: &StepEnd) -> String {
    if e.timed_out {
        format!("timed out after {:.0} s", e.secs)
    } else {
        format!("exit {:?}, {:.0} s", e.code, e.secs)
    }
}

fn cargo_test(cfg: &Config, s: &Suite, r: &Runner, dir: &Path) -> Row {
    let src = tool(&pick(&s.source, &cfg.tools.source), ".");
    let mut argv = vec!["cargo".to_string(), "test".into()];
    if let Some(p) = &s.package {
        argv.extend(["-p".to_string(), p.clone()]);
    }
    match s.test.as_deref().unwrap_or_default() {
        "lib" => argv.push("--lib".into()),
        t => argv.extend(["--test".to_string(), t.to_string()]),
    }
    if let Some(f) = &s.filter {
        argv.extend(["--".to_string(), f.clone()]);
    }
    let mut extra = Vec::new();
    if let Some(t) = &cfg.tools.cargo_target {
        extra.push(("CARGO_TARGET_DIR", expand(t).to_string_lossy().into_owned()));
    }
    let log = dir.join("cargo-test.log");
    let e = r.run(&argv, Some(Path::new(&src)), &extra, &log);
    let t = parse_cargo_test(&std::fs::read_to_string(&log).unwrap_or_default());
    let verdict = if e.ok() && t.ok() { "OK" } else { "FAIL" };
    Row {
        suite: s.name.clone(),
        what: format!(
            "cargo test --test {} {}",
            s.test.as_deref().unwrap_or(""),
            s.filter.as_deref().unwrap_or("")
        ),
        verdict: verdict.into(),
        detail: format!(
            "{} passed, {} failed, {} skipped ({}); {}",
            t.passed,
            t.failed,
            t.skipped,
            ended(&e),
            log.display()
        ),
    }
}

fn replay_list(cfg: &Config, s: &Suite, r: &Runner, dir: &Path) -> Result<Vec<Row>, String> {
    let list = expand(s.list.as_deref().unwrap_or(""));
    let text = std::fs::read_to_string(&list).map_err(|e| format!("{}: {e}", list.display()))?;
    let arl = tool(&pick(&s.arlecchino, &cfg.tools.arlecchino), "arlecchino");
    let new_rt = tool(&pick(&s.midp_rt, &cfg.tools.midp_rt), "");
    let base = s.baseline_midp_rt.as_deref().map(expand);
    let max = s.max_ticks.unwrap_or(20_000);
    let replay = |e: &ListEntry, rt: &str, o: &Path| -> StepEnd {
        let mut argv = vec![
            arl.clone(),
            "replay".into(),
            expand(&e.playthrough).to_string_lossy().into_owned(),
            "--jar".into(),
            expand(&e.jar).to_string_lossy().into_owned(),
            "-o".into(),
            o.to_string_lossy().into_owned(),
            "--tick-timeout-ms".into(),
            "20000".into(),
        ];
        if !rt.is_empty() {
            argv.extend(["--midp-rt".to_string(), rt.to_string()]);
        }
        r.run(&argv, None, &[], &o.with_extension("log"))
    };
    let mut rows = Vec::new();
    let mut spoiled: Option<(ListEntry, PathBuf)> = None;
    for (i, e) in parse_list(&text).iter().enumerate() {
        let row = |verdict: &str, detail: String| Row {
            suite: s.name.clone(),
            what: format!("{} ({} ticks)", e.name, e.ticks),
            verdict: verdict.into(),
            detail,
        };
        if e.ticks > max {
            rows.push(row("SKIP", format!("longer than {max} ticks")));
            continue;
        }
        if !expand(&e.playthrough).is_file() || !expand(&e.jar).is_file() {
            rows.push(row("SKIP", "the recording or the jar is gone".into()));
            continue;
        }
        let o = dir.join(format!("{:03}", i + 1));
        let _ = std::fs::remove_dir_all(&o);
        let _ = std::fs::create_dir_all(&o);
        let n = replay(e, &new_rt, &o.join("new"));
        let b = if n.ok() {
            None
        } else {
            base.as_ref()
                .map(|b| replay(e, &b.to_string_lossy(), &o.join("baseline")).ok())
        };
        let v = replay_verdict(n.ok(), b);
        let detail = if v == "OK" {
            String::new()
        } else {
            format!("{}; {}", ended(&n), o.display())
        };
        if v == "OK" && spoiled.is_none() && s.spoil != Some(false) {
            spoiled = Some((e.clone(), o.clone()));
        }
        rows.push(row(v, detail));
    }
    // the replay can fail: one frame hash of a recording that replayed is
    // spoiled, and the same runtime must refuse the copy
    if s.spoil != Some(false) {
        let what = |name: &str| format!("can-fail: {name} with one frame hash spoiled");
        let mut push = |what: String, ok: bool, detail: String| {
            rows.push(Row {
                suite: s.name.clone(),
                what,
                verdict: if ok { "OK" } else { "BLIND" }.into(),
                detail,
            })
        };
        match spoiled {
            None => push(
                "can-fail: a spoiled recording".into(),
                false,
                "no recording replayed with frames to spoil".into(),
            ),
            Some((e, o)) => {
                let text = std::fs::read_to_string(expand(&e.playthrough)).unwrap_or_default();
                match spoil_recording(&text) {
                    None => push(what(&e.name), false, "the recording has no frames".into()),
                    Some(bad) => {
                        let f = o.join("spoiled.json");
                        let _ = std::fs::write(&f, bad);
                        let spoiled_entry = ListEntry {
                            playthrough: f.to_string_lossy().into_owned(),
                            ..e.clone()
                        };
                        let n = replay(&spoiled_entry, &new_rt, &o.join("spoiled"));
                        push(
                            what(&e.name),
                            !n.ok() && !n.timed_out,
                            format!("{}; {}", ended(&n), o.join("spoiled.log").display()),
                        );
                    }
                }
            }
        }
    }
    Ok(rows)
}

fn wine_media(cfg: &Config, s: &Suite, r: &Runner, dir: &Path) -> Vec<Row> {
    let exe = expand(s.exe.as_deref().unwrap_or(""));
    let prefix = expand(s.prefix.as_deref().unwrap_or(""));
    let _ = std::fs::create_dir_all(&prefix);
    let env = [
        ("WINEPREFIX", prefix.to_string_lossy().into_owned()),
        ("WINEDEBUG", "-all".to_string()),
        ("WINEDLLOVERRIDES", "mscoree,mshtml=".to_string()),
    ];
    let wine = |args: &[String], log: &Path| {
        let mut argv = vec!["wine".to_string(), exe.to_string_lossy().into_owned()];
        argv.extend_from_slice(args);
        r.run(&argv, None, &env, log)
    };
    let row = |what: String, ok: bool, detail: String| Row {
        suite: s.name.clone(),
        what,
        verdict: if ok { "OK" } else { "FAIL" }.into(),
        detail,
    };
    let mut rows = Vec::new();
    let log = dir.join("selftest.log");
    let e = wine(&["media".into(), "selftest".into()], &log);
    rows.push(row(
        "media selftest under Wine".into(),
        e.ok(),
        format!("{}; {}", ended(&e), log.display()),
    ));
    let arl = tool(&pick(&s.arlecchino, &cfg.tools.arlecchino), "arlecchino");
    for (i, sample) in s.samples.iter().enumerate() {
        let src = expand(sample);
        let win = dir.join(format!("{:02}-wine.wav", i + 1));
        let lin = dir.join(format!("{:02}-linux.wav", i + 1));
        let _ = std::fs::remove_file(&win);
        let _ = std::fs::remove_file(&lin);
        let ew = wine(
            &[
                "media".into(),
                "convert".into(),
                src.to_string_lossy().into_owned(),
                win.to_string_lossy().into_owned(),
            ],
            &win.with_extension("log"),
        );
        let el = r.run(
            &[
                arl.clone(),
                "media".into(),
                "convert".into(),
                src.to_string_lossy().into_owned(),
                lin.to_string_lossy().into_owned(),
            ],
            None,
            &[],
            &lin.with_extension("log"),
        );
        let a = std::fs::read(&win).ok();
        let b = std::fs::read(&lin).ok();
        let same = ew.ok() && el.ok() && a.is_some() && a == b;
        let detail = match (&a, &b) {
            _ if same => format!("{} bytes", a.as_ref().map_or(0, Vec::len)),
            (Some(a), Some(b)) => format!("Wine {} bytes, Linux {} bytes", a.len(), b.len()),
            _ => format!("Wine: {}; Linux: {}", ended(&ew), ended(&el)),
        };
        rows.push(row(
            format!(
                "media convert {} (Wine = Linux)",
                src.file_name().unwrap_or_default().to_string_lossy()
            ),
            same,
            detail,
        ));
    }
    // the self-test can fail: the same exe without the DLLs next to it must
    // say so (a plain error, not a crash or a pass)
    let bare = dir.join("no-dlls");
    let _ = std::fs::remove_dir_all(&bare);
    let _ = std::fs::create_dir_all(&bare);
    let copy = bare.join(exe.file_name().unwrap_or_default());
    let copied = std::fs::copy(&exe, &copy).is_ok();
    let log = dir.join("no-dlls.log");
    let mut argv = vec!["wine".to_string(), copy.to_string_lossy().into_owned()];
    argv.extend(["media".into(), "selftest".into()]);
    let e = r.run(&argv, None, &env, &log);
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let named = text.to_lowercase().contains(".dll");
    rows.push(Row {
        suite: s.name.clone(),
        what: "can-fail: media selftest without the DLLs".into(),
        verdict: if copied && !e.ok() && !e.timed_out && named {
            "OK"
        } else {
            "BLIND"
        }
        .into(),
        detail: format!(
            "{}{}; {}",
            ended(&e),
            if named {
                ", names the DLL"
            } else {
                ", no DLL named"
            },
            log.display()
        ),
    });
    // Wine's server of this prefix ends by itself; wait for it, never kill it
    let _ = r.run(
        &["wineserver".into(), "-w".into()],
        None,
        &env,
        &dir.join("wineserver.log"),
    );
    rows
}

/// The newest modification time among the inputs of midp-rt's `build.sh` in
/// Arlecchino's tree `source`: the script, `midp-rt/lib`, the `microemu-*`
/// modules, `m3g/src` and the `jrt/data` files it copies in.
pub fn newest_midp_rt_input(source: &Path) -> Option<std::time::SystemTime> {
    fn walk(p: &Path, newest: &mut Option<std::time::SystemTime>) {
        let Ok(meta) = std::fs::symlink_metadata(p) else {
            return;
        };
        if meta.is_dir() {
            for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
                walk(&e.path(), newest);
            }
        } else if let Ok(t) = std::fs::metadata(p).and_then(|m| m.modified()) {
            if newest.is_none_or(|n| t > n) {
                *newest = Some(t);
            }
        }
    }
    let rt = source.join("midp-rt");
    let mut newest = None;
    walk(&rt.join("build.sh"), &mut newest);
    walk(&rt.join("lib"), &mut newest);
    for e in std::fs::read_dir(&rt).into_iter().flatten().flatten() {
        if e.file_name().to_string_lossy().starts_with("microemu-") {
            walk(&e.path(), &mut newest);
        }
    }
    walk(&source.join("m3g").join("src"), &mut newest);
    for f in ["codec-probe.bin", "midp-glyphs.bin", "OFL-Noto.txt"] {
        walk(&source.join("jrt").join("data").join(f), &mut newest);
    }
    newest
}

/// Is the reference midp-rt `rt` the runtime Arlecchino's tree `source`
/// describes: the same bytes as `source/midp-rt/build/midp-rt.jar`, and that
/// build no older than its sources?  Ok — a short detail; Err — what is wrong
/// and what to run.
pub fn midp_rt_freshness(rt: &Path, source: &Path) -> Result<String, String> {
    let build = source.join("midp-rt").join("build").join("midp-rt.jar");
    let script = source.join("midp-rt").join("build.sh");
    let rebuild = format!(
        "rebuild: bash {}, then install it: cp {} {}",
        script.display(),
        build.display(),
        rt.display()
    );
    let Ok(built) = std::fs::metadata(&build).and_then(|m| m.modified()) else {
        return Err(format!("no build {} — {rebuild}", build.display()));
    };
    if let Some(src) = newest_midp_rt_input(source) {
        if src > built {
            let behind = src.duration_since(built).unwrap_or_default().as_secs();
            return Err(format!(
                "the build {} is {behind} s older than its sources — {rebuild}",
                build.display()
            ));
        }
    }
    let (Ok(a), Ok(b)) = (std::fs::read(rt), std::fs::read(&build)) else {
        return Err(format!("cannot read {} — {rebuild}", rt.display()));
    };
    if a != b {
        return Err(format!(
            "{} ({} bytes) is not the checkout's build {} ({} bytes): an outdated reference — \
             install the build: cp {} {}  (or `arlecchino setup` when it is its engines root)",
            rt.display(),
            a.len(),
            build.display(),
            b.len(),
            build.display(),
            rt.display()
        ));
    }
    Ok(format!(
        "{} = {} ({} bytes), not older than its sources",
        rt.display(),
        build.display(),
        a.len()
    ))
}

/// midp-rt-fresh: the reference midp-rt (the suite's, else `[tools] midp_rt`)
/// is the build of Arlecchino's tree (`source`), and that build is current.
/// Its built-in control: a copy of the runtime with one byte more must be
/// judged outdated.
fn midp_rt_fresh(cfg: &Config, s: &Suite, dir: &Path) -> Vec<Row> {
    let row = |what: &str, verdict: &str, detail: String| Row {
        suite: s.name.clone(),
        what: what.into(),
        verdict: verdict.into(),
        detail,
    };
    let (Some(rt), Some(src)) = (
        pick(&s.midp_rt, &cfg.tools.midp_rt),
        pick(&s.source, &cfg.tools.source),
    ) else {
        return vec![row(
            "midp-rt is the checkout's current build",
            "FAILED",
            "needs midp_rt and source (the suite's or [tools])".into(),
        )];
    };
    let (rt, src) = (expand(&rt), expand(&src));
    let mut rows = vec![match midp_rt_freshness(&rt, &src) {
        Ok(d) => row("midp-rt is the checkout's current build", "OK", d),
        Err(e) => row("midp-rt is the checkout's current build", "FAILED", e),
    }];
    // the check can fail: an outdated copy (other bytes) must be caught.  The
    // check already red proves nothing more by a control (its build is
    // missing or stale): the control is skipped, not counted twice.
    if rows[0].verdict != "OK" {
        rows.push(row(
            "can-fail: an outdated midp-rt",
            "SKIP",
            "the check itself is red".into(),
        ));
        return rows;
    }
    let stale = dir.join("stale-midp-rt.jar");
    let spoiled = std::fs::read(&rt).map(|mut b| {
        b.push(0);
        b
    });
    let made = spoiled.and_then(|b| std::fs::write(&stale, b)).is_ok();
    rows.push(match (made, midp_rt_freshness(&stale, &src)) {
        (true, Err(e)) if e.contains("an outdated reference") => {
            row("can-fail: an outdated midp-rt", "OK", e)
        }
        (true, Err(e)) => row(
            "can-fail: an outdated midp-rt",
            "BLIND",
            format!("failed for another reason: {e}"),
        ),
        (true, Ok(d)) => row("can-fail: an outdated midp-rt", "BLIND", d),
        (false, _) => row(
            "can-fail: an outdated midp-rt",
            "BLIND",
            format!("could not write {}", stale.display()),
        ),
    });
    rows
}

fn vars_of<'a>(cfg: &Config, s: &Suite, dir: &Path) -> BTreeMap<&'a str, String> {
    let mut v = BTreeMap::new();
    v.insert(
        "arlecchino",
        tool(&pick(&s.arlecchino, &cfg.tools.arlecchino), "arlecchino"),
    );
    v.insert("midp_rt", tool(&pick(&s.midp_rt, &cfg.tools.midp_rt), ""));
    v.insert("source", tool(&pick(&s.source, &cfg.tools.source), "."));
    v.insert("jrt", tool(&cfg.tools.jrt, ""));
    v.insert("work", dir.to_string_lossy().into_owned());
    v
}

/// Runs `setup` then `argv` (placeholders filled in); the log of all of them
/// is `log`. The end of `argv`, or of the first setup command that failed.
fn run_probe(
    r: &Runner,
    setup: &[Vec<String>],
    argv: &[String],
    cwd: Option<&str>,
    env: &BTreeMap<String, String>,
    vars: &BTreeMap<&str, String>,
    log: &Path,
) -> (StepEnd, String) {
    let cwd = cwd.map(|c| PathBuf::from(subst(c, vars)));
    let extra: Vec<(&str, String)> = env
        .iter()
        .map(|(k, v)| (k.as_str(), subst(v, vars)))
        .collect();
    let mut text = String::new();
    for (i, cmd) in setup.iter().enumerate() {
        let argv: Vec<String> = cmd.iter().map(|a| subst(a, vars)).collect();
        if argv.is_empty() {
            continue;
        }
        let l = log.with_extension(format!("setup{}.log", i + 1));
        let e = r.run(&argv, cwd.as_deref(), &extra, &l);
        text.push_str(&std::fs::read_to_string(&l).unwrap_or_default());
        if !e.ok() {
            text.push_str(&format!("setup {}: {}\n", i + 1, ended(&e)));
            let _ = std::fs::write(log, &text);
            return (e, text);
        }
    }
    let argv: Vec<String> = argv.iter().map(|a| subst(a, vars)).collect();
    let main = log.with_extension("run.log");
    let e = r.run(&argv, cwd.as_deref(), &extra, &main);
    text.push_str(&std::fs::read_to_string(&main).unwrap_or_default());
    let _ = std::fs::write(log, &text);
    (e, text)
}

fn command(s: &Suite, r: &Runner, dir: &Path, vars: &BTreeMap<&str, String>) -> Row {
    let log = dir.join("command.log");
    let (e, text) = run_probe(
        r,
        &s.setup,
        &s.argv,
        s.cwd.as_deref(),
        &BTreeMap::new(),
        vars,
        &log,
    );
    let j = if e.timed_out {
        Err(ended(&e))
    } else {
        s.judge().judge(e.code, &text)
    };
    let (verdict, why) = match j {
        Ok(d) => ("OK", d),
        Err(w) => ("FAIL", w),
    };
    Row {
        suite: s.name.clone(),
        what: s
            .argv
            .iter()
            .skip(1)
            .take(3)
            .map(|a| subst(a, vars).rsplit('/').next().unwrap_or("").to_string())
            .collect::<Vec<_>>()
            .join(" "),
        verdict: verdict.into(),
        detail: format!(
            "{why}{}({}); {}",
            if why.is_empty() { "" } else { " " },
            ended(&e),
            log.display()
        ),
    }
}

/// The negative controls of a suite: each spoiled run must fail its check.
fn controls(s: &Suite, r: &Runner, dir: &Path, vars: &BTreeMap<&str, String>) -> Vec<Row> {
    let judge = s.judge();
    s.controls
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let log = dir.join(format!("control-{:02}.log", i + 1));
            let argv = if c.argv.is_empty() { &s.argv } else { &c.argv };
            let mut vars = vars.clone();
            let mut spoil_err = None;
            if let Some(p) = &c.spoil {
                let f = dir.join(format!("control-{:02}-spoiled.json", i + 1));
                let text = std::fs::read_to_string(expand(&subst(p, &vars))).unwrap_or_default();
                match spoil_recording(&text) {
                    Some(t) if std::fs::write(&f, &t).is_ok() => {
                        vars.insert("spoiled", f.to_string_lossy().into_owned());
                    }
                    _ => spoil_err = Some(format!("{p}: no recording with frames to spoil")),
                }
            }
            let (e, text) = if argv.is_empty() || spoil_err.is_some() {
                (StepEnd::default(), String::new())
            } else {
                run_probe(
                    r,
                    &c.setup,
                    argv,
                    c.cwd.as_deref().or(s.cwd.as_deref()),
                    &c.env,
                    &vars,
                    &log,
                )
            };
            let judged = if e.timed_out {
                Ok(String::new()) // a hang is no proof of anything
            } else {
                c.judge(&judge).judge(e.code, &text)
            };
            let v = if let Some(e) = spoil_err {
                Err(e)
            } else if argv.is_empty() {
                Err("no argv".to_string())
            } else {
                control_verdict(&judged, &text, &c.because, e.secs, c.within_s)
            };
            let (verdict, why) = match v {
                Ok(w) => ("OK", w),
                Err(w) => ("BLIND", w),
            };
            Row {
                suite: s.name.clone(),
                what: format!("can-fail: {}", c.what),
                verdict: verdict.into(),
                detail: format!("{why} ({}); {}", ended(&e), log.display()),
            }
        })
        .collect()
}

/// The suite of the corpus file, for the tests.
pub fn suites_of(text: &str) -> Result<Vec<Suite>, String> {
    Ok(Config::parse(text)?.suites)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_test_output_is_counted_and_a_skip_fails() {
        let log = "running 1 test\nSKIP: no java\ntest x ... ok\n\
                   test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 14 filtered out; finished in 2.1s\n";
        let t = parse_cargo_test(log);
        assert_eq!((t.passed, t.failed, t.skipped), (1, 0, 1));
        assert!(!t.ok(), "a skipped fixture proves nothing");
        let t = parse_cargo_test(
            "test result: ok. 2 passed; 0 failed; 0 ignored\ntest result: FAILED. 1 passed; 1 failed; 0 ignored\n",
        );
        assert_eq!((t.passed, t.failed), (3, 1));
        assert!(!t.ok());
        assert!(parse_cargo_test("test result: ok. 1 passed; 0 failed\n").ok());
        assert!(!parse_cargo_test("test result: ok. 0 passed; 0 failed; 15 filtered out\n").ok());
    }

    #[test]
    fn replay_lists_and_verdicts() {
        let l = parse_list("# c\nA\t100\t/p/a.json\t/j/a.jar\nbad line\nB\tx\t/p\t/j\n");
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].ticks, 100);
        assert_eq!(replay_verdict(true, None), "OK");
        assert_eq!(replay_verdict(false, Some(false)), "OLD");
        assert_eq!(replay_verdict(false, Some(true)), "NEW");
        assert_eq!(replay_verdict(false, None), "NEW");
    }

    #[test]
    fn suites_are_read_and_checked() {
        let s = suites_of(
            "[[suite]]\nname = \"events\"\nkind = \"cargo-test\"\ntest = \"port_check\"\nfilter = \"player\"\n\
             [[suite]]\nname = \"wine\"\nkind = \"wine-media\"\nexe = \"a.exe\"\nprefix = \"p\"\nsamples = [\"x.mp3\"]\n",
        )
        .unwrap();
        assert_eq!(s.len(), 2);
        assert!(s.iter().all(|s| s.validate().is_ok()));
        let bad = Suite {
            name: "x".into(),
            kind: "replay-list".into(),
            ..Suite::default()
        };
        assert!(bad.validate().unwrap_err().contains("needs list"));
        let odd = Suite {
            name: "y".into(),
            kind: "nope".into(),
            ..Suite::default()
        };
        assert!(odd.validate().is_err());
    }

    #[test]
    fn a_command_is_judged_by_its_exit_lines_and_numbers() {
        let m = Metric {
            name: "named".into(),
            after: "meaningful names:".into(),
            min: Some(40.0),
            max: None,
        };
        assert_eq!(
            read_metric(&m, "x\nmeaningful names: 57.3% of 120\n"),
            (Some(57.3), true)
        );
        assert_eq!(
            read_metric(&m, "meaningful names: 12%"),
            (Some(12.0), false)
        );
        assert_eq!(read_metric(&m, "nothing"), (None, false));
        let j = Judge {
            exit: 0,
            expect: vec!["MATCH".into()],
            reject: vec!["BLIND".into()],
            metrics: vec![m],
        };
        assert!(j.judge(Some(0), "MATCH\nmeaningful names: 50%").is_ok());
        assert!(j
            .judge(Some(3), "MATCH\nmeaningful names: 50%")
            .unwrap_err()
            .contains("exit"));
        assert!(j
            .judge(Some(0), "meaningful names: 50%")
            .unwrap_err()
            .contains("no \"MATCH\""));
        assert!(j
            .judge(Some(0), "MATCH BLIND meaningful names: 50%")
            .is_err());
        assert!(j
            .judge(Some(0), "MATCH meaningful names: 5%")
            .unwrap_err()
            .contains("out of"));
    }

    #[test]
    fn a_control_is_caught_only_when_the_spoil_fails_for_its_reason() {
        let fail: Result<String, String> = Err("exit Some(2), wanted 0".into());
        let because = vec!["cannot record".to_string()];
        assert!(control_verdict(&fail, "x cannot record y", &because, 1.0, Some(10.0)).is_ok());
        // a spoil that passes: the check is blind
        assert!(control_verdict(&Ok(String::new()), "", &[], 1.0, None).is_err());
        // failed for another reason
        assert!(control_verdict(&fail, "java crashed", &because, 1.0, None)
            .unwrap_err()
            .contains("not because"));
        // refused only after the game ran
        assert!(
            control_verdict(&fail, "cannot record", &because, 90.0, Some(10.0))
                .unwrap_err()
                .contains("after")
        );
        let s = Suite {
            expect: vec!["MATCH".into()],
            ..Suite::default()
        };
        let c = Control {
            what: "w".into(),
            expect_exit: Some(2),
            ..Control::default()
        };
        let j = c.judge(&s.judge());
        assert_eq!((j.exit, j.expect.clone()), (2, vec!["MATCH".to_string()]));
    }

    #[test]
    fn placeholders_and_a_spoiled_recording() {
        let mut v = BTreeMap::new();
        v.insert("work", "/w".to_string());
        v.insert("arlecchino", "/b/arl".to_string());
        assert_eq!(subst("{work}/stale.jar", &v), "/w/stale.jar");
        assert_eq!(subst("{arlecchino}", &v), "/b/arl");
        let rec = r#"{"frames":[{"tick":1,"sha256":"aa"},{"tick":2,"sha256":"0b"},{"tick":3,"sha256":"cc"}]}"#;
        let bad: serde_json::Value = serde_json::from_str(&spoil_recording(rec).unwrap()).unwrap();
        assert_eq!(bad["frames"][1]["sha256"], "1b");
        assert_eq!(bad["frames"][0]["sha256"], "aa");
        assert!(spoil_recording(r#"{"frames":[]}"#).is_none());
        assert!(spoil_recording("[]").is_none());
    }

    #[test]
    fn command_suites_and_controls_are_read() {
        let s = suites_of(
            "[[suite]]\nname = \"stale\"\nkind = \"command\"\nargv = [\"{arlecchino}\", \"replay\"]\n\
             setup = [[\"cp\", \"a\", \"b\"]]\nexpect = [\"REPLAY_MATCH\"]\n\
             [[suite.metric]]\nname = \"n\"\nafter = \"names:\"\nmin = 1.0\n\
             [[suite.control]]\nwhat = \"stale midp-rt\"\nbecause = [\"cannot record\"]\nwithin_s = 20.0\n\
             [[suite]]\nname = \"lib\"\nkind = \"cargo-test\"\npackage = \"arlecchino-jrt\"\ntest = \"lib\"\n",
        )
        .unwrap();
        assert_eq!(s[0].controls.len(), 1);
        assert_eq!(s[0].metrics.len(), 1);
        assert_eq!(
            s[0].setup,
            vec![vec!["cp".to_string(), "a".into(), "b".into()]]
        );
        assert!(s.iter().all(|s| s.validate().is_ok()));
        let empty = Suite {
            name: "c".into(),
            kind: "command".into(),
            ..Suite::default()
        };
        assert!(empty.validate().unwrap_err().contains("argv"));
    }

    /// midp-rt-fresh: the reference midp-rt must be the checkout's build, and
    /// the build no older than its sources; a stale jar laid in its place (the
    /// negative control) and a source newer than the build are both caught.
    #[test]
    fn midp_rt_fresh_catches_an_outdated_reference_and_a_stale_build() {
        // on disk under target/, not in /tmp (RAM on the dev machine)
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("midp-rt-fresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let age = |p: &Path, secs: u64| {
            let t = std::time::SystemTime::now() - Duration::from_secs(secs);
            std::fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        };
        let src = root.join("arl");
        let java = src.join("midp-rt/microemu-midp/src/main/java/Graphics.java");
        std::fs::create_dir_all(java.parent().unwrap()).unwrap();
        std::fs::create_dir_all(src.join("midp-rt/build")).unwrap();
        std::fs::write(src.join("midp-rt/build.sh"), "#!/bin/sh\n").unwrap();
        std::fs::write(&java, "class Graphics {}\n").unwrap();
        age(&src.join("midp-rt/build.sh"), 600);
        age(&java, 600);
        let build = src.join("midp-rt/build/midp-rt.jar");
        std::fs::write(&build, b"PK new runtime").unwrap();
        let rt = root.join("rt/midp-rt.jar");
        std::fs::create_dir_all(rt.parent().unwrap()).unwrap();
        std::fs::copy(&build, &rt).unwrap();
        // the reference is the current build
        let ok = midp_rt_freshness(&rt, &src);
        assert!(ok.is_ok(), "{ok:?}");
        // a stale jar laid in its place: red, saying what to run
        std::fs::write(&rt, b"PK old runtime, before sin/cos").unwrap();
        let e = midp_rt_freshness(&rt, &src).unwrap_err();
        assert!(
            e.contains("an outdated reference") && e.contains("cp "),
            "{e}"
        );
        // through the suite: the check FAILED, its built-in control caught
        let cfg = Config {
            tools: crate::j2me::Tools {
                midp_rt: Some(rt.to_string_lossy().into_owned()),
                source: Some(src.to_string_lossy().into_owned()),
                ..Default::default()
            },
            ..Default::default()
        };
        let s = Suite {
            name: "midp-rt-fresh".into(),
            kind: "midp-rt-fresh".into(),
            ..Suite::default()
        };
        assert!(s.validate().is_ok());
        let dir = root.join("work");
        std::fs::create_dir_all(&dir).unwrap();
        let v = |rows: &[Row]| -> Vec<String> { rows.iter().map(|r| r.verdict.clone()).collect() };
        assert_eq!(v(&midp_rt_fresh(&cfg, &s, &dir)), ["FAILED", "SKIP"]);
        std::fs::copy(&build, &rt).unwrap();
        assert_eq!(v(&midp_rt_fresh(&cfg, &s, &dir)), ["OK", "OK"]);
        // a source newer than the build: red, even with the same bytes
        std::fs::write(&java, "class Graphics { int sin; }\n").unwrap();
        age(&build, 60);
        let e = midp_rt_freshness(&rt, &src).unwrap_err();
        assert!(
            e.contains("older than its sources") && e.contains("build.sh"),
            "{e}"
        );
        // no build at all
        std::fs::remove_file(&build).unwrap();
        assert!(midp_rt_freshness(&rt, &src)
            .unwrap_err()
            .contains("no build"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
