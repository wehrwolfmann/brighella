//! `j2me-check --suite`: the checks of Arlecchino's runtimes that are not a
//! game's port — each a `[[suite]]` of the corpus file, repeated by the robot
//! the same way every time instead of by hand:
//!
//! * **cargo-test** — a named test of Arlecchino's source (`cargo test --test
//!   TEST -- FILTER --show-output`): a fixture MIDlet run in midp-rt and in its port (the
//!   length of sounds, the player events). Passes when at least one test ran
//!   and passed and none was skipped (a skipped fixture — no Java, no midp-rt —
//!   proves nothing). `--show-output` brings a passed test's `SKIP:` line to
//!   the log; without it libtest keeps that output to itself.
//! * **replay-list** — recordings replayed with the midp-rt under test (a list
//!   of `name<TAB>ticks<TAB>playthrough<TAB>jar`, as the MMAPI corpus): a change
//!   of the runtime must leave every recording replaying. A recording that
//!   fails is replayed again with a baseline midp-rt (the main branch's): one
//!   that fails there too is an old failure (a stalled recording), only a new
//!   one is a divergence.
//!   `--update-recordings` records a recording that no longer replays again
//!   (the same events, this runtime's frames), kept only when two independent
//!   replays of it match (see `rerecord`).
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
//! * **tool-parity** — a rewritten tool against what the old one gave on the
//!   same real inputs (`golden`, a folder per `[[suite.case]]`): every output
//!   file byte for byte or by numbers (see [`crate::j2me_parity`]).
//! * **engine-order** — the same jars decompiled (`arlecchino decompile`)
//!   with several engine lists (`[[suite.variant]]`, each an engine config:
//!   another order, an engine more or less) and compared with the reference
//!   variant on the gate's numbers: the isolated error sum, the whole-tree
//!   errors, the classes still failing and, with `--semdiff`, the drifted
//!   methods. A variant may carry a claim (`not-worse`, `better`) that the
//!   numbers must bear out. Its built-in control: the reference cut down to
//!   its first engine must be judged worse.
//! * **pascal-twins** — programs of our own in Pascal compiled by the
//!   MIDletPascal compiler on this machine and recognised by Arlecchino
//!   (`pascal-check --json`), checked against the `expect:` comments of each
//!   source (see [`crate::j2me_twins`]); its controls spoil the class files of
//!   a source that passed and turn its version.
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
    /// `cargo-test`, `replay-list`, `wine-media`, `command`, `midp-rt-fresh`
    /// `tool-parity`, `engine-order` or `pascal-twins`.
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
    /// engine-order: the jars (a folder stands for its `*.jar`), the engine
    /// lists compared, the one they are compared with (default: the first),
    /// the options of `decompile` (default `--no-metrics --semdiff`).
    #[serde(default)]
    pub jars: Vec<String>,
    #[serde(default, rename = "variant")]
    pub variants: Vec<Variant>,
    #[serde(default)]
    pub reference: Option<String>,
    #[serde(default)]
    pub decompile_args: Option<Vec<String>>,
    /// engine-order: a run whose log already holds a result is not repeated
    /// (an interrupted comparison goes on where it stopped) — if its inputs
    /// are unchanged: the jar, the engine config, the options, the binary.
    #[serde(default)]
    pub resume: bool,
    /// Negative controls: the check on a spoiled input must fail.
    #[serde(default, rename = "control")]
    pub controls: Vec<Control>,
    /// tool-parity: the reference outputs (a folder per case) and the cases
    /// (see [`crate::j2me_parity`]).
    #[serde(default)]
    pub golden: Option<String>,
    #[serde(default, rename = "case")]
    pub cases: Vec<crate::j2me_parity::Case>,
    /// pascal-twins: the MIDletPascal compiler, its `{$I}` preprocessor (`pp.sh
    /// IN OUT`), its library folder (`-l`, `-p`; its classes are the runtime
    /// put next to each program), the sources (folders, files, `*` globs), the
    /// compiler options of a source without `{ mode: … }` (default `-m1`) and
    /// the folder for the class files (default: the suite's own). See
    /// [`crate::j2me_twins`].
    #[serde(default)]
    pub compiler: Option<String>,
    #[serde(default)]
    pub preprocessor: Option<String>,
    #[serde(default)]
    pub libs: Option<String>,
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub work: Option<String>,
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

/// An engine list of an `engine-order` suite: an Arlecchino engine config and
/// what it claims against the reference (`not-worse`, `better`; none: the
/// numbers are only reported).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    pub name: String,
    pub config: String,
    #[serde(default)]
    pub claim: Option<String>,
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
            "tool-parity" => crate::j2me_parity::validate(&self.name, &self.golden, &self.cases),
            "engine-order" => self.validate_engine_order(),
            "pascal-twins" => crate::j2me_twins::validate(self),
            k => Err(format!(
                "suite {}: unknown kind {k} (cargo-test, replay-list, wine-media, command, midp-rt-fresh, tool-parity, engine-order, pascal-twins)",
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
pub fn run(
    cfg: &Config,
    only: &[String],
    out: Option<&Path>,
    update_recordings: bool,
) -> Result<i32, String> {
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
            "replay-list" => rows.extend(replay_list(cfg, s, &r, &dir, update_recordings)?),
            "command" => rows.push(command(s, &r, &dir, &vars)),
            "midp-rt-fresh" => rows.extend(midp_rt_fresh(cfg, s, &dir)),
            "tool-parity" => rows.extend(
                crate::j2me_parity::run(
                    s.golden.as_deref().unwrap_or(""),
                    &s.cases,
                    &r.env,
                    r.timeout,
                    &dir,
                    &vars,
                )
                .into_iter()
                .map(|(what, verdict, detail)| Row {
                    suite: s.name.clone(),
                    what,
                    verdict,
                    detail,
                }),
            ),
            "engine-order" => rows.extend(engine_order(s, &r, &dir, &vars)),
            "pascal-twins" => {
                rows.extend(crate::j2me_twins::run(s, &r, &dir, &vars).into_iter().map(
                    |(what, verdict, detail)| Row {
                        suite: s.name.clone(),
                        what,
                        verdict,
                        detail,
                    },
                ))
            }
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
        .filter(|r| !matches!(r.verdict.as_str(), "OK" | "OLD" | "SKIP" | "REC"))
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
    let rec: Vec<&Row> = rows.iter().filter(|r| r.verdict == "REC").collect();
    if !rec.is_empty() {
        let _ = writeln!(md, "\n## Re-recorded (--update-recordings)\n");
        for r in rec {
            let _ = writeln!(md, "- {}: {}", r.what, r.detail);
        }
    }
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

/// The arguments after `--` of a `cargo-test` suite: the user's filter and
/// `--show-output`. Without it libtest keeps a passed test's output to itself,
/// so its `SKIP:` line never reaches the log and a skip passes as OK.
/// `--nocapture` (or the flag itself) as the filter already shows it; libtest
/// refuses a flag given twice.
fn libtest_args(filter: Option<&str>) -> Vec<String> {
    let mut v: Vec<String> = filter.map(str::to_string).into_iter().collect();
    if !matches!(filter, Some("--nocapture" | "--show-output")) {
        v.push("--show-output".into());
    }
    v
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
    argv.push("--".into());
    argv.extend(libtest_args(s.filter.as_deref()));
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

fn replay_list(
    cfg: &Config,
    s: &Suite,
    r: &Runner,
    dir: &Path,
    update: bool,
) -> Result<Vec<Row>, String> {
    let list = expand(s.list.as_deref().unwrap_or(""));
    let text = std::fs::read_to_string(&list).map_err(|e| format!("{}: {e}", list.display()))?;
    let arl = tool(&pick(&s.arlecchino, &cfg.tools.arlecchino), "arlecchino");
    let new_rt = tool(&pick(&s.midp_rt, &cfg.tools.midp_rt), "");
    let base = s.baseline_midp_rt.as_deref().map(expand);
    let max = s.max_ticks.unwrap_or(20_000);
    let replay_into = |e: &ListEntry, rt: &str, o: &Path, hashes: Option<&Path>| -> StepEnd {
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
        if let Some(h) = hashes {
            argv.extend(["--hashes-out".to_string(), h.to_string_lossy().into_owned()]);
        }
        r.run(&argv, None, &[], &o.with_extension("log"))
    };
    let replay = |e: &ListEntry, rt: &str, o: &Path| replay_into(e, rt, o, None);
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
        // --update-recordings: the same events, the frames of this runtime —
        // kept only when two independent replays of the new file match
        let mut refused = None;
        if update && !n.ok() {
            match rerecord(e, &new_rt, &o, &replay_into) {
                Ok(backup) => {
                    rows.push(row(
                        "REC",
                        format!(
                            "re-recorded ({}; MATCH ×2); the old one: {}",
                            ended(&n),
                            backup.display()
                        ),
                    ));
                    continue;
                }
                Err(why) => refused = Some(why),
            }
        }
        let b = if n.ok() {
            None
        } else {
            base.as_ref()
                .map(|b| replay(e, &b.to_string_lossy(), &o.join("baseline")).ok())
        };
        let v = replay_verdict(n.ok(), b);
        let mut detail = if v == "OK" {
            String::new()
        } else {
            format!("{}; {}", ended(&n), o.display())
        };
        if let Some(why) = refused {
            let _ = write!(detail, "; not re-recorded: {why}");
        }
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

/// A replay of a list entry with a runtime into a directory, with or
/// without `--hashes-out`.
type ReplayFn<'a> = dyn Fn(&ListEntry, &str, &Path, Option<&Path>) -> StepEnd + 'a;

/// `--update-recordings` for one recording that no longer replays: the
/// runtime under test replays its events once more and writes the frames it
/// drew (`replay --hashes-out`); the recording with those frames (everything
/// else kept) must then match in two independent replays — a runtime that
/// draws differently from run to run is a defect, not a recording to
/// replace. Only then the old file goes next to it as
/// `<name>.before-<date>.json` and the new one takes its place. Returns the
/// backup; an error says why the recording was left as it was.
fn rerecord(e: &ListEntry, rt: &str, o: &Path, replay_into: &ReplayFn) -> Result<PathBuf, String> {
    let file = expand(&e.playthrough);
    let old = std::fs::read_to_string(&file).map_err(|x| format!("{}: {x}", file.display()))?;
    let hashes = o.join("rerecord-hashes.json");
    let _ = std::fs::remove_file(&hashes);
    let t = replay_into(e, rt, &o.join("rerecord"), Some(&hashes));
    if t.timed_out {
        return Err(format!("taking the frames {}", ended(&t)));
    }
    let new = std::fs::read_to_string(&hashes)
        .map_err(|x| format!("no frames written ({}; {x})", ended(&t)))?;
    let today = civil_date(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() / 86_400)
            .unwrap_or(0),
    );
    let text = rerecorded(
        &old,
        &new,
        &format!("{today} brighella j2me-check --update-recordings"),
    )?;
    let cand = o.join("rerecorded.json");
    std::fs::write(&cand, &text).map_err(|x| format!("{}: {x}", cand.display()))?;
    let entry = ListEntry {
        playthrough: cand.to_string_lossy().into_owned(),
        ..e.clone()
    };
    for k in 1..=2 {
        let v = replay_into(&entry, rt, &o.join(format!("verify-{k}")), None);
        if !v.ok() {
            return Err(format!(
                "replay {k} of the re-recorded file does not match ({}; {}) — the runtime draws differently from run to run",
                ended(&v),
                o.join(format!("verify-{k}.log")).display()
            ));
        }
    }
    let backup = backup_path(&file, &today);
    std::fs::copy(&file, &backup).map_err(|x| format!("{}: {x}", backup.display()))?;
    std::fs::write(&file, &text).map_err(|x| format!("{}: {x}", file.display()))?;
    Ok(backup)
}

/// The recording `old` with the frames of a replay's `--hashes-out` file
/// `new`: its events, stores, screen, jar and the rest kept, the frame list
/// replaced, the run's environment (the text and image decoders it drew
/// with) laid over the recorded one, and `meta` saying so — `jvm_math:
/// fdlibm` (Arlecchino's reference runs compute `Math.sin` & co. by fdlibm)
/// and `rerecorded`. The replay must have covered every recorded tick.
pub fn rerecorded(old: &str, new: &str, stamp: &str) -> Result<String, String> {
    use serde_json::Value;
    let mut rec: Value =
        serde_json::from_str(old).map_err(|x| format!("the recording is not JSON: {x}"))?;
    let run: Value =
        serde_json::from_str(new).map_err(|x| format!("the frames are not JSON: {x}"))?;
    let frames = run
        .get("frames")
        .and_then(Value::as_array)
        .filter(|f| !f.is_empty())
        .ok_or("the replay wrote no frames")?;
    let (want, got) = (
        rec.get("ticks").and_then(Value::as_u64),
        run.get("ticks").and_then(Value::as_u64),
    );
    if want.is_none() || want != got {
        return Err(format!(
            "the replay covered {} ticks of {} (stalled?)",
            got.unwrap_or(0),
            want.unwrap_or(0)
        ));
    }
    let obj = rec
        .as_object_mut()
        .ok_or("the recording is not an object")?;
    obj.insert("frames".into(), Value::Array(frames.clone()));
    if let Some(env) = run.get("env").and_then(Value::as_object) {
        let e = obj
            .entry("env")
            .or_insert_with(|| Value::Object(Default::default()));
        if let Some(e) = e.as_object_mut() {
            for (k, v) in env {
                e.insert(k.clone(), v.clone());
            }
        }
    }
    let meta = obj
        .entry("meta")
        .or_insert_with(|| Value::Object(Default::default()));
    let meta = meta.as_object_mut().ok_or("meta is not an object")?;
    meta.insert("jvm_math".into(), Value::String("fdlibm".into()));
    meta.insert("rerecorded".into(), Value::String(stamp.into()));
    Ok(playthrough_text(&rec))
}

/// A playthrough as the runtime writes it: one field per line, one event or
/// frame per line (the keys a runtime writes first come first).
fn playthrough_text(v: &serde_json::Value) -> String {
    const ORDER: [&str; 18] = [
        "format",
        "version",
        "recorded_by",
        "jar",
        "jar_sha256",
        "midlet",
        "screen",
        "key_names",
        "scheduler",
        "time",
        "env",
        "rms",
        "idle_nudge_ms",
        "seed",
        "meta",
        "ticks",
        "events",
        "frames",
    ];
    let Some(obj) = v.as_object() else {
        return v.to_string();
    };
    let mut keys: Vec<&String> = obj.keys().collect();
    let rank = |k: &str| {
        ORDER
            .iter()
            .position(|o| *o == k)
            .unwrap_or(ORDER.len() - 2)
    };
    keys.sort_by_key(|k| rank(k));
    let mut out = String::from("{\n");
    for (i, k) in keys.iter().enumerate() {
        let val = &obj[k.as_str()];
        let _ = write!(out, "  {}: ", serde_json::Value::String(k.to_string()));
        match val.as_array() {
            Some(a) if !a.is_empty() => {
                out.push_str("[\n");
                for (j, x) in a.iter().enumerate() {
                    let _ = writeln!(out, "    {x}{}", if j + 1 < a.len() { "," } else { "" });
                }
                out.push_str("  ]");
            }
            _ => out.push_str(&val.to_string()),
        }
        out.push_str(if i + 1 < keys.len() { ",\n" } else { "\n" });
    }
    out.push_str("}\n");
    out
}

/// `<name>.before-<date>.json` next to the recording (`-2`, `-3` … when taken).
pub fn backup_path(file: &Path, date: &str) -> PathBuf {
    let stem = file
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = file.parent().unwrap_or(Path::new("."));
    let mut p = dir.join(format!("{stem}.before-{date}.json"));
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem}.before-{date}-{n}.json"));
        n += 1;
    }
    p
}

/// `YYYY-MM-DD` of a day counted from 1970-01-01 (UTC).
pub fn civil_date(days: u64) -> String {
    // Howard Hinnant's civil_from_days
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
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

impl Suite {
    fn validate_engine_order(&self) -> Result<(), String> {
        let bad = |w: String| Err(format!("suite {}: engine-order {w}", self.name));
        if self.jars.is_empty() {
            return bad("needs jars".into());
        }
        if self.variants.len() < 2 {
            return bad("needs two [[suite.variant]] at least".into());
        }
        for (i, v) in self.variants.iter().enumerate() {
            if v.name.is_empty() || v.config.is_empty() {
                return bad(format!("variant {}: needs name and config", i + 1));
            }
            if self.variants[..i].iter().any(|w| w.name == v.name) {
                return bad(format!("variant {}: twice", v.name));
            }
            if let Some(c) = &v.claim {
                if !matches!(c.as_str(), "not-worse" | "better") {
                    return bad(format!("variant {}: claim {c} (not-worse, better)", v.name));
                }
            }
        }
        if let Some(r) = &self.reference {
            if !self.variants.iter().any(|v| &v.name == r) {
                return bad(format!("reference {r} is no variant"));
            }
        }
        Ok(())
    }
}

/// The gate's numbers of one `arlecchino decompile` run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Score {
    pub isolated: u64,
    /// javac stops at 100: 100 means "100 or more".
    pub tree: u64,
    pub failing: u64,
    /// Methods flagged by `--semdiff` (None: not measured).
    pub semdiff: Option<u64>,
}

impl Score {
    fn add(&mut self, o: &Score) {
        self.isolated += o.isolated;
        self.tree += o.tree;
        self.failing += o.failing;
        self.semdiff = match (self.semdiff, o.semdiff) {
            (Some(a), Some(b)) => Some(a + b),
            _ => None,
        };
    }

    /// `isolated / tree / failing / semdiff`, as the reports write it.
    pub fn show(&self) -> String {
        format!(
            "{}/{}/{}/{}",
            self.isolated,
            self.tree,
            self.failing,
            self.semdiff.map_or("-".into(), |n| n.to_string())
        )
    }

    fn parts(&self) -> [Option<u64>; 4] {
        [
            Some(self.isolated),
            Some(self.tree),
            Some(self.failing),
            self.semdiff,
        ]
    }
}

/// The numbers of a `decompile` log: the last `RESULT merged:` line (the
/// isolated sum, the whole-tree errors, the classes still failing) and the
/// semdiff verdict. None: the run gave no result.
pub fn parse_decompile(log: &str) -> Option<Score> {
    let line = log
        .lines()
        .rev()
        .find(|l| l.contains("RESULT merged: isolated-sum="))?;
    let num = |key: &str| -> Option<u64> {
        let i = line.find(key)? + key.len();
        let n: String = line[i..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect();
        n.parse().ok()
    };
    let semdiff = if log.contains("no semantic drift flagged") {
        Some(0)
    } else {
        log.lines().rev().find_map(|l| {
            let rest = l.trim_start().strip_prefix("FLAGGED ")?;
            rest.split_whitespace().next()?.parse().ok()
        })
    };
    Some(Score {
        isolated: num("isolated-sum=")?,
        tree: num("whole-tree errors=")?,
        failing: num("classes still failing: ").unwrap_or(0),
        semdiff,
    })
}

/// How a variant stands to the reference, over the jars both have.
#[derive(Clone, Debug, PartialEq)]
pub struct Cmp {
    pub reference: Score,
    pub variant: Score,
    /// `better`, `equal`, `worse` or `mixed` (better in one number, worse in
    /// another).
    pub verdict: &'static str,
    /// The jars whose numbers differ: `jar ref→variant`.
    pub differs: Vec<String>,
}

/// Compares the totals number by number (semdiff only when both measured it).
pub fn compare(reference: &BTreeMap<String, Score>, variant: &BTreeMap<String, Score>) -> Cmp {
    let (mut r, mut v) = (Score::default(), Score::default());
    r.semdiff = Some(0);
    v.semdiff = Some(0);
    let mut differs = Vec::new();
    for (jar, a) in reference {
        let Some(b) = variant.get(jar) else { continue };
        r.add(a);
        v.add(b);
        if a != b {
            differs.push(format!("{jar} {}→{}", a.show(), b.show()));
        }
    }
    let (mut less, mut more) = (false, false);
    for (a, b) in r.parts().iter().zip(v.parts().iter()) {
        if let (Some(a), Some(b)) = (a, b) {
            less |= b < a;
            more |= b > a;
        }
    }
    let verdict = match (less, more) {
        (true, true) => "mixed",
        (true, false) => "better",
        (false, true) => "worse",
        (false, false) => "equal",
    };
    Cmp {
        reference: r,
        variant: v,
        verdict,
        differs,
    }
}

/// Whether a claim holds for a comparison's verdict.
pub fn claim_holds(claim: &str, verdict: &str) -> bool {
    match claim {
        "better" => verdict == "better",
        _ => matches!(verdict, "better" | "equal"),
    }
}

/// The control's spoiled engine list: the config cut down to its first
/// `[[engine]]` (what comes before it — `engines_root` — kept). None: a
/// config with fewer than two engines, which cannot be cut down.
pub fn spoil_engines(config: &str) -> Option<String> {
    let starts: Vec<usize> = config
        .match_indices("[[engine]]")
        .map(|(i, _)| i)
        .filter(|&i| i == 0 || config[..i].ends_with('\n'))
        .collect();
    if starts.len() < 2 {
        return None;
    }
    Some(config[..starts[1]].to_string())
}

/// The jars of the suite: files as given, a folder's `*.jar` / `*.JAR`
/// (sorted).
fn jars_of(s: &Suite, vars: &BTreeMap<&str, String>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for j in &s.jars {
        let p = expand(&subst(j, vars));
        if p.is_dir() {
            let mut v: Vec<PathBuf> = std::fs::read_dir(&p)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|f| f.extension().is_some_and(|x| x.eq_ignore_ascii_case("jar")))
                .collect();
            v.sort();
            out.extend(v);
        } else {
            out.push(p);
        }
    }
    out
}

fn stem_of(jar: &Path) -> String {
    jar.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The jars' keys: the file name, and for a name that two jars share also a
/// short hash of the path (`a/field.jar`, `b/field.jar` → `field-1a2b3c4d`,
/// `field-5e6f7a8b`), so that each has its own output, log and row.
pub fn jar_keys(jars: &[PathBuf]) -> Vec<(String, PathBuf)> {
    jars.iter()
        .map(|jar| {
            let stem = stem_of(jar);
            let shared = jars.iter().filter(|j| stem_of(j) == stem).count() > 1;
            let key = if shared {
                let h = Fnv::of(jar.as_os_str().as_encoded_bytes()) as u32;
                format!("{stem}-{h:08x}")
            } else {
                stem
            };
            (key, jar.clone())
        })
        .collect()
}

/// FNV-1a, 64 bits: a hash that stays the same from one build to the next
/// (keys and fingerprints are written to disk), not a secure one.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    fn feed(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    fn of(bytes: &[u8]) -> u64 {
        let mut h = Fnv::new();
        h.feed(bytes);
        h.0
    }
}

/// The hash and size of a file's bytes ("missing" when it cannot be read).
fn file_hash(p: &Path) -> String {
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(p) else {
        return "missing".into();
    };
    let (mut h, mut buf, mut size) = (Fnv::new(), vec![0u8; 1 << 16], 0u64);
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                h.feed(&buf[..n]);
                size += n as u64;
            }
            Err(_) => return "unreadable".into(),
        }
    }
    format!("{:016x} {size}", h.0)
}

/// The program a command name runs: a path as given, a bare name looked up
/// in `PATH`.
fn resolve_program(name: &str) -> PathBuf {
    if name.contains('/') {
        return PathBuf::from(name);
    }
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

/// What a decompile run's result depends on: the jar's bytes, the engine
/// config's bytes (the engines and their order), the options and the
/// Arlecchino binary (its path, size and modification time). A resumed run
/// reuses a log only when this is unchanged.
pub fn run_inputs(arlecchino: &str, jar: &Path, config: &Path, args: &[String]) -> String {
    let bin = resolve_program(arlecchino);
    let stamp = std::fs::metadata(&bin).map_or("missing".to_string(), |m| {
        let mtime = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        format!("{} {mtime}", m.len())
    });
    format!(
        "jar {}\nconfig {}\nargs {}\narlecchino {} {stamp}\n",
        file_hash(jar),
        file_hash(config),
        serde_json::to_string(args).unwrap_or_default(),
        bin.display()
    )
}

/// Decompiles every jar with one engine config; the numbers by jar key and
/// the jars that gave none. With `resume`, a log that holds a result is
/// reused only if its run had the same inputs (`{key}.inputs`).
fn decompile_all(
    s: &Suite,
    r: &Runner,
    dir: &Path,
    vars: &BTreeMap<&str, String>,
    label: &str,
    config: &Path,
    jars: &[(String, PathBuf)],
) -> (BTreeMap<String, Score>, Vec<String>) {
    let args: Vec<String> = s
        .decompile_args
        .clone()
        .unwrap_or_else(|| vec!["--no-metrics".into(), "--semdiff".into()])
        .iter()
        .map(|a| subst(a, vars))
        .collect();
    let vdir = dir.join(label);
    let _ = std::fs::create_dir_all(&vdir);
    let (mut got, mut missing) = (BTreeMap::new(), Vec::new());
    for (key, jar) in jars {
        let out = vdir.join(key);
        let mut argv = vec![
            vars["arlecchino"].clone(),
            "decompile".into(),
            jar.to_string_lossy().into_owned(),
            "-o".into(),
            out.to_string_lossy().into_owned(),
            "--config".into(),
            config.to_string_lossy().into_owned(),
        ];
        argv.extend(args.iter().cloned());
        let log = vdir.join(format!("{key}.log"));
        let stamp = vdir.join(format!("{key}.inputs"));
        let inputs = run_inputs(&vars["arlecchino"], jar, config, &args);
        if s.resume && std::fs::read_to_string(&stamp).is_ok_and(|t| t == inputs) {
            if let Some(sc) = parse_decompile(&std::fs::read_to_string(&log).unwrap_or_default()) {
                got.insert(key.clone(), sc);
                continue;
            }
        }
        let _ = std::fs::remove_file(&stamp);
        let _ = std::fs::remove_dir_all(&out);
        let e = r.run(&argv, None, &[], &log);
        // the trees are large and only the numbers are kept
        let _ = std::fs::remove_dir_all(&out);
        match parse_decompile(&std::fs::read_to_string(&log).unwrap_or_default()) {
            Some(sc) if !e.timed_out => {
                let _ = std::fs::write(&stamp, &inputs);
                got.insert(key.clone(), sc);
            }
            _ => missing.push(format!("{key} ({})", ended(&e))),
        }
    }
    (got, missing)
}

/// engine-order: every variant over every jar, compared with the reference;
/// a table of all the numbers (`engine-order.md`), a row per variant and the
/// built-in control (the reference cut down to one engine must be worse).
fn engine_order(s: &Suite, r: &Runner, dir: &Path, vars: &BTreeMap<&str, String>) -> Vec<Row> {
    let row = |what: String, verdict: &str, detail: String| Row {
        suite: s.name.clone(),
        what,
        verdict: verdict.into(),
        detail,
    };
    let jars = jars_of(s, vars);
    if jars.is_empty() {
        return vec![row("jars".into(), "FAILED", "no jar found".into())];
    }
    let jars = jar_keys(&jars);
    let ref_name = s
        .reference
        .clone()
        .unwrap_or_else(|| s.variants[0].name.clone());
    let mut results: Vec<(&Variant, BTreeMap<String, Score>, Vec<String>)> = Vec::new();
    for v in &s.variants {
        let cfg = expand(&subst(&v.config, vars));
        let (got, missing) = decompile_all(s, r, dir, vars, &v.name, &cfg, &jars);
        results.push((v, got, missing));
    }
    let reference = results
        .iter()
        .find(|(v, _, _)| v.name == ref_name)
        .map(|(_, g, _)| g.clone())
        .unwrap_or_default();
    let table = dir.join("engine-order.md");
    let mut rows = Vec::new();
    let mut md = format!(
        "# engine-order: {}\n\nisolated / whole-tree (javac stops at 100) / still failing / semdiff; \
         reference: {ref_name}\n\n| jar |",
        s.name
    );
    for (v, _, _) in &results {
        let _ = write!(md, " {} |", v.name);
    }
    md.push_str("\n|---|");
    md.push_str(&"---:|".repeat(results.len()));
    md.push('\n');
    for (key, jar) in &jars {
        // a key that is not the file name: a name two jars share, told apart
        // by their paths
        if *key == stem_of(jar) {
            let _ = write!(md, "| {key} |");
        } else {
            let _ = write!(md, "| {key} ({}) |", jar.display());
        }
        for (_, g, _) in &results {
            let _ = write!(md, " {} |", g.get(key).map_or("—".into(), Score::show));
        }
        md.push('\n');
    }
    md.push_str("| **total vs reference** |");
    for (v, g, missing) in &results {
        let c = compare(&reference, g);
        let _ = write!(md, " **{}** ({}) |", c.variant.show(), c.verdict);
        let what = match &v.claim {
            Some(cl) => format!("variant {}: {cl} than {ref_name}", v.name),
            None => format!("variant {}", v.name),
        };
        let detail = format!(
            "{} {} vs {} ({}); differs: {}{}; {}",
            c.verdict,
            c.variant.show(),
            c.reference.show(),
            ref_name,
            if c.differs.is_empty() {
                "none".to_string()
            } else {
                c.differs.join(", ")
            },
            if missing.is_empty() {
                String::new()
            } else {
                format!("; NO RESULT: {}", missing.join(", "))
            },
            table.display()
        );
        let ok = missing.is_empty()
            && v.claim
                .as_deref()
                .is_none_or(|cl| claim_holds(cl, c.verdict));
        rows.push(row(what, if ok { "OK" } else { "FAIL" }, detail));
    }
    md.push('\n');
    // the comparison can fail: the reference with one engine left must come
    // out worse (a judge that calls it not-worse is blind)
    let what = "can-fail: the reference cut down to its first engine".to_string();
    let ref_cfg = s
        .variants
        .iter()
        .find(|v| v.name == ref_name)
        .map(|v| expand(&subst(&v.config, vars)));
    let ref_bad = results
        .iter()
        .any(|(v, g, m)| v.name == ref_name && (g.is_empty() || !m.is_empty()));
    let control = if ref_bad {
        row(what, "SKIP", "the reference itself gave no result".into())
    } else {
        let spoiled = ref_cfg
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| spoil_engines(&t));
        let path = dir.join("control-one-engine.toml");
        match spoiled.map(|t| std::fs::write(&path, t)) {
            Some(Ok(())) => {
                let (g, missing) =
                    decompile_all(s, r, dir, vars, "control-one-engine", &path, &jars);
                let c = compare(&reference, &g);
                let _ = writeln!(
                    md,
                    "control (first engine only): **{}** ({})",
                    c.variant.show(),
                    c.verdict
                );
                if !missing.is_empty() {
                    row(what, "BLIND", format!("no result: {}", missing.join(", ")))
                } else if claim_holds("not-worse", c.verdict) {
                    row(
                        what,
                        "BLIND",
                        format!(
                            "judged {} ({} vs {})",
                            c.verdict,
                            c.variant.show(),
                            c.reference.show()
                        ),
                    )
                } else {
                    row(
                        what,
                        "OK",
                        format!(
                            "caught — {} {} vs {}",
                            c.verdict,
                            c.variant.show(),
                            c.reference.show()
                        ),
                    )
                }
            }
            _ => row(
                what,
                "BLIND",
                "the reference config has fewer than two [[engine]] to cut down".into(),
            ),
        }
    };
    rows.push(control);
    let _ = std::fs::write(&table, &md);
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

    /// A fake `cargo` that behaves like libtest: a passed test's `SKIP:` line
    /// shows only with `--show-output`/`--nocapture`, and a flag given twice
    /// is refused. Arlecchino's determinism suite with a broken javac passed
    /// as `OK, 2 passed, 0 skipped` before the suite asked for the output.
    #[test]
    fn cargo_test_sees_the_skip_of_a_passed_test() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("cargo-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("bin")).unwrap();
        // written aside and installed by another process: no writable fd of
        // ours can be inherited by a parallel test's fork (ETXTBSY)
        let src = root.join("cargo.sh");
        std::fs::write(
            &src,
            "#!/bin/sh\necho \"$*\" >> \"$ARGS_LOG\"\nshow=0; seen=\n\
             for a; do case $a in --nocapture|--show-output)\n\
             case \" $seen \" in *\" $a \"*) echo \"error: Option '$a' given more than once\"; exit 101;; esac\n\
             seen=\"$seen $a\"; show=1;; esac; done\n\
             [ \"$show\" = 1 ] && [ -n \"$FAKE_SKIP\" ] && echo 'SKIP: javac missing'\n\
             echo 'test result: ok. 2 passed; 0 failed; 0 ignored'\n",
        )
        .unwrap();
        let st = std::process::Command::new("install")
            .arg("-m")
            .arg("755")
            .arg(&src)
            .arg(root.join("bin/cargo"))
            .status()
            .unwrap();
        assert!(st.success());
        let dir = root.join("work");
        std::fs::create_dir_all(&dir).unwrap();
        let args_log = root.join("args.log");
        let path = format!(
            "{}:{}",
            root.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let run = |filter: Option<&str>, skip: bool| -> Row {
            let mut env = quiet_env(&dir);
            env.push(("PATH".into(), path.clone()));
            env.push(("ARGS_LOG".into(), args_log.to_string_lossy().into_owned()));
            env.push(("FAKE_SKIP".into(), if skip { "1" } else { "" }.into()));
            let r = Runner {
                env,
                timeout: Duration::from_secs(30),
            };
            let s = Suite {
                name: "determinism".into(),
                kind: "cargo-test".into(),
                source: Some(root.to_string_lossy().into_owned()),
                test: Some("determinism".into()),
                filter: filter.map(str::to_string),
                ..Suite::default()
            };
            cargo_test(&Config::default(), &s, &r, &dir)
        };
        let row = run(None, true);
        assert_eq!(row.verdict, "FAIL", "{}", row.detail);
        assert!(row.detail.contains("1 skipped"), "{}", row.detail);
        let row = run(Some("frames"), true);
        assert_eq!(row.verdict, "FAIL", "{}", row.detail);
        // the old workaround in a corpus file is not doubled
        let row = run(Some("--nocapture"), true);
        assert_eq!(row.verdict, "FAIL", "{}", row.detail);
        assert!(row.detail.contains("1 skipped"), "{}", row.detail);
        let row = run(None, false);
        assert_eq!(row.verdict, "OK", "{}", row.detail);
        let log = std::fs::read_to_string(&args_log).unwrap();
        assert_eq!(
            log.lines().collect::<Vec<_>>(),
            [
                "test --test determinism -- --show-output",
                "test --test determinism -- frames --show-output",
                "test --test determinism -- --nocapture",
                "test --test determinism -- --show-output",
            ]
        );
        let _ = std::fs::remove_dir_all(&root);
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

    /// `--update-recordings`: a recording that no longer replays gets the
    /// frames of the runtime under test (its events and the rest kept, the
    /// old file backed up) — but only when two independent replays of the new
    /// file match; a runtime that draws differently in the second replay is
    /// left red and its recording untouched.
    #[test]
    fn update_recordings_rerecords_only_what_replays_twice() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("rerecord-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("pt")).unwrap();
        // a fake `arlecchino replay`: the runtime under test draws "fresh";
        // the flaky game draws something else in the second verifying replay
        let arl = root.join("arlecchino");
        crate::test_support::write_script(
            &arl,
            "#!/bin/sh\nfile=$2; shift 2; hashes=; jar=; out=\n\
             while [ $# -gt 0 ]; do case $1 in --hashes-out) hashes=$2; shift;; --jar) jar=$2; shift;; -o) out=$2; shift;; esac; shift; done\n\
             [ -n \"$hashes\" ] && printf '{\"ticks\": 3, \"env\": {\"codec\": \"codec-1/x\"}, \"frames\": [{\"tick\": 0, \"sha256\": \"fresh\"}]}\\n' > \"$hashes\"\n\
             case ${jar##*/}:${out##*/} in flaky.jar:verify-2) exit 5;; esac\n\
             grep -q '\"fresh\"' \"$file\" && exit 0\nexit 5\n",
        );
        let old = r#"{"format":"midp-playthrough","ticks":3,"env":{"text":"t"},"meta":{"source":"tick script"},"events":[{"tick":1,"key":"FIRE","action":"press"}],"frames":[{"tick":0,"sha256":"stale"}]}"#;
        let mut list = String::from("# name\tticks\tplaythrough\tjar\n");
        for g in ["good", "flaky"] {
            std::fs::write(root.join(format!("pt/{g}.json")), old).unwrap();
            std::fs::write(root.join(format!("{g}.jar")), "PK").unwrap();
            let _ = writeln!(
                list,
                "{g}\t3\t{}\t{}",
                root.join(format!("pt/{g}.json")).display(),
                root.join(format!("{g}.jar")).display()
            );
        }
        std::fs::write(root.join("list.tsv"), list).unwrap();
        let cfg = Config::default();
        let s = Suite {
            name: "game-regressions".into(),
            kind: "replay-list".into(),
            list: Some(root.join("list.tsv").to_string_lossy().into_owned()),
            arlecchino: Some(arl.to_string_lossy().into_owned()),
            spoil: Some(false),
            ..Suite::default()
        };
        let dir = root.join("work");
        std::fs::create_dir_all(&dir).unwrap();
        let r = Runner {
            env: quiet_env(&dir),
            timeout: Duration::from_secs(30),
        };
        let v = |rows: &[Row]| -> Vec<String> { rows.iter().map(|r| r.verdict.clone()).collect() };
        // a plain run: both stale, nothing written
        assert_eq!(
            v(&replay_list(&cfg, &s, &r, &dir, false).unwrap()),
            ["NEW", "NEW"]
        );
        assert_eq!(
            std::fs::read_to_string(root.join("pt/good.json")).unwrap(),
            old
        );
        // --update-recordings
        let rows = replay_list(&cfg, &s, &r, &dir, true).unwrap();
        assert_eq!(
            v(&rows),
            ["REC", "NEW"],
            "{:?}",
            rows.iter().map(|r| &r.detail).collect::<Vec<_>>()
        );
        assert!(rows[1].detail.contains("replay 2"), "{}", rows[1].detail);
        let new: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("pt/good.json")).unwrap())
                .unwrap();
        assert_eq!(new["frames"][0]["sha256"], "fresh");
        assert_eq!(new["events"][0]["key"], "FIRE", "the events are kept");
        assert_eq!(new["meta"]["source"], "tick script");
        assert_eq!(new["meta"]["jvm_math"], "fdlibm");
        assert_eq!(
            (new["env"]["text"].as_str(), new["env"]["codec"].as_str()),
            (Some("t"), Some("codec-1/x"))
        );
        let backups: Vec<_> = std::fs::read_dir(root.join("pt"))
            .unwrap()
            .map(|d| d.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".before-"))
            .collect();
        assert_eq!(backups.len(), 1, "{backups:?}");
        assert!(backups[0].starts_with("good.before-"));
        assert_eq!(
            std::fs::read_to_string(root.join("pt").join(&backups[0])).unwrap(),
            old
        );
        assert_eq!(
            std::fs::read_to_string(root.join("pt/flaky.json")).unwrap(),
            old,
            "a flaky game is not re-recorded"
        );
        // the next plain run: the re-recorded game replays
        assert_eq!(
            v(&replay_list(&cfg, &s, &r, &dir, false).unwrap()),
            ["OK", "NEW"]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rerecorded_keeps_the_recording_and_refuses_a_short_run() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(19_723), "2024-01-01");
        assert_eq!(civil_date(20_807), "2026-12-20");
        let old = r#"{"ticks":5,"events":[],"frames":[{"tick":0,"sha256":"a"}]}"#;
        let short = r#"{"ticks":4,"frames":[{"tick":0,"sha256":"b"}]}"#;
        assert!(rerecorded(old, short, "s")
            .unwrap_err()
            .contains("4 ticks of 5"));
        assert!(rerecorded(old, r#"{"ticks":5,"frames":[]}"#, "s").is_err());
        let t = rerecorded(
            old,
            r#"{"ticks":5,"frames":[{"tick":0,"sha256":"b"}]}"#,
            "s",
        )
        .unwrap();
        assert!(t.contains("\n    {\"sha256\":\"b\",\"tick\":0}\n"), "{t}");
        assert!(t.find("\"ticks\"").unwrap() < t.find("\"frames\"").unwrap());
    }

    /// engine-order: the variants are read, a suite without two of them, with
    /// an unknown claim or a reference that is no variant is refused.
    #[test]
    fn engine_order_suites_are_read_and_checked() {
        let s = suites_of(
            "[[suite]]\nname = \"order\"\nkind = \"engine-order\"\njars = [\"~/j2me\"]\n\
             reference = \"now\"\n\
             [[suite.variant]]\nname = \"now\"\nconfig = \"a.toml\"\n\
             [[suite.variant]]\nname = \"sf-first\"\nconfig = \"b.toml\"\nclaim = \"not-worse\"\n",
        )
        .unwrap();
        assert_eq!(s[0].variants.len(), 2);
        assert!(!s[0].resume);
        assert_eq!(s[0].variants[1].claim.as_deref(), Some("not-worse"));
        assert_eq!(s[0].validate(), Ok(()));
        let mut one = s[0].clone();
        one.variants.truncate(1);
        assert!(one.validate().unwrap_err().contains("two"));
        let mut claim = s[0].clone();
        claim.variants[1].claim = Some("faster".into());
        assert!(claim.validate().unwrap_err().contains("faster"));
        let mut r = s[0].clone();
        r.reference = Some("nope".into());
        assert!(r.validate().unwrap_err().contains("nope"));
        let mut nojar = s[0].clone();
        nojar.jars.clear();
        assert!(nojar.validate().unwrap_err().contains("jars"));
    }

    /// The numbers of a decompile log: the last RESULT line, semdiff flagged
    /// or clean, and no result at all.
    #[test]
    fn decompile_numbers_are_read() {
        let log = "RESULT merged: isolated-sum=9, whole-tree errors=9 (classes still failing: 3)\n\
                   …\nRESULT merged: isolated-sum=3, whole-tree errors=100 (classes still failing: 2)\n\
                   == semdiff ==\n  FLAGGED 4 method(s) across 2 class(es):\n";
        assert_eq!(
            parse_decompile(log),
            Some(Score {
                isolated: 3,
                tree: 100,
                failing: 2,
                semdiff: Some(4)
            })
        );
        let clean = "RESULT merged: isolated-sum=0, whole-tree errors=0 (classes still failing: 0)\n  no semantic drift flagged.\n";
        assert_eq!(parse_decompile(clean).unwrap().semdiff, Some(0));
        let nosem =
            "RESULT merged: isolated-sum=1, whole-tree errors=2 (classes still failing: 1)\n";
        assert_eq!(parse_decompile(nosem).unwrap().semdiff, None);
        assert_eq!(parse_decompile("error: no java\n"), None);
    }

    /// Totals decide: lower in one number and no higher in any is better, the
    /// other way round worse, both ways mixed; a claim holds only as stated.
    #[test]
    fn variants_compare_by_their_totals() {
        let sc = |i, t, f, s| Score {
            isolated: i,
            tree: t,
            failing: f,
            semdiff: Some(s),
        };
        let m = |v: &[(&str, Score)]| -> BTreeMap<String, Score> {
            v.iter().map(|(k, s)| (k.to_string(), *s)).collect()
        };
        let r = m(&[("a", sc(5, 5, 2, 0)), ("b", sc(1, 1, 1, 0))]);
        assert_eq!(compare(&r, &r).verdict, "equal");
        assert!(compare(&r, &r).differs.is_empty());
        let better = m(&[("a", sc(3, 3, 2, 0)), ("b", sc(1, 1, 1, 0))]);
        let c = compare(&r, &better);
        assert_eq!(c.verdict, "better");
        assert_eq!(c.differs, vec!["a 5/5/2/0→3/3/2/0".to_string()]);
        assert_eq!(c.variant.show(), "4/4/3/0");
        let worse = m(&[("a", sc(5, 5, 2, 0)), ("b", sc(1, 1, 1, 2))]);
        assert_eq!(compare(&r, &worse).verdict, "worse");
        let mixed = m(&[("a", sc(3, 3, 2, 0)), ("b", sc(1, 1, 1, 2))]);
        assert_eq!(compare(&r, &mixed).verdict, "mixed");
        assert!(claim_holds("not-worse", "equal") && claim_holds("not-worse", "better"));
        assert!(!claim_holds("not-worse", "mixed") && !claim_holds("not-worse", "worse"));
        assert!(!claim_holds("better", "equal") && claim_holds("better", "better"));
        // semdiff unmeasured on one side: compared without it
        let nos = m(&[
            (
                "a",
                Score {
                    semdiff: None,
                    ..sc(5, 5, 2, 0)
                },
            ),
            ("b", sc(1, 1, 1, 9)),
        ]);
        assert_eq!(compare(&r, &nos).verdict, "equal");
    }

    /// The control's engine list: the header and the first engine only.
    #[test]
    fn the_spoiled_engine_list_keeps_one_engine() {
        let cfg = "engines_root = \"~/e\"\n\n[[engine]]\nname = \"vineflower\"\n# [[engine]] in a comment\n\n[[engine]]\nname = \"cfr\"\n";
        let t = spoil_engines(cfg).unwrap();
        assert!(
            t.contains("engines_root") && t.contains("vineflower"),
            "{t}"
        );
        assert!(!t.contains("cfr"), "{t}");
        assert_eq!(spoil_engines("[[engine]]\nname = \"one\"\n"), None);
    }

    /// A scratch folder with a fake `arlecchino decompile`: its isolated sum
    /// is the `n=` of the config plus the number in the jar, and each run
    /// is counted in `runs`.
    fn fake_decompile(name: &str) -> (PathBuf, PathBuf, Runner) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("work")).unwrap();
        let arl = root.join("arlecchino");
        crate::test_support::write_script(
            &arl,
            "#!/bin/sh\necho run >> \"$(dirname \"$0\")/runs\"\n\
             n=$(sed -n 's/^n=//p' \"$6\"); j=$(cat \"$2\")\n\
             echo \"RESULT merged: isolated-sum=$((n + j)), whole-tree errors=0 (classes still failing: 0)\"\n\
             echo '  no semantic drift flagged.'\n",
        );
        let r = Runner {
            env: quiet_env(&root.join("work")),
            timeout: Duration::from_secs(30),
        };
        (root, arl, r)
    }

    fn runs(root: &Path) -> usize {
        std::fs::read_to_string(root.join("runs"))
            .unwrap_or_default()
            .lines()
            .count()
    }

    /// A resumed comparison reuses a log only when its run had the same
    /// inputs: a changed engine config, jar, option or Arlecchino binary is
    /// decompiled again, not judged by the old numbers.
    #[test]
    fn resume_reuses_a_log_only_for_the_same_inputs() {
        let (root, arl, r) = fake_decompile("resume");
        let (jar, cfg) = (root.join("game.jar"), root.join("engines.toml"));
        std::fs::write(&jar, "0").unwrap();
        std::fs::write(&cfg, "n=5\n").unwrap();
        let mut s = Suite {
            resume: true,
            ..Suite::default()
        };
        let mut vars = BTreeMap::new();
        vars.insert("arlecchino", arl.to_string_lossy().into_owned());
        let dir = root.join("work");
        let jars = jar_keys(std::slice::from_ref(&jar));
        let isolated = |s: &Suite| {
            let (got, missing) = decompile_all(s, &r, &dir, &vars, "v", &cfg, &jars);
            assert!(missing.is_empty(), "{missing:?}");
            got["game"].isolated
        };
        assert_eq!((isolated(&s), runs(&root)), (5, 1));
        assert_eq!((isolated(&s), runs(&root)), (5, 1), "same inputs: reused");
        std::fs::write(&cfg, "n=7\n").unwrap();
        assert_eq!((isolated(&s), runs(&root)), (7, 2), "another engine list");
        std::fs::write(&jar, "1").unwrap();
        assert_eq!((isolated(&s), runs(&root)), (8, 3), "another jar");
        s.decompile_args = Some(vec!["--no-metrics".into()]);
        assert_eq!((isolated(&s), runs(&root)), (8, 4), "other options");
        let mut script = std::fs::read_to_string(&arl).unwrap();
        script.push_str("# rebuilt\n");
        crate::test_support::write_script(&arl, &script);
        assert_eq!((isolated(&s), runs(&root)), (8, 5), "another binary");
        assert_eq!((isolated(&s), runs(&root)), (8, 5), "and reused again");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Two jars with one file name in different folders each get their own
    /// key, log and numbers, and the report tells them apart by path.
    #[test]
    fn jars_with_one_name_in_two_folders_are_kept_apart() {
        let (root, arl, r) = fake_decompile("same-name");
        for (d, n) in [("a", "1"), ("b", "2")] {
            std::fs::create_dir_all(root.join(d)).unwrap();
            std::fs::write(root.join(d).join("field.jar"), n).unwrap();
        }
        std::fs::write(root.join("a").join("other.jar"), "3").unwrap();
        for (c, n) in [("ref.toml", "0"), ("alt.toml", "0")] {
            std::fs::write(root.join(c), format!("n={n}\n")).unwrap();
        }
        let s = Suite {
            name: "order".into(),
            kind: "engine-order".into(),
            jars: vec![
                root.join("a").to_string_lossy().into_owned(),
                root.join("b").to_string_lossy().into_owned(),
            ],
            variants: ["ref", "alt"]
                .iter()
                .map(|v| Variant {
                    name: (*v).into(),
                    config: root
                        .join(format!("{v}.toml"))
                        .to_string_lossy()
                        .into_owned(),
                    claim: None,
                })
                .collect(),
            ..Suite::default()
        };
        let mut vars = BTreeMap::new();
        vars.insert("arlecchino", arl.to_string_lossy().into_owned());
        let dir = root.join("work");
        let keys = jar_keys(&jars_of(&s, &vars));
        let names: Vec<&str> = keys.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names.len(), 3);
        assert_eq!(names[1], "other", "a name of its own stays as it is");
        assert!(names[0].starts_with("field-") && names[2].starts_with("field-"));
        assert_ne!(names[0], names[2]);
        let (got, missing) =
            decompile_all(&s, &r, &dir, &vars, "ref", &root.join("ref.toml"), &keys);
        assert!(missing.is_empty(), "{missing:?}");
        let sums: Vec<u64> = names.iter().map(|k| got[*k].isolated).collect();
        assert_eq!(sums, [1, 3, 2], "each jar keeps its own numbers");
        engine_order(&s, &r, &dir, &vars);
        let md = std::fs::read_to_string(dir.join("engine-order.md")).unwrap();
        for d in ["a", "b"] {
            let p = root.join(d).join("field.jar");
            assert!(md.contains(&format!("({}) |", p.display())), "{md}");
        }
        assert!(md.contains("| other |"), "{md}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
