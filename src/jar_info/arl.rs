//! `jar-info` asks Arlecchino whether a jar is a MIDletPascal program.
//!
//! Arlecchino's `pascal-check` reads the program itself — the compiler's
//! frame and templates in the bytecode — and so also knows a program whose
//! runtime classes an obfuscator renamed (`M` is found through the type of
//! a field of `FW`). Its verdict carries the compiler's version, whether the
//! program is obfuscated and the roles of the classes it identified. This
//! module runs it and reads its JSON; Brighella's own check (the runtime's
//! class names, [`super::analyse_bytes`]) stays as the fallback when no
//! `arlecchino` is there, and every report says who answered.
//!
//! Which `arlecchino`: `--arlecchino BIN`, then `[tools] arlecchino` of the
//! jar-index config, then `[tools] arlecchino` of the `j2me-check` corpus it
//! names (the binary the other J2ME subcommands run), then `arlecchino` in
//! `PATH`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{JarInfo, Maker};
use crate::j2me::expand;

/// Paths given to one run of `pascal-check` (the command line stays short).
const CHUNK: usize = 200;

/// One run of `pascal-check` is killed after this long.
const LIMIT: Duration = Duration::from_secs(300);

/// The `arlecchino` asked, and where it was named.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Tool {
    pub bin: String,
    /// "--arlecchino", "jar-index [tools]", "corpus [tools]" or "PATH".
    pub from: String,
}

/// Picks the `arlecchino` to ask; `None` when none is named and none is in
/// `PATH`.
pub fn find(
    given: Option<&str>,
    index_tools: Option<&str>,
    corpus: Option<&toml::Value>,
    path_var: Option<&std::ffi::OsStr>,
) -> Option<Tool> {
    let named = |p: &str, from: &str| Tool {
        bin: expand(p).to_string_lossy().into_owned(),
        from: from.to_string(),
    };
    if let Some(p) = given {
        return Some(named(p, "--arlecchino"));
    }
    if let Some(p) = index_tools {
        return Some(named(p, "jar-index [tools]"));
    }
    if let Some(p) = corpus
        .and_then(|c| c.get("tools"))
        .and_then(|t| t.get("arlecchino"))
        .and_then(toml::Value::as_str)
    {
        return Some(named(p, "corpus [tools]"));
    }
    let dirs = path_var?;
    std::env::split_paths(dirs)
        .map(|d| d.join("arlecchino"))
        .find(|p| is_executable(p))
        .map(|p| Tool {
            bin: p.to_string_lossy().into_owned(),
            from: "PATH".into(),
        })
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

/// Arlecchino's verdict on one jar (an entry of `pascal-check --json`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Verdict {
    pub path: String,
    #[serde(default)]
    pub pascal: bool,
    /// The compiler's version ("2.0x", "3.x").
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub version_why: Option<String>,
    /// Why it is not MIDletPascal.
    #[serde(default)]
    pub why: Option<String>,
    #[serde(default)]
    pub obfuscated: bool,
    /// Class → the role Arlecchino gave it ("midlet", "program", "strings"…).
    #[serde(default)]
    pub classes: BTreeMap<String, String>,
    #[serde(default)]
    pub main_class: Option<String>,
    #[serde(default)]
    pub midlet_class: Option<String>,
    #[serde(default)]
    pub evidence: Vec<String>,
    /// The jar could not be read.
    #[serde(default)]
    pub error: Option<String>,
}

impl Verdict {
    /// "MIDletPascal 2.0x, obfuscated" / "not MIDletPascal".
    pub fn label(&self) -> String {
        if let Some(e) = &self.error {
            return format!("unreadable: {e}");
        }
        if !self.pascal {
            return "not MIDletPascal".into();
        }
        let mut s = "MIDletPascal".to_string();
        if let Some(v) = &self.version {
            s.push(' ');
            s.push_str(v);
        }
        if self.obfuscated {
            s.push_str(", obfuscated");
        }
        s
    }

    /// "FW midlet, g program".
    pub fn roles(&self) -> String {
        self.classes
            .iter()
            .map(|(c, r)| format!("{c} {r}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// Reads the output of `pascal-check --json`: path → verdict.
pub fn parse(text: &str) -> Result<BTreeMap<String, Verdict>, String> {
    let v: Vec<Verdict> =
        serde_json::from_str(text).map_err(|e| format!("not pascal-check's JSON: {e}"))?;
    Ok(v.into_iter().map(|x| (x.path.clone(), x)).collect())
}

/// Runs `BIN pascal-check JAR… --json FILE` over the jars (in chunks), its
/// JSON and log in `scratch`. A jar missing from the answer has no verdict
/// (an older `arlecchino` prints an unreadable jar's error instead).
pub fn ask(
    bin: &str,
    jars: &[String],
    scratch: &Path,
) -> Result<BTreeMap<String, Verdict>, String> {
    std::fs::create_dir_all(scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
    let id = std::process::id();
    let json = scratch.join(format!("pascal-check-{id}.json"));
    let log = scratch.join(format!("pascal-check-{id}.log"));
    let mut all = BTreeMap::new();
    let res = (|| {
        for chunk in jars.chunks(CHUNK) {
            let _ = std::fs::remove_file(&json);
            run_one(bin, chunk, &json, &log)?;
            let text = std::fs::read_to_string(&json).map_err(|e| {
                format!(
                    "{bin} pascal-check wrote no JSON ({e}); its output: {}",
                    tail(&log)
                )
            })?;
            let got = parse(&text)?;
            // Arlecchino names a jar by the absolute path it was given;
            // the answer is keyed by the path asked about
            for j in chunk {
                if let Some(v) = got.get(absolute(j).to_string_lossy().as_ref()) {
                    all.insert(j.clone(), v.clone());
                }
            }
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&json);
    let _ = std::fs::remove_file(&log);
    res.map(|()| all)
}

fn run_one(bin: &str, jars: &[String], json: &Path, log: &Path) -> Result<(), String> {
    let out = std::fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let err = out.try_clone().map_err(|e| e.to_string())?;
    // paths first and `--json FILE` last: every jar path of the index is
    // absolute, so none is taken for an option
    let mut child = Command::new(bin)
        .arg("pascal-check")
        .args(jars.iter().map(|j| absolute(j)))
        .arg("--json")
        .arg(json)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .spawn()
        .map_err(|e| format!("{bin}: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) => {
                // 2 = some path could not be read: the others still have
                // their verdicts in the JSON
                return match st.code() {
                    Some(0) | Some(2) => Ok(()),
                    c => Err(format!(
                        "{bin} pascal-check ended with {c:?}: {}",
                        tail(log)
                    )),
                };
            }
            Ok(None) if start.elapsed() > LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "{bin} pascal-check took longer than {} s",
                    LIMIT.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("{bin}: {e}")),
        }
    }
}

fn absolute(p: &str) -> PathBuf {
    let p = PathBuf::from(p);
    if p.is_absolute() {
        p
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    }
}

fn tail(log: &Path) -> String {
    let t = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = t.lines().filter(|l| !l.trim().is_empty()).collect();
    let n = lines.len().saturating_sub(3);
    let s = lines[n..].join(" | ");
    if s.is_empty() {
        "(nothing)".into()
    } else {
        s
    }
}

/// Who answered whether a jar is MIDletPascal.
#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// Arlecchino's verdict.
    Arlecchino(Verdict),
    /// Brighella's own check; the reason Arlecchino did not answer.
    Own(String),
}

/// The jar as Arlecchino sees it: its verdict decides MIDletPascal or not.
/// A jar Brighella took for MobileBASIC stays so unless Arlecchino finds a
/// MIDletPascal program in it.
pub fn apply(j: &JarInfo, a: &Answer) -> JarInfo {
    let mut j = j.clone();
    if let Answer::Arlecchino(v) = a {
        if v.error.is_none() {
            if v.pascal {
                j.maker = Maker::MidletPascal;
            } else if j.maker == Maker::MidletPascal {
                j.maker = Maker::Java;
            }
        }
    }
    j
}

/// Brighella's own check and Arlecchino's verdict differ on MIDletPascal.
pub fn disagreement(own: &JarInfo, a: &Answer) -> Option<String> {
    let Answer::Arlecchino(v) = a else {
        return None;
    };
    if v.error.is_some() {
        return None;
    }
    let own_pascal = own.maker == Maker::MidletPascal;
    (own_pascal != v.pascal).then(|| {
        format!(
            "Brighella's own check says {}, Arlecchino says {}",
            if own_pascal {
                "MIDletPascal"
            } else {
                own.maker.label()
            },
            v.label()
        )
    })
}

/// The `made with` lines of one jar: who answered, Arlecchino's verdict and
/// roles, and the own check when it disagrees.
pub fn render(own: &JarInfo, a: &Answer, tool: Option<&Tool>) -> String {
    let mut o = String::new();
    match a {
        Answer::Arlecchino(v) => {
            let by = tool
                .map(|t| format!("{} ({})", t.bin, t.from))
                .unwrap_or_else(|| "arlecchino".into());
            o.push_str(&format!("  answered  by Arlecchino: {by}\n"));
            let why = if v.pascal {
                v.version_why
                    .as_ref()
                    .map(|w| format!(" — {w}"))
                    .unwrap_or_default()
            } else {
                v.why
                    .as_ref()
                    .map(|w| format!(" — {w}"))
                    .unwrap_or_default()
            };
            o.push_str(&format!("  pascal    {}{why}\n", v.label()));
            if v.pascal && !v.classes.is_empty() {
                o.push_str(&format!("  roles     {}\n", v.roles()));
            }
            if let Some(d) = disagreement(own, a) {
                o.push_str(&format!("  disagree  {d}\n"));
            }
        }
        Answer::Own(why) => {
            o.push_str(&format!(
                "  answered  by Brighella's own check (runtime class names): {why}\n"
            ));
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    const KALEOSTRA: &str = r#"[
      {"path": "/j/kaleostra.jar", "pascal": true, "version": "2.0x",
       "version_why": "from the order of FW's fields by type",
       "evidence": ["g.run() handler pops"], "classes": {"FW": "midlet", "g": "program"},
       "obfuscated": true, "main_class": "g", "midlet_class": "FW", "main_block": null,
       "methods": [{"class": "g", "name": "a", "kind": "function"}]},
      {"path": "/j/gc.jar", "pascal": false, "why": "no class FW"},
      {"path": "/j/broken.jar", "error": "not a zip"}
    ]"#;

    #[test]
    fn verdicts_are_read_with_roles_and_obfuscation() {
        let v = parse(KALEOSTRA).unwrap();
        let k = &v["/j/kaleostra.jar"];
        assert!(k.pascal && k.obfuscated);
        assert_eq!(k.label(), "MIDletPascal 2.0x, obfuscated");
        assert_eq!(k.roles(), "FW midlet, g program");
        assert_eq!(v["/j/gc.jar"].label(), "not MIDletPascal");
        assert_eq!(v["/j/broken.jar"].label(), "unreadable: not a zip");
        assert!(parse("pascal-check: no such file").is_err());
    }

    #[test]
    fn arlecchino_decides_and_disagreement_is_told() {
        let v = parse(KALEOSTRA).unwrap();
        let own = JarInfo {
            path: "/j/kaleostra.jar".into(),
            obfuscated: true,
            ..JarInfo::default()
        };
        let a = Answer::Arlecchino(v["/j/kaleostra.jar"].clone());
        assert_eq!(apply(&own, &a).maker, Maker::MidletPascal);
        let d = disagreement(&own, &a).unwrap();
        assert!(d.contains("own check says Java") && d.contains("MIDletPascal 2.0x"));
        let text = render(&own, &a, None);
        assert!(text.contains("answered  by Arlecchino"), "{text}");
        assert!(text.contains("roles     FW midlet, g program"), "{text}");
        assert!(text.contains("disagree"), "{text}");

        // the own check took it for MIDletPascal, Arlecchino does not
        let mut mp = own.clone();
        mp.maker = Maker::MidletPascal;
        let no = Answer::Arlecchino(v["/j/gc.jar"].clone());
        assert_eq!(apply(&mp, &no).maker, Maker::Java);
        assert!(disagreement(&mp, &no).is_some());
        // agreement: no line
        assert!(disagreement(&own, &no).is_none());
        // MobileBASIC stays when Arlecchino finds no Pascal program
        let mut mb = own.clone();
        mb.maker = Maker::MobileBasic;
        assert_eq!(apply(&mb, &no).maker, Maker::MobileBasic);
        // an unreadable jar: the own check stands, no disagreement
        let br = Answer::Arlecchino(v["/j/broken.jar"].clone());
        assert_eq!(apply(&mp, &br).maker, Maker::MidletPascal);
        assert!(disagreement(&mp, &br).is_none());
        // no arlecchino: said so
        let text = render(&own, &Answer::Own("no arlecchino".into()), None);
        assert!(text.contains("own check") && text.contains("no arlecchino"));
    }

    #[test]
    fn the_tool_is_found_in_order() {
        let corpus: toml::Value = toml::from_str("[tools]\narlecchino = \"/c/arl\"\n").unwrap();
        let t = find(Some("/g/arl"), Some("/i/arl"), Some(&corpus), None).unwrap();
        assert_eq!(
            (t.bin.as_str(), t.from.as_str()),
            ("/g/arl", "--arlecchino")
        );
        let t = find(None, Some("/i/arl"), Some(&corpus), None).unwrap();
        assert_eq!(t.from, "jar-index [tools]");
        let t = find(None, None, Some(&corpus), None).unwrap();
        assert_eq!(
            (t.bin.as_str(), t.from.as_str()),
            ("/c/arl", "corpus [tools]")
        );
        let dir = std::env::temp_dir().join(format!("brighella-arl-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(find(None, None, None, Some(dir.as_os_str())), None);
        crate::test_support::write_script(&dir.join("arlecchino"), "#!/bin/sh\nexit 0\n");
        let t = find(None, None, None, Some(dir.as_os_str())).unwrap();
        assert_eq!(t.from, "PATH");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_fake_arlecchino_is_asked_and_its_failures_reported() {
        let dir = std::env::temp_dir().join(format!("brighella-arl-ask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("arlecchino");
        // writes one verdict per path given, the path after --json is the file
        crate::test_support::write_script(
            &bin,
            r#"#!/bin/sh
[ "$1" = pascal-check ] || exit 9
shift
out=""; sep=""; json=""
while [ $# -gt 0 ]; do
  case "$1" in
    --json) json="$2"; shift 2; continue ;;
    *kaleo*) out="$out$sep{\"path\":\"$1\",\"pascal\":true,\"version\":\"2.0x\",\"obfuscated\":true,\"classes\":{\"FW\":\"midlet\",\"g\":\"program\"}}" ;;
    *) out="$out$sep{\"path\":\"$1\",\"pascal\":false,\"why\":\"no class FW\"}" ;;
  esac
  sep=","; shift
done
echo "[$out]" > "$json"
"#,
        );
        let jars = vec!["/j/kaleostra.jar".to_string(), "/j/gc.jar".to_string()];
        let v = ask(&bin.to_string_lossy(), &jars, &dir.join("scratch")).unwrap();
        assert!(v["/j/kaleostra.jar"].pascal);
        assert!(!v["/j/gc.jar"].pascal);
        // nothing left in the scratch folder
        assert_eq!(std::fs::read_dir(dir.join("scratch")).unwrap().count(), 0);

        // an arlecchino that fails says why
        let bad = dir.join("bad");
        crate::test_support::write_script(
            &bad,
            "#!/bin/sh\necho 'unknown subcommand' >&2\nexit 1\n",
        );
        let e = ask(&bad.to_string_lossy(), &jars, &dir.join("scratch")).unwrap_err();
        assert!(e.contains("unknown subcommand"), "{e}");
        // and a missing one too
        let e = ask("/nonexistent/arlecchino", &jars, &dir.join("scratch")).unwrap_err();
        assert!(e.contains("/nonexistent/arlecchino"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
