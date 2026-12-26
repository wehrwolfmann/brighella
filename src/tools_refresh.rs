//! `brighella tools-refresh [--config FILE] [--dry-run]`: the tools we run
//! (the shared `arlecchino` binary, the installed `midp-rt.jar`) brought up
//! to their source after it changed, instead of by hand.
//!
//! The config (default `~/.config/brighella/tools-refresh.toml`, an example
//! in `docs/tools-refresh.example.toml`) names the source checkout, every
//! tool with how it is built, what the build gives and where it is
//! installed, and the suites to run after. A run:
//!
//! 1. refuses a source with uncommitted changes to tracked files (what is
//!    installed must be a build of its HEAD), unless `require_clean = false`;
//! 2. builds every tool in the source through `heavy-run` (`heavy` in the
//!    config). A tool with `fresh = "midp-rt"` is built only when the
//!    checkout's `midp-rt/build/midp-rt.jar` is missing or older than its
//!    sources (the rule of the `midp-rt-fresh` suite kind,
//!    [`crate::j2me_suite::newest_midp_rt_input`]); a cargo build is always
//!    run, it does nothing when it is current. A build that fails or leaves
//!    no file stops the run: nothing is replaced;
//! 3. compares the build with every installed copy **by content**: only a
//!    copy whose bytes differ is replaced. Nothing differs — up to date, done;
//! 4. keeps the old copy as `<file>.before-<date>` (`-2`, `-3` … when taken)
//!    and puts the new one in with `install -m MODE` into a temporary file next
//!    to it, then an atomic rename (never written in place: a running binary
//!    is not disturbed, an install that breaks off leaves the old file);
//! 5. runs the suites (`brighella j2me-check --config CORPUS --suite NAME…`
//!    through `heavy`). On red every replaced copy is put back from its
//!    backup and the run says which suite lines were red.
//!
//! `--dry-run` builds nothing and changes nothing: it shows the source's
//! HEAD, which builds would run, what differs now, where the backups would
//! go and which suites would run.
//!
//! Exit codes: 0 — up to date or updated with green suites (dry run: the
//! plan is shown); 1 — no verdict (a build failed, an install failed, the
//! source is dirty, the suites were red and a copy could not be put back);
//! 2 — bad arguments or config; 3 — the suites were red and every old copy
//! is back.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::j2me::expand;
use crate::j2me_suite::{civil_date, newest_midp_rt_input};

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The source checkout (Arlecchino's).
    pub source: String,
    /// What builds and suites go through (default `["heavy-run"]`; `[]` —
    /// directly).
    #[serde(default = "default_heavy")]
    pub heavy: Vec<String>,
    /// Refuse a source with uncommitted changes to tracked files.
    #[serde(default = "default_true")]
    pub require_clean: bool,
    /// Where the build and suite logs go (default `~/build/tools-refresh`).
    #[serde(default)]
    pub log_dir: Option<String>,
    #[serde(default, rename = "tool")]
    pub tools: Vec<Tool>,
    #[serde(default)]
    pub after: After,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub name: String,
    /// The build command, run in the source.
    pub build: Vec<String>,
    /// What the build gives, relative to the source.
    pub built: String,
    /// The installed copies.
    pub install: Vec<String>,
    /// Their mode (`install -m`), default 755.
    #[serde(default)]
    pub mode: Option<String>,
    /// `midp-rt`: build only when the checkout's build is missing or older
    /// than its sources.
    #[serde(default)]
    pub fresh: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct After {
    /// The corpus file of `j2me-check`.
    #[serde(default)]
    pub config: Option<String>,
    /// The suites (`j2me-check --suite NAME…`); none — no run after.
    #[serde(default)]
    pub suites: Vec<String>,
    /// The brighella that runs them (default: this one).
    #[serde(default)]
    pub brighella: Option<String>,
}

fn default_heavy() -> Vec<String> {
    vec!["heavy-run".into()]
}

fn default_true() -> bool {
    true
}

impl Config {
    pub fn parse(text: &str) -> Result<Config, String> {
        let c: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        if c.tools.is_empty() {
            return Err("no [[tool]]".into());
        }
        for t in &c.tools {
            if t.build.is_empty() || t.install.is_empty() || t.built.is_empty() {
                return Err(format!("tool {}: needs build, built and install", t.name));
            }
            if let Some(f) = &t.fresh {
                if f != "midp-rt" {
                    return Err(format!("tool {}: unknown fresh = {f:?} (midp-rt)", t.name));
                }
            }
            let mode = t.mode.as_deref().unwrap_or("755");
            if mode.is_empty() || !mode.chars().all(|c| c.is_digit(8)) {
                return Err(format!("tool {}: mode {mode:?} is not octal", t.name));
            }
        }
        if !c.after.suites.is_empty() && c.after.config.is_none() {
            return Err("[after] suites need config (the corpus file)".into());
        }
        Ok(c)
    }

    fn log_dir(&self) -> PathBuf {
        expand(self.log_dir.as_deref().unwrap_or("~/build/tools-refresh"))
    }
}

/// `<file>.before-<date>` next to `file` (`-2`, `-3` … when taken).
pub fn backup_path(file: &Path, date: &str) -> PathBuf {
    let mut n = 1;
    loop {
        let mut s = file.as_os_str().to_owned();
        s.push(format!(".before-{date}"));
        if n > 1 {
            s.push(format!("-{n}"));
        }
        let p = PathBuf::from(s);
        if !p.exists() {
            return p;
        }
        n += 1;
    }
}

#[cfg(test)]
thread_local! {
    /// A backup copy that breaks off after this many bytes (a full disk), for tests.
    static BACKUP_BREAKS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// `dest` copied to its backup `b`. A copy that breaks off half-way (a full
/// disk) leaves no short `b` behind: it would look like a real backup, and
/// the next run would take the name `-2`. Err: why, and what became of `b`.
fn backup(dest: &Path, b: &Path) -> Result<(), String> {
    let res = {
        #[cfg(test)]
        let broken = BACKUP_BREAKS.with(|c| c.get());
        #[cfg(not(test))]
        let broken: Option<usize> = None;
        match broken {
            Some(n) => std::fs::read(dest).and_then(|bytes| {
                std::fs::write(b, &bytes[..n.min(bytes.len())])?;
                Err(std::io::Error::other("No space left on device"))
            }),
            // pre-review: allow non-atomic-replace — `b` is a new name, and a copy cut short is removed below
            None => std::fs::copy(dest, b).map(|_| ()),
        }
    };
    let Err(e) = res else { return Ok(()) };
    let what = if !b.exists() {
        String::new()
    } else {
        match std::fs::remove_file(b) {
            Ok(()) => format!("; the half-written {} is removed", b.display()),
            Err(r) => format!(
                "; the half-written {} could NOT be removed: {r}",
                b.display()
            ),
        }
    };
    Err(format!("{e}{what}"))
}

/// How an installed copy stands against a build.
#[derive(Clone, Debug, PartialEq)]
pub enum Standing {
    Same,
    Differs { installed: u64, built: u64 },
    NotInstalled,
    NoBuild,
}

pub fn standing(built: &Path, installed: &Path) -> Standing {
    let Ok(b) = std::fs::read(built) else {
        return Standing::NoBuild;
    };
    match std::fs::read(installed) {
        Err(_) => Standing::NotInstalled,
        Ok(i) if i == b => Standing::Same,
        Ok(i) => Standing::Differs {
            installed: i.len() as u64,
            built: b.len() as u64,
        },
    }
}

fn describe(s: &Standing) -> String {
    match s {
        Standing::Same => "same bytes as the build".into(),
        Standing::Differs { installed, built } => {
            format!("differs from the build ({installed} → {built} bytes)")
        }
        Standing::NotInstalled => "not installed yet".into(),
        Standing::NoBuild => "no build to compare with yet".into(),
    }
}

/// Does the tool need its build run? Ok(Some(note)) — build, and say why it
/// could not be told (a time that could not be read is not "up to date");
/// Err — why not (for the report).
fn needs_build(t: &Tool, source: &Path) -> Result<Option<String>, String> {
    if t.fresh.as_deref() != Some("midp-rt") {
        return Ok(None);
    }
    let built = source.join(&t.built);
    let at = match std::fs::metadata(&built).and_then(|m| m.modified()) {
        Ok(at) => at,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Ok(Some(format!(
                "the time of {} could not be read ({e}): built to be sure",
                built.display()
            )))
        }
    };
    match newest_midp_rt_input(source) {
        Some(src) if src > at => Ok(None),
        Some(_) => Err(format!(
            "{} is not older than its sources: no build",
            built.display()
        )),
        None => Ok(Some(format!(
            "no source of {} could be read to compare times: built to be sure",
            built.display()
        ))),
    }
}

/// For the plan: is the build older than the commit of HEAD (then the build
/// will likely change it, and what is compared below is not yet what will be
/// installed)?
fn behind_head(built: &Path, head_time: Option<u64>) -> String {
    let at = std::fs::metadata(built)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs());
    match (at, head_time) {
        (None, _) => " (there is no build yet)".into(),
        (Some(a), Some(h)) if a < h => format!(
            " (the build is {} min older than the HEAD commit: it will likely change, compare again after it)",
            (h - a).div_ceil(60)
        ),
        _ => String::new(),
    }
}

fn git(source: &Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git")
        .arg("-C")
        .arg(source)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    o.status
        .success()
        .then(|| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// `argv` through `heavy`, in `cwd`, its output into `log`: the exit code.
fn run_logged(heavy: &[String], argv: &[String], cwd: &Path, log: &Path) -> Option<i32> {
    let all: Vec<&String> = heavy.iter().chain(argv.iter()).collect();
    let f = std::fs::File::create(log).ok()?;
    let err = f.try_clone().ok()?;
    match Command::new(all[0])
        .args(&all[1..])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(f)
        .stderr(err)
        .status()
    {
        Ok(s) => s.code(),
        Err(e) => {
            if let Err(w) = std::fs::write(log, format!("{}: {e}\n", all[0])) {
                eprintln!("{}: {e} (and the log {}: {w})", all[0], log.display());
            }
            None
        }
    }
}

fn tail(log: &Path, n: usize) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(n)..]
        .iter()
        .map(|l| format!("    {l}\n"))
        .collect()
}

#[cfg(test)]
thread_local! {
    /// The `install` a test puts in instead (one that breaks off midway).
    static INSTALL: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

fn install_program() -> PathBuf {
    #[cfg(test)]
    if let Some(p) = INSTALL.with(|c| c.borrow().clone()) {
        return p;
    }
    PathBuf::from("install")
}

/// `from` put at `to` with MODE: `install -m MODE` into a temporary file next
/// to `to` (the same folder, the same file system), then an atomic rename. An
/// install that breaks off (a full disk) leaves `to` as it was, and its
/// temporary file is removed; `to` is never written in place.
fn install(from: &Path, to: &Path, mode: &str) -> Result<(), String> {
    let dir = to.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut name = std::ffi::OsString::from(".");
    name.push(to.file_name().unwrap_or_default());
    name.push(format!(".tools-refresh-{}", std::process::id()));
    let tmp = dir.join(name);
    let res = Command::new(install_program())
        .args(["-m", mode])
        .arg(from)
        .arg(&tmp)
        .output()
        .map_err(|e| format!("install: {e}"))
        .and_then(|o| {
            if o.status.success() {
                Ok(())
            } else {
                Err(format!(
                    "install {} {}: {}",
                    from.display(),
                    to.display(),
                    String::from_utf8_lossy(&o.stderr).trim()
                ))
            }
        })
        .and_then(|()| {
            std::fs::rename(&tmp, to)
                .map_err(|e| format!("rename {} → {}: {e}", tmp.display(), to.display()))
        });
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// A copy that was replaced: where it is, its backup (None — there was no
/// copy before), its mode.
struct Replaced {
    dest: PathBuf,
    backup: Option<PathBuf>,
    mode: String,
}

/// Puts every replaced copy back; what could not be put back: the copy and why.
fn roll_back(done: &[Replaced]) -> Vec<(PathBuf, String)> {
    let mut errs = Vec::new();
    for r in done.iter().rev() {
        let res = match &r.backup {
            // pre-review: allow non-atomic-replace — `install` writes a temporary file and renames it
            Some(b) => install(b, &r.dest, &r.mode),
            None => std::fs::remove_file(&r.dest).map_err(|e| format!("{}: {e}", r.dest.display())),
        };
        if let Err(e) = res {
            errs.push((r.dest.clone(), e));
        }
    }
    errs
}

/// Rolls `done` back after a failure half-way through the installs and says
/// which copies are still the new build (a roll back that fails is named, not
/// swallowed).
fn say_roll_back(done: &[Replaced], say: &mut dyn FnMut(String)) {
    for (dest, e) in roll_back(done) {
        say(format!("FAILED  roll back: {e}"));
        say(format!("        still the new build: {}", dest.display()));
    }
}

/// One refresh by `cfg`; `say` gets the report line by line. Returns the
/// exit code.
pub fn refresh(cfg: &Config, dry_run: bool, date: &str, say: &mut dyn FnMut(String)) -> i32 {
    let source = expand(&cfg.source);
    let Some(head) = git(&source, &["log", "-1", "--format=%h %cd %s", "--date=iso"]) else {
        say(format!(
            "NO VERDICT  {} is not a git checkout",
            source.display()
        ));
        return 1;
    };
    say(format!("source  {}  HEAD {head}", source.display()));
    let head_time =
        git(&source, &["log", "-1", "--format=%ct"]).and_then(|t| t.parse::<u64>().ok());
    // A `git status` that fails is not a clean tree: no verdict.
    let Some(dirty) = git(&source, &["status", "--porcelain", "--untracked-files=no"]) else {
        say(format!(
            "NO VERDICT  `git status` failed in {}: whether the source has uncommitted changes is unknown",
            source.display()
        ));
        return 1;
    };
    if !dirty.is_empty() {
        let files: Vec<&str> = dirty.lines().take(5).collect();
        if cfg.require_clean {
            say(format!(
                "NO VERDICT  uncommitted changes in the source, a build would not be its HEAD: {}",
                files.join("; ")
            ));
            return 1;
        }
        say(format!(
            "note    uncommitted changes in the source (require_clean = false): {}",
            files.join("; ")
        ));
    }
    let heavy = if cfg.heavy.is_empty() {
        String::new()
    } else {
        format!("{} ", cfg.heavy.join(" "))
    };
    let logs = cfg.log_dir();
    if !dry_run {
        if let Err(e) = std::fs::create_dir_all(&logs) {
            say(format!("NO VERDICT  {}: {e}", logs.display()));
            return 1;
        }
    }

    // 1. builds
    for t in &cfg.tools {
        let cmd = format!("{heavy}{}", t.build.join(" "));
        let need = needs_build(t, &source);
        if let Ok(Some(note)) = &need {
            say(format!("note    {}: {note}", t.name));
        }
        match need {
            Err(why) => say(format!("build   {}: {why}", t.name)),
            Ok(_) if dry_run => say(format!(
                "build   {}: would run `{cmd}` in {}{}",
                t.name,
                source.display(),
                behind_head(&source.join(&t.built), head_time)
            )),
            Ok(_) => {
                let log = logs.join(format!("build-{}.log", t.name));
                say(format!("build   {}: `{cmd}` → {}", t.name, log.display()));
                let code = run_logged(&cfg.heavy, &t.build, &source, &log);
                if code != Some(0) {
                    say(format!(
                        "FAILED  build of {} (exit {code:?}): nothing replaced; the end of its log:\n{}",
                        t.name,
                        tail(&log, 15)
                    ));
                    return 1;
                }
            }
        }
        let built = source.join(&t.built);
        if !dry_run && !built.is_file() {
            say(format!(
                "FAILED  the build of {} left no {}: nothing replaced",
                t.name,
                built.display()
            ));
            return 1;
        }
    }

    // 2. what differs, by content
    let mut todo: Vec<(&Tool, PathBuf, PathBuf)> = Vec::new();
    for t in &cfg.tools {
        let built = source.join(&t.built);
        for dest in t.install.iter().map(|d| expand(d)) {
            let s = standing(&built, &dest);
            say(format!(
                "compare {}: {} — {}",
                t.name,
                dest.display(),
                describe(&s)
            ));
            if s != Standing::Same {
                todo.push((t, built.clone(), dest));
            }
        }
    }
    let suites = if cfg.after.suites.is_empty() {
        None
    } else {
        let brighella = cfg
            .after
            .brighella
            .as_deref()
            .map(expand)
            .unwrap_or_else(|| {
                std::env::current_exe().unwrap_or_else(|_| PathBuf::from("brighella"))
            });
        let mut argv = vec![
            brighella.to_string_lossy().into_owned(),
            "j2me-check".into(),
            "--config".into(),
            expand(cfg.after.config.as_deref().unwrap_or_default())
                .to_string_lossy()
                .into_owned(),
            "--suite".into(),
        ];
        argv.extend(cfg.after.suites.iter().cloned());
        Some(argv)
    };

    if dry_run {
        if todo.is_empty() {
            say("plan    nothing differs now (a build above may still change that)".into());
        }
        for (t, built, dest) in &todo {
            let mode = t.mode.as_deref().unwrap_or("755");
            if dest.exists() {
                say(format!(
                    "plan    keep {} as {}",
                    dest.display(),
                    backup_path(dest, date).display()
                ));
            }
            say(format!(
                "plan    install -m {mode} {} {} (through a temporary file and rename)",
                built.display(),
                dest.display()
            ));
        }
        match &suites {
            Some(argv) => say(format!(
                "plan    after a replacement: `{heavy}{}`; red → the old copies back",
                argv.join(" ")
            )),
            None => say("plan    no suites after ([after] suites is empty)".into()),
        }
        say("dry run: nothing built, nothing changed".into());
        return 0;
    }
    if todo.is_empty() {
        say("OK      every installed copy is the build of HEAD: up to date".into());
        return 0;
    }

    // 3. backups and installs
    let mut done: Vec<Replaced> = Vec::new();
    for (t, built, dest) in &todo {
        let mode = t.mode.clone().unwrap_or_else(|| "755".into());
        let backup = if dest.exists() {
            let b = backup_path(dest, date);
            if let Err(e) = backup(dest, &b) {
                say(format!(
                    "FAILED  backup {} → {}: {e}",
                    dest.display(),
                    b.display()
                ));
                say_roll_back(&done, say);
                return 1;
            }
            Some(b)
        } else {
            None
        };
        if let Err(e) = install(built, dest, &mode) {
            say(format!("FAILED  {e}"));
            say_roll_back(&done, say);
            return 1;
        }
        say(format!(
            "install {}: {}{}",
            t.name,
            dest.display(),
            backup
                .as_ref()
                .map(|b| format!(" (old one: {})", b.display()))
                .unwrap_or_default()
        ));
        done.push(Replaced {
            dest: dest.clone(),
            backup,
            mode,
        });
    }

    // 4. the suites
    let Some(argv) = suites else {
        say(format!(
            "OK      {} copy(ies) replaced; no suites to run",
            done.len()
        ));
        return 0;
    };
    let log = logs.join(format!("suites-{date}.log"));
    say(format!(
        "suites  `{heavy}{}` → {}",
        argv.join(" "),
        log.display()
    ));
    let code = run_logged(&cfg.heavy, &argv, &source, &log);
    if code == Some(0) {
        say(format!(
            "OK      {} copy(ies) replaced, the suites are green",
            done.len()
        ));
        return 0;
    }
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let red: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("FAILED") || l.contains("BLIND"))
        .take(20)
        .collect();
    say(format!(
        "RED     the suites exited with {code:?}; why:\n{}",
        if red.is_empty() {
            tail(&log, 15)
        } else {
            red.iter().map(|l| format!("    {l}\n")).collect()
        }
    ));
    let errs = roll_back(&done);
    if errs.is_empty() {
        say(format!(
            "ROLLED BACK  the old copies are back ({}); the new build stays in {}",
            done.iter()
                .map(|r| r.dest.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
            source.display()
        ));
    }
    if errs.is_empty() {
        return 3;
    }
    // not every old copy is back: "rolled back" would be a lie
    for (dest, e) in &errs {
        say(format!("FAILED  roll back: {e}"));
        say(format!("        still the new build: {}", dest.display()));
    }
    say(format!(
        "NO VERDICT  the suites are red and {} of {} copy(ies) could not be put back",
        errs.len(),
        done.len()
    ));
    1
}

const USAGE: &str = "usage: brighella tools-refresh [--config FILE] [--dry-run]";

pub fn main(args: &[String]) -> i32 {
    let mut config = {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| expand("~/.config"));
        base.join("brighella/tools-refresh.toml")
    };
    let mut dry_run = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--config" => match it.next() {
                Some(v) => config = expand(v),
                None => {
                    eprintln!("tools-refresh: --config needs a value\n{USAGE}");
                    return 2;
                }
            },
            "--dry-run" => dry_run = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other => {
                eprintln!("tools-refresh: unknown argument {other}\n{USAGE}");
                return 2;
            }
        }
    }
    let cfg = match std::fs::read_to_string(&config)
        .map_err(|e| e.to_string())
        .and_then(|t| Config::parse(&t))
    {
        Ok(c) => c,
        Err(e) => {
            eprintln!("tools-refresh: {}: {e}", config.display());
            return 2;
        }
    };
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0);
    refresh(&cfg, dry_run, &civil_date(days), &mut |l| println!("{l}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::write_script;

    /// A path quoted for sh, whatever folder the tests run in (a quote too).
    fn sq(p: &Path) -> String {
        format!("'{}'", p.display().to_string().replace('\'', "'\\''"))
    }

    /// A path as a TOML basic string.
    fn tq(p: &Path) -> String {
        format!("{:?}", p.display().to_string())
    }

    struct Fixture {
        root: PathBuf,
        src: PathBuf,
        dest: PathBuf,
        calls: PathBuf,
    }

    /// A source checkout whose "build" copies `version.txt` to `out/tool`, an
    /// installed `v1`, a heavy-run that logs and runs, a brighella whose
    /// suites exit with the code in `suite-exit`.
    fn fixture(name: &str) -> Fixture {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("tools-refresh-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src = root.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("version.txt"), "v2\n").unwrap();
        std::fs::write(src.join(".gitignore"), "/out\n").unwrap();
        write_script(
            &src.join("build.sh"),
            "#!/bin/sh\n[ -f broken ] && { echo 'error: it does not build'; exit 1; }\n\
             [ -f empty ] && exit 0\nmkdir -p out && cp version.txt out/tool\n",
        );
        let g = |args: &[&str]| {
            assert!(Command::new("git")
                .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
                .args(args)
                .current_dir(&src)
                .output()
                .unwrap()
                .status
                .success());
        };
        g(&["init", "--quiet"]);
        g(&["add", "."]);
        g(&["commit", "--quiet", "-m", "v2"]);
        let calls = root.join("calls.log");
        write_script(
            &root.join("heavy"),
            &format!(
                "#!/bin/sh\necho \"heavy $*\" >> {}\nexec \"$@\"\n",
                sq(&calls)
            ),
        );
        write_script(
            &root.join("brighella"),
            &format!(
                "#!/bin/sh\necho \"brighella $*\" >> {}\nc=$(cat {} 2>/dev/null || echo 0)\n\
                 [ \"$c\" = 0 ] || echo 'game-regressions  liftboy  FAILED  frame 12 differs'\nexit $c\n",
                sq(&calls),
                sq(&root.join("suite-exit"))
            ),
        );
        let dest = root.join("bin/tool");
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, "v1\n").unwrap();
        Fixture {
            root,
            src,
            dest,
            calls,
        }
    }

    fn config(f: &Fixture) -> Config {
        Config::parse(&format!(
            "source = {src}\nheavy = [{heavy}]\nlog_dir = {logs}\n\
             [[tool]]\nname = 'tool'\nbuild = ['sh', 'build.sh']\nbuilt = 'out/tool'\ninstall = [{dest}]\n\
             [after]\nconfig = {corpus}\nsuites = ['midp-rt-fresh-installed', 'game-regressions']\n\
             brighella = {brighella}\n",
            src = tq(&f.src),
            heavy = tq(&f.root.join("heavy")),
            logs = tq(&f.root.join("logs")),
            dest = tq(&f.dest),
            corpus = tq(&f.root.join("corpus.toml")),
            brighella = tq(&f.root.join("brighella")),
        ))
        .unwrap()
    }

    fn go(cfg: &Config, dry: bool) -> (i32, String) {
        let mut out = String::new();
        let code = refresh(cfg, dry, "2026-12-25", &mut |l| {
            out.push_str(&l);
            out.push('\n')
        });
        (code, out)
    }

    fn read(p: &Path) -> String {
        std::fs::read_to_string(p).unwrap_or_default()
    }

    #[test]
    fn a_changed_source_is_built_installed_and_checked() {
        let f = fixture("update");
        let cfg = config(&f);
        let (code, out) = go(&cfg, false);
        assert_eq!(code, 0, "{out}");
        assert_eq!(read(&f.dest), "v2\n");
        let backup = f.root.join("bin/tool.before-2026-12-25");
        assert_eq!(read(&backup), "v1\n");
        let calls = read(&f.calls);
        assert!(calls.contains("heavy sh build.sh"), "{calls}");
        assert!(
            calls.contains(&format!(
                "brighella j2me-check --config {}/corpus.toml --suite midp-rt-fresh-installed game-regressions",
                f.root.display()
            )),
            "{calls}"
        );
        // a second run: same bytes, nothing replaced, no suites
        std::fs::remove_file(&f.calls).unwrap();
        let (code, out) = go(&cfg, false);
        assert_eq!(code, 0);
        assert!(out.contains("up to date"), "{out}");
        assert!(!read(&f.calls).contains("brighella"));
        assert!(!f.root.join("bin/tool.before-2026-12-25-2").exists());
        let _ = std::fs::remove_dir_all(&f.root);
    }

    /// The control: a build that breaks (or leaves nothing) must not
    /// replace the working copy.
    #[test]
    fn a_broken_build_replaces_nothing() {
        let f = fixture("broken");
        let cfg = config(&f);
        std::fs::write(f.src.join("broken"), "").unwrap();
        let (code, out) = go(&cfg, false);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("it does not build"), "{out}");
        assert_eq!(read(&f.dest), "v1\n");
        assert!(!f.root.join("bin/tool.before-2026-12-25").exists());
        assert!(!read(&f.calls).contains("brighella"));

        std::fs::remove_file(f.src.join("broken")).unwrap();
        std::fs::write(f.src.join("empty"), "").unwrap();
        let (code, out) = go(&cfg, false);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("left no"), "{out}");
        assert_eq!(read(&f.dest), "v1\n");
        let _ = std::fs::remove_dir_all(&f.root);
    }

    #[test]
    fn red_suites_put_the_old_copy_back() {
        let f = fixture("red");
        let cfg = config(&f);
        std::fs::write(f.root.join("suite-exit"), "3").unwrap();
        let (code, out) = go(&cfg, false);
        assert_eq!(code, 3, "{out}");
        assert!(out.contains("liftboy  FAILED  frame 12 differs"), "{out}");
        assert!(out.contains("ROLLED BACK"), "{out}");
        assert_eq!(read(&f.dest), "v1\n");
        assert_eq!(read(&f.root.join("bin/tool.before-2026-12-25")), "v1\n");
        let _ = std::fs::remove_dir_all(&f.root);
    }

    /// Codex on #60: an install that breaks off on the file it is writing
    /// must leave the old file byte for byte.
    #[test]
    fn an_install_that_breaks_off_leaves_the_old_file() {
        let f = fixture("install-breaks");
        let fake = f.root.join("install");
        write_script(
            &fake,
            "#!/bin/sh\nfor last; do :; done\nprintf 'half' > \"$last\"\necho 'install: No space left on device' >&2\nexit 1\n",
        );
        INSTALL.with(|c| *c.borrow_mut() = Some(fake));
        let (code, out) = go(&config(&f), false);
        INSTALL.with(|c| *c.borrow_mut() = None);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("No space left on device"), "{out}");
        assert_eq!(std::fs::read(&f.dest).unwrap(), b"v1\n");
        let leftovers: Vec<_> = std::fs::read_dir(f.dest.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "tool" && !n.starts_with("tool.before-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        assert!(!read(&f.calls).contains("brighella"));
        let _ = std::fs::remove_dir_all(&f.root);
    }

    /// Codex on #60: red suites and a roll back that fails for one file are
    /// no verdict, and the report names the file left new.
    #[test]
    fn a_failed_roll_back_is_no_verdict_and_names_the_file() {
        let f = fixture("rollback-fails");
        std::fs::write(f.root.join("suite-exit"), "3").unwrap();
        let fake = f.root.join("install");
        write_script(
            &fake,
            "#!/bin/sh\ncase \"$3\" in *.before-*) echo 'install: Read-only file system' >&2; exit 1;; esac\nexec install \"$@\"\n",
        );
        INSTALL.with(|c| *c.borrow_mut() = Some(fake));
        let (code, out) = go(&config(&f), false);
        INSTALL.with(|c| *c.borrow_mut() = None);
        assert_eq!(code, 1, "{out}");
        assert!(!out.contains("ROLLED BACK"), "{out}");
        assert!(
            out.contains(&format!("still the new build: {}", f.dest.display())),
            "{out}"
        );
        assert_eq!(read(&f.dest), "v2\n");
        let _ = std::fs::remove_dir_all(&f.root);
    }

    /// The second copy fails to install and the first cannot be put back:
    /// the report names the first as still the new build.
    #[test]
    fn a_failed_roll_back_after_a_broken_install_names_the_file() {
        let f = fixture("install-then-rollback-fails");
        let dest2 = f.root.join("bin/tool2");
        std::fs::write(&dest2, "v1\n").unwrap();
        let mut cfg = config(&f);
        cfg.tools[0].install.push(dest2.display().to_string());
        let fake = f.root.join("install");
        write_script(
            &fake,
            "#!/bin/sh\ncase \"$3 $4\" in *.before-*|*tool2*) echo 'install: Read-only file system' >&2; exit 1;; esac\nexec install \"$@\"\n",
        );
        INSTALL.with(|c| *c.borrow_mut() = Some(fake));
        let (code, out) = go(&cfg, false);
        INSTALL.with(|c| *c.borrow_mut() = None);
        assert_eq!(code, 1, "{out}");
        assert_eq!(read(&f.dest), "v2\n");
        assert_eq!(read(&dest2), "v1\n");
        assert!(
            out.contains(&format!("still the new build: {}", f.dest.display())),
            "{out}"
        );
        assert!(!read(&f.calls).contains("brighella"));
        let _ = std::fs::remove_dir_all(&f.root);
    }

    /// `faults` on #65: a backup cut short by a full disk was left as
    /// `tool.before-DATE` (0 or 64 KiB) and looked real; the next run took `-2`.
    #[test]
    fn a_backup_cut_short_is_removed() {
        let f = fixture("backup-breaks");
        BACKUP_BREAKS.with(|c| c.set(Some(2)));
        let (code, out) = go(&config(&f), false);
        BACKUP_BREAKS.with(|c| c.set(None));
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("No space left on device"), "{out}");
        assert!(out.contains("half-written"), "{out}");
        assert_eq!(read(&f.dest), "v1\n");
        assert!(!f.root.join("bin/tool.before-2026-12-25").exists(), "{out}");
        assert!(!read(&f.calls).contains("brighella"));
        let _ = std::fs::remove_dir_all(&f.root);
    }

    #[test]
    fn a_dry_run_shows_the_plan_and_changes_nothing() {
        let f = fixture("dry");
        std::fs::create_dir_all(f.src.join("out")).unwrap();
        std::fs::write(f.src.join("out/tool"), "v2\n").unwrap();
        let (code, out) = go(&config(&f), true);
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("would run"), "{out}");
        assert!(
            out.contains("differs from the build (3 → 3 bytes)"),
            "{out}"
        );
        assert!(out.contains("tool.before-2026-12-25"), "{out}");
        assert!(
            out.contains("--suite midp-rt-fresh-installed game-regressions"),
            "{out}"
        );
        assert_eq!(read(&f.dest), "v1\n");
        assert!(!f.calls.exists());
        assert!(!f.root.join("logs").exists());
        let _ = std::fs::remove_dir_all(&f.root);
    }

    #[test]
    fn a_failing_git_status_is_not_a_clean_source() {
        let f = fixture("status-fails");
        // `git log` still reads the commits, `git status` cannot read the index
        std::fs::write(f.src.join(".git/index"), "not an index\n").unwrap();
        let (code, out) = go(&config(&f), false);
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("NO VERDICT  `git status` failed"), "{out}");
        assert_eq!(read(&f.dest), "v1\n");
        let _ = std::fs::remove_dir_all(&f.root);
    }

    #[test]
    fn an_unreadable_midp_rt_time_is_built_and_said() {
        let f = fixture("midp-unreadable");
        let rt = f.src.join("midp-rt");
        std::fs::create_dir_all(&rt).unwrap();
        // `build` a file: the time of `build/midp-rt.jar` cannot be read (not NotFound)
        std::fs::write(rt.join("build"), "").unwrap();
        std::fs::write(rt.join("build.sh"), "#!/bin/sh\n").unwrap();
        let t = Tool {
            name: "midp-rt".into(),
            build: vec!["false".into()],
            built: "midp-rt/build/midp-rt.jar".into(),
            install: vec!["x".into()],
            mode: Some("644".into()),
            fresh: Some("midp-rt".into()),
        };
        let note = needs_build(&t, &f.src).unwrap().unwrap();
        assert!(note.contains("could not be read"), "{note}");
        // a build there, but no source to compare with: built, and said
        std::fs::remove_file(rt.join("build")).unwrap();
        std::fs::remove_file(rt.join("build.sh")).unwrap();
        std::fs::create_dir_all(rt.join("build")).unwrap();
        std::fs::write(rt.join("build/midp-rt.jar"), "jar\n").unwrap();
        let note = needs_build(&t, &f.src).unwrap().unwrap();
        assert!(note.contains("no source"), "{note}");
        let _ = std::fs::remove_dir_all(&f.root);
    }

    #[test]
    fn a_dirty_source_is_refused() {
        let f = fixture("dirty");
        std::fs::write(f.src.join("version.txt"), "v3-local\n").unwrap();
        let (code, out) = go(&config(&f), false);
        assert_eq!(code, 1);
        assert!(out.contains("uncommitted changes"), "{out}");
        assert_eq!(read(&f.dest), "v1\n");
        let _ = std::fs::remove_dir_all(&f.root);
    }

    #[test]
    fn a_current_midp_rt_build_is_not_built_again() {
        let f = fixture("midp");
        let rt = f.src.join("midp-rt");
        std::fs::create_dir_all(rt.join("build")).unwrap();
        std::fs::write(rt.join("build.sh"), "#!/bin/sh\n").unwrap();
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
        std::fs::File::options()
            .write(true)
            .open(rt.join("build.sh"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        std::fs::write(rt.join("build/midp-rt.jar"), "jar\n").unwrap();
        let t = Tool {
            name: "midp-rt".into(),
            build: vec!["false".into()],
            built: "midp-rt/build/midp-rt.jar".into(),
            install: vec!["x".into()],
            mode: Some("644".into()),
            fresh: Some("midp-rt".into()),
        };
        assert!(needs_build(&t, &f.src).unwrap_err().contains("not older"));
        // the sources newer than the build: build
        std::fs::write(rt.join("build.sh"), "#!/bin/sh\n# changed\n").unwrap();
        std::fs::File::options()
            .write(true)
            .open(rt.join("build/midp-rt.jar"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(needs_build(&t, &f.src).is_ok());
        let _ = std::fs::remove_dir_all(&f.root);
    }

    #[test]
    fn configs_and_backup_names() {
        assert!(Config::parse("source = 'x'\n")
            .unwrap_err()
            .contains("no [[tool]]"));
        let t = "source='x'\n[[tool]]\nname='a'\nbuild=['b']\nbuilt='c'\ninstall=['d']\n";
        assert_eq!(Config::parse(t).unwrap().heavy, ["heavy-run"]);
        assert!(Config::parse(&format!("{t}fresh='cargo'\n")).is_err());
        assert!(Config::parse(&format!("{t}mode='rwx'\n")).is_err());
        assert!(Config::parse(&format!("{t}[after]\nsuites=['s']\n")).is_err());
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-tmp")
            .join(format!("tools-refresh-names-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("arlecchino");
        assert_eq!(
            backup_path(&f, "2026-12-25"),
            d.join("arlecchino.before-2026-12-25")
        );
        std::fs::write(d.join("arlecchino.before-2026-12-25"), "").unwrap();
        assert_eq!(
            backup_path(&f, "2026-12-25"),
            d.join("arlecchino.before-2026-12-25-2")
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
