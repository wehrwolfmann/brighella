//! `brighella fetch-ia` — files of an Internet Archive item, fetched so that
//! a broken connection, Ctrl-C or a reboot costs nothing already received,
//! checked against the item's metadata (size, SHA-1, MD5) before they are
//! accepted, and the members of a 7z or zip archive among them taken out
//! and checked.
//!
//! The bytes go through `curl` (the robot's way to the network elsewhere
//! too), one ranged request after another, written in place into
//! `NAME.part`; what is safely on disk is kept in `NAME.fetch-state` (data
//! synced first, the state replaced atomically after it). `NAME.part`
//! becomes `NAME` only when every check passed. A solid 7z far larger than
//! what is wanted from it can be read remotely (`--remote`): its headers and
//! only the blocks (solid folders) that hold the wanted members — up to the
//! last of them — come into a sparse `NAME.sparse`, and `7z` extracts from
//! that; every member is then checked against the CRC-32 of the listing.
//!
//! See docs/fetch-ia.md.

use crate::j2me::parse_manifest;
use crate::jar_info::manifest_value;
use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const USAGE: &str = "usage: brighella fetch-ia IDENTIFIER FILE|GLOB… --dest DIR [OPTIONS]
  --limit-rate RATE      at most RATE bytes a second (curl's form: 500K, 2M)
  --connections N        requests at once, each for its own piece (default 4)
  --retries N            attempts in a row without progress before giving up (default 30)
  --retry-wait S         first pause between attempts, doubled up to 10 minutes (default 30)
  --offline-wait H       hours to wait out a lost network (no DNS, no route) before giving up (default 48)
  --list                 the archive's table of contents into DIR/NAME.listing.tsv
  --extract GLOB|@FILE   members to take out (a GLOB without / matches the file name)
  --match-jad PATH|@FILE members that a JAD describes (MIDlet-Jar-Size, name, MIDlet-1 class)
  --midlet-class CLASS   keep only jars with a MIDlet-n of CLASS whose class file is there
  --manifest KEY=REGEX   keep only jars whose manifest KEY matches REGEX
  --remote               a 7z: fetch its headers and only the blocks of the wanted members
  --whole-blocks         with --remote: whole blocks, not only up to the last wanted member
  --base URL             the archive's address (default https://archive.org)
  --json                 the report as JSON";

/// One file of the item, as the metadata tells it.
#[derive(Clone, Debug, Serialize)]
pub struct IaFile {
    pub name: String,
    pub size: u64,
    pub sha1: Option<String>,
    pub md5: Option<String>,
}

#[derive(Debug)]
struct Opts {
    id: String,
    names: Vec<String>,
    dest: PathBuf,
    base: String,
    limit_rate: Option<String>,
    retries: u32,
    retry_wait: u64,
    list: bool,
    extract: Vec<String>,
    jads: Vec<PathBuf>,
    midlet_class: Option<String>,
    manifest: Vec<(String, Regex)>,
    remote: bool,
    whole_blocks: bool,
    json: bool,
    curl: String,
    sevenz: String,
    /// Seconds below one byte a second before curl gives a connection up.
    stall: u64,
    /// Seconds between two progress lines.
    progress_every: u64,
    /// Packed bytes fetched past the estimate of a block prefix.
    /// Seconds of lost network (curl 5, 6, 7) waited out before giving up.
    offline_wait: u64,
    /// Requests at once.
    connections: usize,
    /// The piece one request asks for at most.
    chunk: u64,
    margin: u64,
}

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        id: String::new(),
        names: Vec::new(),
        dest: PathBuf::new(),
        base: "https://archive.org".into(),
        limit_rate: None,
        retries: 30,
        retry_wait: 30,
        list: false,
        extract: Vec::new(),
        jads: Vec::new(),
        midlet_class: None,
        manifest: Vec::new(),
        remote: false,
        whole_blocks: false,
        json: false,
        curl: std::env::var("BRIGHELLA_CURL").unwrap_or_else(|_| "curl".into()),
        sevenz: std::env::var("BRIGHELLA_7Z").unwrap_or_else(|_| "7z".into()),
        stall: 120,
        progress_every: 60,
        margin: 8 << 20,
        offline_wait: 48 * 3600,
        connections: 4,
        chunk: 64 << 20,
    };
    let mut free = Vec::new();
    let mut dest = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            match &inline {
                Some(v) => Ok(v.clone()),
                None => it.next().cloned().ok_or(format!("{name} needs a value")),
            }
        };
        match flag {
            "--dest" => dest = Some(PathBuf::from(value(flag)?)),
            "--base" => o.base = value(flag)?.trim_end_matches('/').to_string(),
            "--limit-rate" => {
                let v = value(flag)?;
                let digits = v.trim_end_matches(['k', 'K', 'm', 'M', 'g', 'G']);
                let ok = !digits.is_empty()
                    && digits.len() + 1 >= v.len()
                    && digits.bytes().all(|b| b.is_ascii_digit());
                if !ok {
                    return Err(format!("--limit-rate {v}: a number, maybe with K, M or G"));
                }
                o.limit_rate = Some(v);
            }
            "--retries" => {
                o.retries = value(flag)?
                    .parse()
                    .map_err(|_| "--retries needs a number".to_string())?
            }
            "--retry-wait" => {
                o.retry_wait = value(flag)?
                    .parse()
                    .map_err(|_| "--retry-wait needs seconds".to_string())?
            }
            "--stall" => {
                o.stall = value(flag)?
                    .parse()
                    .map_err(|_| "--stall needs seconds".to_string())?
            }
            "--progress-every" => {
                o.progress_every = value(flag)?
                    .parse()
                    .map_err(|_| "--progress-every needs seconds".to_string())?
            }
            "--chunk" => {
                o.chunk = value(flag)?
                    .parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("--chunk needs bytes".to_string())?
            }
            "--connections" => {
                o.connections = value(flag)?
                    .parse()
                    .ok()
                    .filter(|n| (1..=16).contains(n))
                    .ok_or("--connections needs 1 to 16".to_string())?
            }
            "--offline-wait" => {
                let h: f64 = value(flag)?
                    .parse()
                    .map_err(|_| "--offline-wait needs hours".to_string())?;
                o.offline_wait = (h * 3600.0) as u64;
            }
            "--prefix-margin" => {
                o.margin = value(flag)?
                    .parse()
                    .map_err(|_| "--prefix-margin needs bytes".to_string())?
            }
            "--list" => o.list = true,
            "--extract" => o.extract.extend(patterns(&value(flag)?)?),
            "--match-jad" => {
                let v = value(flag)?;
                if let Some(list) = v.strip_prefix('@') {
                    o.jads
                        .extend(lines_of(Path::new(list))?.into_iter().map(PathBuf::from));
                } else {
                    o.jads.push(PathBuf::from(v));
                }
            }
            "--midlet-class" => o.midlet_class = Some(value(flag)?),
            "--manifest" => {
                let v = value(flag)?;
                let (k, re) = v
                    .split_once('=')
                    .ok_or(format!("--manifest {v}: KEY=REGEX"))?;
                let re = Regex::new(re).map_err(|e| format!("--manifest {v}: {e}"))?;
                o.manifest.push((k.trim().to_string(), re));
            }
            "--remote" => o.remote = true,
            "--whole-blocks" => o.whole_blocks = true,
            "--json" => o.json = true,
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with('-') => return Err(format!("unknown option {s}")),
            _ => free.push(a.clone()),
        }
    }
    let mut free = free.into_iter();
    o.id = free.next().ok_or("an IDENTIFIER is needed")?;
    o.names = free.collect();
    if o.names.is_empty() {
        return Err("a FILE or GLOB of the item is needed".into());
    }
    o.dest = dest.ok_or("--dest DIR is needed")?;
    // A directory of JADs: every *.jad in it.
    let mut jads = Vec::new();
    for j in std::mem::take(&mut o.jads) {
        if j.is_dir() {
            let mut d: Vec<PathBuf> = std::fs::read_dir(&j)
                .map_err(|e| format!("{}: {e}", j.display()))?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jad")))
                .collect();
            d.sort();
            jads.extend(d);
        } else {
            jads.push(j);
        }
    }
    o.jads = jads;
    let wants_members = !o.extract.is_empty() || !o.jads.is_empty();
    if o.remote && !wants_members && !o.list {
        return Err("--remote needs --list, --extract or --match-jad".into());
    }
    if (o.midlet_class.is_some() || !o.manifest.is_empty()) && !wants_members {
        return Err(
            "--midlet-class and --manifest filter members: give --extract or --match-jad".into(),
        );
    }
    Ok(o)
}

/// `GLOB` or the lines of `@FILE` (empty lines and `#` comments left out).
fn patterns(v: &str) -> Result<Vec<String>, String> {
    match v.strip_prefix('@') {
        Some(f) => lines_of(Path::new(f)),
        None => Ok(vec![v.to_string()]),
    }
}

fn lines_of(p: &Path) -> Result<Vec<String>, String> {
    let t = std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(t.lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect())
}

/// `*` and `?` over a whole string.
pub fn glob_match(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// A member pattern: one with `/` is held to the whole path, one without to
/// the file name.
fn member_match(pat: &str, path: &str) -> bool {
    if pat.contains('/') {
        glob_match(pat, path)
    } else {
        glob_match(pat, path.rsplit('/').next().unwrap_or(path))
    }
}

/// A file name as a path segment of a URL: everything but the unreserved
/// characters and `/` percent-encoded.
pub fn url_path(name: &str) -> String {
    let mut s = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// The files of the item from `metadata/ID` (JSON).
pub fn parse_metadata(text: &str) -> Result<Vec<IaFile>, String> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("metadata is not JSON: {e}"))?;
    let files = v
        .get("files")
        .and_then(|f| f.as_array())
        .ok_or("metadata has no files (a wrong identifier, or the item is dark)")?;
    let mut out = Vec::new();
    for f in files {
        let Some(name) = f.get("name").and_then(|n| n.as_str()) else {
            continue;
        };
        let num = |k: &str| -> Option<u64> {
            match f.get(k)? {
                serde_json::Value::String(s) => s.parse().ok(),
                serde_json::Value::Number(n) => n.as_u64(),
                _ => None,
            }
        };
        let text = |k: &str| f.get(k).and_then(|x| x.as_str()).map(str::to_lowercase);
        let Some(size) = num("size") else {
            continue; // the item's own generated files (_files.xml) have none
        };
        out.push(IaFile {
            name: name.to_string(),
            size,
            sha1: text("sha1"),
            md5: text("md5"),
        });
    }
    Ok(out)
}

/// Ranges of a file known to be on disk, half-open, sorted and merged.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Ranges(pub Vec<(u64, u64)>);

impl Ranges {
    pub fn add(&mut self, a: u64, b: u64) {
        if a >= b {
            return;
        }
        self.0.push((a, b));
        self.0.sort();
        let mut out: Vec<(u64, u64)> = Vec::new();
        for &(s, e) in &self.0 {
            match out.last_mut() {
                Some(l) if s <= l.1 => l.1 = l.1.max(e),
                _ => out.push((s, e)),
            }
        }
        self.0 = out;
    }

    /// The first part of `[a, b)` not covered yet.
    pub fn first_gap(&self, a: u64, b: u64) -> Option<(u64, u64)> {
        let mut pos = a;
        for &(s, e) in &self.0 {
            if e <= pos {
                continue;
            }
            if s > pos {
                return Some((pos, s.min(b))).filter(|g| g.0 < g.1);
            }
            pos = e;
            if pos >= b {
                return None;
            }
        }
        (pos < b).then_some((pos, b))
    }

    /// Bytes of `[a, b)` covered.
    pub fn covered(&self, a: u64, b: u64) -> u64 {
        self.0
            .iter()
            .map(|&(s, e)| e.min(b).saturating_sub(s.max(a)))
            .sum()
    }
}

/// What is on disk of one file being fetched, beside it.
#[derive(Debug, Default, Serialize, serde::Deserialize)]
struct State {
    identifier: String,
    name: String,
    size: u64,
    sha1: Option<String>,
    md5: Option<String>,
    ranges: Ranges,
}

/// A failure: the exit code and what to say.
#[derive(Debug)]
struct Fail(i32, String);

fn fail<T>(code: i32, msg: impl Into<String>) -> Result<T, Fail> {
    Err(Fail(code, msg.into()))
}

/// The pause before attempt `n` (from 1): `first` doubled, at most 10 minutes.
fn backoff(first: u64, n: u32) -> u64 {
    first
        .saturating_mul(1u64 << n.saturating_sub(1).min(16))
        .min(600)
}

fn human(n: u64) -> String {
    const U: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

fn hms(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 {
        format!("{h}h{m:02}m")
    } else {
        format!("{m}m{s:02}s")
    }
}

fn now_utc() -> String {
    let out = Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => "?".into(),
    }
}

/// The last HTTP status in a curl header dump (after redirects).
fn last_status(headers: &str) -> Option<u16> {
    headers
        .lines()
        .filter(|l| l.starts_with("HTTP/"))
        .filter_map(|l| l.split_whitespace().nth(1)?.parse().ok())
        .next_back()
}

/// Whether a curl exit code means the machine has no network (no proxy or
/// host name resolved, no connection): waited out rather than counted.
fn offline(code: Option<i32>) -> bool {
    matches!(code, Some(5..=7))
}

/// A redirect as the last status means curl did not get to follow it (the
/// next host did not answer): worth another attempt too.
/// Whether an HTTP status is worth another attempt.
fn retryable(status: u16) -> bool {
    status >= 500 || status == 408 || status == 429 || (300..400).contains(&status)
}

/// The file being fetched: where it comes from, where it goes, its size.
struct Target<'f> {
    url: &'f str,
    file: &'f File,
    whole: u64,
}

struct Net<'a> {
    o: &'a Opts,
    /// Where curl dumps the headers of the current request.
    headers: PathBuf,
}

/// The outcome of one ranged request.
enum Got {
    /// All asked for came.
    Done,
    /// Some or none came; worth another attempt.
    Again(String, bool),
    /// No point in another attempt.
    Fatal(String),
}

impl<'a> Net<'a> {
    fn curl(&self) -> Command {
        let mut c = Command::new(&self.o.curl);
        c.args([
            "-sS",
            "-L",
            "--connect-timeout",
            "60",
            "-A",
            "brighella-fetch-ia",
        ]);
        c.args([
            "--speed-limit",
            "1",
            "--speed-time",
            &self.o.stall.to_string(),
        ]);
        c
    }

    /// A whole small document (the metadata), with the same patience as
    /// the bytes.
    fn get_text(&self, url: &str) -> Result<String, Fail> {
        let mut attempt = 0;
        let started = Instant::now();
        loop {
            let out = self
                .curl()
                .arg("-D")
                .arg(&self.headers)
                .arg(url)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| Fail(1, format!("{}: {e}", self.o.curl)))?;
            let status = std::fs::read_to_string(&self.headers)
                .ok()
                .and_then(|h| last_status(&h));
            let why = match status {
                Some(200) if out.status.success() => {
                    return Ok(String::from_utf8_lossy(&out.stdout).into_owned())
                }
                Some(s) if !retryable(s) => return fail(1, format!("{url}: HTTP {s}")),
                Some(s) => format!("HTTP {s}"),
                None => String::from_utf8_lossy(&out.stderr).trim().to_string(),
            };
            if status.is_none()
                && offline(out.status.code())
                && started.elapsed() < Duration::from_secs(self.o.offline_wait)
            {
                let w = backoff(self.o.retry_wait, attempt + 1).min(300);
                eprintln!("fetch-ia: {url}: {why} (offline?); again in {w} s");
                std::thread::sleep(Duration::from_secs(w));
                continue;
            }
            attempt += 1;
            if attempt > self.o.retries {
                return fail(1, format!("{url}: {why}; gave up after {attempt} attempts"));
            }
            let w = backoff(self.o.retry_wait, attempt);
            eprintln!("fetch-ia: {url}: {why}; again in {w} s");
            std::thread::sleep(Duration::from_secs(w));
        }
    }

    /// Bytes `[a, b)` of `url` written in place into `file`; `record` is told
    /// of every stretch once its data is synced.
    fn range(
        &self,
        t: &Target,
        a: u64,
        b: u64,
        record: &(dyn Fn(u64, u64) + Sync),
        progress: &Mutex<Progress>,
    ) -> Got {
        // One header dump per request: several may run at once.
        let headers = PathBuf::from(format!("{}.{a}", self.headers.display()));
        let _ = std::fs::remove_file(&headers);
        let got = self.range_into(t, a, b, record, progress, &headers);
        let _ = std::fs::remove_file(&headers);
        got
    }

    fn range_into(
        &self,
        t: &Target,
        a: u64,
        b: u64,
        record: &(dyn Fn(u64, u64) + Sync),
        progress: &Mutex<Progress>,
        headers: &Path,
    ) -> Got {
        let mut c = self.curl();
        c.arg("-D").arg(headers);
        c.arg("-r").arg(format!("{a}-{}", b - 1));
        if let Some(r) = &self.o.limit_rate {
            c.args(["--limit-rate", r]);
        }
        let mut child = match c
            .arg(t.url)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return Got::Fatal(format!("{}: {e}", self.o.curl)),
        };
        let mut out = child.stdout.take().unwrap();
        let mut buf = vec![0u8; 1 << 20];
        let mut pos = a;
        let mut synced = a;
        let mut last_sync = Instant::now();
        let mut checked = false;
        let mut verdict: Option<Got> = None;
        loop {
            let n = match out.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    verdict = Some(Got::Again(format!("reading from curl: {e}"), false));
                    break;
                }
            };
            if !checked {
                // The headers are on disk before the first byte of the body.
                checked = true;
                let st = std::fs::read_to_string(headers)
                    .ok()
                    .and_then(|h| last_status(&h));
                let fine = match st {
                    Some(206) => true,
                    Some(200) => a == 0 && b == t.whole,
                    _ => false,
                };
                if !fine {
                    verdict = Some(match st {
                        Some(200) => Got::Fatal(
                            "the server ignored the byte range (HTTP 200): resuming is impossible"
                                .into(),
                        ),
                        Some(s) if retryable(s) => Got::Again(format!("HTTP {s}"), false),
                        Some(s) => Got::Fatal(format!("HTTP {s}")),
                        None => Got::Again("no HTTP status".into(), false),
                    });
                    break;
                }
            }
            if pos + n as u64 > b {
                verdict = Some(Got::Fatal(format!(
                    "the server sent more than the {} bytes asked for",
                    b - a
                )));
                break;
            }
            if let Err(e) = t.file.write_all_at(&buf[..n], pos) {
                verdict = Some(Got::Fatal(format!("writing: {e}")));
                break;
            }
            pos += n as u64;
            let mut p = progress.lock().unwrap();
            p.add(n as u64);
            p.maybe_print();
            drop(p);
            if pos - synced >= 16 << 20 || last_sync.elapsed() >= Duration::from_secs(10) {
                if t.file.sync_data().is_ok() {
                    record(synced, pos);
                    synced = pos;
                }
                last_sync = Instant::now();
            }
        }
        if verdict.is_some() {
            let _ = child.kill();
        }
        drop(out);
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = e.read_to_string(&mut err);
        }
        let status = child.wait();
        // Bytes that arrived before a failure are good bytes: a status that
        // was not 206 wrote nothing.
        if pos > synced && t.file.sync_data().is_ok() {
            record(synced, pos);
        }
        if let Some(v) = verdict {
            return v;
        }
        let st = std::fs::read_to_string(headers)
            .ok()
            .and_then(|h| last_status(&h));
        match st {
            Some(s) if !(s == 206 || s == 200) => {
                return if retryable(s) {
                    Got::Again(format!("HTTP {s}"), false)
                } else {
                    Got::Fatal(format!("HTTP {s}"))
                }
            }
            _ => {}
        }
        if pos == b {
            return Got::Done;
        }
        let off = matches!(&status, Ok(s) if offline(s.code()));
        let why = match status {
            Ok(s) if s.success() => "the connection closed early".to_string(),
            Ok(s) => format!(
                "curl {}: {}",
                s.code().map_or("killed".into(), |c| c.to_string()),
                err.trim()
            ),
            Err(e) => e.to_string(),
        };
        Got::Again(format!("{why} at byte {pos}"), off)
    }

    /// Every byte of `want` (half-open ranges of one file) on disk, in
    /// pieces of `--chunk` (64 MiB) over up to `--connections` requests at once, with
    /// another attempt after every failure that is worth it.
    fn fetch(
        &self,
        t: &Target,
        want: &[(u64, u64)],
        state: &mut State,
        state_path: &Path,
        label: &str,
    ) -> Result<(), Fail> {
        let total: u64 = want.iter().map(|w| w.1 - w.0).sum();
        let have: u64 = want.iter().map(|w| state.ranges.covered(w.0, w.1)).sum();
        let progress = Mutex::new(Progress::new(label, have, total, self.o.progress_every));
        let mut queue = VecDeque::new();
        for &(wa, wb) in want {
            let mut at = wa;
            while let Some((a, b)) = state.ranges.first_gap(at, wb) {
                let mut x = a;
                while x < b {
                    let y = (x + self.o.chunk).min(b);
                    queue.push_back((x, y));
                    x = y;
                }
                at = b;
            }
        }
        let queue = Mutex::new(queue);
        let shared = Mutex::new(&mut *state);
        let record = |a: u64, b: u64| {
            let mut s = shared.lock().unwrap();
            s.ranges.add(a, b);
            let _ = write_state(state_path, &s);
        };
        let failed: Mutex<Option<Fail>> = Mutex::new(None);
        let workers = self.o.connections.max(1);
        std::thread::scope(|sc| {
            for _ in 0..workers {
                sc.spawn(|| {
                    while failed.lock().unwrap().is_none() {
                        let Some((ca, cb)) = queue.lock().unwrap().pop_front() else {
                            break;
                        };
                        if let Err(f) = self.chunk(t, ca, cb, &shared, &record, &progress, label) {
                            failed.lock().unwrap().get_or_insert(f);
                            break;
                        }
                    }
                });
            }
        });
        if let Some(f) = failed.into_inner().unwrap() {
            return Err(f);
        }
        progress.lock().unwrap().print();
        Ok(())
    }

    /// One piece `[ca, cb)`, tried until it is on disk or hopeless.
    #[allow(clippy::too_many_arguments)]
    fn chunk(
        &self,
        t: &Target,
        ca: u64,
        cb: u64,
        shared: &Mutex<&mut State>,
        record: &(dyn Fn(u64, u64) + Sync),
        progress: &Mutex<Progress>,
        label: &str,
    ) -> Result<(), Fail> {
        let mut offline_since: Option<Instant> = None;
        let mut offline_n = 0u32;
        let mut attempt = 0u32;
        let gap = || shared.lock().unwrap().ranges.first_gap(ca, cb);
        let covered = || shared.lock().unwrap().ranges.covered(ca, cb);
        while let Some((a, b)) = gap() {
            let before = covered();
            match self.range(t, a, b, record, progress) {
                Got::Done => {
                    attempt = 0;
                    offline_since = None;
                }
                Got::Fatal(why) => return fail(1, format!("{label}: {why}")),
                Got::Again(why, true) => {
                    // No name service or no route: the machine is offline, not
                    // the archive failing. Waited out, up to --offline-wait.
                    let since = *offline_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > Duration::from_secs(self.o.offline_wait) {
                        return fail(
                            1,
                            format!(
                                "{label}: {why}; offline for over {}",
                                hms(self.o.offline_wait)
                            ),
                        );
                    }
                    offline_n += 1;
                    let w = backoff(self.o.retry_wait, offline_n).min(300);
                    eprintln!("fetch-ia: {label}: {why} (offline?); again in {w} s");
                    std::thread::sleep(Duration::from_secs(w));
                }
                Got::Again(why, false) => {
                    offline_since = None;
                    offline_n = 0;
                    if covered() > before {
                        attempt = 0;
                    }
                    attempt += 1;
                    if attempt > self.o.retries {
                        return fail(
                            1,
                            format!(
                                "{label}: {why}; gave up after {} attempts without progress",
                                attempt
                            ),
                        );
                    }
                    let w = backoff(self.o.retry_wait, attempt);
                    eprintln!("fetch-ia: {label}: {why}; again in {w} s");
                    std::thread::sleep(Duration::from_secs(w));
                }
            }
        }
        Ok(())
    }
}

struct Progress {
    label: String,
    start: Instant,
    last: Instant,
    every: u64,
    have_before: u64,
    got: u64,
    total: u64,
}

impl Progress {
    fn new(label: &str, have: u64, total: u64, every: u64) -> Self {
        Progress {
            label: label.into(),
            start: Instant::now(),
            last: Instant::now(),
            every,
            have_before: have,
            got: 0,
            total,
        }
    }
    fn add(&mut self, n: u64) {
        self.got += n;
    }
    fn maybe_print(&mut self) {
        if self.every > 0 && self.last.elapsed() >= Duration::from_secs(self.every) {
            self.print();
        }
    }
    fn print(&mut self) {
        self.last = Instant::now();
        let have = (self.have_before + self.got).min(self.total);
        let secs = self.start.elapsed().as_secs_f64().max(0.001);
        let speed = self.got as f64 / secs;
        let eta = if speed > 0.0 {
            hms(((self.total - have) as f64 / speed) as u64)
        } else {
            "?".into()
        };
        eprintln!(
            "fetch-ia: {}: {} of {} ({:.1}%), {}/s, ETA {} [{}]",
            self.label,
            human(have),
            human(self.total),
            if self.total == 0 {
                100.0
            } else {
                have as f64 * 100.0 / self.total as f64
            },
            human(speed as u64),
            eta,
            now_utc()
        );
    }
}

fn write_state(path: &Path, s: &State) -> std::io::Result<()> {
    let tmp = path.with_extension("fetch-state.tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(serde_json::to_string_pretty(s).unwrap().as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

fn read_state(path: &Path) -> Option<State> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// SHA-1 and MD5 of a file, read once.
fn hashes(path: &Path) -> std::io::Result<(String, String)> {
    use md5::Digest as _;
    let mut f = File::open(path)?;
    let mut s1 = sha1::Sha1::new();
    let mut m5 = md5::Md5::new();
    let mut buf = vec![0u8; 4 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        s1.update(&buf[..n]);
        m5.update(&buf[..n]);
    }
    Ok((hex(&s1.finalize()), hex(&m5.finalize())))
}

fn sha1_bytes(b: &[u8]) -> String {
    use sha1::Digest as _;
    hex(&sha1::Sha1::digest(b))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// CRC-32 (IEEE), as 7z lists it.
pub fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *t = c;
    }
    let mut c = !0u32;
    for &b in data {
        c = table[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// A 7z NUMBER (the first byte's leading ones count the bytes after it).
fn read_number(b: &[u8], i: &mut usize) -> Option<u64> {
    let first = *b.get(*i)?;
    *i += 1;
    let mut mask = 0x80u8;
    let mut value = 0u64;
    for n in 0..8 {
        if first & mask == 0 {
            let high = (first & mask.wrapping_sub(1)) as u64;
            return Some(value | (high << (8 * n)));
        }
        value |= (*b.get(*i)? as u64) << (8 * n);
        *i += 1;
        mask >>= 1;
    }
    Some(value)
}

/// Where a 7z keeps its headers: the start header (32 bytes) names the end
/// header; an encoded end header (`kEncodedHeader`) names the packed real
/// header before it. Returns the ranges to fetch besides the first 32 bytes.
pub fn seven_zip_header_ranges(start: &[u8]) -> Result<(u64, u64), String> {
    if start.len() < 32 || &start[..6] != b"7z\xBC\xAF\x27\x1C" {
        return Err("not a 7z archive (no 7z signature)".into());
    }
    let off = u64::from_le_bytes(start[12..20].try_into().unwrap());
    let size = u64::from_le_bytes(start[20..28].try_into().unwrap());
    Ok((32 + off, 32 + off + size))
}

/// The packed header an encoded end header points at, as `[a, b)` of the
/// file; `None` when the end header is plain.
pub fn seven_zip_packed_header(end: &[u8]) -> Result<Option<(u64, u64)>, String> {
    match end.first() {
        Some(0x01) => return Ok(None),
        Some(0x17) => {}
        _ => return Err("the 7z end header is neither plain nor encoded".into()),
    }
    let bad = || "the 7z encoded header cannot be read".to_string();
    let mut i = 1;
    if end.get(i) != Some(&0x06) {
        return Err(bad());
    }
    i += 1;
    let pos = read_number(end, &mut i).ok_or_else(bad)?;
    let streams = read_number(end, &mut i).ok_or_else(bad)?;
    if end.get(i) != Some(&0x09) {
        return Err(bad());
    }
    i += 1;
    let mut size = 0u64;
    for _ in 0..streams {
        size += read_number(end, &mut i).ok_or_else(bad)?;
    }
    Ok(Some((32 + pos, 32 + pos + size)))
}

/// One member of an archive, as `7z l -slt` lists it.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Member {
    pub path: String,
    pub size: u64,
    /// The solid block (folder) it is in; `None` for directories and empty files.
    pub block: Option<usize>,
    pub crc: Option<u32>,
    /// The packed size of its block, given at the block's first member.
    #[serde(skip)]
    pub block_packed: Option<u64>,
}

/// The members of `7z l -slt` output (files only, in the archive's order).
pub fn parse_slt(text: &str) -> Vec<Member> {
    let body = match text.find("\n----------\n") {
        Some(i) => &text[i + 12..],
        None => return Vec::new(),
    };
    let mut out = Vec::new();
    for rec in body.split("\n\n") {
        let mut m = Member::default();
        let mut dir = false;
        let mut seen = false;
        for l in rec.lines() {
            let Some((k, v)) = l.split_once(" = ") else {
                continue;
            };
            match k {
                "Path" => {
                    m.path = v.to_string();
                    seen = true;
                }
                "Size" => m.size = v.parse().unwrap_or(0),
                "Packed Size" => m.block_packed = v.parse().ok(),
                "Attributes" => dir = v.starts_with('D'),
                "Folder" => dir |= v == "+",
                "CRC" => m.crc = u32::from_str_radix(v, 16).ok(),
                "Block" => m.block = v.parse().ok(),
                _ => {}
            }
        }
        if seen && !dir {
            out.push(m);
        }
    }
    out
}

/// One solid block: where its packed bytes lie and how much it unpacks to.
#[derive(Clone, Debug, Serialize)]
pub struct Block {
    pub index: usize,
    pub start: u64,
    pub packed: u64,
    pub unpacked: u64,
}

/// The blocks of a 7z whose packed streams follow the start header one
/// after another (what 7-Zip writes).
pub fn blocks_of(members: &[Member]) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    for m in members {
        let Some(b) = m.block else { continue };
        while out.len() <= b {
            out.push(Block {
                index: out.len(),
                start: 0,
                packed: 0,
                unpacked: 0,
            });
        }
        if let Some(p) = m.block_packed.filter(|p| *p > 0) {
            out[b].packed = out[b].packed.max(p);
        }
        out[b].unpacked += m.size;
    }
    let mut at = 32;
    for b in &mut out {
        b.start = at;
        at += b.packed;
    }
    out
}

/// The packed bytes of `block` worth fetching to reach the end of its
/// member that ends `unpacked_end` bytes into it: in proportion, with a
/// margin (a twentieth and `margin`, 8 MiB by default), never past the block.
pub fn prefix_of(block: &Block, unpacked_end: u64, margin: u64) -> u64 {
    if block.unpacked == 0 {
        return block.packed;
    }
    let part = (block.packed as u128 * unpacked_end as u128 / block.unpacked as u128) as u64;
    (part + part / 20 + margin).min(block.packed)
}

/// A JAD and the member it describes.
#[derive(Clone, Debug, Serialize)]
pub struct JadMatch {
    pub jad: String,
    pub name: String,
    pub version: String,
    pub jar_size: Option<u64>,
    pub class: Option<String>,
    pub member: Option<String>,
    pub note: String,
    pub verdict: String,
    pub ok: bool,
}

/// The class of `MIDlet-1` (`name, icon, class`).
fn midlet_class_of(v: &str) -> Option<String> {
    let c = v.split(',').nth(2)?.trim();
    (!c.is_empty()).then(|| c.to_string())
}

/// The member a JAD describes: the size `MIDlet-Jar-Size` gives, and among
/// several of that size the one whose file name holds `MIDlet-Name` or the
/// class in braces (`{cpu}`, how collections name jars).
pub fn match_jad(jad_name: &str, text: &str, members: &[Member]) -> JadMatch {
    let m = parse_manifest(text);
    let get = |k: &str| manifest_value(&m, k).unwrap_or("").to_string();
    let name = get("MIDlet-Name");
    let class = manifest_value(&m, "MIDlet-1").and_then(midlet_class_of);
    let jar_size = get("MIDlet-Jar-Size").replace(' ', "").parse::<u64>().ok();
    let mut j = JadMatch {
        jad: jad_name.to_string(),
        name: name.clone(),
        version: get("MIDlet-Version"),
        jar_size,
        class: class.clone(),
        member: None,
        note: String::new(),
        verdict: String::new(),
        ok: false,
    };
    let Some(size) = jar_size else {
        j.verdict = "NO-SIZE (MIDlet-Jar-Size missing)".into();
        return j;
    };
    let same: Vec<&Member> = members
        .iter()
        .filter(|x| x.size == size && x.path.to_lowercase().ends_with(".jar"))
        .collect();
    let file = |x: &Member| x.path.rsplit('/').next().unwrap_or("").to_lowercase();
    let by_name = |x: &&&Member| !name.is_empty() && file(x).contains(&name.to_lowercase());
    let by_class = |x: &&&Member| {
        class
            .as_ref()
            .is_some_and(|c| file(x).contains(&format!("{{{}}}", c.to_lowercase())))
    };
    let pick: Vec<&&Member> = match same.len() {
        0 => Vec::new(),
        1 => same.iter().collect(),
        _ => {
            let both: Vec<_> = same.iter().filter(|x| by_name(x) && by_class(x)).collect();
            if !both.is_empty() {
                both
            } else {
                let n: Vec<_> = same.iter().filter(by_name).collect();
                if !n.is_empty() {
                    n
                } else {
                    same.iter().filter(by_class).collect()
                }
            }
        }
    };
    match pick.as_slice() {
        [] if same.is_empty() => j.verdict = format!("NOT-FOUND (no jar of {size} bytes)"),
        [] => {
            j.verdict = format!(
                "AMBIGUOUS ({} jars of {size} bytes, none named like it)",
                same.len()
            )
        }
        [one] => {
            j.member = Some(one.path.clone());
            j.note = match (by_name(one), by_class(one)) {
                (true, true) => "size, name, class".into(),
                (true, false) => "size, name".into(),
                (false, true) => "size, class".into(),
                (false, false) => "size only".into(),
            };
            j.verdict = "FOUND".into();
        }
        many => {
            j.verdict = format!("AMBIGUOUS ({} jars of {size} bytes fit)", many.len());
        }
    }
    j
}

/// What a jar holds, as far as the checks need it.
#[derive(Debug)]
pub struct JarFacts {
    pub manifest: BTreeMap<String, String>,
    pub classes: BTreeSet<String>,
}

/// A jar read: a zip that opens, with a manifest.
pub fn jar_facts(bytes: &[u8]) -> Result<JarFacts, String> {
    let mut z = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("not a readable zip: {e}"))?;
    let mut manifest = None;
    let mut classes = BTreeSet::new();
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| format!("zip member {i}: {e}"))?;
        let n = e.name().to_string();
        if n.eq_ignore_ascii_case("META-INF/MANIFEST.MF") {
            let mut s = Vec::new();
            e.read_to_end(&mut s)
                .map_err(|e| format!("the manifest cannot be read: {e}"))?;
            manifest = Some(parse_manifest(&String::from_utf8_lossy(&s)));
        } else if let Some(c) = n.strip_suffix(".class") {
            classes.insert(c.replace('/', "."));
        }
    }
    let manifest = manifest.ok_or("no META-INF/MANIFEST.MF")?;
    Ok(JarFacts { manifest, classes })
}

/// The classes of every `MIDlet-n` of a manifest.
fn midlet_classes(m: &BTreeMap<String, String>) -> Vec<String> {
    (1..=64)
        .filter_map(|n| manifest_value(m, &format!("MIDlet-{n}")).and_then(midlet_class_of))
        .collect()
}

/// One member taken out and checked.
#[derive(Clone, Debug, Serialize)]
pub struct Extracted {
    pub path: String,
    pub size: u64,
    pub sha1: String,
    /// OK, BROKEN (…), REJECTED (…), MISSING, CRC (…).
    pub verdict: String,
    pub ok: bool,
    pub rejected: bool,
    pub check: String,
}

#[derive(Debug, Default, Serialize)]
struct FileReport {
    name: String,
    url: String,
    size: u64,
    sha1: Option<String>,
    md5: Option<String>,
    mode: String,
    fetched: u64,
    verdict: String,
    ok: bool,
}

#[derive(Debug, Default, Serialize)]
struct ArchiveReport {
    archive: String,
    members: usize,
    listing: Option<String>,
    selected: usize,
    blocks: Vec<BlockFetch>,
    extracted: Vec<Extracted>,
    jads: Vec<JadMatch>,
}

#[derive(Debug, Serialize)]
struct BlockFetch {
    index: usize,
    packed: u64,
    fetched: u64,
}

#[derive(Debug, Default, Serialize)]
struct Report {
    identifier: String,
    dest: String,
    files: Vec<FileReport>,
    archive: Option<ArchiveReport>,
    ok: bool,
}

pub fn main(args: &[String]) -> i32 {
    let o = match parse_args(args) {
        Ok(o) => o,
        Err(e) if e.is_empty() => {
            println!("{USAGE}");
            return 0;
        }
        Err(e) => {
            eprintln!("fetch-ia: {e}\n{USAGE}");
            return 2;
        }
    };
    let mut report = Report {
        identifier: o.id.clone(),
        dest: o.dest.display().to_string(),
        ..Default::default()
    };
    let res = run(&o, &mut report);
    report.ok = res.is_ok()
        && report.files.iter().all(|f| f.ok)
        && report.archive.as_ref().is_none_or(|a| {
            a.extracted.iter().all(|e| e.ok || e.rejected) && a.jads.iter().all(|j| j.ok)
        });
    if o.json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    } else {
        print_report(&report);
    }
    match res {
        Err(Fail(code, msg)) => {
            eprintln!("fetch-ia: {msg}");
            code
        }
        Ok(()) if report.ok => 0,
        Ok(()) => 3,
    }
}

fn print_report(r: &Report) {
    println!("fetch-ia: {} → {}", r.identifier, r.dest);
    for f in &r.files {
        println!("  {}  {}  {}  {}", f.name, human(f.size), f.mode, f.verdict);
    }
    if let Some(a) = &r.archive {
        println!(
            "  {}: {} members, {} selected",
            a.archive, a.members, a.selected
        );
        if let Some(l) = &a.listing {
            println!("  listing: {l}");
        }
        if !a.blocks.is_empty() {
            let f: u64 = a.blocks.iter().map(|b| b.fetched).sum();
            let p: u64 = a.blocks.iter().map(|b| b.packed).sum();
            println!(
                "  blocks: {} ({} of their {} fetched)",
                a.blocks
                    .iter()
                    .map(|b| b.index.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
                human(f),
                human(p)
            );
        }
        for j in &a.jads {
            println!(
                "  JAD {}  {} {}  {}  {}{}",
                j.jad,
                j.name,
                j.version,
                j.verdict,
                j.member.as_deref().unwrap_or(""),
                if j.note.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", j.note)
                }
            );
        }
        for e in &a.extracted {
            println!("  {:<8} {}  {}  {}", e.verdict, e.path, e.size, e.sha1);
        }
        let ok = a.extracted.iter().filter(|e| e.ok).count();
        let rej = a.extracted.iter().filter(|e| e.rejected).count();
        if !a.extracted.is_empty() {
            println!(
                "  members: {ok} OK, {rej} rejected by the filters, {} failed",
                a.extracted.len() - ok - rej
            );
        }
    }
    println!("verdict: {}", if r.ok { "OK" } else { "FAILED" });
}

/// `flock` on DIR/.fetch-ia.lock, held while the process lives.
fn lock(dest: &Path) -> Result<File, Fail> {
    use std::os::fd::AsRawFd;
    let p = dest.join(".fetch-ia.lock");
    let f = File::create(&p).map_err(|e| Fail(1, format!("{}: {e}", p.display())))?;
    // SAFETY: flock on a descriptor this function owns.
    let r = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if r != 0 {
        return fail(
            1,
            format!(
                "another fetch-ia works in {} (lock {})",
                dest.display(),
                p.display()
            ),
        );
    }
    Ok(f)
}

fn run(o: &Opts, report: &mut Report) -> Result<(), Fail> {
    std::fs::create_dir_all(&o.dest).map_err(|e| Fail(1, format!("{}: {e}", o.dest.display())))?;
    let _lock = lock(&o.dest)?;
    // Header dumps a killed run left behind (the lock says none is running).
    if let Ok(rd) = std::fs::read_dir(&o.dest) {
        for e in rd.flatten() {
            if e.file_name()
                .to_string_lossy()
                .starts_with(".fetch-ia.headers")
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let net = Net {
        o,
        headers: o.dest.join(".fetch-ia.headers"),
    };
    let meta_url = format!("{}/metadata/{}", o.base, url_path(&o.id));
    let files = parse_metadata(&net.get_text(&meta_url)?).map_err(|e| Fail(1, e))?;
    let mut chosen: Vec<IaFile> = Vec::new();
    for pat in &o.names {
        let hits: Vec<&IaFile> = files.iter().filter(|f| glob_match(pat, &f.name)).collect();
        if hits.is_empty() {
            return fail(3, format!("{}: no file {pat} in the item", o.id));
        }
        for h in hits {
            if !chosen.iter().any(|c| c.name == h.name) {
                chosen.push(h.clone());
            }
        }
    }
    let wants_members = o.list || !o.extract.is_empty() || !o.jads.is_empty();
    if o.remote || wants_members {
        if chosen.len() != 1 {
            return fail(
                2,
                format!(
                    "archive work takes one file; {} match: {}",
                    chosen.len(),
                    chosen
                        .iter()
                        .map(|c| c.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            );
        }
        if o.remote && !chosen[0].name.to_lowercase().ends_with(".7z") {
            return fail(
                2,
                format!("--remote reads a 7z; {} is not one", chosen[0].name),
            );
        }
    }
    if wants_members && which(&o.sevenz).is_none() {
        return fail(
            1,
            format!(
                "`{}` is not installed: archive listing and extraction need 7-Zip (p7zip or 7zip)",
                o.sevenz
            ),
        );
    }
    for f in &chosen {
        let url = format!(
            "{}/download/{}/{}",
            o.base,
            url_path(&o.id),
            url_path(&f.name)
        );
        let mut fr = FileReport {
            name: f.name.clone(),
            url: url.clone(),
            size: f.size,
            sha1: f.sha1.clone(),
            md5: f.md5.clone(),
            ..Default::default()
        };
        if o.remote {
            fr.mode = "remote-7z".into();
            let res = remote(o, &net, f, &url, report, &mut fr);
            report.files.push(fr);
            res?;
        } else {
            fr.mode = "full".into();
            let res = full(o, &net, f, &url, &mut fr);
            let ok = fr.ok;
            report.files.push(fr);
            res?;
            if ok && wants_members {
                local_archive(o, &o.dest.join(&f.name), report)?;
            }
        }
    }
    write_source(o, report).map_err(|e| Fail(1, format!("SOURCE.txt: {e}")))?;
    Ok(())
}

/// A whole file: fetched into NAME.part, checked, renamed.
fn full(o: &Opts, net: &Net, f: &IaFile, url: &str, fr: &mut FileReport) -> Result<(), Fail> {
    let final_path = o.dest.join(&f.name);
    let part = o.dest.join(format!("{}.part", f.name));
    let state_path = o.dest.join(format!("{}.fetch-state", f.name));
    if final_path.exists() && !part.exists() {
        // Fetched before: the file is checked again, not fetched again.
        let (sha1, md5) = hashes(&final_path).map_err(|e| Fail(1, e.to_string()))?;
        let size = std::fs::metadata(&final_path)
            .map_err(|e| Fail(1, format!("{}: {e}", final_path.display())))?
            .len();
        let (ok, verdict) = verdict_of(f, size, &sha1, &md5);
        fr.verdict = format!("{verdict} (already here)");
        fr.ok = ok;
        return Ok(());
    }
    let mut state = match read_state(&state_path) {
        Some(s) if s.size == f.size && s.sha1 == f.sha1 && s.md5 == f.md5 => s,
        Some(_) => {
            eprintln!(
                "fetch-ia: {}: the item's file changed; starting over",
                f.name
            );
            let _ = std::fs::remove_file(&part);
            new_state(o, f)
        }
        None => {
            let _ = std::fs::remove_file(&part);
            new_state(o, f)
        }
    };
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&part)
        .map_err(|e| Fail(1, format!("{}: {e}", part.display())))?;
    if file.metadata().map(|m| m.len()).unwrap_or(0) != f.size {
        file.set_len(f.size)
            .map_err(|e| Fail(1, format!("{}: {e}", part.display())))?;
    }
    let tgt = Target {
        url,
        file: &file,
        whole: f.size,
    };
    let had = state.ranges.covered(0, f.size);
    if f.size > 0 {
        net.fetch(&tgt, &[(0, f.size)], &mut state, &state_path, &f.name)?;
    }
    fr.fetched = f.size - had;
    let (sha1, md5) = hashes(&part).map_err(|e| Fail(1, e.to_string()))?;
    let (ok, verdict) = verdict_of(f, f.size, &sha1, &md5);
    fr.verdict = verdict;
    fr.ok = ok;
    if ok {
        std::fs::rename(&part, &final_path)
            .map_err(|e| Fail(1, format!("{}: {e}", final_path.display())))?;
        let _ = std::fs::remove_file(&state_path);
        update_sha1sums(&o.dest, &[(f.name.clone(), sha1)])
            .map_err(|e| Fail(1, format!("SHA1SUMS: {e}")))?;
    } else {
        // Not accepted, and not resumed either: the bytes are wrong
        // somewhere. Kept as NAME.bad to look at.
        let bad = o.dest.join(format!("{}.bad", f.name));
        match std::fs::rename(&part, &bad) {
            Ok(()) => {
                let _ = std::fs::remove_file(&state_path);
                fr.verdict = format!("{} — kept as {}", fr.verdict, bad.display());
            }
            Err(e) => {
                fr.verdict = format!(
                    "{} — left as {} (renaming to .bad failed: {e}); delete it before another run",
                    fr.verdict,
                    part.display()
                )
            }
        }
    }
    Ok(())
}

fn new_state(o: &Opts, f: &IaFile) -> State {
    State {
        identifier: o.id.clone(),
        name: f.name.clone(),
        size: f.size,
        sha1: f.sha1.clone(),
        md5: f.md5.clone(),
        ranges: Ranges::default(),
    }
}

/// OK when size and every hash the metadata has agree; MISMATCH otherwise.
fn verdict_of(f: &IaFile, size: u64, sha1: &str, md5: &str) -> (bool, String) {
    let mut good = Vec::new();
    let mut bad = Vec::new();
    match &f.sha1 {
        Some(s) if s == sha1 => good.push("sha1"),
        Some(_) => bad.push(format!(
            "sha1 {sha1}, the item says {}",
            f.sha1.as_deref().unwrap()
        )),
        None => {}
    }
    if size == f.size {
        good.push("size");
    } else {
        bad.push(format!("size {size}, the item says {}", f.size));
    }
    match &f.md5 {
        Some(s) if s == md5 => good.push("md5"),
        Some(_) => bad.push(format!(
            "md5 {md5}, the item says {}",
            f.md5.as_deref().unwrap()
        )),
        None => {}
    }
    if !bad.is_empty() {
        (false, format!("MISMATCH ({})", bad.join("; ")))
    } else if f.sha1.is_none() && f.md5.is_none() {
        (false, "UNCHECKED (the item lists no hash)".into())
    } else {
        (true, format!("OK ({})", good.join(", ")))
    }
}

fn which(cmd: &str) -> Option<PathBuf> {
    // pre-review: allow path-by-slash — the rule of execvp: a bare name is looked up in PATH
    if cmd.contains('/') {
        return Path::new(cmd).is_file().then(|| PathBuf::from(cmd));
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(cmd))
        .find(|p| p.is_file())
}

/// The members of an archive on disk (full or sparse).
fn list_members(o: &Opts, archive: &Path) -> Result<Vec<Member>, Fail> {
    let out = Command::new(&o.sevenz)
        .args(["l", "-slt", "-sccUTF-8", "-scsUTF-8"])
        .arg(archive)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Fail(1, format!("{}: {e}", o.sevenz)))?;
    if !out.status.success() {
        return fail(
            3,
            format!(
                "{} cannot list {}: {}",
                o.sevenz,
                archive.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        );
    }
    Ok(parse_slt(&String::from_utf8_lossy(&out.stdout)))
}

fn write_listing(o: &Opts, name: &str, members: &[Member]) -> Result<PathBuf, Fail> {
    let p = o.dest.join(format!("{name}.listing.tsv"));
    let mut s = String::from("# block\tsize\tcrc32\tpath\n");
    for m in members {
        s.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            m.block.map_or("-".into(), |b| b.to_string()),
            m.size,
            m.crc.map_or("-".into(), |c| format!("{c:08X}")),
            m.path
        ));
    }
    std::fs::write(&p, s).map_err(|e| Fail(1, format!("{}: {e}", p.display())))?;
    Ok(p)
}

/// The members the options ask for, and the JADs matched.
fn select(o: &Opts, members: &[Member]) -> Result<(Vec<Member>, Vec<JadMatch>), Fail> {
    let mut want: BTreeSet<String> = BTreeSet::new();
    for m in members {
        if o.extract.iter().any(|p| member_match(p, &m.path)) {
            want.insert(m.path.clone());
        }
    }
    let mut jads = Vec::new();
    for j in &o.jads {
        let bytes = std::fs::read(j).map_err(|e| Fail(2, format!("{}: {e}", j.display())))?;
        let name = j.file_name().map_or(j.display().to_string(), |n| {
            n.to_string_lossy().into_owned()
        });
        let m = match_jad(&name, &String::from_utf8_lossy(&bytes), members);
        if let Some(p) = &m.member {
            want.insert(p.clone());
        }
        jads.push(m);
    }
    let sel = members
        .iter()
        .filter(|m| want.contains(&m.path))
        .cloned()
        .collect();
    Ok((sel, jads))
}

/// An archive fetched whole: listed, members taken out and checked.
fn local_archive(o: &Opts, archive: &Path, report: &mut Report) -> Result<(), Fail> {
    let members = list_members(o, archive)?;
    let name = archive.file_name().unwrap().to_string_lossy().into_owned();
    let mut a = ArchiveReport {
        archive: name.clone(),
        members: members.len(),
        ..Default::default()
    };
    if o.list {
        a.listing = Some(write_listing(o, &name, &members)?.display().to_string());
    }
    let (sel, jads) = select(o, &members)?;
    a.selected = sel.len();
    a.jads = jads;
    if !sel.is_empty() {
        extract(o, archive, &sel)?;
        a.extracted = check_members(o, &sel, &mut a.jads);
        record_extracted(o, &a.extracted)?;
    }
    report.archive = Some(a);
    Ok(())
}

/// `7z x` of the selected members into DIR/extracted (their paths kept).
fn extract(o: &Opts, archive: &Path, sel: &[Member]) -> Result<(), Fail> {
    let out_dir = o.dest.join("extracted");
    std::fs::create_dir_all(&out_dir).map_err(|e| Fail(1, e.to_string()))?;
    let list = o.dest.join(".fetch-ia.members");
    let text: String = sel.iter().map(|m| format!("{}\n", m.path)).collect();
    std::fs::write(&list, text).map_err(|e| Fail(1, e.to_string()))?;
    // The exit code is not trusted either way: every member is checked on
    // its own afterwards (size, CRC-32), and a damaged block of a sparse
    // archive makes 7z fail although the members before it came out whole.
    let r = Command::new(&o.sevenz)
        .args(["x", "-y", "-aoa", "-bd", "-sccUTF-8", "-scsUTF-8"])
        .arg(format!("-o{}", out_dir.display()))
        .arg(archive)
        .arg(format!("-i@{}", list.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| Fail(1, format!("{}: {e}", o.sevenz)))?;
    let _ = std::fs::remove_file(&list);
    if !r.status.success() {
        let e = String::from_utf8_lossy(&r.stderr);
        let first = e.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        eprintln!("fetch-ia: 7z x ended with {}: {first}", r.status);
    }
    Ok(())
}

/// Which selected members came out whole (size and CRC-32 of the listing).
fn whole_members(o: &Opts, sel: &[Member]) -> Vec<bool> {
    let dir = o.dest.join("extracted");
    sel.iter()
        .map(|m| match std::fs::read(dir.join(&m.path)) {
            Ok(b) => b.len() as u64 == m.size && m.crc.is_none_or(|c| crc32(&b) == c),
            Err(_) => false,
        })
        .collect()
}

/// Every selected member checked: whole (size, CRC-32), a jar that opens
/// with a manifest, the filters, and what its JAD says.
fn check_members(o: &Opts, sel: &[Member], jads: &mut [JadMatch]) -> Vec<Extracted> {
    let dir = o.dest.join("extracted");
    let mut out = Vec::new();
    for m in sel {
        let p = dir.join(&m.path);
        let mut e = Extracted {
            path: m.path.clone(),
            size: m.size,
            sha1: String::new(),
            verdict: String::new(),
            ok: false,
            rejected: false,
            check: String::new(),
        };
        let bytes = match std::fs::read(&p) {
            Ok(b) => b,
            Err(_) => {
                e.verdict = "MISSING".into();
                out.push(e);
                continue;
            }
        };
        e.sha1 = sha1_bytes(&bytes);
        if bytes.len() as u64 != m.size {
            e.verdict = format!("SIZE ({} bytes, the listing says {})", bytes.len(), m.size);
        } else if let Some(c) = m.crc.filter(|c| crc32(&bytes) != *c) {
            e.verdict = format!("CRC ({:08X}, the listing says {c:08X})", crc32(&bytes));
        }
        if !e.verdict.is_empty() {
            let _ = std::fs::remove_file(&p);
            out.push(e);
            continue;
        }
        let is_jar = m.path.to_lowercase().ends_with(".jar");
        let mine: Vec<&mut JadMatch> = jads
            .iter_mut()
            .filter(|j| j.member.as_deref() == Some(&m.path))
            .collect();
        if !is_jar {
            e.verdict = "OK".into();
            e.check = "crc32".into();
            e.ok = true;
            out.push(e);
            continue;
        }
        let facts = match jar_facts(&bytes) {
            Ok(f) => f,
            Err(why) => {
                e.verdict = format!("BROKEN ({why})");
                for j in mine {
                    j.verdict = format!("BROKEN JAR ({why})");
                }
                out.push(e);
                continue;
            }
        };
        let classes = midlet_classes(&facts.manifest);
        let mut checks = vec!["crc32".to_string(), "jar+manifest".to_string()];
        let mut reject = Vec::new();
        if let Some(c) = &o.midlet_class {
            if classes.iter().any(|k| k == c) && facts.classes.contains(c) {
                checks.push(format!("MIDlet class {c}"));
            } else if classes.iter().any(|k| k == c) {
                reject.push(format!("no {c}.class"));
            } else {
                reject.push(format!("MIDlet classes {}", classes.join(",")));
            }
        }
        for (k, re) in &o.manifest {
            match manifest_value(&facts.manifest, k) {
                Some(v) if re.is_match(v) => checks.push(k.to_string()),
                Some(v) => reject.push(format!("{k}: {v}")),
                None => reject.push(format!("no {k}")),
            }
        }
        // A member a JAD named is held to it: the jar's version and class
        // must be the JAD's (names may come in another encoding).
        let mut jad_bad = Vec::new();
        for j in mine {
            let jm = &facts.manifest;
            let mut diff = Vec::new();
            let v = manifest_value(jm, "MIDlet-Version").unwrap_or("");
            if v != j.version {
                diff.push(format!("version {v} ≠ {}", j.version));
            }
            if let Some(c) = &j.class {
                if !classes.contains(c) {
                    diff.push(format!("class {} ≠ {c}", classes.join(",")));
                } else if !facts.classes.contains(c) {
                    diff.push(format!("no {c}.class"));
                }
            }
            let n = manifest_value(jm, "MIDlet-Name").unwrap_or("");
            if diff.is_empty() {
                j.verdict = "OK".into();
                j.ok = true;
                if n != j.name {
                    j.note.push_str(&format!("; jar name «{n}»"));
                }
            } else {
                j.verdict = format!("DIFFERS ({})", diff.join("; "));
                jad_bad.push(j.jad.clone());
            }
        }
        e.check = checks.join(", ");
        if !jad_bad.is_empty() {
            e.verdict = format!("JAD ({} differs)", jad_bad.join(","));
        } else if !reject.is_empty() {
            e.verdict = format!("REJECTED ({})", reject.join("; "));
            e.rejected = true;
            let _ = std::fs::remove_file(&p);
        } else {
            e.verdict = "OK".into();
            e.ok = true;
        }
        out.push(e);
    }
    out
}

/// SHA1SUMS for the members that passed; one line per path, replaced on a
/// later run.
fn record_extracted(o: &Opts, ex: &[Extracted]) -> Result<(), Fail> {
    let rows: Vec<(String, String)> = ex
        .iter()
        .filter(|e| e.ok)
        .map(|e| (format!("extracted/{}", e.path), e.sha1.clone()))
        .collect();
    update_sha1sums(&o.dest, &rows).map_err(|e| Fail(1, format!("SHA1SUMS: {e}")))
}

fn update_sha1sums(dest: &Path, rows: &[(String, String)]) -> std::io::Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let p = dest.join("SHA1SUMS");
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    if let Ok(t) = std::fs::read_to_string(&p) {
        for l in t.lines() {
            if let Some((h, n)) = l.split_once("  ") {
                map.insert(n.to_string(), h.to_string());
            }
        }
    }
    for (n, h) in rows {
        map.insert(n.clone(), h.clone());
    }
    let s: String = map.iter().map(|(n, h)| format!("{h}  {n}\n")).collect();
    std::fs::write(p, s)
}

/// A 7z read remotely: headers, then only the blocks of the wanted members.
fn remote(
    o: &Opts,
    net: &Net,
    f: &IaFile,
    url: &str,
    report: &mut Report,
    fr: &mut FileReport,
) -> Result<(), Fail> {
    let sparse = o.dest.join(format!("{}.sparse", f.name));
    let state_path = o.dest.join(format!("{}.fetch-state", f.name));
    let mut state = match read_state(&state_path) {
        Some(s) if s.size == f.size && s.sha1 == f.sha1 => s,
        other => {
            if other.is_some() {
                eprintln!(
                    "fetch-ia: {}: the item's file changed; starting over",
                    f.name
                );
            }
            let _ = std::fs::remove_file(&sparse);
            new_state(o, f)
        }
    };
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&sparse)
        .map_err(|e| Fail(1, format!("{}: {e}", sparse.display())))?;
    if file.metadata().map(|m| m.len()).unwrap_or(0) != f.size {
        file.set_len(f.size).map_err(|e| Fail(1, e.to_string()))?;
    }
    let before = state.ranges.covered(0, f.size);
    let tgt = Target {
        url,
        file: &file,
        whole: f.size,
    };
    let label = format!("{} (headers)", f.name);
    let read_at = |a: u64, b: u64| -> Result<Vec<u8>, Fail> {
        let mut v = vec![0u8; (b - a) as usize];
        file.read_exact_at(&mut v, a)
            .map_err(|e| Fail(1, e.to_string()))?;
        Ok(v)
    };
    net.fetch(
        &tgt,
        &[(0, 32.min(f.size))],
        &mut state,
        &state_path,
        &label,
    )?;
    let (ea, eb) = seven_zip_header_ranges(&read_at(0, 32.min(f.size))?).map_err(|e| Fail(3, e))?;
    if eb > f.size || ea >= eb {
        return fail(
            3,
            format!("{}: the 7z start header points outside the file", f.name),
        );
    }
    net.fetch(&tgt, &[(ea, eb)], &mut state, &state_path, &label)?;
    let packed = seven_zip_packed_header(&read_at(ea, eb)?).map_err(|e| Fail(3, e))?;
    if let Some((pa, pb)) = packed {
        if pb > ea || pa >= pb {
            return fail(
                3,
                format!("{}: the encoded 7z header points outside", f.name),
            );
        }
        net.fetch(&tgt, &[(pa, pb)], &mut state, &state_path, &label)?;
    }
    let members = list_members(o, &sparse)?;
    let blocks = blocks_of(&members);
    if let (Some(last), Some((pa, _))) = (blocks.last(), packed) {
        if last.start + last.packed != pa {
            return fail(
                3,
                format!(
                    "{}: the blocks do not end where the packed header starts ({} ≠ {pa}); \
                     this 7z is laid out in a way --remote does not read",
                    f.name,
                    last.start + last.packed
                ),
            );
        }
    }
    let mut a = ArchiveReport {
        archive: f.name.clone(),
        members: members.len(),
        ..Default::default()
    };
    if o.list {
        a.listing = Some(write_listing(o, &f.name, &members)?.display().to_string());
    }
    let (sel, jads) = select(o, &members)?;
    a.selected = sel.len();
    a.jads = jads;
    // Per block: how far into it the last wanted member ends.
    let mut need: BTreeMap<usize, u64> = BTreeMap::new();
    let mut cum: BTreeMap<usize, u64> = BTreeMap::new();
    let wanted: BTreeSet<&str> = sel.iter().map(|m| m.path.as_str()).collect();
    for m in &members {
        let Some(b) = m.block else { continue };
        let c = cum.entry(b).or_insert(0);
        *c += m.size;
        if wanted.contains(m.path.as_str()) {
            need.insert(b, *c);
        }
    }
    let span = |b: &Block, end: u64, whole: bool| -> (u64, u64) {
        let len = if whole {
            b.packed
        } else {
            prefix_of(b, end, o.margin)
        };
        (b.start, b.start + len)
    };
    let mut want: Vec<(u64, u64)> = need
        .iter()
        .map(|(&i, &end)| span(&blocks[i], end, o.whole_blocks))
        .collect();
    let label = f.name.clone();
    net.fetch(&tgt, &want, &mut state, &state_path, &label)?;
    if !sel.is_empty() {
        extract(o, &sparse, &sel)?;
        // A block whose prefix fell short: fetched whole, and its members
        // taken out again.
        let whole = whole_members(o, &sel);
        let short: BTreeSet<usize> = sel
            .iter()
            .zip(&whole)
            .filter(|(_, w)| !**w)
            .filter_map(|(m, _)| m.block)
            .filter(|b| {
                let full = (blocks[*b].start, blocks[*b].start + blocks[*b].packed);
                state.ranges.covered(full.0, full.1) < blocks[*b].packed
            })
            .collect();
        if !short.is_empty() {
            eprintln!(
                "fetch-ia: blocks {} were short of their members; fetching them whole",
                short
                    .iter()
                    .map(|b| b.to_string())
                    .collect::<Vec<_>>()
                    .join(",")
            );
            let more: Vec<(u64, u64)> = short.iter().map(|&b| span(&blocks[b], 0, true)).collect();
            net.fetch(&tgt, &more, &mut state, &state_path, &label)?;
            want.extend(more);
            // Every member not out whole, not only those of the widened
            // blocks: a data error may have ended 7z before later blocks.
            let again: Vec<Member> = sel
                .iter()
                .zip(&whole)
                .filter(|(_, w)| !**w)
                .map(|(m, _)| m.clone())
                .collect();
            extract(o, &sparse, &again)?;
        }
        a.extracted = check_members(o, &sel, &mut a.jads);
        record_extracted(o, &a.extracted)?;
    }
    for &i in need.keys() {
        let b = &blocks[i];
        a.blocks.push(BlockFetch {
            index: i,
            packed: b.packed,
            fetched: state.ranges.covered(b.start, b.start + b.packed),
        });
    }
    fr.fetched = state.ranges.covered(0, f.size) - before;
    let got = state.ranges.covered(0, f.size);
    fr.verdict = format!(
        "PARTIAL ({} of {} on disk: headers and {} of {} blocks; members checked by CRC-32)",
        human(got),
        human(f.size),
        need.len(),
        blocks.len()
    );
    fr.ok = true;
    report.archive = Some(a);
    Ok(())
}

/// SOURCE.txt: a section per run, below the earlier ones.
fn write_source(o: &Opts, r: &Report) -> std::io::Result<()> {
    let date = now_utc();
    let mut s = format!("# fetch-ia {date}\n");
    s.push_str(&format!("identifier: {}\n", o.id));
    s.push_str(&format!("record: https://archive.org/details/{}\n", o.id));
    s.push_str(&format!(
        "metadata: {}/metadata/{}\n",
        o.base,
        url_path(&o.id)
    ));
    s.push_str(&format!("date: {date}\n"));
    s.push_str("files:\n");
    for f in &r.files {
        s.push_str(&format!("- {}\n", f.name));
        s.push_str(&format!("  url: {}\n", f.url));
        s.push_str(&format!("  size: {}\n", f.size));
        s.push_str(&format!("  sha1: {}\n", f.sha1.as_deref().unwrap_or("-")));
        s.push_str(&format!("  md5: {}\n", f.md5.as_deref().unwrap_or("-")));
        s.push_str(&format!("  mode: {}\n", f.mode));
        s.push_str(&format!("  verdict: {}\n", f.verdict));
    }
    if let Some(a) = &r.archive {
        if !a.jads.is_empty() {
            s.push_str("jads:\n");
            for j in &a.jads {
                s.push_str(&format!(
                    "- {}  {}  {}\n",
                    j.jad,
                    j.verdict,
                    j.member.as_deref().unwrap_or("-")
                ));
            }
        }
        if !a.extracted.is_empty() {
            s.push_str("extracted:\n");
            for e in &a.extracted {
                s.push_str(&format!(
                    "- {}  {}  {}  {}\n",
                    e.path, e.size, e.sha1, e.verdict
                ));
            }
        }
    }
    s.push('\n');
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(o.dest.join("SOURCE.txt"))?;
    f.write_all(s.as_bytes())
}

#[cfg(test)]
mod tests;
