//! The two executors of the search: the explore build of a port (fast — one
//! process per round, a `fork()` per branch, see Arlecchino's
//! `jrt/src/api/explore.rs`), and the original in midp-rt (slow — one JVM per
//! branch, the whole prefix replayed every time; for games without a port).
//!
//! Both get the same job — a chapter start (a playthrough header with its
//! stores), the prefix keys up to the fork tick, the branches — and give back
//! samples: per branch and sampled tick, the frame's hash, a small picture,
//! the values of the state and the coverage counters first hit.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use super::config::{expand, Ev};
use super::sh;

/// One branch of a job: keys at ticks counted from the fork point.
#[derive(Clone, Debug, PartialEq)]
pub struct Branch {
    pub ticks: i32,
    pub events: Vec<Ev>,
}

/// A round of the search.
pub struct Job<'a> {
    /// The chapter's playthrough header (with `rms`), without events/frames.
    pub header: &'a Value,
    /// Keys from the chapter's start up to `fork`.
    pub prefix: &'a [Ev],
    pub fork: i32,
    pub branches: &'a [Branch],
    pub sample_every: i32,
}

/// A sample: branch (-1: the fork point), tick boundary, frame hash, picture,
/// values, coverage ids first hit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sample {
    pub b: i32,
    pub t: i32,
    pub f: String,
    pub p: String,
    pub v: Vec<i64>,
    pub c: Vec<u32>,
}

/// The end of a branch: where it ended, why, and its stores.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct End {
    pub b: i32,
    pub end: Option<i32>,
    pub done: bool,
    pub stopped: Option<String>,
    pub rms: Value,
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub samples: Vec<Sample>,
    pub ends: Vec<End>,
    pub secs: f64,
    /// The prefix did not reach the fork point (the path no longer replays).
    pub prefix_failed: Option<String>,
}

pub trait Exec {
    /// The names of the values a sample carries.
    fn names(&self) -> &[String];
    fn run(&mut self, job: &Job) -> Result<Outcome, String>;
}

/// A playthrough: the header, keys and ticks (no frames).
pub fn playthrough(header: &Value, events: &[Ev], ticks: i32) -> Value {
    let mut p = header.clone();
    p["events"] = serde_json::to_value(events).unwrap_or(json!([]));
    p["ticks"] = json!(ticks);
    p["frames"] = json!([]);
    p
}

/// Parses the JSON lines of `--probe-out`.
pub fn parse_samples(text: &str) -> (Vec<String>, Vec<Sample>, Vec<End>) {
    let mut names = vec![];
    let mut samples = vec![];
    let mut ends = vec![];
    for line in text.lines() {
        let Ok(j) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(n) = j.get("names").and_then(|n| n.as_array()) {
            names = n
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect();
            continue;
        }
        let b = j["b"].as_i64().unwrap_or(-1) as i32;
        if j.get("end").is_some() {
            ends.push(End {
                b,
                end: j["end"].as_i64().map(|x| x as i32),
                done: j["done"].as_bool().unwrap_or(false),
                stopped: j["stopped"].as_str().map(String::from),
                rms: j["rms"].clone(),
            });
            continue;
        }
        samples.push(Sample {
            b,
            t: j["t"].as_i64().unwrap_or(0) as i32,
            f: j["f"].as_str().unwrap_or("").to_string(),
            p: j["p"].as_str().unwrap_or("").to_string(),
            v: j["v"]
                .as_array()
                .map(|a| a.iter().map(|x| x.as_i64().unwrap_or(0)).collect())
                .unwrap_or_default(),
            c: j["c"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_u64().map(|x| x as u32))
                        .collect()
                })
                .unwrap_or_default(),
        });
    }
    (names, samples, ends)
}

// ─────────────────────────────────────────────────────────────────────────────
// The port
// ─────────────────────────────────────────────────────────────────────────────

pub struct PortExec {
    pub bin: PathBuf,
    pub res: PathBuf,
    pub dir: PathBuf,
    pub runner: Vec<String>,
    /// The probe values asked for (indices into the full list), and their names.
    pub select: Vec<usize>,
    pub names: Vec<String>,
    pub branch_wall_ms: u64,
}

impl PortExec {
    /// Every value the probe of `bin` has (a run of one tick).
    pub fn all_names(
        bin: &Path,
        res: &Path,
        dir: &Path,
        header: &Value,
    ) -> Result<Vec<String>, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let p = dir.join("names.json");
        std::fs::write(&p, playthrough(header, &[], 1).to_string()).map_err(|e| e.to_string())?;
        let out = dir.join("names.jsonl");
        let argv = vec![
            bin.to_string_lossy().into_owned(),
            "--playthrough".into(),
            p.to_string_lossy().into_owned(),
            "--res-dir".into(),
            res.to_string_lossy().into_owned(),
            "--probe-out".into(),
            out.to_string_lossy().into_owned(),
        ];
        sh::run_logged(
            &argv,
            None,
            &[],
            &dir.join("names.log"),
            Duration::from_secs(120),
        );
        let (names, _, _) = parse_samples(&std::fs::read_to_string(&out).unwrap_or_default());
        if names.is_empty() {
            return Err(format!(
                "the probe of {} lists no values (see {})",
                bin.display(),
                dir.join("names.log").display()
            ));
        }
        Ok(names)
    }
}

impl Exec for PortExec {
    fn names(&self) -> &[String] {
        &self.names
    }

    fn run(&mut self, job: &Job) -> Result<Outcome, String> {
        let t = std::time::Instant::now();
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let pre = self.dir.join("prefix.json");
        std::fs::write(
            &pre,
            playthrough(job.header, job.prefix, job.fork).to_string(),
        )
        .map_err(|e| e.to_string())?;
        let br: Vec<Value> = job
            .branches
            .iter()
            .map(|b| json!({"ticks": b.ticks, "events": b.events}))
            .collect();
        let brf = self.dir.join("branches.json");
        std::fs::write(&brf, json!({ "branches": br }).to_string()).map_err(|e| e.to_string())?;
        let sel = self.dir.join("select.txt");
        let s: Vec<String> = self.select.iter().map(|i| i.to_string()).collect();
        std::fs::write(&sel, s.join("\n")).map_err(|e| e.to_string())?;
        let out = self.dir.join("samples.jsonl");
        let _ = std::fs::remove_file(&out);
        let mut argv: Vec<String> = self
            .runner
            .iter()
            .map(|r| expand(r).to_string_lossy().into_owned())
            .collect();
        argv.extend([
            self.bin.to_string_lossy().into_owned(),
            "--playthrough".into(),
            pre.to_string_lossy().into_owned(),
            "--res-dir".into(),
            self.res.to_string_lossy().into_owned(),
            "--probe-out".into(),
            out.to_string_lossy().into_owned(),
            "--probe-every".into(),
            job.sample_every.to_string(),
            "--branches".into(),
            brf.to_string_lossy().into_owned(),
            "--probe-select".into(),
            sel.to_string_lossy().into_owned(),
            "--branch-wall-ms".into(),
            self.branch_wall_ms.to_string(),
        ]);
        let limit = Duration::from_millis(self.branch_wall_ms * (job.branches.len() as u64 + 2));
        let code = sh::run_logged(&argv, None, &[], &self.dir.join("run.log"), limit);
        let (_, samples, ends) = parse_samples(&std::fs::read_to_string(&out).unwrap_or_default());
        let prefix_failed = match code {
            Some(0) => None,
            Some(c) => Some(format!(
                "exit {c}: {}",
                std::fs::read_to_string(self.dir.join("run.log"))
                    .unwrap_or_default()
                    .lines()
                    .last()
                    .unwrap_or("")
            )),
            None => Some("killed at the time limit".into()),
        };
        Ok(Outcome {
            samples,
            ends,
            secs: t.elapsed().as_secs_f64(),
            prefix_failed,
        })
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The original in midp-rt
// ─────────────────────────────────────────────────────────────────────────────

/// midp-rt's `--observe`: the values of the game's primitive fields, as a
/// running map, sampled at given ticks.
pub fn observe_at(text: &str, ticks: &[i32]) -> Vec<(i32, BTreeMap<String, i64>)> {
    let mut cur: BTreeMap<String, i64> = BTreeMap::new();
    let mut out = vec![];
    let mut want = ticks.iter().copied().peekable();
    for line in text.lines() {
        let Ok(j) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(t) = j.get("t").and_then(|t| t.as_i64()) else {
            continue;
        };
        // a line `t` holds the values read at boundary t
        while let Some(&w) = want.peek() {
            if (w as i64) < t {
                out.push((w, cur.clone()));
                want.next();
            } else {
                break;
            }
        }
        if let Some(m) = j["v"].as_object() {
            for (k, v) in m {
                cur.insert(k.clone(), v.as_i64().unwrap_or(0));
            }
        }
    }
    for w in want {
        out.push((w, cur.clone()));
    }
    out
}

pub struct OriginalExec {
    pub java: String,
    pub midp_rt: PathBuf,
    pub jar: PathBuf,
    pub dir: PathBuf,
    pub runner: Vec<String>,
    /// The observed fields the cells use (the names a sample's values follow).
    pub names: Vec<String>,
    pub tick_timeout_ms: u64,
}

impl OriginalExec {
    fn classpath(&self) -> String {
        let lib = self
            .midp_rt
            .parent()
            .map(|p| p.join("../lib"))
            .unwrap_or_default();
        let mut cp = vec![self.midp_rt.to_string_lossy().into_owned()];
        if let Ok(rd) = std::fs::read_dir(&lib) {
            let mut jars: Vec<String> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("asm"))
                })
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            jars.sort();
            cp.extend(jars);
        }
        cp.join(":")
    }

    /// One run of the original: the playthrough `play` replayed (no frames to
    /// check) with its frame hashes and the observed fields.
    pub fn replay(
        &self,
        play: &Value,
        tag: &str,
    ) -> Result<(Vec<String>, String, Option<i32>), String> {
        let d = self.dir.join(tag);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("home")).map_err(|e| e.to_string())?;
        let f = d.join("play.json");
        std::fs::write(&f, play.to_string()).map_err(|e| e.to_string())?;
        let mut argv: Vec<String> = self
            .runner
            .iter()
            .map(|r| expand(r).to_string_lossy().into_owned())
            .collect();
        let (w, h) = (
            play["screen"]["width"].as_i64().unwrap_or(240),
            play["screen"]["height"].as_i64().unwrap_or(320),
        );
        argv.extend([
            self.java.clone(),
            "-Xmx256m".into(),
            "-Djava.awt.headless=true".into(),
            format!("-Duser.home={}", d.join("home").display()),
            "-cp".into(),
            self.classpath(),
            "org.microemu.app.Headless".into(),
            "--replay".into(),
            f.to_string_lossy().into_owned(),
            "--hashes-out".into(),
            d.join("h.json").to_string_lossy().into_owned(),
            "--observe".into(),
            d.join("obs.jsonl").to_string_lossy().into_owned(),
            "--tick-timeout-ms".into(),
            self.tick_timeout_ms.to_string(),
            "--rms-out".into(),
            d.join("end-rms").to_string_lossy().into_owned(),
            "--resizableDevice".into(),
            w.to_string(),
            h.to_string(),
            self.jar.to_string_lossy().into_owned(),
        ]);
        let code = sh::run_logged(
            &argv,
            None,
            &[],
            &d.join("run.log"),
            Duration::from_secs(1800),
        );
        let hashes = std::fs::read_to_string(d.join("h.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .map(|h| expand_frames(&h))
            .unwrap_or_default();
        let obs = std::fs::read_to_string(d.join("obs.jsonl")).unwrap_or_default();
        Ok((hashes, obs, code))
    }
}

/// Run-length `frames` → one hash per tick.
pub fn expand_frames(h: &Value) -> Vec<String> {
    let n = h["ticks"].as_i64().unwrap_or(0) as usize;
    let mut out = vec![String::new(); n];
    let fr = h["frames"].as_array().cloned().unwrap_or_default();
    for (i, f) in fr.iter().enumerate() {
        let from = f["tick"].as_i64().unwrap_or(0) as usize;
        let to = fr
            .get(i + 1)
            .and_then(|g| g["tick"].as_i64())
            .map(|t| t as usize)
            .unwrap_or(n);
        let s = f["sha256"].as_str().unwrap_or("").to_string();
        for slot in out.iter_mut().take(to.min(n)).skip(from) {
            *slot = s.clone();
        }
    }
    out
}

impl Exec for OriginalExec {
    fn names(&self) -> &[String] {
        &self.names
    }

    fn run(&mut self, job: &Job) -> Result<Outcome, String> {
        let t0 = std::time::Instant::now();
        let mut samples = vec![];
        let mut ends = vec![];
        for (i, b) in job.branches.iter().enumerate() {
            let mut ev: Vec<Ev> = job.prefix.to_vec();
            ev.extend(b.events.iter().map(|e| Ev {
                tick: e.tick + job.fork,
                ..e.clone()
            }));
            let ticks = job.fork + b.ticks;
            let play = playthrough(job.header, &ev, ticks);
            let (hashes, obs, code) = self.replay(&play, &format!("b{i}"))?;
            let mut want: Vec<i32> = vec![];
            if i == 0 {
                want.push(job.fork);
            }
            let mut k = job.sample_every.max(1);
            while k < b.ticks {
                want.push(job.fork + k);
                k += job.sample_every.max(1);
            }
            want.push(ticks);
            for (t, vals) in observe_at(&obs, &want) {
                let f = hashes
                    .get((t - 1).max(0) as usize)
                    .map(|h| h.chars().take(16).collect())
                    .unwrap_or_default();
                if f == String::new() {
                    continue;
                }
                let v = self
                    .names
                    .iter()
                    .map(|n| vals.get(n).copied().unwrap_or(0))
                    .collect();
                samples.push(Sample {
                    b: if t == job.fork { -1 } else { i as i32 },
                    t,
                    f,
                    p: String::new(),
                    v,
                    c: vec![],
                });
            }
            let rms = super::explore::stores_of_dir(&self.dir.join(format!("b{i}/end-rms")));
            ends.push(End {
                b: i as i32,
                end: Some(hashes.len() as i32),
                done: code == Some(0) && hashes.len() as i32 >= ticks,
                stopped: (code != Some(0)).then(|| format!("midp-rt exit {code:?}")),
                rms,
            });
        }
        Ok(Outcome {
            samples,
            ends,
            secs: t0.elapsed().as_secs_f64(),
            prefix_failed: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_lines_are_parsed() {
        let t = "{\"names\": [\"a\", \"b\"]}\n{\"b\": -1, \"t\": 10, \"f\": \"ab\", \"p\": \"0f\", \"v\": [1,2], \"c\": [3]}\n{\"b\": 0, \"end\": 30, \"done\": true, \"stopped\": null, \"rms\": []}\n";
        let (n, s, e) = parse_samples(t);
        assert_eq!(n, vec!["a", "b"]);
        assert_eq!(
            s,
            vec![Sample {
                b: -1,
                t: 10,
                f: "ab".into(),
                p: "0f".into(),
                v: vec![1, 2],
                c: vec![3]
            }]
        );
        assert_eq!(e[0].end, Some(30));
        assert!(e[0].done);
    }

    #[test]
    fn observed_values_are_taken_at_the_sampled_ticks() {
        let t = "{\"format\":\"midp-observe\",\"version\":1}\n{\"t\":0,\"v\":{\"A.a:I\":1,\"A.b:Z\":0}}\n{\"t\":3,\"v\":{\"A.a:I\":2}}\n{\"t\":7,\"v\":{\"A.b:Z\":1}}\n";
        let s = observe_at(t, &[0, 3, 5, 9]);
        assert_eq!(s[0].0, 0);
        assert_eq!(s[0].1["A.a:I"], 1);
        assert_eq!(s[1].1["A.a:I"], 2);
        assert_eq!(s[2].1["A.a:I"], 2);
        assert_eq!(s[3].1["A.b:Z"], 1);
    }

    #[test]
    fn run_length_frames_expand_to_a_hash_per_tick() {
        let h =
            json!({"ticks": 5, "frames": [{"tick": 0, "sha256": "a"}, {"tick": 3, "sha256": "b"}]});
        assert_eq!(expand_frames(&h), vec!["a", "a", "a", "b", "b"]);
    }
}
