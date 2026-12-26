//! `tool-parity` suites: a tool rewritten (Python → Rust, an old build → a
//! new one) must give what the old one gave on the same real inputs.
//!
//! The reference outputs are taken once with the old tool, before it goes:
//! a folder per case under `golden`, holding `stdout.txt`, `stderr.txt`,
//! `exit.txt` (`exit N`) and every file the run wrote. The suite runs each
//! case's `argv` with the tool under test in an empty folder (`{out}`), its
//! standard output, error output and exit code saved the same way, and
//! compares every file of the case's golden folder with the file of the same
//! name in `{out}`: byte for byte (`compare = "bytes"`, the default), or by
//! numbers (`compare = "numbers"`: the text between numbers must be the same
//! and every number equal within `tolerance`, default 0). A file missing on
//! either side is a difference.
//!
//! **It can fail:** after a case matches, its golden is spoiled — every
//! non-empty golden file on its own (or only those the case's `spoil` names),
//! one byte changed (`numbers`: its first number moved by more than any
//! tolerance) — and the same comparison must reject each change, or the
//! case is BLIND. A case whose only non-empty file is `exit.txt` says so:
//! it compares the exit code and empty output, nothing more.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::j2me::expand;
use crate::j2me_suite::subst;

/// A `[[suite.case]]` of a `tool-parity` suite.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Case {
    /// The case's folder under the suite's `golden`, and its own under `{work}`.
    pub name: String,
    /// What runs (in `{out}`): `{out}`, `{golden}` (the suite's golden root)
    /// and the suite's placeholders (`{arlecchino}`, `{work}`, …) filled in.
    pub argv: Vec<String>,
    /// `bytes` (default) or `numbers`.
    #[serde(default)]
    pub compare: Option<String>,
    /// numbers: the largest difference allowed (default 0: equal).
    #[serde(default)]
    pub tolerance: Option<f64>,
    /// The golden files the control spoils, relative to the case's folder
    /// (`["names.tsv"]`): each must be there and not empty. Default: every
    /// non-empty golden file, each spoiled on its own.
    #[serde(default)]
    pub spoil: Option<Vec<String>>,
}

/// One line of the summary: what, verdict, detail.
pub type Line = (String, String, String);

pub fn validate(suite: &str, golden: &Option<String>, cases: &[Case]) -> Result<(), String> {
    if golden.as_deref().unwrap_or("").is_empty() {
        return Err(format!("suite {suite}: tool-parity needs golden"));
    }
    if cases.is_empty() {
        return Err(format!("suite {suite}: tool-parity needs [[suite.case]]"));
    }
    for c in cases {
        if c.argv.is_empty() {
            return Err(format!("suite {suite}: case {} needs argv", c.name));
        }
        if !matches!(c.compare.as_deref(), None | Some("bytes") | Some("numbers")) {
            return Err(format!(
                "suite {suite}: case {}: compare is bytes or numbers",
                c.name
            ));
        }
        if let Some(s) = &c.spoil {
            if s.is_empty() {
                return Err(format!(
                    "suite {suite}: case {}: spoil names no file (leave it out for every file)",
                    c.name
                ));
            }
            for f in s {
                let p = Path::new(f);
                let inside = !f.is_empty()
                    && p.is_relative()
                    && p.components()
                        .all(|x| matches!(x, std::path::Component::Normal(_)));
                if !inside {
                    return Err(format!(
                        "suite {suite}: case {}: spoil {f:?} is not a path inside the case's golden folder",
                        c.name
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Runs every case and its built-in control.
pub fn run(
    golden: &str,
    cases: &[Case],
    env: &[(String, String)],
    timeout: Duration,
    dir: &Path,
    vars: &BTreeMap<&str, String>,
) -> Vec<Line> {
    // absolute before they are substituted: the case runs in its own folder
    let root = absolute(&expand(golden));
    let dir = &absolute(dir);
    let mut out = Vec::new();
    for c in cases {
        let want = root.join(&c.name);
        let got = dir.join(&c.name);
        let numbers = c.compare.as_deref() == Some("numbers");
        let tol = c.tolerance.unwrap_or(0.0);
        let _ = std::fs::remove_dir_all(&got);
        if let Err(e) = std::fs::create_dir_all(&got) {
            out.push((
                c.name.clone(),
                "FAIL".into(),
                format!("{}: {e}", got.display()),
            ));
            continue;
        }
        if !want.is_dir() {
            out.push((
                c.name.clone(),
                "FAIL".into(),
                format!("no golden {}", want.display()),
            ));
            continue;
        }
        let mut v = vars.clone();
        v.insert("out", got.to_string_lossy().into_owned());
        v.insert("golden", root.to_string_lossy().into_owned());
        let argv: Vec<String> = c.argv.iter().map(|a| subst(a, &v)).collect();
        let t = Instant::now();
        let ran = run_split(&argv, &got, env, timeout);
        let secs = t.elapsed().as_secs_f64();
        let res = ran.and_then(|()| compare_dirs(&want, &got, numbers, tol));
        match res {
            Ok(d) => {
                out.push((
                    c.name.clone(),
                    "OK".into(),
                    format!("{d} ({secs:.1} s); {}", got.display()),
                ));
                out.push(control(c, &want, &got, numbers, tol));
            }
            Err(e) => out.push((
                c.name.clone(),
                "FAIL".into(),
                format!("{e}; {}", got.display()),
            )),
        }
    }
    out
}

/// The case's comparison on its golden spoiled: it must find the change.
///
/// Every compared file is spoiled on its own (or those the case's `spoil`
/// names), the others left as they are, and each change must be rejected:
/// spoiling only the first file by name would test `exit.txt` when the
/// table the case is about is `names.tsv`.
fn control(c: &Case, want: &Path, got: &Path, numbers: bool, tol: f64) -> Line {
    let what = format!("can-fail: {} against a spoiled golden", c.name);
    let non_empty = |f: &Path| std::fs::metadata(want.join(f)).is_ok_and(|m| m.len() > 0);
    let picks: Vec<PathBuf> = match &c.spoil {
        Some(named) => {
            let mut v = Vec::new();
            for f in named {
                let p = PathBuf::from(f);
                if !want.join(&p).is_file() {
                    return (
                        what,
                        "BLIND".into(),
                        format!("spoil {f}: not in the golden"),
                    );
                }
                if !non_empty(&p) {
                    return (
                        what,
                        "BLIND".into(),
                        format!("spoil {f}: empty in the golden, nothing to spoil"),
                    );
                }
                v.push(p);
            }
            v
        }
        None => list_files(want)
            .unwrap_or_default()
            .into_iter()
            .filter(|f| non_empty(f))
            .collect(),
    };
    if picks.is_empty() {
        return (
            what,
            "BLIND".into(),
            "every golden file is empty: nothing to spoil".into(),
        );
    }
    let mut caught = Vec::new();
    let mut missed = Vec::new();
    for rel in &picks {
        let read = |p: PathBuf| std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()));
        let (golden, mine) = match (read(want.join(rel)), read(got.join(rel))) {
            (Ok(a), Ok(b)) => (a, b),
            (Err(e), _) | (_, Err(e)) => {
                return (what, "BLIND".into(), format!("cannot spoil: {e}"));
            }
        };
        let spoiled = spoil(&golden, numbers, tol);
        match compare_bytes(&spoiled, &mine, numbers, tol) {
            Err(_) => caught.push(rel.display().to_string()),
            Ok(_) => missed.push(rel.display().to_string()),
        }
    }
    if !missed.is_empty() {
        return (
            what,
            "BLIND".into(),
            format!("a spoiled golden still matches: {}", missed.join(", ")),
        );
    }
    if caught == ["exit.txt"] {
        return (
            what,
            "OK".into(),
            "exit.txt caught; it is the only file with content: this case compares the exit code and empty output, nothing more".into(),
        );
    }
    (
        what,
        "OK".into(),
        format!(
            "each of {} spoiled files caught: {}",
            caught.len(),
            caught.join(", ")
        ),
    )
}

/// One byte changed (the last), or — numbers — the first number moved by
/// more than the tolerance.
pub fn spoil(data: &[u8], numbers: bool, tol: f64) -> Vec<u8> {
    if numbers {
        let text = String::from_utf8_lossy(data);
        if let Some((a, b, v)) = tokens(&text).into_iter().find_map(|t| match t {
            Tok::Num(a, b, v) => Some((a, b, v)),
            Tok::Text(..) => None,
        }) {
            let moved = v + 1.0 + tol.abs() * 2.0;
            return format!("{}{moved}{}", &text[..a], &text[b..]).into_bytes();
        }
    }
    let mut d = data.to_vec();
    match d.last_mut() {
        Some(b) => *b ^= 1,
        None => d.push(b'x'),
    }
    d
}

/// Every file under `root`, as paths relative to it, sorted.
pub fn list_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut todo = vec![PathBuf::new()];
    while let Some(rel) = todo.pop() {
        let rd = std::fs::read_dir(root.join(&rel))
            .map_err(|e| format!("{}: {e}", root.join(&rel).display()))?;
        for e in rd.flatten() {
            let r = rel.join(e.file_name());
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                todo.push(r);
            } else {
                out.push(r);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Every file of `want` against `got` (and no file more in `got`).
pub fn compare_dirs(want: &Path, got: &Path, numbers: bool, tol: f64) -> Result<String, String> {
    let wf = list_files(want)?;
    let gf = list_files(got)?;
    if let Some(x) = gf.iter().find(|f| !wf.contains(f)) {
        return Err(format!("{}: not in the golden", x.display()));
    }
    let mut bytes = 0u64;
    for f in &wf {
        let a =
            std::fs::read(want.join(f)).map_err(|e| format!("{}: {e}", want.join(f).display()))?;
        let Ok(b) = std::fs::read(got.join(f)) else {
            return Err(format!("{}: not written", f.display()));
        };
        compare_bytes(&a, &b, numbers, tol).map_err(|e| format!("{}: {e}", f.display()))?;
        bytes += a.len() as u64;
    }
    let how = if numbers {
        "same text and numbers"
    } else {
        "identical"
    };
    Ok(format!("{} files, {bytes} bytes {how}", wf.len()))
}

/// `p` from the current folder when it is relative.
fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// An integer token (decimal or `0x` hex, no point, no exponent) without loss:
/// its value when it fits an i128, else its digits with the sign and leading
/// zeros normalised. None for a fractional token.
fn exact_int(s: &str) -> Option<Result<i128, String>> {
    let (neg, body) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let (digits, radix) = match body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        Some(h) => (h, 16),
        None => (body, 10),
    };
    let ok = !digits.is_empty()
        && digits.bytes().all(|c| match radix {
            16 => c.is_ascii_hexdigit(),
            _ => c.is_ascii_digit(),
        });
    if !ok {
        return None;
    }
    Some(match i128::from_str_radix(digits, radix) {
        Ok(v) => Ok(if neg { -v } else { v }),
        Err(_) => {
            let d = digits.trim_start_matches('0').to_ascii_lowercase();
            Err(format!("{}{radix}:{d}", if neg { "-" } else { "" }))
        }
    })
}

/// Two number tokens within `tol`: integers compared without loss, f64 only for
/// fractions (and integers too long for an i128 that differ, under a tolerance).
fn numbers_match(sa: &str, sb: &str, x: f64, y: f64, tol: f64) -> bool {
    match (exact_int(sa), exact_int(sb)) {
        (Some(Ok(a)), Some(Ok(b))) => a == b || (tol > 0.0 && a.abs_diff(b) as f64 <= tol),
        (Some(a), Some(b)) if a == b => true,
        (Some(_), Some(_)) if tol == 0.0 => false,
        _ => (x - y).abs() <= tol && x.is_nan() == y.is_nan(),
    }
}

/// The golden `a` against `b`: Ok, or where they part.
pub fn compare_bytes(a: &[u8], b: &[u8], numbers: bool, tol: f64) -> Result<(), String> {
    if a == b {
        return Ok(());
    }
    if !numbers {
        let at = a
            .iter()
            .zip(b)
            .position(|(x, y)| x != y)
            .unwrap_or(a.len().min(b.len()));
        let line = a[..at].iter().filter(|&&c| c == b'\n').count() + 1;
        return Err(format!(
            "differs at byte {at} (line {line}; {} vs {} bytes)",
            a.len(),
            b.len()
        ));
    }
    let (ta, tb) = (String::from_utf8_lossy(a), String::from_utf8_lossy(b));
    let (xa, xb) = (tokens(&ta), tokens(&tb));
    let line = |t: &str, at: usize| t[..at].matches('\n').count() + 1;
    for (i, (p, q)) in xa.iter().zip(&xb).enumerate() {
        match (p, q) {
            (Tok::Num(s, e, x), Tok::Num(s2, e2, y)) => {
                if !numbers_match(&ta[*s..*e], &tb[*s2..*e2], *x, *y, tol) {
                    return Err(format!(
                        "line {}: {} vs {} (token {i})",
                        line(&ta, *s),
                        &ta[*s..*e],
                        &tb[*s2..*e2]
                    ));
                }
            }
            (Tok::Text(s, e), Tok::Text(s2, e2)) if ta[*s..*e] == tb[*s2..*e2] => {}
            (Tok::Text(s, _) | Tok::Num(s, _, _), _) => {
                return Err(format!(
                    "line {}: the text differs (token {i})",
                    line(&ta, *s)
                ));
            }
        }
    }
    if xa.len() != xb.len() {
        return Err(format!("{} vs {} tokens", xa.len(), xb.len()));
    }
    Ok(())
}

#[derive(Debug, PartialEq)]
pub enum Tok {
    /// byte range
    Text(usize, usize),
    /// byte range, value
    Num(usize, usize, f64),
}

/// Text cut into numbers (`-12`, `3.5`, `1e-05`, `0x1f`) and the text between.
pub fn tokens(t: &str) -> Vec<Tok> {
    let b = t.as_bytes();
    let (mut out, mut i, mut text) = (Vec::new(), 0, 0);
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    while i < b.len() {
        let start = i;
        let neg = b[i] == b'-' && b.get(i + 1).is_some_and(u8::is_ascii_digit);
        let at_digit = b[i].is_ascii_digit() || neg;
        // a digit inside a word (`r4`, `utf8`) is part of the word
        if !at_digit || (start > 0 && word(b[start - 1])) {
            i += 1;
            continue;
        }
        let mut j = if neg { i + 1 } else { i };
        let value = if b[j] == b'0'
            && matches!(b.get(j + 1), Some(b'x' | b'X'))
            && b.get(j + 2).is_some_and(u8::is_ascii_hexdigit)
        {
            let k = j + 2;
            j = k;
            while j < b.len() && b[j].is_ascii_hexdigit() {
                j += 1;
            }
            let v = u64::from_str_radix(&t[k..j], 16)
                .map(|v| v as f64)
                .unwrap_or(f64::NAN);
            if neg {
                -v
            } else {
                v
            }
        } else {
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j + 1 < b.len() && b[j] == b'.' && b[j + 1].is_ascii_digit() {
                j += 1;
                while j < b.len() && b[j].is_ascii_digit() {
                    j += 1;
                }
            }
            if j < b.len() && matches!(b[j], b'e' | b'E') {
                let mut k = j + 1;
                if k < b.len() && matches!(b[k], b'+' | b'-') {
                    k += 1;
                }
                if k < b.len() && b[k].is_ascii_digit() {
                    while k < b.len() && b[k].is_ascii_digit() {
                        k += 1;
                    }
                    j = k;
                }
            }
            t[start..j].parse().unwrap_or(f64::NAN)
        };
        // a number glued to a word after it (`3rd`, `0abc`) is text
        if j < b.len() && word(b[j]) {
            i = j;
            continue;
        }
        if text < start {
            out.push(Tok::Text(text, start));
        }
        out.push(Tok::Num(start, j, value));
        i = j;
        text = j;
    }
    if text < b.len() {
        out.push(Tok::Text(text, b.len()));
    }
    out
}

/// Runs `argv` in `cwd`: standard output to `stdout.txt`, error output to
/// `stderr.txt`, `exit N` to `exit.txt`; the whole process group is killed at
/// the time limit.
fn run_split(
    argv: &[String],
    cwd: &Path,
    env: &[(String, String)],
    timeout: Duration,
) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let f = |n: &str| std::fs::File::create(cwd.join(n)).map_err(|e| format!("{n}: {e}"));
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(f("stdout.txt")?)
        .stderr(f("stderr.txt")?)
        .process_group(0);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", argv[0]))?;
    let t = Instant::now();
    loop {
        if let Ok(Some(s)) = child.try_wait() {
            let code = s.code().map_or("signal".to_string(), |c| c.to_string());
            return std::fs::write(cwd.join("exit.txt"), format!("exit {code}\n"))
                .map_err(|e| format!("exit.txt: {e}"));
        }
        if t.elapsed() > timeout {
            // SAFETY: kill(2) on the group the child leads (process_group(0)).
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            return Err(format!("timed out after {} s", timeout.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-tmp")
            .join(format!("parity-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn numbers_are_cut_out_of_the_text() {
        let t = "r4 = -12, x 3.5e-2 at 0x1f; 3rd";
        let nums: Vec<f64> = tokens(t)
            .into_iter()
            .filter_map(|k| {
                if let Tok::Num(_, _, v) = k {
                    Some(v)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(nums, [-12.0, 0.035, 31.0]);
    }

    #[test]
    fn bytes_must_match_exactly() {
        assert!(compare_bytes(b"a 1.0\n", b"a 1.0\n", false, 0.0).is_ok());
        let e = compare_bytes(b"a\nb 1.0\n", b"a\nb 1.00\n", false, 0.0).unwrap_err();
        assert!(e.contains("line 2"), "{e}");
        assert!(compare_bytes(b"x", b"", false, 0.0).is_err());
    }

    #[test]
    fn numbers_compare_by_value_and_tolerance() {
        assert!(compare_bytes(b"score 1.0 of 2", b"score 1.00 of 2.0", true, 0.0).is_ok());
        assert!(compare_bytes(b"score 1.0", b"score 1.01", true, 0.0).is_err());
        assert!(compare_bytes(b"score 1.0", b"score 1.01", true, 0.05).is_ok());
        assert!(compare_bytes(b"score 1", b"points 1", true, 0.0).is_err());
        assert!(compare_bytes(b"1 2", b"1 2 3", true, 0.0).is_err());
    }

    #[test]
    fn a_tool_parity_suite_reads_from_the_corpus_file() {
        let s = crate::j2me_suite::suites_of(
            "[[suite]]\nname = \"p\"\nkind = \"tool-parity\"\ngolden = \"~/g\"\n\
             [[suite.case]]\nname = \"a\"\nargv = [\"{arlecchino}\", \"mbas\", \"scan\", \"{out}\"]\n\
             [[suite.case]]\nname = \"b\"\nargv = [\"x\"]\ncompare = \"numbers\"\ntolerance = 0.5\n",
        )
        .unwrap();
        assert_eq!(s[0].cases.len(), 2);
        assert_eq!(s[0].cases[1].tolerance, Some(0.5));
        assert!(s[0].validate().is_ok());
        let mut bad = s[0].clone();
        bad.cases[1].compare = Some("lines".into());
        assert!(bad.validate().is_err());
        bad.cases.clear();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn a_spoiled_golden_is_caught() {
        for (data, numbers) in [
            (&b"edges: 21 of 26\n"[..], true),
            (b"\x00\x01binary", false),
            (b"", false),
        ] {
            let s = spoil(data, numbers, 0.5);
            assert!(compare_bytes(&s, data, numbers, 0.5).is_err(), "{data:?}");
        }
    }

    #[test]
    fn a_case_runs_matches_and_proves_it_can_fail() {
        let d = scratch("case");
        let golden = d.join("golden/echo");
        std::fs::create_dir_all(golden.join("out")).unwrap();
        std::fs::write(golden.join("stdout.txt"), "pairs: 14\n").unwrap();
        std::fs::write(golden.join("stderr.txt"), "").unwrap();
        std::fs::write(golden.join("exit.txt"), "exit 0\n").unwrap();
        std::fs::write(golden.join("out/a.tsv"), "x\t1\n").unwrap();
        // `{out}` as an argument of its own (`$1`): a folder with a space or
        // a quote in its name stays one word
        let case = |argv: &str| Case {
            name: "echo".into(),
            argv: vec![
                "sh".into(),
                "-c".into(),
                argv.into(),
                "sh".into(),
                "{out}".into(),
            ],
            compare: None,
            tolerance: None,
            spoil: None,
        };
        let vars = BTreeMap::new();
        let g = d.join("golden").to_string_lossy().into_owned();
        let work = d.join("work");
        let good = case("echo 'pairs: 14'; mkdir out; printf 'x\\t1\\n' > \"$1/out/a.tsv\"");
        let rows = run(
            &g,
            std::slice::from_ref(&good),
            &[],
            Duration::from_secs(20),
            &work,
            &vars,
        );
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].1, "OK", "{rows:?}");
        assert_eq!(
            (rows[1].0.as_str(), rows[1].1.as_str()),
            ("can-fail: echo against a spoiled golden", "OK")
        );
        // one number off, an extra file, a wrong exit code: each is a failure
        for bad in [
            "echo 'pairs: 15'; mkdir out; printf 'x\\t1\\n' > out/a.tsv",
            "echo 'pairs: 14'; mkdir out; printf 'x\\t1\\n' > out/a.tsv; touch extra",
            "echo 'pairs: 14'; mkdir out; printf 'x\\t1\\n' > out/a.tsv; exit 1",
        ] {
            let rows = run(&g, &[case(bad)], &[], Duration::from_secs(20), &work, &vars);
            assert_eq!(
                (rows.len(), rows[0].1.as_str()),
                (1, "FAIL"),
                "{bad}: {rows:?}"
            );
        }
        assert!(validate("s", &Some(g), &[good]).is_ok());
        assert!(validate("s", &None, &[case("true")]).is_err());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn integers_past_2_53_are_compared_without_loss() {
        // 2^53 + 1 and 2^53 are one f64
        let (a, b) = (
            &b"hash 9007199254740993\n"[..],
            &b"hash 9007199254740992\n"[..],
        );
        assert!(compare_bytes(a, b, true, 0.0).is_err());
        assert!(compare_bytes(a, a, true, 0.0).is_ok());
        assert!(compare_bytes(a, b, true, 1.0).is_ok());
        // past i128 and in hex too
        let big = "1".repeat(45);
        let big2 = format!("{}2", "1".repeat(44));
        assert!(compare_bytes(big.as_bytes(), big2.as_bytes(), true, 0.0).is_err());
        assert!(compare_bytes(b"0x20000000000001", b"0x20000000000000", true, 0.0).is_err());
        // fractions keep the tolerance
        assert!(compare_bytes(b"x 0.5", b"x 0.75", true, 0.3).is_ok());
        assert!(compare_bytes(b"x 0.5", b"x 0.75", true, 0.1).is_err());
    }

    #[test]
    fn a_relative_out_and_golden_point_where_they_say() {
        let d = scratch("relative");
        let golden = d.join("golden/rel");
        std::fs::create_dir_all(golden.join("out")).unwrap();
        std::fs::write(golden.join("stdout.txt"), "pairs: 14\n").unwrap();
        std::fs::write(golden.join("stderr.txt"), "").unwrap();
        std::fs::write(golden.join("exit.txt"), "exit 0\n").unwrap();
        std::fs::write(golden.join("out/a.tsv"), "x\t1\n").unwrap();
        // both given relative to the current folder (the crate's, under cargo test)
        let cwd = std::env::current_dir().unwrap();
        let rel = |p: &Path| p.strip_prefix(&cwd).unwrap().to_string_lossy().into_owned();
        let c = Case {
            name: "rel".into(),
            argv: vec![
                "sh".into(),
                "-c".into(),
                "cat \"$1/rel/stdout.txt\"; mkdir -p \"$2/out\"; printf 'x\\t1\\n' > \"$2/out/a.tsv\""
                    .into(),
                "sh".into(),
                "{golden}".into(),
                "{out}".into(),
            ],
            compare: None,
            tolerance: None,
            spoil: None,
        };
        let work = PathBuf::from(rel(&d.join("work")));
        let rows = run(
            &rel(&d.join("golden")),
            &[c],
            &[],
            Duration::from_secs(20),
            &work,
            &BTreeMap::new(),
        );
        assert_eq!(rows[0].1, "OK", "{rows:?}");
        let _ = std::fs::remove_dir_all(d);
    }

    /// A golden like arc-names-parity's: `-o names.tsv` in `{out}`, nothing
    /// on stdout. By name `exit.txt` comes first; the table must be spoiled
    /// (and caught) too, not only the exit code.
    #[test]
    fn the_control_spoils_the_table_not_just_the_first_file_by_name() {
        let d = scratch("control-table");
        let golden = d.join("golden/names");
        std::fs::create_dir_all(&golden).unwrap();
        std::fs::write(golden.join("exit.txt"), "exit 0\n").unwrap();
        std::fs::write(golden.join("names.tsv"), "0x1f\tGR/menu.png\n").unwrap();
        std::fs::write(golden.join("stdout.txt"), "").unwrap();
        std::fs::write(golden.join("stderr.txt"), "").unwrap();
        let case = |spoil: Option<Vec<String>>| Case {
            name: "names".into(),
            argv: vec![
                "sh".into(),
                "-c".into(),
                "printf '0x1f\\tGR/menu.png\\n' > names.tsv".into(),
            ],
            compare: None,
            tolerance: None,
            spoil,
        };
        let g = d.join("golden").to_string_lossy().into_owned();
        let work = d.join("work");
        let go = |c: Case| {
            run(
                &g,
                &[c],
                &[],
                Duration::from_secs(20),
                &work,
                &BTreeMap::new(),
            )
        };
        let rows = go(case(None));
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[1].1, "OK", "{rows:?}");
        assert!(
            rows[1].2.contains("names.tsv") && rows[1].2.contains("exit.txt"),
            "the table was not spoiled: {rows:?}"
        );
        // the main file named in the config: only it is spoiled
        let rows = go(case(Some(vec!["names.tsv".into()])));
        assert_eq!(rows[1].1, "OK", "{rows:?}");
        assert!(rows[1].2.contains("names.tsv"), "{rows:?}");
        assert!(!rows[1].2.contains("exit.txt"), "{rows:?}");
        // a named file the golden lacks, or one that is empty: BLIND, not OK
        for bad in ["names.json", "stdout.txt"] {
            let rows = go(case(Some(vec![bad.into()])));
            assert_eq!(rows[1].1, "BLIND", "{bad}: {rows:?}");
            assert!(rows[1].2.contains(bad), "{rows:?}");
        }
        // a run that writes nothing: only the exit code to spoil, said so
        std::fs::remove_file(golden.join("names.tsv")).unwrap();
        let mut quiet = case(None);
        quiet.argv = vec!["true".into()];
        let rows = go(quiet);
        assert_eq!(rows[1].1, "OK", "{rows:?}");
        assert!(rows[1].2.contains("only file with content"), "{rows:?}");
        // spoil must point inside the case's folder
        let g2 = Some(g.clone());
        for bad in [
            vec![],
            vec!["../x".to_string()],
            vec!["/etc/passwd".to_string()],
        ] {
            assert!(
                validate("s", &g2, &[case(Some(bad.clone()))]).is_err(),
                "{bad:?}"
            );
        }
        assert!(validate("s", &g2, &[case(Some(vec!["out/a.tsv".into()]))]).is_ok());
        let _ = std::fs::remove_dir_all(d);
    }
}
