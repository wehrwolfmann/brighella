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
//! Every run is silent (null ALSA device, no audio server) and has the step's
//! time limit; Wine's own server is waited for (`wineserver -w`), never killed.

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::j2me::{expand, quiet_env, Config, Runner, StepEnd};

/// A `[[suite]]` of the corpus file.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Suite {
    pub name: String,
    /// `cargo-test`, `replay-list` or `wine-media`.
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
            k => Err(format!(
                "suite {}: unknown kind {k} (cargo-test, replay-list, wine-media)",
                self.name
            )),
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
    let r = Runner {
        env: quiet_env(&work),
        timeout: Duration::from_secs(cfg.check.timeout_s),
    };
    let mut rows = Vec::new();
    for s in suites {
        let dir = work.join(&s.name);
        let _ = std::fs::create_dir_all(&dir);
        match s.kind.as_str() {
            "cargo-test" => rows.push(cargo_test(cfg, s, &r, &dir)),
            "replay-list" => rows.extend(replay_list(cfg, s, &r, &dir)?),
            _ => rows.extend(wine_media(cfg, s, &r, &dir)),
        }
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
    let _ = writeln!(md, "\n{} checks, {} failed", rows.len(), bad);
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
    let mut argv = vec![
        "cargo".to_string(),
        "test".into(),
        "--test".into(),
        s.test.clone().unwrap_or_default(),
    ];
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
        rows.push(row(v, detail));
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
    // Wine's server of this prefix ends by itself; wait for it, never kill it
    let _ = r.run(
        &["wineserver".into(), "-w".into()],
        None,
        &env,
        &dir.join("wineserver.log"),
    );
    rows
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
}
