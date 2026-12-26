//! `brighella fetch-ia IDENTIFIER` — files of an Internet Archive record,
//! taken and proved to be the record's.
//!
//! The record's metadata (`{base}/metadata/IDENTIFIER`) names every file with
//! its size and checksums. The files chosen (`--file NAME`, `--glob PAT`)
//! are downloaded with curl into `--out DIR` (a `.part` file first, resumed
//! when it is there, a stall and a time limit), then checked against the
//! metadata: SHA-1, and the size and MD5 when the record gives them; a zip
//! (`.zip`, `.jar`) is read through to its end, every entry's CRC checked.
//! A file that does not match is renamed `NAME.bad` and the exit code is 1.
//! `DIR/SHA1SUMS` (the `sha1sum -c` format) gets a line per proved file and
//! `DIR/SOURCE.txt` a section per run: identifier, record URL, date, title,
//! the `--note` (the owner's terms for those files), every file with its
//! URL, sums and verdict. Nothing downloaded is ever run.
//!
//! No selection lists the record's files and downloads nothing. No network
//! (curl cannot resolve or connect) is said as such, exit code 2.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const USAGE: &str = "usage: brighella fetch-ia IDENTIFIER [--file NAME]… [--glob PAT]… --out DIR [--note TEXT] [--timeout SECS] [--base-url URL] [--curl PATH]";

/// A plain client name: no person, no address.
const USER_AGENT: &str = concat!("brighella-fetch-ia/", env!("CARGO_PKG_VERSION"));

/// What a run needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Opts {
    pub id: String,
    pub files: Vec<String>,
    pub globs: Vec<String>,
    pub out: Option<PathBuf>,
    pub note: Option<String>,
    /// Per file, curl's `--max-time`.
    pub timeout: u64,
    /// `https://archive.org`; a test points it at a local server.
    pub base: String,
    pub curl: String,
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            id: String::new(),
            files: Vec::new(),
            globs: Vec::new(),
            out: None,
            note: None,
            timeout: 3600,
            base: "https://archive.org".into(),
            curl: "curl".into(),
        }
    }
}

/// One file of the record, as its metadata gives it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IaFile {
    pub name: String,
    pub size: Option<u64>,
    pub sha1: Option<String>,
    pub md5: Option<String>,
}

/// The record: its title and files.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    pub title: String,
    pub files: Vec<IaFile>,
}

/// How a file came out.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Every sum the record gives matches (what was checked).
    Ok(Vec<&'static str>),
    /// Already in DIR with the record's SHA-1: not downloaded again.
    Kept,
    /// A sum or the size differs: renamed `.bad`.
    Bad(String),
    /// Matches the record, but the zip itself is broken (the upload is).
    Broken(String),
    /// The record gives no SHA-1: kept, not proved.
    Unverified(Vec<&'static str>),
    /// Not downloaded.
    Failed(String),
}

impl Verdict {
    fn good(&self) -> bool {
        matches!(self, Verdict::Ok(_) | Verdict::Kept)
    }
    fn text(&self) -> String {
        match self {
            Verdict::Ok(c) => format!("OK ({})", c.join(", ")),
            Verdict::Kept => "OK (already here, sha1)".into(),
            Verdict::Bad(e) => format!("BAD: {e}"),
            Verdict::Broken(e) => format!("BROKEN: {e}"),
            Verdict::Unverified(c) if c.is_empty() => {
                "UNVERIFIED: the record gives no SHA-1".into()
            }
            Verdict::Unverified(c) => format!(
                "UNVERIFIED: the record gives no SHA-1 (only {})",
                c.join(", ")
            ),
            Verdict::Failed(e) => format!("FAILED: {e}"),
        }
    }
}

/// The record out of `/metadata/ID`'s JSON.
pub fn parse_metadata(id: &str, json: &str) -> Result<Record, String> {
    let v: Value =
        serde_json::from_str(json).map_err(|e| format!("{id}: the metadata is not JSON: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| format!("{id}: the metadata is not an object"))?;
    if obj.is_empty() {
        return Err(format!(
            "{id}: no such record (archive.org answered with empty metadata)"
        ));
    }
    if obj.get("is_dark").and_then(Value::as_bool) == Some(true) {
        return Err(format!("{id}: the record is dark (taken down)"));
    }
    let title = match v.pointer("/metadata/title") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" / "),
        _ => String::new(),
    };
    let s = |f: &Value, k: &str| f.get(k).and_then(Value::as_str).map(str::to_string);
    let files = v
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{id}: the metadata lists no files"))?
        .iter()
        .filter_map(|f| {
            Some(IaFile {
                name: s(f, "name")?,
                size: match f.get("size") {
                    Some(Value::String(x)) => x.parse().ok(),
                    Some(Value::Number(n)) => n.as_u64(),
                    _ => None,
                },
                sha1: s(f, "sha1").map(|x| x.to_ascii_lowercase()),
                md5: s(f, "md5").map(|x| x.to_ascii_lowercase()),
            })
        })
        .collect();
    Ok(Record { title, files })
}

/// Whether `pat` (`*` any run, `?` one character) matches the whole `name`.
pub fn glob(pat: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pat.chars().collect(), name.chars().collect());
    let (mut i, mut j) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while j < n.len() {
        if i < p.len() && (p[i] == '?' || p[i] == n[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

/// The files chosen, in the record's order; a `--file` the record lacks or
/// a `--glob` matching nothing is an error.
pub fn select<'a>(
    rec: &'a Record,
    files: &[String],
    globs: &[String],
) -> Result<Vec<&'a IaFile>, String> {
    for f in files {
        if !rec.files.iter().any(|x| &x.name == f) {
            return Err(format!("--file {f}: not in the record"));
        }
    }
    for g in globs {
        if !rec.files.iter().any(|x| glob(g, &x.name)) {
            return Err(format!("--glob {g}: matches no file of the record"));
        }
    }
    Ok(rec
        .files
        .iter()
        .filter(|x| files.contains(&x.name) || globs.iter().any(|g| glob(g, &x.name)))
        .collect())
}

/// A file name of the record as a path under DIR: plain parts only.
fn local_path(name: &str) -> Option<PathBuf> {
    let p = Path::new(name);
    let ok = !name.is_empty()
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    ok.then(|| p.to_path_buf())
}

/// Every byte but unreserved ones and `/` as `%XX`.
pub fn url_path(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// The download URL of a file.
pub fn file_url(base: &str, id: &str, name: &str) -> String {
    format!(
        "{}/download/{}/{}",
        base.trim_end_matches('/'),
        url_path(id),
        url_path(name)
    )
}

/// The first word of `sha1sum`/`md5sum` FILE.
fn digest(tool: &str, p: &Path) -> Result<String, String> {
    let o = Command::new(tool)
        .arg("--")
        .arg(p)
        .output()
        .map_err(|e| format!("{tool}: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "{tool} {}: {}",
            p.display(),
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    String::from_utf8_lossy(&o.stdout)
        .split_whitespace()
        .next()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| format!("{tool} {}: no sum", p.display()))
}

/// Every entry of a zip read to its end (its CRC checked on the way).
pub fn check_zip(p: &Path) -> Result<usize, String> {
    let f = std::fs::File::open(p).map_err(|e| e.to_string())?;
    let mut z = zip::ZipArchive::new(f).map_err(|e| format!("not a readable zip: {e}"))?;
    let mut buf = vec![0u8; 64 * 1024];
    for i in 0..z.len() {
        let mut e = z.by_index(i).map_err(|e| format!("entry {i}: {e}"))?;
        let name = e.name().to_string();
        loop {
            match e.read(&mut buf) {
                Ok(0) => break,
                Ok(_) => {}
                Err(err) => return Err(format!("{name}: {err}")),
            }
        }
    }
    Ok(z.len())
}

fn is_zip(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with(".zip") || l.ends_with(".jar")
}

/// curl failed: no network said as such.
fn curl_error(code: Option<i32>, err: &str) -> String {
    let last = err.lines().last().unwrap_or("").trim();
    match code {
        Some(5) | Some(6) => format!("no network: the name does not resolve ({last})"),
        Some(7) => format!("no network: cannot connect ({last})"),
        Some(28) => format!("timed out ({last})"),
        Some(22) => format!("the server refused: {last}"),
        Some(c) => format!("curl exit {c}: {last}"),
        None => format!("curl killed: {last}"),
    }
}

/// Whether a curl failure means there is no network at all.
fn no_network(e: &str) -> bool {
    e.starts_with("no network")
}

/// `curl` for one URL into `to`, resumed (`-C -`) when `resume`.
fn curl(o: &Opts, url: &str, to: &Path, resume: bool) -> Result<(), String> {
    let mut c = Command::new(&o.curl);
    c.args(["-sS", "-f", "-L", "--retry", "3", "--connect-timeout", "30"])
        .args(["--speed-limit", "1024", "--speed-time", "60"])
        .args(["--max-time", &o.timeout.to_string()])
        .args(["-A", USER_AGENT]);
    if resume {
        c.args(["-C", "-"]);
    }
    c.arg("-o").arg(to).arg("--").arg(url);
    let out = c.output().map_err(|e| format!("{}: {e}", o.curl))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(curl_error(
            out.status.code(),
            &String::from_utf8_lossy(&out.stderr),
        ))
    }
}

/// `p` with `.EXT` added to its name.
fn with_suffix(p: &Path, ext: &str) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(ext);
    PathBuf::from(s)
}

/// What the record says, checked against the file at `p`.
fn verify(f: &IaFile, p: &Path) -> Result<Vec<&'static str>, String> {
    let mut checked = Vec::new();
    let len = std::fs::metadata(p).map_err(|e| e.to_string())?.len();
    if let Some(s) = f.size {
        if s != len {
            return Err(format!("size {len}, the record says {s}"));
        }
        checked.push("size");
    }
    if let Some(want) = &f.sha1 {
        let got = digest("sha1sum", p)?;
        if &got != want {
            return Err(format!("sha1 {got}, the record says {want}"));
        }
        checked.insert(0, "sha1");
    }
    if let Some(want) = &f.md5 {
        let got = digest("md5sum", p)?;
        if &got != want {
            return Err(format!("md5 {got}, the record says {want}"));
        }
        checked.push("md5");
    }
    Ok(checked)
}

/// Downloads and checks one file.
fn fetch_one(o: &Opts, dir: &Path, f: &IaFile) -> Verdict {
    let Some(rel) = local_path(&f.name) else {
        return Verdict::Failed(format!("{:?}: not a plain path, not saved", f.name));
    };
    let dest = dir.join(&rel);
    if let Some(parent) = dest.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return Verdict::Failed(format!("{}: {e}", parent.display()));
        }
    }
    // already here and the record's: nothing to take
    if let Some(want) = &f.sha1 {
        if dest.is_file() && digest("sha1sum", &dest).as_ref() == Ok(want) {
            return Verdict::Kept;
        }
    }
    let part = with_suffix(&dest, ".part");
    // the length of a part left by an earlier run; None: there is none
    let have = match part_len(&part) {
        Ok(Some(n)) if f.size.is_some_and(|s| n > s) => {
            // longer than the file: not a beginning of it
            if let Err(e) = std::fs::remove_file(&part) {
                return Verdict::Failed(format!("{}: {e}", part.display()));
            }
            None
        }
        Ok(Some(0)) => None,
        Ok(h) => h,
        Err(e) => return Verdict::Failed(e),
    };
    // a part as long as the file is all there: a range past its end is refused
    if !(have.is_some() && f.size == have) {
        let url = file_url(&o.base, &o.id, &f.name);
        let mut got = curl(o, &url, &part, have.is_some());
        // a server that will not resume (curl 33) or a part it refuses:
        // the whole file once more
        if have.is_some() && got.as_ref().is_err_and(|e| !no_network(e)) {
            if let Err(e) = std::fs::remove_file(&part) {
                return Verdict::Failed(format!("{}: {e}", part.display()));
            }
            got = curl(o, &url, &part, false);
        }
        if let Err(e) = got {
            return Verdict::Failed(e);
        }
    }
    match verify(f, &part) {
        Err(e) => {
            let bad = with_suffix(&dest, ".bad");
            match std::fs::rename(&part, &bad) {
                Ok(()) => Verdict::Bad(format!("{e}; kept as {}", bad.display())),
                Err(re) => Verdict::Bad(format!(
                    "{e}; not renamed to {} ({re}): still {}",
                    bad.display(),
                    part.display()
                )),
            }
        }
        Ok(checked) => {
            if let Err(e) = std::fs::rename(&part, &dest) {
                return Verdict::Failed(format!("{}: {e}", dest.display()));
            }
            let mut checked = checked;
            if is_zip(&f.name) {
                match check_zip(&dest) {
                    Ok(_) => checked.push("zip"),
                    Err(e) => return Verdict::Broken(format!("zip: {e} (the record's own bytes)")),
                }
            }
            if f.sha1.is_none() {
                Verdict::Unverified(checked)
            } else {
                Verdict::Ok(checked)
            }
        }
    }
}

/// The length of the file at `p`; None when it is not there.
fn part_len(p: &Path) -> Result<Option<u64>, String> {
    match std::fs::metadata(p) {
        Ok(m) => Ok(Some(m.len())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// The text of the file at `p`; None when it is not there.
fn read_if_there(p: &Path) -> Result<Option<String>, String> {
    match std::fs::read_to_string(p) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// `SHA1SUMS` with `lines` (sum, name) put in: a name already there is
/// replaced, the rest kept, sorted by name.
fn merge_sums(path: &Path, lines: &[(String, String)]) -> Result<(), String> {
    let old = read_if_there(path)?.unwrap_or_default();
    let mut all: Vec<(String, String)> = old
        .lines()
        .filter_map(|l| {
            let (s, n) = l.split_once("  ")?;
            Some((s.to_string(), n.to_string()))
        })
        .filter(|(_, n)| !lines.iter().any(|(_, m)| m == n))
        .collect();
    all.extend(lines.iter().cloned());
    all.sort_by(|a, b| a.1.cmp(&b.1));
    let text: String = all.iter().map(|(s, n)| format!("{s}  {n}\n")).collect();
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The section of `SOURCE.txt` for one run.
pub fn source_section(o: &Opts, rec: &Record, done: &[(&IaFile, Verdict)], date: &str) -> String {
    let base = o.base.trim_end_matches('/');
    let mut s = format!("# fetch-ia {date}\n");
    s.push_str(&format!("identifier: {}\n", o.id));
    s.push_str(&format!("record: {base}/details/{}\n", url_path(&o.id)));
    s.push_str(&format!("metadata: {base}/metadata/{}\n", url_path(&o.id)));
    s.push_str(&format!("title: {}\n", rec.title));
    s.push_str(&format!("date: {date}\n"));
    if let Some(n) = &o.note {
        for l in n.lines() {
            s.push_str(&format!("note: {l}\n"));
        }
    }
    s.push_str("files:\n");
    for (f, v) in done {
        s.push_str(&format!("- {}\n", f.name));
        s.push_str(&format!(
            "  url: {}\n",
            file_url(&o.id_base(), &o.id, &f.name)
        ));
        if let Some(n) = f.size {
            s.push_str(&format!("  size: {n}\n"));
        }
        if let Some(h) = &f.sha1 {
            s.push_str(&format!("  sha1: {h}\n"));
        }
        if let Some(h) = &f.md5 {
            s.push_str(&format!("  md5: {h}\n"));
        }
        s.push_str(&format!("  verdict: {}\n", v.text()));
    }
    s.push('\n');
    s
}

impl Opts {
    fn id_base(&self) -> String {
        self.base.trim_end_matches('/').to_string()
    }
}

/// The whole run; the exit code.
pub fn fetch(o: &Opts) -> i32 {
    let meta_url = format!("{}/metadata/{}", o.id_base(), url_path(&o.id));
    let Some(dir) = &o.out else {
        eprintln!("brighella fetch-ia: --out DIR is needed\n{USAGE}");
        return 2;
    };
    // the metadata goes into DIR too: what the sums were checked against
    if let Err(e) = std::fs::create_dir_all(dir) {
        eprintln!("brighella fetch-ia: {}: {e}", dir.display());
        return 2;
    }
    let meta_file = dir.join(format!(".{}.metadata.json", o.id.replace('/', "_")));
    if let Err(e) = curl(o, &meta_url, &meta_file, false) {
        let _ = std::fs::remove_file(&meta_file);
        eprintln!("brighella fetch-ia: {meta_url}: {e}");
        return 2;
    }
    let json = match std::fs::read_to_string(&meta_file) {
        Ok(j) => j,
        Err(e) => {
            eprintln!("brighella fetch-ia: {}: {e}", meta_file.display());
            return 2;
        }
    };
    let rec = match parse_metadata(&o.id, &json) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("brighella fetch-ia: {e}");
            return 2;
        }
    };
    if o.files.is_empty() && o.globs.is_empty() {
        println!("{} — {}", o.id, rec.title);
        for f in &rec.files {
            println!(
                "  {}  {}  sha1 {}",
                f.name,
                f.size.map_or("?".into(), |n| n.to_string()),
                f.sha1.as_deref().unwrap_or("—")
            );
        }
        println!("nothing chosen: --file NAME or --glob PAT takes files");
        return 0;
    }
    let chosen = match select(&rec, &o.files, &o.globs) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("brighella fetch-ia: {}: {e}", o.id);
            return 2;
        }
    };
    let mut done = Vec::new();
    let mut offline = false;
    for f in chosen {
        let v = if offline {
            Verdict::Failed("no network (an earlier file could not reach it)".into())
        } else {
            fetch_one(o, dir, f)
        };
        if let Verdict::Failed(e) = &v {
            offline |= no_network(e);
        }
        println!(
            "{:<10} {}",
            v.text().split([':', ' ']).next().unwrap_or(""),
            f.name
        );
        if !v.good() {
            println!("           {}", v.text());
        }
        done.push((f, v));
    }
    let sums: Vec<(String, String)> = done
        .iter()
        .filter(|(f, v)| v.good() && f.sha1.is_some())
        .map(|(f, _)| (f.sha1.clone().unwrap_or_default(), f.name.clone()))
        .collect();
    let mut code = if done.iter().all(|(_, v)| v.good()) {
        0
    } else {
        1
    };
    if !sums.is_empty() {
        if let Err(e) = merge_sums(&dir.join("SHA1SUMS"), &sums) {
            eprintln!("brighella fetch-ia: {e}");
            code = 1;
        }
    }
    let date = crate::gh::utc(crate::gh::now_secs());
    let section = source_section(o, &rec, &done, &date);
    let src = dir.join("SOURCE.txt");
    let appended = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&src)
        .and_then(|mut f| std::io::Write::write_all(&mut f, section.as_bytes()));
    if let Err(e) = appended {
        eprintln!("brighella fetch-ia: {}: {e}", src.display());
        code = 1;
    }
    if offline {
        eprintln!("brighella fetch-ia: no network: nothing more could be taken");
        return 2;
    }
    code
}

/// The arguments.
pub fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |what: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{what} needs a value"))
        };
        match a.as_str() {
            "--file" => o.files.push(val("--file")?),
            "--glob" => o.globs.push(val("--glob")?),
            "--out" | "-o" => o.out = Some(PathBuf::from(val("--out")?)),
            "--note" => o.note = Some(val("--note")?),
            "--timeout" => {
                let v = val("--timeout")?;
                o.timeout = v
                    .parse()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or_else(|| format!("--timeout {v}: seconds, more than 0"))?;
            }
            "--base-url" => o.base = val("--base-url")?,
            "--curl" => o.curl = val("--curl")?,
            "-h" | "--help" => return Err(String::new()),
            s if s.starts_with('-') => return Err(format!("unknown argument {s}")),
            s => {
                if !o.id.is_empty() {
                    return Err(format!("one IDENTIFIER, not {} and {s}", o.id));
                }
                o.id = s.to_string();
            }
        }
    }
    if o.id.is_empty() {
        return Err("IDENTIFIER is needed".into());
    }
    if o.out.is_none() {
        return Err("--out DIR is needed".into());
    }
    Ok(o)
}

pub fn main(args: &[String]) -> i32 {
    match parse_args(args) {
        Ok(o) => fetch(&o),
        Err(e) if e.is_empty() => {
            println!("{USAGE}");
            0
        }
        Err(e) => {
            eprintln!("brighella fetch-ia: {e}\n{USAGE}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn scratch(name: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-tmp")
            .join(format!("fetch-ia-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Every request seen: path and its Range header.
    type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

    /// A local HTTP server: path → body, `Range: bytes=N-` answered with 206.
    fn serve(files: BTreeMap<String, Vec<u8>>) -> (String, Seen) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let seen: Seen = Arc::default();
        let s = seen.clone();
        std::thread::spawn(move || {
            for c in l.incoming().flatten() {
                let mut c = c;
                let mut req = Vec::new();
                let mut b = [0u8; 1];
                while !req.ends_with(b"\r\n\r\n") {
                    match c.read(&mut b) {
                        Ok(1) => req.push(b[0]),
                        _ => break,
                    }
                }
                let req = String::from_utf8_lossy(&req).into_owned();
                let path = req.split(' ').nth(1).unwrap_or("").to_string();
                let range = req.lines().find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("range")
                        .then(|| v.trim().to_string())
                });
                s.lock().unwrap().push((path.clone(), range.clone()));
                let Some(body) = files.get(&path) else {
                    let _ = c.write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    continue;
                };
                let from = range
                    .as_deref()
                    .and_then(|r| r.strip_prefix("bytes="))
                    .and_then(|r| r.trim_end_matches('-').parse::<usize>().ok())
                    // a server that does not resume
                    .filter(|_| !path.contains("norange"));
                let head = match from {
                    Some(n) => format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {n}-{}/{}\r\nConnection: close\r\n\r\n",
                        body.len() - n,
                        body.len() - 1,
                        body.len()
                    ),
                    None => format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    ),
                };
                let _ = c.write_all(head.as_bytes());
                let _ = c.write_all(&body[from.unwrap_or(0)..]);
            }
        });
        (base, seen)
    }

    fn jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let o = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (n, b) in entries {
            w.start_file(*n, o).unwrap();
            w.write_all(b).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn sums(d: &Path, data: &[u8]) -> (String, String) {
        let p = d.join("sum-input");
        std::fs::write(&p, data).unwrap();
        let s = (
            digest("sha1sum", &p).unwrap(),
            digest("md5sum", &p).unwrap(),
        );
        std::fs::remove_file(p).unwrap();
        s
    }

    fn entry(name: &str, data: &[u8], sha1: &str, md5: &str) -> Value {
        serde_json::json!({"name": name, "source": "original", "size": data.len().to_string(), "sha1": sha1, "md5": md5})
    }

    #[test]
    fn a_record_is_taken_checked_and_written_down() {
        let d = scratch("record");
        let good = jar(&[
            ("META-INF/MANIFEST.MF", b"MIDlet-Name: Dawnstar\r\n"),
            ("a.class", &[0xca, 0xfe, 0xba, 0xbe]),
        ]);
        let other = b"not this one".to_vec();
        let liar = b"bytes the record does not know".to_vec();
        // a zip cut short, its sums the record's own: the upload is broken
        let cut = good[..good.len() - 10].to_vec();
        let (gs, gm) = sums(&d, &good);
        let (os, om) = sums(&d, &other);
        let (cs, cm) = sums(&d, &cut);
        let (_, lm) = sums(&d, &liar);
        let meta = serde_json::json!({
            "metadata": {"identifier": "test_j2me", "title": ["J2ME games", "test"]},
            "files": [
                entry("Dawnstar.jar", &good, &gs, &gm),
                entry("readme.txt", &other, &os, &om),
                entry("Stormhold.jar", &liar, "0000000000000000000000000000000000000000", &lm),
                entry("cut.zip", &cut, &cs, &cm),
                entry("norange.txt", &other, &os, &om),
                {"name": "test_j2me_files.xml", "source": "metadata"},
            ]
        });
        let mut files = BTreeMap::new();
        files.insert(
            "/metadata/test_j2me".to_string(),
            meta.to_string().into_bytes(),
        );
        files.insert("/download/test_j2me/Dawnstar.jar".into(), good.clone());
        files.insert("/download/test_j2me/readme.txt".into(), other.clone());
        files.insert("/download/test_j2me/Stormhold.jar".into(), liar.clone());
        files.insert("/download/test_j2me/cut.zip".into(), cut.clone());
        files.insert("/download/test_j2me/norange.txt".into(), other.clone());
        let (base, seen) = serve(files);
        let out = d.join("out");
        let opts = |files: &[&str], globs: &[&str]| Opts {
            id: "test_j2me".into(),
            files: files.iter().map(|s| s.to_string()).collect(),
            globs: globs.iter().map(|s| s.to_string()).collect(),
            out: Some(out.clone()),
            note: Some("local only, static analysis, only names go out".into()),
            timeout: 30,
            base: base.clone(),
            curl: "curl".into(),
        };

        // a part already there is resumed, not taken again
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("Dawnstar.jar.part"), &good[..20]).unwrap();
        assert_eq!(fetch(&opts(&["Dawnstar.jar"], &[])), 0);
        assert_eq!(std::fs::read(out.join("Dawnstar.jar")).unwrap(), good);
        assert!(!out.join("Dawnstar.jar.part").exists());
        assert!(
            seen.lock()
                .unwrap()
                .iter()
                .any(|(p, r)| p.ends_with("Dawnstar.jar") && r.as_deref() == Some("bytes=20-")),
            "{seen:?}"
        );
        let sha1sums = std::fs::read_to_string(out.join("SHA1SUMS")).unwrap();
        assert_eq!(sha1sums, format!("{gs}  Dawnstar.jar\n"));
        let src = std::fs::read_to_string(out.join("SOURCE.txt")).unwrap();
        for want in [
            "identifier: test_j2me",
            &format!("record: {base}/details/test_j2me"),
            "title: J2ME games / test",
            "note: local only, static analysis, only names go out",
            &format!("url: {base}/download/test_j2me/Dawnstar.jar"),
            &format!("sha1: {gs}"),
            &format!("md5: {gm}"),
            "verdict: OK (sha1, size, md5, zip)",
        ] {
            assert!(src.contains(want), "{want}:\n{src}");
        }

        // already here with the record's SHA-1: no new download
        let before = seen.lock().unwrap().len();
        assert_eq!(fetch(&opts(&["Dawnstar.jar"], &[])), 0);
        let after = seen.lock().unwrap().clone();
        assert_eq!(
            after.len(),
            before + 1,
            "only the metadata again: {after:?}"
        );

        // a sum that differs: .bad, exit 1, not in SHA1SUMS
        assert_eq!(fetch(&opts(&[], &["Storm*.jar"])), 1);
        assert!(out.join("Stormhold.jar.bad").exists());
        assert!(!out.join("Stormhold.jar").exists());
        let sha1sums = std::fs::read_to_string(out.join("SHA1SUMS")).unwrap();
        assert!(!sha1sums.contains("Stormhold"), "{sha1sums}");
        assert!(std::fs::read_to_string(out.join("SOURCE.txt"))
            .unwrap()
            .contains("verdict: BAD: sha1 "));

        // the record's own bytes, but a broken zip: kept, exit 1, said so
        assert_eq!(fetch(&opts(&["cut.zip"], &[])), 1);
        assert!(out.join("cut.zip").exists());
        assert!(std::fs::read_to_string(out.join("SOURCE.txt"))
            .unwrap()
            .contains("verdict: BROKEN: zip"));

        // a part the server will not resume: taken whole once more
        std::fs::write(out.join("norange.txt.part"), b"not th").unwrap();
        assert_eq!(fetch(&opts(&["norange.txt"], &[])), 0);
        assert_eq!(std::fs::read(out.join("norange.txt")).unwrap(), other);

        // a second good file: SHA1SUMS keeps the first one
        assert_eq!(fetch(&opts(&["readme.txt"], &[])), 0);
        let sha1sums = std::fs::read_to_string(out.join("SHA1SUMS")).unwrap();
        assert_eq!(
            sha1sums,
            format!("{gs}  Dawnstar.jar\n{os}  norange.txt\n{os}  readme.txt\n")
        );

        // a file the record lacks, a glob matching nothing: usage errors
        assert_eq!(fetch(&opts(&["Oblivion.jar"], &[]),), 2);
        assert_eq!(fetch(&opts(&[], &["*.cso"])), 2);
        // nothing chosen: the list, nothing taken
        let before = seen.lock().unwrap().len();
        assert_eq!(fetch(&opts(&[], &[])), 0);
        assert_eq!(seen.lock().unwrap().len(), before + 1);
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn no_network_is_said_as_such() {
        let d = scratch("offline");
        // a port nobody listens on
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let o = Opts {
            id: "x".into(),
            files: vec!["a.jar".into()],
            out: Some(d.join("out")),
            base: format!("http://127.0.0.1:{port}"),
            timeout: 10,
            ..Opts::default()
        };
        assert_eq!(fetch(&o), 2);
        assert!(
            curl_error(Some(6), "curl: (6) Could not resolve host: archive.org")
                .starts_with("no network")
        );
        assert!(curl_error(Some(7), "curl: (7) Failed to connect").starts_with("no network"));
        assert!(!no_network(&curl_error(Some(22), "curl: (22) 404")));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn metadata_globs_paths_and_arguments() {
        assert!(parse_metadata("x", "{}")
            .unwrap_err()
            .contains("no such record"));
        assert!(parse_metadata("x", r#"{"is_dark": true, "files": []}"#)
            .unwrap_err()
            .contains("dark"));
        let r = parse_metadata(
            "x",
            r#"{"metadata": {"title": "T"}, "files": [{"name": "a b.jar", "size": "3", "sha1": "AB"}, {"name": "c", "size": 7}]}"#,
        )
        .unwrap();
        assert_eq!(r.title, "T");
        assert_eq!(r.files[0].sha1.as_deref(), Some("ab"));
        assert_eq!(r.files[1].size, Some(7));
        assert!(glob("*.jar", "Dawnstar.jar"));
        assert!(glob("Oblivion_??????.zip", "Oblivion_090606.zip"));
        assert!(!glob("*.jar", "Dawnstar.jar.txt"));
        assert!(glob("a*b*c", "a__b__c"));
        assert_eq!(
            file_url("https://archive.org/", "id", "dir/a b+.jar"),
            "https://archive.org/download/id/dir/a%20b%2B.jar"
        );
        assert!(local_path("../etc/x").is_none());
        assert!(local_path("/etc/x").is_none());
        assert_eq!(local_path("d/x.jar"), Some(PathBuf::from("d/x.jar")));
        let a = |s: &[&str]| parse_args(&s.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        let o = a(&[
            "id",
            "--file",
            "a",
            "--glob",
            "*.zip",
            "--out",
            "d",
            "--note",
            "n",
            "--timeout",
            "5",
        ])
        .unwrap();
        assert_eq!((o.files.len(), o.globs.len(), o.timeout), (1, 1, 5));
        assert_eq!(o.base, "https://archive.org");
        assert!(a(&["id"]).is_err());
        assert!(a(&["--out", "d"]).is_err());
        assert!(a(&["a", "b", "--out", "d"]).is_err());
        assert!(a(&["id", "--out", "d", "--timeout", "0"]).is_err());
        assert!(USER_AGENT.starts_with("brighella-fetch-ia/") && !USER_AGENT.contains('@'));
    }
}
