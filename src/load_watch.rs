//! `brighella load-watch`: a night watch over the machine's load and heat.
//!
//! Every `--every` seconds (120 by default) one line goes to the log (and to
//! stdout): the local time, the 1-minute load, the CPU temperature, the
//! available memory and how many heavy jobs run (cargo, rustc, linkers,
//! javac, qemu). The first three fields keep the format of the shell loop it
//! replaces, so old logs and new ones read the same:
//!
//! ```text
//! 03:51 load=8.68 temp=+92.1°C
//! 03:53 load=8.80 temp=+93.0°C mem=11.4G heavy=4(cargo:1,rustc:3) HOT
//! 03:53 HOT for 2 min: top processes: 81% rustc --crate-name brighella …; …
//! ```
//!
//! A temperature at or above `--warn-temp` (88 °C) marks the line `WARN`,
//! at or above `--hot-temp` (92 °C) `HOT`. When HOT holds for two samples
//! in a row, a line names the five processes that took the most CPU since
//! the previous sample (their command cut to 100 characters); while it stays
//! hot, that line is repeated every [`HOT_REPEAT`] samples. At or above
//! `--crit-temp` (95 °C) the line is marked `HOT CRIT` and a `CRIT: top
//! processes` line follows at once, without waiting for a second sample.
//!
//! No sensor (no k10temp, zenpower, coretemp in hwmon) is `temp=unknown`,
//! never 0: a summary must not take a missing sensor for a cool CPU.
//!
//! `load-watch summary FILE` reads such a log (old or new lines) and tells
//! the peaks with their times, the minutes at or above warn and hot, and the
//! averages: what is shown to the owner in the morning.

use serde::Serialize;
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;

use crate::agents::{cpu_temp, machine, Roots};

const USAGE: &str = "usage: brighella load-watch [--every SECONDS] [--log FILE] \
[--warn-temp C] [--hot-temp C] [--crit-temp C] [--once] [--json]\n       \
brighella load-watch summary FILE [--warn-temp C] [--hot-temp C] [--crit-temp C] [--json]";

/// While HOT holds, the top-processes line comes again every this many samples.
pub const HOT_REPEAT: u32 = 5;
/// How many processes the HOT line names, and how long a command may be.
const TOP_N: usize = 5;
const COMMAND_MAX: usize = 100;

// ─────────────────────────────────────────────────────────────────────────────
// One sample
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mark {
    Ok,
    Warn,
    Hot,
    /// At or above the critical limit (HOT too).
    Crit,
}

impl Mark {
    /// HOT or worse.
    pub fn hot(self) -> bool {
        matches!(self, Mark::Hot | Mark::Crit)
    }
}

/// The temperature limits, °C.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    pub warn: f64,
    pub hot: f64,
    pub crit: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            warn: 88.0,
            hot: 92.0,
            crit: 95.0,
        }
    }
}

pub fn mark(temp_c: Option<f64>, l: &Limits) -> Mark {
    match temp_c {
        Some(t) if t >= l.crit => Mark::Crit,
        Some(t) if t >= l.hot => Mark::Hot,
        Some(t) if t >= l.warn => Mark::Warn,
        _ => Mark::Ok,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Sample {
    /// Local `HH:MM`.
    pub time: String,
    pub load1: f64,
    pub temp_c: Option<f64>,
    /// `k10temp Tctl`, `coretemp Package id 0`.
    pub temp_sensor: Option<String>,
    /// `None` when MemAvailable could not be read (`mem=unknown`).
    pub mem_available_mib: Option<u64>,
    /// Heavy jobs by kind (`cargo`, `rustc`, `ld`, `javac`, `qemu`), sorted.
    pub heavy: Vec<(String, u32)>,
    pub mark: Mark,
}

impl Sample {
    pub fn heavy_total(&self) -> u32 {
        self.heavy.iter().map(|h| h.1).sum()
    }

    /// The log line: `HH:MM load=… temp=+…°C mem=…G heavy=N(kind:n,…) [WARN|HOT]`.
    pub fn line(&self) -> String {
        let temp = match self.temp_c {
            Some(t) => format!("{t:+.1}°C"),
            None => "unknown".into(),
        };
        let mem = match self.mem_available_mib {
            Some(m) => format!("{:.1}G", m as f64 / 1024.0),
            None => "unknown".into(),
        };
        let mut s = format!(
            "{} load={:.2} temp={temp} mem={mem} heavy={}",
            self.time,
            self.load1,
            self.heavy_total()
        );
        if !self.heavy.is_empty() {
            let kinds: Vec<String> = self.heavy.iter().map(|(k, n)| format!("{k}:{n}")).collect();
            s += &format!("({})", kinds.join(","));
        }
        match self.mark {
            Mark::Ok => {}
            Mark::Warn => s += " WARN",
            Mark::Hot => s += " HOT",
            Mark::Crit => s += " HOT CRIT",
        }
        s
    }
}

/// The kind of a heavy job by its `comm`, if it is one.
pub fn heavy_kind(comm: &str) -> Option<&'static str> {
    match comm {
        "cargo" => Some("cargo"),
        "rustc" => Some("rustc"),
        "javac" => Some("javac"),
        "ld" | "ld.bfd" | "ld.gold" | "ld.lld" | "lld" | "mold" | "collect2" => Some("ld"),
        c if c.starts_with("qemu-") || c == "qemu" => Some("qemu"),
        _ => None,
    }
}

/// One process as the watch needs it: its name and its CPU time so far.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcTime {
    pub pid: u32,
    pub comm: String,
    /// utime + stime, in clock ticks.
    pub ticks: u64,
}

/// `(comm, utime + stime)` from a `/proc/PID/stat` line (comm may hold
/// spaces and parentheses: the fields are counted after the last `)`).
fn parse_stat(s: &str) -> Option<(String, u64)> {
    let open = s.find('(')?;
    let close = s.rfind(')')?;
    let comm = s.get(open + 1..close)?.to_string();
    let rest: Vec<&str> = s[close + 1..].split_whitespace().collect();
    // rest[0] is field 3 (state); utime is field 14, stime field 15.
    let utime: u64 = rest.get(11)?.parse().ok()?;
    let stime: u64 = rest.get(12)?.parse().ok()?;
    Some((comm, utime + stime))
}

pub fn read_proc_times(roots: &Roots) -> Vec<ProcTime> {
    let Ok(dir) = std::fs::read_dir(&roots.proc) else {
        return Vec::new();
    };
    let mut out: Vec<ProcTime> = dir
        .flatten()
        .filter_map(|e| {
            let pid = e.file_name().to_str()?.parse::<u32>().ok()?;
            let (comm, ticks) = parse_stat(&std::fs::read_to_string(e.path().join("stat")).ok()?)?;
            Some(ProcTime { pid, comm, ticks })
        })
        .collect();
    out.sort_by_key(|p| p.pid);
    out
}

pub fn count_heavy(procs: &[ProcTime]) -> Vec<(String, u32)> {
    let mut m: HashMap<&str, u32> = HashMap::new();
    for p in procs {
        if let Some(k) = heavy_kind(&p.comm) {
            *m.entry(k).or_default() += 1;
        }
    }
    let mut v: Vec<(String, u32)> = m.into_iter().map(|(k, n)| (k.to_string(), n)).collect();
    v.sort();
    v
}

/// The local time now, broken down (`None` if the libc cannot tell it).
pub fn local_tm() -> Option<libc::tm> {
    // SAFETY: time(NULL) and localtime_r into a zeroed struct.
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&t, &mut tm).is_null()).then_some(tm)
    }
}

/// Local `HH:MM` now.
pub fn local_hm() -> String {
    match local_tm() {
        Some(tm) => format!("{:02}:{:02}", tm.tm_hour, tm.tm_min),
        None => "??:??".into(),
    }
}

pub fn sample(roots: &Roots, procs: &[ProcTime], time: String, l: &Limits) -> Sample {
    let m = machine(roots);
    let temp = cpu_temp(roots);
    let temp_c = temp.as_ref().map(|t| t.0);
    Sample {
        time,
        load1: m.load1,
        temp_c,
        temp_sensor: temp.map(|t| t.1),
        mem_available_mib: m.mem_available_mib,
        heavy: count_heavy(procs),
        mark: mark(temp_c, l),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// HOT that holds, and who is to blame
// ─────────────────────────────────────────────────────────────────────────────

/// Counts HOT samples in a row; says when the top-processes line is due.
#[derive(Clone, Debug, Default)]
pub struct HotStreak {
    pub samples: u32,
}

impl HotStreak {
    /// Takes the next sample's mark; `Some(minutes hot so far)` when the
    /// top-processes line is due: at the second HOT sample in a row, then
    /// every [`HOT_REPEAT`] samples while it holds.
    pub fn push(&mut self, mark: Mark, every_s: u64) -> Option<u64> {
        if !mark.hot() {
            self.samples = 0;
            return None;
        }
        self.samples += 1;
        let due = self.samples >= 2 && (self.samples - 2) % HOT_REPEAT == 0;
        due.then(|| (u64::from(self.samples - 1) * every_s).div_ceil(60))
    }

    /// The next sample: a CRIT sample reports at once (every such sample);
    /// otherwise as [`HotStreak::push`].
    pub fn report(&mut self, mark: Mark, every_s: u64) -> Option<Report> {
        let hot = self.push(mark, every_s);
        if mark == Mark::Crit {
            Some(Report::Crit)
        } else {
            hot.map(Report::Hot)
        }
    }
}

/// A line about who heats the CPU, when one is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    /// At or above the critical limit.
    Crit,
    /// HOT that holds, for so many minutes.
    Hot(u64),
}

/// A process that took CPU since the previous sample.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Top {
    pub pid: u32,
    /// Percent of one core over the interval.
    pub cpu_percent: f64,
    pub command: String,
}

/// The `n` processes whose CPU time grew the most between two snapshots
/// (a process new since then counts from 0).
pub fn top_by_cpu(
    before: &[ProcTime],
    now: &[ProcTime],
    elapsed_s: f64,
    ticks_per_s: f64,
    n: usize,
) -> Vec<(u32, f64, String)> {
    let prev: HashMap<u32, u64> = before.iter().map(|p| (p.pid, p.ticks)).collect();
    let mut v: Vec<(u32, f64, String)> = now
        .iter()
        .filter_map(|p| {
            let d = p
                .ticks
                .saturating_sub(prev.get(&p.pid).copied().unwrap_or(0));
            (d > 0).then(|| {
                let pct = d as f64 / ticks_per_s / elapsed_s.max(1.0) * 100.0;
                (p.pid, pct, p.comm.clone())
            })
        })
        .collect();
    v.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    v.truncate(n);
    v
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut c: String = s.chars().take(max - 1).collect();
        c.push('…');
        c
    }
}

/// The command of a process (its cmdline, else `comm`), cut to 100 characters.
fn command_of(roots: &Roots, pid: u32, comm: &str) -> String {
    let full = std::fs::read(roots.proc.join(pid.to_string()).join("cmdline"))
        .map(|b| {
            b.split(|&c| c == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    cut(if full.is_empty() { comm } else { &full }, COMMAND_MAX)
}

pub fn hot_line(time: &str, minutes: u64, top: &[Top]) -> String {
    report_line(time, &format!("HOT for {minutes} min"), top)
}

pub fn crit_line(time: &str, top: &[Top]) -> String {
    report_line(time, "CRIT", top)
}

fn report_line(time: &str, head: &str, top: &[Top]) -> String {
    let list: Vec<String> = top
        .iter()
        .map(|t| format!("{:.0}% {}", t.cpu_percent, t.command))
        .collect();
    let list = if list.is_empty() {
        "none took CPU since the previous sample".to_string()
    } else {
        list.join("; ")
    };
    format!("{time} {head}: top processes: {list}")
}

// ─────────────────────────────────────────────────────────────────────────────
// Summary of a log
// ─────────────────────────────────────────────────────────────────────────────

/// One sample line of a log: `HH:MM load=X temp=+Y°C …` (old or new).
#[derive(Clone, Debug, PartialEq)]
pub struct LogPoint {
    /// Minutes since midnight.
    pub minute: u32,
    pub time: String,
    pub load1: Option<f64>,
    pub temp_c: Option<f64>,
}

fn parse_hm(s: &str) -> Option<u32> {
    let (h, m) = s.split_once(':')?;
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

/// Parses a sample line; `None` for anything else (HOT lines, junk).
pub fn parse_line(line: &str) -> Option<LogPoint> {
    let mut words = line.split_whitespace();
    let time = words.next()?;
    let minute = parse_hm(time)?;
    let mut load1 = None;
    let mut temp_c = None;
    let mut seen = false;
    for w in words {
        if let Some(v) = w.strip_prefix("load=") {
            load1 = v.parse().ok();
            seen = true;
        } else if let Some(v) = w.strip_prefix("temp=") {
            temp_c = v
                .trim_end_matches("°C")
                .trim_end_matches('C')
                .trim_end_matches('°')
                .parse::<f64>()
                .ok();
            seen = true;
        }
    }
    // The old loop wrote `temp=` with nothing after it when `sensors` failed.
    if !seen {
        return None;
    }
    Some(LogPoint {
        minute,
        time: time.to_string(),
        load1,
        temp_c,
    })
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Peak {
    pub value: f64,
    pub time: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Summary {
    pub samples: usize,
    pub first: Option<String>,
    pub last: Option<String>,
    /// Minutes one sample stands for (the median gap between samples).
    pub step_min: u32,
    pub warn_temp_c: f64,
    pub hot_temp_c: f64,
    pub crit_temp_c: f64,
    pub peak_temp: Option<Peak>,
    pub peak_load: Option<Peak>,
    pub avg_temp_c: Option<f64>,
    pub avg_load: Option<f64>,
    /// Minutes at or above warn (hot included), and at or above hot.
    pub minutes_warn: u32,
    pub minutes_hot: u32,
    /// The longest stretch of HOT samples in a row, in minutes, and when it began.
    pub longest_hot_min: u32,
    pub longest_hot_from: Option<String>,
    pub temp_unknown: usize,
    pub hot_reports: usize,
    /// Samples at or above the critical limit, and their times.
    pub crit_samples: usize,
    pub crit_times: Vec<String>,
}

pub fn summarize(text: &str, l: &Limits) -> Summary {
    let (warn, hot, crit) = (l.warn, l.hot, l.crit);
    let points: Vec<LogPoint> = text.lines().filter_map(parse_line).collect();
    let hot_reports = text.lines().filter(|l| l.contains(" HOT for ")).count();
    // Gaps between samples, across midnight too.
    let mut gaps: Vec<u32> = points
        .windows(2)
        .map(|w| (w[1].minute + 1440 - w[0].minute) % 1440)
        .filter(|&g| g > 0)
        .collect();
    gaps.sort_unstable();
    let step = gaps.get(gaps.len() / 2).copied().unwrap_or(2).max(1);
    let best = |f: &dyn Fn(&LogPoint) -> Option<f64>| -> Option<Peak> {
        let mut out: Option<Peak> = None;
        for p in &points {
            if let Some(v) = f(p) {
                if out.as_ref().is_none_or(|o| v > o.value) {
                    out = Some(Peak {
                        value: v,
                        time: p.time.clone(),
                    });
                }
            }
        }
        out
    };
    let avg = |f: &dyn Fn(&LogPoint) -> Option<f64>| -> Option<f64> {
        let v: Vec<f64> = points.iter().filter_map(f).collect();
        (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
    };
    let temps = |p: &LogPoint| p.temp_c;
    let loads = |p: &LogPoint| p.load1;
    let n_warn = points
        .iter()
        .filter(|p| p.temp_c.is_some_and(|t| t >= warn))
        .count() as u32;
    let n_hot = points
        .iter()
        .filter(|p| p.temp_c.is_some_and(|t| t >= hot))
        .count() as u32;
    let crit_times: Vec<String> = points
        .iter()
        .filter(|p| p.temp_c.is_some_and(|t| t >= crit))
        .map(|p| p.time.clone())
        .collect();
    let (mut run, mut longest, mut from, mut run_from) = (0u32, 0u32, None, None);
    for p in &points {
        if p.temp_c.is_some_and(|t| t >= hot) {
            if run == 0 {
                run_from = Some(p.time.clone());
            }
            run += 1;
            if run > longest {
                longest = run;
                from = run_from.clone();
            }
        } else {
            run = 0;
        }
    }
    Summary {
        samples: points.len(),
        first: points.first().map(|p| p.time.clone()),
        last: points.last().map(|p| p.time.clone()),
        step_min: step,
        warn_temp_c: warn,
        hot_temp_c: hot,
        crit_temp_c: crit,
        peak_temp: best(&temps),
        peak_load: best(&loads),
        avg_temp_c: avg(&temps),
        avg_load: avg(&loads),
        minutes_warn: n_warn * step,
        minutes_hot: n_hot * step,
        longest_hot_min: longest * step,
        longest_hot_from: from,
        temp_unknown: points.iter().filter(|p| p.temp_c.is_none()).count(),
        hot_reports,
        crit_samples: crit_times.len(),
        crit_times,
    }
}

pub fn render_summary(s: &Summary) -> String {
    if s.samples == 0 {
        return "load-watch summary: no samples in the log\n".into();
    }
    let peak = |p: &Option<Peak>, f: &dyn Fn(f64) -> String| match p {
        Some(p) => format!("{} at {}", f(p.value), p.time),
        None => "unknown".into(),
    };
    let mut o = format!(
        "load-watch summary: {} samples, {}–{}, one every {} min\n",
        s.samples,
        s.first.as_deref().unwrap_or("?"),
        s.last.as_deref().unwrap_or("?"),
        s.step_min
    );
    o += &format!(
        "  peak temperature  {}\n",
        peak(&s.peak_temp, &|v| format!("{v:.1} °C"))
    );
    o += &format!(
        "  peak load         {}\n",
        peak(&s.peak_load, &|v| format!("{v:.2}"))
    );
    o += &format!(
        "  average           {} · load {}\n",
        s.avg_temp_c
            .map_or("temp unknown".into(), |t| format!("{t:.1} °C")),
        s.avg_load.map_or("unknown".into(), |l| format!("{l:.2}"))
    );
    o += &format!(
        "  at or above warn  {} min (≥ {} °C)\n",
        s.minutes_warn, s.warn_temp_c
    );
    o += &format!(
        "  at or above hot   {} min (≥ {} °C)",
        s.minutes_hot, s.hot_temp_c
    );
    if s.longest_hot_min > 0 {
        o += &format!(
            ", longest {} min from {}",
            s.longest_hot_min,
            s.longest_hot_from.as_deref().unwrap_or("?")
        );
    }
    o += "\n";
    if s.crit_samples > 0 {
        o += &format!(
            "  at or above crit  {} samples (≥ {} °C) at {}\n",
            s.crit_samples,
            s.crit_temp_c,
            s.crit_times.join(", ")
        );
    }
    if s.temp_unknown > 0 {
        o += &format!("  temp unknown      {} samples\n", s.temp_unknown);
    }
    if s.hot_reports > 0 {
        o += &format!(
            "  HOT reports       {} (top processes in the log)\n",
            s.hot_reports
        );
    }
    o
}

// ─────────────────────────────────────────────────────────────────────────────
// The command
// ─────────────────────────────────────────────────────────────────────────────

struct Opts {
    every: u64,
    log: Option<PathBuf>,
    limits: Limits,
    once: bool,
    json: bool,
    summary: Option<PathBuf>,
}

fn parse_args(args: &[String]) -> Result<Opts, String> {
    let mut o = Opts {
        every: 120,
        log: None,
        limits: Limits::default(),
        once: false,
        json: false,
        summary: None,
    };
    let mut it = args.iter();
    let mut first = true;
    while let Some(k) = it.next() {
        if first && k == "summary" {
            let f = it.next().ok_or("summary needs a FILE")?;
            o.summary = Some(crate::j2me::expand(f));
            first = false;
            continue;
        }
        first = false;
        let (key, inline) = match k.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (k.as_str(), None),
        };
        let mut val = || {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or(format!("{key} needs a value"))
        };
        match key {
            "--every" => {
                o.every = val()?
                    .parse()
                    .ok()
                    .filter(|&n: &u64| n > 0)
                    .ok_or("--every needs a number of seconds above 0")?
            }
            "--log" => o.log = Some(crate::j2me::expand(&val()?)),
            "--warn-temp" => {
                o.limits.warn = val()?.parse().map_err(|_| "--warn-temp needs a number")?
            }
            "--hot-temp" => {
                o.limits.hot = val()?.parse().map_err(|_| "--hot-temp needs a number")?
            }
            "--crit-temp" => {
                o.limits.crit = val()?.parse().map_err(|_| "--crit-temp needs a number")?
            }
            "--once" => o.once = true,
            "--json" => o.json = true,
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(o)
}

/// Appends a line to the log, if there is one. A failed open or write (a
/// full disk) is an error: the log and its morning summary would lie.
pub(crate) fn append(log: &Option<PathBuf>, line: &str) -> Result<(), String> {
    let Some(path) = log else { return Ok(()) };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| format!("cannot open {}: {e}", path.display()))?;
    writeln!(f, "{line}")
        .and_then(|()| f.flush())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Says on stderr when writing the log starts failing and when it works
/// again (not on every tick); whether this line was written.
fn log_line(log: &Option<PathBuf>, line: &str, failing: &mut bool) -> bool {
    match append(log, line) {
        Ok(()) => {
            if std::mem::take(failing) {
                eprintln!("brighella load-watch: the log is written again");
            }
            true
        }
        Err(e) => {
            if !*failing {
                eprintln!("brighella load-watch: {e}; the log misses lines from here on");
            }
            *failing = true;
            false
        }
    }
}

pub fn main(args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}\n(see docs/robot.md, \"Night load watch\")");
        return 0;
    }
    let o = match parse_args(args) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("brighella load-watch: {e}\n{USAGE}");
            return 2;
        }
    };
    if let Some(file) = &o.summary {
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("brighella load-watch: cannot read {}: {e}", file.display());
                return 2;
            }
        };
        let s = summarize(&text, &o.limits);
        if o.json {
            println!("{}", serde_json::to_string_pretty(&s).unwrap_or_default());
        } else {
            print!("{}", render_summary(&s));
        }
        return 0;
    }
    let roots = Roots::default();
    let ticks = crate::agents::clock_ticks();
    let mut streak = HotStreak::default();
    let mut before = read_proc_times(&roots);
    let mut before_at = std::time::Instant::now();
    let mut log_failing = false;
    loop {
        let now = read_proc_times(&roots);
        let s = sample(&roots, &now, local_hm(), &o.limits);
        if o.json {
            println!("{}", serde_json::to_string(&s).unwrap_or_default());
        } else {
            println!("{}", s.line());
        }
        let logged = log_line(&o.log, &s.line(), &mut log_failing);
        if o.once {
            return if logged { 0 } else { 1 };
        }
        if let Some(report) = streak.report(s.mark, o.every) {
            let elapsed = before_at.elapsed().as_secs_f64();
            let top: Vec<Top> = top_by_cpu(&before, &now, elapsed, ticks, TOP_N)
                .into_iter()
                .map(|(pid, cpu_percent, comm)| Top {
                    pid,
                    cpu_percent,
                    command: command_of(&roots, pid, &comm),
                })
                .collect();
            let line = match report {
                Report::Crit => crit_line(&s.time, &top),
                Report::Hot(minutes) => hot_line(&s.time, minutes, &top),
            };
            if o.json {
                let hot = match report {
                    Report::Crit => {
                        serde_json::json!({"time": s.time, "crit": true, "temp_c": s.temp_c, "top": top})
                    }
                    Report::Hot(minutes) => {
                        serde_json::json!({"time": s.time, "hot_minutes": minutes, "top": top})
                    }
                };
                println!("{hot}");
            } else {
                println!("{line}");
            }
            log_line(&o.log, &line, &mut log_failing);
        }
        before = now;
        before_at = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_secs(o.every));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const L: Limits = Limits {
        warn: 88.0,
        hot: 92.0,
        crit: 95.0,
    };

    struct Fake {
        root: PathBuf,
    }

    impl Fake {
        fn new(name: &str) -> Fake {
            let root = std::env::temp_dir().join(format!(
                "brighella-load-watch-{name}-{}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("proc")).unwrap();
            std::fs::create_dir_all(root.join("sys/class/hwmon")).unwrap();
            std::fs::write(root.join("proc/loadavg"), "8.68 7.10 6.00 3/900 1234\n").unwrap();
            std::fs::write(
                root.join("proc/meminfo"),
                "MemTotal:       32000000 kB\nMemAvailable:   12000000 kB\n",
            )
            .unwrap();
            Fake { root }
        }
        fn roots(&self) -> Roots {
            Roots {
                proc: self.root.join("proc"),
                sys: self.root.join("sys"),
            }
        }
        fn hwmon(&self, n: u32, name: &str, sensors: &[(&str, i64)]) {
            let d = self.root.join(format!("sys/class/hwmon/hwmon{n}"));
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("name"), format!("{name}\n")).unwrap();
            for (i, (label, milli)) in sensors.iter().enumerate() {
                std::fs::write(d.join(format!("temp{}_label", i + 1)), format!("{label}\n"))
                    .unwrap();
                std::fs::write(d.join(format!("temp{}_input", i + 1)), format!("{milli}\n"))
                    .unwrap();
            }
        }
        fn process(&self, pid: u32, comm: &str, ticks: u64, cmdline: &str) {
            let d = self.root.join(format!("proc/{pid}"));
            std::fs::create_dir_all(&d).unwrap();
            // Fields 3..: state ppid pgrp session tty tpgid flags minflt
            // cminflt majflt cmajflt utime stime …
            std::fs::write(
                d.join("stat"),
                format!("{pid} ({comm}) R 1 1 1 0 -1 0 0 0 0 0 {ticks} 0 0 0 20 0 1 0 100 0 0\n"),
            )
            .unwrap();
            std::fs::write(d.join("cmdline"), cmdline.replace(' ', "\0")).unwrap();
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn k10temp_tctl_is_the_cpu_temperature() {
        let f = Fake::new("k10");
        f.hwmon(0, "nvme", &[("Composite", 45_850)]);
        f.hwmon(2, "k10temp", &[("Tccd1", 80_000), ("Tctl", 92_125)]);
        let s = sample(&f.roots(), &[], "03:51".into(), &L);
        assert_eq!(s.temp_c, Some(92.125));
        assert_eq!(s.temp_sensor.as_deref(), Some("k10temp Tctl"));
        assert_eq!(s.mark, Mark::Hot);
        assert_eq!(
            s.line(),
            "03:51 load=8.68 temp=+92.1°C mem=11.4G heavy=0 HOT"
        );
    }

    #[test]
    fn coretemp_package_on_intel() {
        let f = Fake::new("core");
        f.hwmon(
            1,
            "coretemp",
            &[("Core 0", 70_000), ("Package id 0", 89_000)],
        );
        let s = sample(&f.roots(), &[], "01:00".into(), &L);
        assert_eq!(s.temp_c, Some(89.0));
        assert_eq!(s.temp_sensor.as_deref(), Some("coretemp Package id 0"));
        assert_eq!(s.mark, Mark::Warn);
        assert!(s.line().ends_with("temp=+89.0°C mem=11.4G heavy=0 WARN"));
    }

    #[test]
    fn no_sensor_is_unknown_not_zero() {
        let f = Fake::new("none");
        f.hwmon(0, "nvme", &[("Composite", 45_000)]);
        let s = sample(&f.roots(), &[], "02:00".into(), &L);
        assert_eq!(s.temp_c, None);
        assert_eq!(s.mark, Mark::Ok);
        assert!(s.line().contains(" temp=unknown "), "{}", s.line());
        // And a summary of such lines does not see a cool CPU.
        let sum = summarize(&format!("{}\n{}\n", s.line(), s.line()), &L);
        assert_eq!(sum.peak_temp, None);
        assert_eq!(sum.avg_temp_c, None);
        assert_eq!(sum.temp_unknown, 2);
        assert!(render_summary(&sum).contains("temp unknown"));
    }

    #[test]
    fn heavy_jobs_are_counted_by_kind() {
        let f = Fake::new("heavy");
        f.process(10, "cargo", 5, "cargo test");
        f.process(11, "rustc", 900, "rustc --crate-name brighella");
        f.process(12, "rustc", 300, "rustc --crate-name zbus");
        f.process(13, "ld.lld", 10, "ld.lld");
        f.process(14, "qemu-system-x86", 50, "qemu-system-x86_64 -m 4G");
        f.process(15, "fish", 1, "fish");
        f.process(16, "Web Content (x)", 1, "firefox");
        let procs = read_proc_times(&f.roots());
        assert_eq!(procs.len(), 7);
        assert_eq!(procs[6].comm, "Web Content (x)");
        let h = count_heavy(&procs);
        assert_eq!(
            h,
            vec![
                ("cargo".to_string(), 1),
                ("ld".to_string(), 1),
                ("qemu".to_string(), 1),
                ("rustc".to_string(), 2)
            ]
        );
        let s = sample(&f.roots(), &procs, "03:00".into(), &L);
        assert!(
            s.line().ends_with("heavy=5(cargo:1,ld:1,qemu:1,rustc:2)"),
            "{}",
            s.line()
        );
    }

    #[test]
    fn hot_reports_after_two_samples_in_a_row() {
        let mut h = HotStreak::default();
        assert_eq!(
            h.push(Mark::Hot, 120),
            None,
            "one HOT sample is not yet a report"
        );
        assert_eq!(h.push(Mark::Warn, 120), None);
        assert_eq!(h.push(Mark::Hot, 120), None, "the streak starts again");
        assert_eq!(
            h.push(Mark::Hot, 120),
            Some(2),
            "second in a row: hot for 2 min"
        );
        for _ in 0..HOT_REPEAT - 1 {
            assert_eq!(h.push(Mark::Hot, 120), None);
        }
        assert_eq!(h.push(Mark::Hot, 120), Some(12), "repeated while it holds");
        assert_eq!(h.push(Mark::Ok, 120), None);
        assert_eq!(h.push(Mark::Hot, 120), None);
        assert_eq!(h.push(Mark::Hot, 30), Some(1));
    }

    #[test]
    fn top_processes_by_cpu_since_the_last_sample() {
        let p = |pid, comm: &str, ticks| ProcTime {
            pid,
            comm: comm.into(),
            ticks,
        };
        let before = vec![p(1, "rustc", 1000), p(2, "cargo", 50), p(3, "fish", 7)];
        let now = vec![
            p(1, "rustc", 1000 + 2 * 100 * 100), // two cores for 100 s
            p(2, "cargo", 60),
            p(3, "fish", 7),      // took nothing
            p(4, "ld.lld", 5000), // new since then
        ];
        let top = top_by_cpu(&before, &now, 100.0, 100.0, 5);
        assert_eq!(top.len(), 3);
        assert_eq!((top[0].0, top[0].1.round()), (1, 200.0));
        assert_eq!((top[1].0, top[1].1.round()), (4, 50.0));
        assert_eq!(top[2].0, 2);
        let line = hot_line(
            "03:53",
            2,
            &[Top {
                pid: 1,
                cpu_percent: 200.0,
                command: cut(&"x".repeat(300), COMMAND_MAX),
            }],
        );
        assert!(line.starts_with("03:53 HOT for 2 min: top processes: 200% xxx"));
        assert_eq!(
            cut(&"я".repeat(300), COMMAND_MAX).chars().count(),
            COMMAND_MAX
        );
        // The command comes from cmdline, cut.
        let f = Fake::new("cmd");
        f.process(42, "rustc", 1, &format!("rustc {}", "a".repeat(200)));
        let c = command_of(&f.roots(), 42, "rustc");
        assert!(c.starts_with("rustc aaa") && c.ends_with('…') && c.chars().count() == 100);
        assert_eq!(command_of(&f.roots(), 43, "gone"), "gone");
    }

    // Real lines of the shell loop's log of the night to 25.12.2026.
    const OLD_LOG: &str = "\
02:17 load=3.20 temp=+81.0°C
02:19 load=3.29 temp=+71.1°C
03:47 load=7.95 temp=+88.4°C
03:49 load=8.12 temp=+91.0°C
03:51 load=8.68 temp=+92.1°C
03:53 load=8.40 temp=+93.4°C
03:55 load=6.02 temp=+92.0°C
03:57 load=4.10 temp=+86.3°C
03:59 load=2.00 temp=
04:01 load=0.92 temp=+57.0°C
";

    #[test]
    fn summary_of_an_old_log() {
        let s = summarize(OLD_LOG, &L);
        assert_eq!(s.samples, 10);
        assert_eq!(s.step_min, 2);
        assert_eq!(
            (s.first.as_deref(), s.last.as_deref()),
            (Some("02:17"), Some("04:01"))
        );
        let pt = s.peak_temp.clone().unwrap();
        assert_eq!((pt.value, pt.time.as_str()), (93.4, "03:53"));
        let pl = s.peak_load.clone().unwrap();
        assert_eq!((pl.value, pl.time.as_str()), (8.68, "03:51"));
        // ≥ 88: 88.4 91.0 92.1 93.4 92.0 → 5 samples × 2 min; ≥ 92: 3 × 2.
        assert_eq!(s.minutes_warn, 10);
        assert_eq!(s.minutes_hot, 6);
        assert_eq!(
            (s.longest_hot_min, s.longest_hot_from.as_deref()),
            (6, Some("03:51"))
        );
        assert_eq!(s.temp_unknown, 1, "`temp=` with nothing is unknown");
        let avg_t = s.avg_temp_c.unwrap();
        assert!((avg_t - 83.588_888).abs() < 0.01, "{avg_t}");
        let text = render_summary(&s);
        assert!(
            text.contains("peak temperature  93.4 °C at 03:53"),
            "{text}"
        );
        assert!(text.contains("peak load         8.68 at 03:51"), "{text}");
        assert!(
            text.contains("at or above hot   6 min (≥ 92 °C), longest 6 min from 03:51"),
            "{text}"
        );
    }

    #[test]
    fn summary_reads_new_lines_and_crosses_midnight() {
        let log = "\
23:58 load=1.00 temp=+50.0°C mem=20.0G heavy=0
00:00 load=9.50 temp=+93.0°C mem=8.1G heavy=6(cargo:1,rustc:5) HOT
00:02 load=9.00 temp=+92.5°C mem=8.0G heavy=6(cargo:1,rustc:5) HOT
00:02 HOT for 2 min: top processes: 98% rustc --crate-name x
not a sample line
";
        let s = summarize(log, &L);
        assert_eq!(s.samples, 3);
        assert_eq!(s.step_min, 2);
        assert_eq!(s.minutes_hot, 4);
        assert_eq!(s.hot_reports, 1);
        assert_eq!(s.peak_load.unwrap().time, "00:00");
        assert_eq!(summarize("", &L).samples, 0);
    }

    #[test]
    fn arguments() {
        let a = |v: &[&str]| parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let o = a(&["--every=60", "--warn-temp", "80", "--once"]).unwrap();
        assert_eq!(
            (o.every, o.limits.warn, o.limits.hot, o.limits.crit, o.once),
            (60, 80.0, 92.0, 95.0, true)
        );
        let o = a(&["summary", "/x/load.log", "--json"]).unwrap();
        assert_eq!(o.summary, Some(PathBuf::from("/x/load.log")));
        assert!(o.json);
        assert!(a(&["--every", "0"]).is_err());
        assert!(a(&["--bogus"]).is_err());
        assert!(a(&["summary"]).is_err());
        assert_eq!(a(&["--crit-temp=97"]).unwrap().limits.crit, 97.0);
        assert!(a(&["--crit-temp", "hot"]).is_err());
    }

    #[test]
    fn crit_reports_at_once() {
        assert_eq!(mark(Some(95.0), &L), Mark::Crit);
        assert_eq!(mark(Some(94.9), &L), Mark::Hot);
        let mut h = HotStreak::default();
        // A single sample at 99.6 °C (03:39 of the night to 25.12.2026) reports
        // at once; a single one at 93 °C does not.
        assert_eq!(h.report(mark(Some(93.0), &L), 120), None);
        assert_eq!(h.report(Mark::Ok, 120), None);
        assert_eq!(h.report(mark(Some(99.6), &L), 120), Some(Report::Crit));
        // CRIT counts as HOT for the streak: CRIT then HOT is two in a row.
        assert_eq!(h.report(Mark::Hot, 120), Some(Report::Hot(2)));
        // Every CRIT sample reports, a HOT report due at the same time included.
        assert_eq!(h.report(Mark::Crit, 120), Some(Report::Crit));
        let f = Fake::new("crit");
        f.hwmon(2, "k10temp", &[("Tctl", 99_600)]);
        let s = sample(&f.roots(), &[], "03:39".into(), &L);
        assert_eq!(s.mark, Mark::Crit);
        assert!(s.line().ends_with(" HOT CRIT"), "{}", s.line());
        assert_eq!(
            crit_line("03:39", &[]),
            "03:39 CRIT: top processes: none took CPU since the previous sample"
        );
    }

    #[test]
    fn summary_counts_crit_samples_with_their_times() {
        // Real lines of the night to 25.12.2026, old format, and a new one.
        let log = "\
02:31 load=11.26 temp=+95.9°C
02:33 load=9.10 temp=+90.2°C
02:37 load=6.25 temp=+98.9°C
03:39 load=15.95 temp=+99.6°C mem=9.0G heavy=3(rustc:3) HOT CRIT
03:39 CRIT: top processes: 380% rustc --crate-name brighella
03:41 load=8.00 temp=+94.0°C
";
        let s = summarize(log, &L);
        assert_eq!(s.crit_samples, 3);
        assert_eq!(s.crit_times, vec!["02:31", "02:37", "03:39"]);
        let text = render_summary(&s);
        assert!(
            text.contains("at or above crit  3 samples (≥ 95 °C) at 02:31, 02:37, 03:39"),
            "{text}"
        );
        assert_eq!(summarize(OLD_LOG, &L).crit_samples, 0);
        assert!(!render_summary(&summarize(OLD_LOG, &L)).contains("crit"));
    }

    /// A log that opens but cannot be written (a full disk: `/dev/full`)
    /// is an error, not a silent gap in the morning summary.
    #[test]
    fn a_failed_write_to_the_log_is_reported() {
        let full = Some(PathBuf::from("/dev/full"));
        if std::path::Path::new("/dev/full").exists() {
            let e = append(&full, "03:51 load=1.00").unwrap_err();
            assert!(e.contains("cannot write /dev/full"), "{e}");
            let mut failing = false;
            assert!(!log_line(&full, "x", &mut failing));
            assert!(failing);
        }
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/load-watch-tests")
            .join(format!("log-ok-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ok = Some(dir.join("night.log"));
        let mut failing = true;
        assert!(log_line(&ok, "03:53 load=2.00", &mut failing));
        assert!(!failing);
        assert_eq!(
            std::fs::read_to_string(dir.join("night.log")).unwrap(),
            "03:53 load=2.00\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(append(&None, "x"), Ok(()));
    }

    /// No MemAvailable: `mem=unknown`, not `mem=0.0G`.
    #[test]
    fn unread_memory_is_unknown_in_the_line() {
        let s = Sample {
            time: "03:51".into(),
            load1: 1.0,
            temp_c: None,
            temp_sensor: None,
            mem_available_mib: None,
            heavy: vec![],
            mark: Mark::Ok,
        };
        assert_eq!(s.line(), "03:51 load=1.00 temp=unknown mem=unknown heavy=0");
    }
}
