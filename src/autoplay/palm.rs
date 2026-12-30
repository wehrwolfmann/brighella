//! Mode `palm`: the automatic player on the ORIGINAL of a Palm OS game
//! (EDGE) in the deterministic emulator `cp-uarm --deterministic`.
//!
//! A J2ME port forks at a tick; the emulator cannot, but it can save its
//! whole machine (`save-session`) and start again from that file, and a run
//! started from a session goes on exactly as the run that saved it (checked:
//! the frames after the session are the frames of the cold run, see
//! `docs/autoplay.md`, "Palm"). So a cell of the archive keeps a session file,
//! a round starts up to two emulators from the chosen cell's session, and
//! each plays a branch of *meaningful* actions — walk to a tile, talk to (or
//! hit) the creature next to you, answer a line, pick something up, rest,
//! cast — reading the game's memory between them (the layout of
//! `edge-port/emulator/gamestate.py`, now `palm_record.rs`), because a tap means nothing without
//! the camera it was made under.
//!
//! The paths are the emulator's own records (`--record`: every pen and key
//! command with the frame it reached the machine on), counted from the root
//! session; the root session is the end of a boot script run from a cold
//! start (an etalon of `edge-port`, e.g. `quest_lorne.script`). An etalon is
//! therefore the boot script followed by the path, as a cp-uarm script, and
//! `brighella autoplay palm-record` (`palm_record.rs`) turns it into the usual
//! `NAME.json` + `.state.jsonl` + `.traps.tsv` + `.timeline.jsonl`; it is
//! kept only if its end is the cell's state and two replays agree.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

use super::cells::{self, CellSpec, Names};
use super::config::{expand, Ev, Game, Queue};
use super::explore::{self, now_unix, CellRec, CompiledHints, Paths, Rng, State};
use super::lang::t;
use super::report::{self, Turn};

// ─────────────────────────────────────────────────────────────────────────────
// The game file's `[palm]`
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PalmCfg {
    /// The cp-uarm binary with `--deterministic`.
    #[serde(default = "d_cp_uarm")]
    pub cp_uarm: String,
    pub nor: String,
    pub nand: String,
    /// The `edge-port` tree: the working folder of the emulator (the PRC
    /// paths of a script are relative to it) and its `extracted/maps.json`.
    pub project: String,
    /// The boot script (relative to `project`): from a cold start to where
    /// the search begins; its end is the root session.
    pub boot: String,
    #[serde(default = "d_mips")]
    pub mips: u32,
    /// Actions per branch (from … to).
    #[serde(default = "d_apb")]
    pub actions: [u32; 2],
    /// Emulators at a time (at most 2).
    #[serde(default = "d_par")]
    pub parallel: usize,
    /// Session files kept (the cells with the best scores; the others are
    /// reached again by replaying their path from the root session).
    #[serde(default = "d_keep")]
    pub sessions_keep: usize,
    /// A wall-time limit of one branch, seconds.
    #[serde(default = "d_bwall")]
    pub branch_wall_s: u64,
    /// Where the etalons found are written (outside git).
    pub etalons: String,
    /// The port's replay for `edge-check` (optional).
    #[serde(default)]
    pub port_bin: Option<String>,
    /// Gone: the playthroughs are recorded by Brighella itself
    /// (`autoplay palm-record`); an old file that still names a Python is
    /// refused with a message saying so (see `Game::load`).
    #[serde(default, rename = "python")]
    pub legacy_python: Option<serde::de::IgnoredAny>,
}

fn d_cp_uarm() -> String {
    "~/Projects/cloudpilot-emu/src/uarm/cp-uarm".into()
}
fn d_mips() -> u32 {
    200
}
fn d_apb() -> [u32; 2] {
    [4, 10]
}
fn d_par() -> usize {
    2
}
fn d_keep() -> usize {
    120
}
fn d_bwall() -> u64 {
    1200
}

/// The actions a game file may name (`[[action]] keys = [...]`); `hold` is
/// the action's argument range (radius, frames, answer number).
pub const ACTION_NAMES: [&str; 11] = [
    "walk", "far", "npc", "answer", "done", "wait", "key", "get", "rest", "spell", "door",
];

// ─────────────────────────────────────────────────────────────────────────────
// The memory of EDGE (edge-port/emulator/gamestate.py, docs/playthrough.md)
// ─────────────────────────────────────────────────────────────────────────────

/// A5 of EDGE in the deterministic mode (always the same).
pub const A5: u32 = 0x0031_bf80;
/// The globals read in one piece: A5-GLOBALS … A5.
pub const GLOBALS: u32 = 0x7300;
const HERO: u32 = 0x244;
const MAP: u32 = 0xfb4;
const CAMERA: u32 = 0x71f0;
const TALK: u32 = 0x718c;
const QUESTS: u32 = 0x323c;
const VARS: u32 = 0x6244;
const KEYS: u32 = 0xbb4;
const GEAR_HDR: u32 = 0x7168;
const NPC_LIST: u32 = 0x721c;
/// Quest numbers 0 … QUEST_SLOTS-1 (EDGE's go up to 90).
pub const QUEST_SLOTS: usize = 96;
/// The DONE button of a loading screen.
pub const DONE_BUTTON: (i64, i64) = (287, 282);
/// HUD icons (y 300): get, rest, spells; the first spell of the panel.
const ICON_GET: i64 = 178;
const ICON_REST: i64 = 258;
const ICON_SPELLS: i64 = 297;
const SPELL_SLOT1: (i64, i64) = (160, 265);

/// The values a sample carries, in this order, then `Q[0]`…`Q[95]` (the stage
/// of every quest: 0 not taken, 0xFF done).
pub const SCALARS: [&str; 24] = [
    "map",
    "x",
    "y",
    "hp",
    "mana",
    "max_hp",
    "max_mana",
    "gold",
    "level",
    "xp",
    "class",
    "talk",
    "gear",
    "weapon",
    "armor",
    "weight",
    "npcs",
    "kills",
    "maps_seen",
    "seen_lo",
    "seen_hi",
    "vars",
    "keys",
    "dead",
];

pub fn value_names() -> Vec<String> {
    let mut v: Vec<String> = SCALARS.iter().map(|s| s.to_string()).collect();
    v.extend((0..QUEST_SLOTS).map(|i| format!("Q[{i}]")));
    v
}

fn ix(name: &str) -> usize {
    SCALARS.iter().position(|s| *s == name).unwrap()
}

/// What one look at the memory gives.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub map: i64,
    pub x: i64,
    pub y: i64,
    pub hp: i64,
    pub mana: i64,
    pub max_hp: i64,
    pub max_mana: i64,
    pub gold: i64,
    pub level: i64,
    pub xp: i64,
    pub class: i64,
    pub talk: i64,
    pub gear: i64,
    pub weapon: i64,
    pub armor: i64,
    pub weight: i64,
    pub vars: i64,
    pub keys: i64,
    pub quests: Vec<i64>,
    /// Camera: tile (cx, cy) and shift (ox, oy).
    pub cam: [i64; 4],
    pub npc_head: u32,
    pub name: String,
    /// The creatures of the map: (address, x, y, hp).
    pub npcs: Vec<(u32, i64, i64, i64)>,
}

fn be16(b: &[u8], at: usize) -> i64 {
    u16::from_be_bytes([b[at], b[at + 1]]) as i64
}
fn s16(b: &[u8], at: usize) -> i64 {
    i16::from_be_bytes([b[at], b[at + 1]]) as i64
}
fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// The globals block (A5-GLOBALS … A5) → a look (without the creatures).
pub fn decode_globals(g: &[u8]) -> Option<Look> {
    if g.len() < GLOBALS as usize {
        return None;
    }
    let at = |neg: u32| (GLOBALS - neg) as usize;
    let h = &g[at(HERO)..at(HERO) + 0x60];
    let name: String = h[0x14..0x24]
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as char)
        .collect();
    let q = &g[at(QUESTS)..at(QUESTS) + QUEST_SLOTS];
    let c = at(CAMERA);
    let gh = at(GEAR_HDR);
    Some(Look {
        map: be16(g, at(MAP)),
        x: h[6] as i64,
        y: h[7] as i64,
        hp: h[8] as i64,
        mana: h[9] as i64,
        max_hp: h[0x3c] as i64,
        max_mana: h[0x3d] as i64,
        gold: be16(h, 0x30),
        level: h[0x36] as i64,
        xp: be16(h, 0x40),
        class: h[0x37] as i64,
        talk: be16(g, at(TALK)),
        gear: be16(g, gh + 4),
        weapon: be16(h, 0x48),
        armor: be16(h, 0x46),
        weight: be16(h, 0x3e),
        vars: g[at(VARS)..at(VARS) + 0x100]
            .iter()
            .filter(|&&b| b != 0)
            .count() as i64,
        keys: g[at(KEYS)..at(KEYS) + 0x100]
            .iter()
            .filter(|&&b| b != 0)
            .count() as i64,
        quests: q.iter().map(|&b| b as i64).collect(),
        cam: [s16(g, c), s16(g, c + 2), s16(g, c + 8), s16(g, c + 10)],
        npc_head: be32(g, at(NPC_LIST)),
        name,
        npcs: vec![],
    })
}

impl Look {
    /// A look of EDGE in the world (not another program, not a menu).
    pub fn in_game(&self) -> bool {
        (1..=75).contains(&self.map) && !self.name.is_empty()
    }

    /// The point a tap on tile (tx, ty) is made at (`etalon_macro.py`: the
    /// projection under the camera tile and shift).
    pub fn tile_point(&self, tx: i64, ty: i64) -> (i64, i64) {
        let (dx, dy) = (tx - self.cam[0], ty - self.cam[1]);
        (
            160 + self.cam[2] + 40 * (dx - dy),
            146 + self.cam[3] + 28 * (dx + dy),
        )
    }

    pub fn on_screen(p: (i64, i64)) -> bool {
        (15..=305).contains(&p.0) && (8..=236).contains(&p.1)
    }
}

/// The running values of a path (they do not live in the game's memory).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Carry {
    pub kills: i64,
    pub seen: u128,
}

impl Carry {
    pub fn from_values(v: &[i64]) -> Carry {
        let lo = v.get(ix("seen_lo")).copied().unwrap_or(0) as u64 as u128;
        let hi = v.get(ix("seen_hi")).copied().unwrap_or(0) as u64 as u128;
        Carry {
            kills: v.get(ix("kills")).copied().unwrap_or(0),
            seen: lo | hi << 64,
        }
    }
}

/// A look and the path's running values → the sample's values.
pub fn values(l: &Look, c: &Carry) -> Vec<i64> {
    let alive = l.npcs.iter().filter(|n| n.3 > 0).count() as i64;
    let mut v = vec![
        l.map,
        l.x,
        l.y,
        l.hp,
        l.mana,
        l.max_hp,
        l.max_mana,
        l.gold,
        l.level,
        l.xp,
        l.class,
        l.talk,
        l.gear,
        l.weapon,
        l.armor,
        l.weight,
        alive,
        c.kills,
        c.seen.count_ones() as i64,
        c.seen as u64 as i64,
        (c.seen >> 64) as u64 as i64,
        l.vars,
        l.keys,
        (l.hp == 0 && l.in_game()) as i64,
    ];
    let mut q = l.quests.clone();
    q.resize(QUEST_SLOTS, 0);
    v.extend(q);
    v
}

/// One step of the running values: the map is seen, creatures that had hit
/// points and have none now are kills.
pub fn carry_step(c: &mut Carry, before: Option<&Look>, now: &Look) {
    if (0..128).contains(&now.map) && now.in_game() {
        c.seen |= 1u128 << now.map;
    }
    if let Some(b) = before {
        if b.map == now.map {
            for n in &now.npcs {
                if n.3 == 0 && b.npcs.iter().any(|o| o.0 == n.0 && o.3 > 0) {
                    c.kills += 1;
                }
            }
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The emulator, driven through its command line on a pseudo terminal
// ─────────────────────────────────────────────────────────────────────────────

pub struct Machine {
    child: Child,
    master: OwnedFd,
    buf: Vec<u8>,
    lines: std::collections::VecDeque<String>,
    seq: u64,
    log: std::fs::File,
    pub frame: u64,
}

impl Machine {
    /// `argv[0]` with its arguments, in `cwd`, without a window or sound.
    pub fn spawn(argv: &[String], cwd: &Path, log: &Path) -> Result<Machine, String> {
        let (mut m, mut s) = (0, 0);
        // SAFETY: plain libc calls on fresh descriptors.
        unsafe {
            if libc::openpty(
                &mut m,
                &mut s,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
            ) != 0
            {
                return Err("openpty failed".into());
            }
            let mut t: libc::termios = std::mem::zeroed();
            libc::tcgetattr(s, &mut t);
            libc::cfmakeraw(&mut t);
            libc::tcsetattr(s, libc::TCSANOW, &t);
            let fl = libc::fcntl(m, libc::F_GETFL);
            libc::fcntl(m, libc::F_SETFL, fl | libc::O_NONBLOCK);
        }
        // SAFETY: the descriptors were just made and are owned here.
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(m), OwnedFd::from_raw_fd(s)) };
        let so = |f: &OwnedFd| -> Result<Stdio, String> {
            Ok(Stdio::from(f.try_clone().map_err(|e| e.to_string())?))
        };
        let child = Command::new(&argv[0])
            .args(&argv[1..])
            .current_dir(cwd)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env("SDL_VIDEODRIVER", "x11")
            .env("SDL_AUDIODRIVER", "dummy")
            .env("PULSE_SERVER", "none")
            .env("ALSA_CONFIG_PATH", "/dev/null")
            .stdin(so(&slave)?)
            .stdout(so(&slave)?)
            .stderr(so(&slave)?)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("{}: {e}", argv[0]))?;
        drop(slave);
        let log = std::fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
        Ok(Machine {
            child,
            master,
            buf: vec![],
            lines: Default::default(),
            seq: 0,
            log,
            frame: 0,
        })
    }

    fn pump(&mut self, timeout: Duration) -> bool {
        let mut pfd = libc::pollfd {
            fd: self.master.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd.
        let r = unsafe { libc::poll(&mut pfd, 1, timeout.as_millis().min(60_000) as i32) };
        if r <= 0 {
            return false;
        }
        let mut chunk = [0u8; 65536];
        let mut f = std::fs::File::from(self.master.try_clone().expect("dup"));
        match f.read(&mut chunk) {
            Ok(n) if n > 0 => {
                let _ = self.log.write_all(&chunk[..n]);
                self.buf.extend_from_slice(&chunk[..n]);
                while let Some(p) = self.buf.iter().position(|&c| c == b'\n') {
                    let line: Vec<u8> = self.buf.drain(..=p).collect();
                    let s = String::from_utf8_lossy(&line)
                        .trim_end_matches(['\r', '\n'])
                        .to_string();
                    self.lines.push_back(s);
                }
                true
            }
            _ => false,
        }
    }

    /// Waits for a line `pick` accepts (earlier lines are dropped).
    pub fn expect<T>(
        &mut self,
        what: &str,
        timeout: Duration,
        mut pick: impl FnMut(&str) -> Option<T>,
    ) -> Result<T, String> {
        let t0 = Instant::now();
        loop {
            while let Some(l) = self.lines.pop_front() {
                if let Some(x) = pick(&l) {
                    return Ok(x);
                }
            }
            if let Ok(Some(st)) = self.child.try_wait() {
                // what is still in the pipe
                while self.pump(Duration::from_millis(50)) {}
                while let Some(l) = self.lines.pop_front() {
                    if let Some(x) = pick(&l) {
                        return Ok(x);
                    }
                }
                return Err(format!(
                    "the emulator ended ({st}) while waiting for {what}"
                ));
            }
            if t0.elapsed() > timeout {
                return Err(format!("no {what} in {} s", timeout.as_secs()));
            }
            self.pump(Duration::from_millis(500));
        }
    }

    /// Waits until the emulator runs (the queue of heavy work may hold it
    /// for a while): its line `deterministic: … cycles/s`.
    pub fn started(&mut self) -> Result<(), String> {
        self.expect("the emulator's start", Duration::from_secs(4 * 3600), |l| {
            (l.starts_with("deterministic:") && l.contains("cycles/s")).then_some(())
        })
    }

    pub fn send(&mut self, line: &str) -> Result<(), String> {
        let mut f = std::fs::File::from(self.master.try_clone().map_err(|e| e.to_string())?);
        // the master is non-blocking: retry while the terminal is full
        let data = format!("{line}\n");
        let mut off = 0;
        let t0 = Instant::now();
        while off < data.len() {
            match f.write(&data.as_bytes()[off..]) {
                Ok(n) => off += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    self.pump(Duration::from_millis(20));
                    if t0.elapsed() > Duration::from_secs(60) {
                        return Err("the emulator does not read its input".into());
                    }
                }
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(())
    }

    /// Sends commands and waits until the command line has run them; the
    /// frame then.
    pub fn cmd(&mut self, lines: &[String]) -> Result<u64, String> {
        self.seq += 1;
        let tag = format!("SYNC{}", self.seq);
        for l in lines {
            self.send(l)?;
        }
        self.send(&format!("echo {tag}"))?;
        let want = format!("] {tag}");
        let f = self.expect(&tag, Duration::from_secs(900), |l| {
            l.ends_with(&want)
                .then(|| {
                    l.split("[frame ")
                        .nth(1)?
                        .split(']')
                        .next()?
                        .parse::<u64>()
                        .ok()
                })
                .flatten()
        })?;
        self.frame = f;
        Ok(f)
    }

    pub fn sync(&mut self) -> Result<u64, String> {
        self.cmd(&[])
    }

    pub fn wait(&mut self, frames: u64) -> Result<u64, String> {
        self.cmd(&[format!("wait-frames {frames}")])
    }

    pub fn tap(&mut self, p: (i64, i64), wait: u64) -> Result<u64, String> {
        self.cmd(&[
            format!("tap {} {}", p.0, p.1),
            format!("wait-frames {wait}"),
        ])
    }

    pub fn key(&mut self, name: &str, hold: u64, wait: u64) -> Result<u64, String> {
        self.cmd(&[
            format!("key {name} down"),
            format!("wait-frames {hold}"),
            format!("key {name} up"),
            format!("wait-frames {wait}"),
        ])
    }

    pub fn mem(&mut self, addr: u32, size: u32) -> Result<Vec<u8>, String> {
        self.send(&format!("read-mem 0x{addr:x} {size}"))?;
        let head = format!("read-mem 0x{addr:x} {size} ");
        let hex = self.expect("read-mem", Duration::from_secs(300), |l| {
            l.strip_prefix(&head).map(|h| h.trim().to_string())
        })?;
        if hex.len() != 2 * size as usize {
            return Err(format!("read-mem 0x{addr:x}: {} hex digits", hex.len()));
        }
        (0..size as usize)
            .map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(|e| e.to_string()))
            .collect()
    }

    /// The globals, then the creatures of the map.
    pub fn look(&mut self) -> Result<Look, String> {
        let g = self.mem(A5 - GLOBALS, GLOBALS)?;
        let mut l = decode_globals(&g).ok_or("short globals")?;
        let mut p = l.npc_head;
        while p != 0 && l.npcs.len() < 64 && l.in_game() {
            let e = self.mem(p, 0x10)?;
            l.npcs.push((p, e[6] as i64, e[7] as i64, e[8] as i64));
            p = be32(&e, 0);
        }
        Ok(l)
    }

    /// Saves the machine at an exact frame (the command line is held until
    /// then: `until-frame N`, `save-session`, `echo`; the echo one frame
    /// later proves the save ran at N); the frame it was saved at.
    pub fn save_session(&mut self, path: &Path) -> Result<u64, String> {
        for margin in [10u64, 40] {
            let at = self.sync()? + margin;
            self.seq += 1;
            let tag = format!("SAVED{}", self.seq);
            self.send(&format!("until-frame {at}"))?;
            self.send(&format!("save-session {}", path.display()))?;
            self.send(&format!("echo {tag}"))?;
            let want = format!("wrote session to {}", path.display());
            self.expect("save-session", Duration::from_secs(300), |l| {
                if l.contains("failed to") && l.contains("session") {
                    Some(Err(l.to_string()))
                } else {
                    (l.trim() == want).then_some(Ok(()))
                }
            })??;
            let end = format!("] {tag}");
            let f = self.expect(&tag, Duration::from_secs(300), |l| {
                l.ends_with(&end)
                    .then(|| {
                        l.split("[frame ")
                            .nth(1)?
                            .split(']')
                            .next()?
                            .parse::<u64>()
                            .ok()
                    })
                    .flatten()
            })?;
            self.frame = f;
            if f == at + 1 {
                return Ok(at);
            }
        }
        Err("save-session: its frame cannot be told (the command line lags)".into())
    }

    /// Ends the run (the record is written on the way out).
    pub fn quit(mut self) -> Result<(), String> {
        let _ = self.send("quit");
        let t0 = Instant::now();
        loop {
            self.pump(Duration::from_millis(200));
            if let Ok(Some(_)) = self.child.try_wait() {
                return Ok(());
            }
            if t0.elapsed() > Duration::from_secs(300) {
                self.kill();
                return Err("the emulator did not quit".into());
            }
        }
    }

    pub fn kill(&mut self) {
        // SAFETY: the child leads its own process group.
        unsafe {
            libc::killpg(self.child.id() as i32, libc::SIGKILL);
        }
        let _ = self.child.wait();
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            self.kill();
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Actions
// ─────────────────────────────────────────────────────────────────────────────

/// A step of a macro of the hints (`;`-separated).
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Tap(i64, i64, u64),
    Wait(u64),
    Key(String),
    Answer(i64),
    Done,
    /// Walk to an absolute tile of the current map.
    Walk(i64, i64),
    /// Tap the tile at (dx, dy) from the hero.
    Tile(i64, i64),
}

pub fn parse_macro(text: &str) -> Result<Vec<Step>, String> {
    let mut out = vec![];
    for part in text.split(';') {
        let w: Vec<&str> = part.split_whitespace().collect();
        if w.is_empty() {
            continue;
        }
        let n = |i: usize| -> Result<i64, String> {
            w.get(i)
                .and_then(|x| x.parse::<i64>().ok())
                .ok_or(format!("`{}`: a number expected", part.trim()))
        };
        out.push(match w[0] {
            "tap" => Step::Tap(n(1)?, n(2)?, n(3).unwrap_or(60).max(1) as u64),
            "wait" => Step::Wait(n(1)?.max(1) as u64),
            "key" => match w.get(1) {
                Some(k) if ["up", "down", "left", "right", "select"].contains(k) => {
                    Step::Key(k.to_string())
                }
                _ => return Err(format!("`{}`: key up|down|left|right|select", part.trim())),
            },
            "answer" => Step::Answer(n(1)?.clamp(1, 3)),
            "done" => Step::Done,
            "walk" => Step::Walk(n(1)?, n(2)?),
            "tile" => Step::Tile(n(1)?, n(2)?),
            o => return Err(format!("unknown step `{o}`")),
        });
    }
    if out.is_empty() {
        return Err("an empty macro".into());
    }
    Ok(out)
}

/// What a branch may do: the game file's actions (or the defaults), the
/// macros and targets of the hints.
#[derive(Clone, Debug)]
pub struct Moves {
    pub actions: Vec<(String, [i32; 2], f64)>,
    pub macros: Vec<(f64, Vec<Step>)>,
    pub targets: Vec<(f64, [i64; 3])>,
}

pub fn default_actions() -> Vec<(String, [i32; 2], f64)> {
    vec![
        ("walk".into(), [1, 4], 6.0),
        ("far".into(), [5, 12], 4.0),
        ("npc".into(), [1, 6], 3.0),
        ("door".into(), [0, 0], 2.0),
        ("answer".into(), [1, 3], 1.0),
        ("get".into(), [0, 0], 0.5),
        ("rest".into(), [0, 0], 0.3),
        ("wait".into(), [30, 150], 0.7),
        ("key".into(), [0, 0], 0.2),
        ("done".into(), [0, 0], 0.2),
    ]
}

pub fn moves_of(game: &Game, hints: &CompiledHints) -> Moves {
    let actions = if game.actions.is_empty() {
        default_actions()
    } else {
        game.actions
            .iter()
            .flat_map(|a| {
                a.keys
                    .iter()
                    .map(move |k| (k.clone(), a.hold, a.weight / a.keys.len().max(1) as f64))
            })
            .collect()
    };
    Moves {
        actions,
        macros: hints
            .macros
            .iter()
            .filter_map(|(w, t)| parse_macro(t).ok().map(|m| (*w, m)))
            .collect(),
        targets: hints.raw.targets.clone(),
    }
}

/// Taps toward (tx, ty): the farthest tile of the segment hero → target that
/// is on the screen. `None`: nothing on the screen.
pub fn toward(l: &Look, tx: i64, ty: i64) -> Option<(i64, i64)> {
    let n = (tx - l.x).abs().max((ty - l.y).abs());
    for s in (1..=n).rev() {
        let a = l.x + ((tx - l.x) as f64 * s as f64 / n as f64).round() as i64;
        let b = l.y + ((ty - l.y) as f64 * s as f64 / n as f64).round() as i64;
        let p = l.tile_point(a, b);
        if Look::on_screen(p) {
            return Some(p);
        }
    }
    None
}

/// Plays one step; a short text of what was done (for the log).
fn play_step(m: &mut Machine, l: &Look, s: &Step) -> Result<String, String> {
    Ok(match s {
        Step::Tap(x, y, w) => {
            m.tap((*x, *y), *w)?;
            format!("tap {x} {y}")
        }
        Step::Wait(n) => {
            m.wait(*n)?;
            format!("wait {n}")
        }
        Step::Key(k) => {
            m.key(k, 10, 30)?;
            format!("key {k}")
        }
        Step::Answer(k) => {
            m.tap((160, 256 + 22 * (k - 1)), 120)?;
            format!("answer {k}")
        }
        Step::Done => {
            m.tap(DONE_BUTTON, 90)?;
            "done".into()
        }
        Step::Walk(x, y) => {
            let mut cur = l.clone();
            let mut tapped = false;
            for _ in 0..3 {
                if (cur.x, cur.y) == (*x, *y) {
                    break;
                }
                match toward(&cur, *x, *y) {
                    Some(p) => m.tap(p, 150)?,
                    None => break,
                };
                tapped = true;
                cur = m.look()?;
                // a new map, or the hero is hit: stop walking (the next action may hit back)
                if cur.map != l.map || cur.hp < l.hp {
                    break;
                }
            }
            if !tapped {
                m.wait(20)?;
            }
            format!("walk {x} {y}")
        }
        Step::Tile(dx, dy) => {
            let p = l.tile_point(l.x + dx, l.y + dy);
            m.tap(p, 150)?;
            format!("tile {dx} {dy}")
        }
    })
}

/// Chooses and plays one action from look `l`.
fn play_action(
    m: &mut Machine,
    l: &Look,
    mv: &Moves,
    rng: &mut Rng,
    hurt: bool,
) -> Result<String, String> {
    // in a talk only the answers mean something (mostly)
    if l.talk != 0 && rng.f() < 0.85 {
        return play_step(m, l, &Step::Answer(rng.range(1, 3) as i64));
    }
    // hit back: the hero lost hit points and a creature stands next to him
    if hurt && rng.f() < 0.75 {
        let foe = l
            .npcs
            .iter()
            .filter(|n| n.3 > 0)
            .min_by_key(|n| (n.1 - l.x).abs().max((n.2 - l.y).abs()))
            .filter(|n| (n.1 - l.x).abs().max((n.2 - l.y).abs()) <= 2);
        if let Some(n) = foe {
            let p = l.tile_point(n.1, n.2);
            if Look::on_screen(p) {
                m.tap(p, 45)?;
                return Ok(format!("hit back at {} {}", n.1, n.2));
            }
        }
    }
    let mut w: Vec<f64> = mv.actions.iter().map(|a| a.2).collect();
    w.extend(mv.macros.iter().map(|m| m.0));
    let here: Vec<&(f64, [i64; 3])> = mv
        .targets
        .iter()
        .filter(|t| t.1[0] == l.map && (t.1[1], t.1[2]) != (l.x, l.y))
        .collect();
    w.extend(here.iter().map(|t| t.0 * 4.0));
    let i = rng.pick_weighted(&w);
    if i >= mv.actions.len() + mv.macros.len() {
        let t = here[i - mv.actions.len() - mv.macros.len()].1;
        return play_step(m, l, &Step::Walk(t[1], t[2])).map(|s| format!("target: {s}"));
    }
    if i >= mv.actions.len() {
        let mut out = vec![];
        let mut cur = l.clone();
        for s in &mv.macros[i - mv.actions.len()].1 {
            out.push(play_step(m, &cur, s)?);
            cur = m.look()?;
        }
        return Ok(format!("macro: {}", out.join("; ")));
    }
    let (name, arg, _) = &mv.actions[i];
    let a = rng.range(arg[0], arg[1]) as i64;
    match name.as_str() {
        "walk" => {
            for _ in 0..12 {
                let (dx, dy) = (
                    rng.range(-a as i32, a as i32),
                    rng.range(-a as i32, a as i32),
                );
                if (dx, dy) == (0, 0) {
                    continue;
                }
                let p = l.tile_point(l.x + dx as i64, l.y + dy as i64);
                if Look::on_screen(p) {
                    m.tap(p, 150)?;
                    return Ok(format!("walk {dx} {dy}"));
                }
            }
            m.wait(30)?;
            Ok("walk: nothing on the screen".into())
        }
        "far" => {
            let d = [
                (1, 0),
                (-1, 0),
                (0, 1),
                (0, -1),
                (1, 1),
                (-1, -1),
                (1, -1),
                (-1, 1),
            ][(rng.next() % 8) as usize];
            let (tx, ty) = (l.x + d.0 * a, l.y + d.1 * a);
            play_step(m, l, &Step::Walk(tx, ty)).map(|s| format!("far: {s}"))
        }
        "npc" => {
            let near: Vec<&(u32, i64, i64, i64)> = l
                .npcs
                .iter()
                .filter(|n| n.3 > 0 && (n.1 - l.x).abs().max((n.2 - l.y).abs()) <= a)
                .filter(|n| Look::on_screen(l.tile_point(n.1, n.2)))
                .collect();
            if near.is_empty() {
                m.wait(20)?;
                return Ok("npc: nobody near".into());
            }
            let n = near[(rng.next() % near.len() as u64) as usize];
            m.tap(l.tile_point(n.1, n.2), 150)?;
            Ok(format!("npc at {} {}", n.1, n.2))
        }
        "door" => {
            // a door opens on the first tap and lets the hero through on the second
            let d = [(1, 0), (-1, 0), (0, 1), (0, -1)][(rng.next() % 4) as usize];
            let p = l.tile_point(l.x + d.0, l.y + d.1);
            m.tap(p, 150)?;
            let now = m.look()?;
            m.tap(now.tile_point(l.x + d.0, l.y + d.1), 150)?;
            Ok(format!("door {} {}", d.0, d.1))
        }
        "answer" => play_step(m, l, &Step::Answer(a.clamp(1, 3))),
        "done" => play_step(m, l, &Step::Done),
        "wait" => play_step(m, l, &Step::Wait(a.max(1) as u64)),
        "key" => {
            let k = ["up", "down", "left", "right"][(rng.next() % 4) as usize];
            play_step(m, l, &Step::Key(k.into()))
        }
        "get" => {
            m.tap((ICON_GET, 300), 90)?;
            Ok("get".into())
        }
        "rest" => {
            m.tap((ICON_REST, 300), 120)?;
            Ok("rest".into())
        }
        "spell" => {
            m.tap((ICON_SPELLS, 300), 30)?;
            m.tap(SPELL_SLOT1, 60)?;
            Ok("spell".into())
        }
        o => Err(format!("unknown action {o}")),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Scripts and records
// ─────────────────────────────────────────────────────────────────────────────

/// A command of a record as a path event: `Ev { tick, key: "pen_160_100",
/// action: "cmd" }` (the words joined by `_`, so the compact node form keeps
/// one token).
pub fn ev_of(tick: i32, cmd: &[String]) -> Ev {
    Ev {
        tick,
        key: cmd.join("_"),
        action: "press".into(),
    }
}

pub fn cmd_of(e: &Ev) -> String {
    e.key.replace('_', " ")
}

/// The events of a `--record` file (`palm-playthrough`), frames shifted by
/// `base`.
pub fn record_events(play: &Value, base: i32) -> Vec<Ev> {
    play["events"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|e| {
            let t = e["tick"].as_i64()? as i32;
            let cmd: Vec<String> = e["cmd"]
                .as_array()?
                .iter()
                .filter_map(|w| w.as_str().map(String::from))
                .collect();
            Some(ev_of(t + base, &cmd))
        })
        .collect()
}

/// The boot script without its end (`quit` and what follows), and the frame
/// it ends at (its last `until-frame`, where `quit` stood).
pub fn boot_lines(text: &str) -> (Vec<String>, u64) {
    let mut out = vec![];
    let mut end = 0u64;
    let mut t = 0u64;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let w: Vec<&str> = line.split_whitespace().collect();
        match w[0] {
            "quit" | "exit" => {
                end = t;
                break;
            }
            "until-frame" => t = w.get(1).and_then(|x| x.parse().ok()).unwrap_or(t),
            "wait-frames" => t += w.get(1).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0),
            _ => {}
        }
        out.push(line.to_string());
        end = t;
    }
    (out, end)
}

/// Path events (frames from the root session) as script lines.
pub fn path_lines(ev: &[Ev], base: u64) -> Vec<String> {
    let mut out = vec![];
    for e in ev {
        out.push(format!("until-frame {}", e.tick as u64 + base));
        out.push(cmd_of(e));
    }
    out
}

/// A cold-start script: the boot, the path from the root, the end.
pub fn etalon_script(boot: &[String], boot_end: u64, ev: &[Ev], end: u64, title: &str) -> String {
    let mut s = vec![
        t!("# EDGE original: {title}", "# Оригинал EDGE: {title}"),
        t!(
            "# Script written by the Brighella player (brighella autoplay, palm mode): the boot",
            "# Сценарий записан автоигроком Brighella (brighella autoplay, режим palm): загрузка"
        ),
        t!(
            "# (the etalon's script) and the path found; frames are exact, a replay matches bit for bit.",
            "# (сценарий эталона) и найденный путь; кадры точные, повтор совпадает бит в бит."
        ),
        String::new(),
    ];
    s.extend(boot.iter().cloned());
    s.push(format!("until-frame {boot_end}"));
    s.extend(path_lines(ev, boot_end));
    s.push(format!("until-frame {}", boot_end + end));
    s.push("quit".into());
    s.join("\n") + "\n"
}

// ─────────────────────────────────────────────────────────────────────────────
// A branch
// ─────────────────────────────────────────────────────────────────────────────

/// Where a branch starts and how long it plays.
struct BranchJob {
    i: usize,
    /// A session file, or the root session with a prefix script.
    session: PathBuf,
    prefix: Vec<String>,
    /// The frame (from the root) the branch starts playing at.
    fork: u64,
    /// Frames of the session start (from the root): 0 for the root.
    base: u64,
    carry: Carry,
    actions: u32,
    seed: u64,
    dir: PathBuf,
}

/// A new state a branch saved.
#[derive(Clone, Debug)]
struct Found {
    tick: u64,
    values: Vec<i64>,
    session: PathBuf,
    why: String,
}

struct BranchOut {
    i: usize,
    found: Vec<Found>,
    /// The branch's own events (from the root), from `fork` on.
    events: Vec<Ev>,
    frames: u64,
    log: Vec<String>,
    error: Option<String>,
}

struct Ctx<'a> {
    cfg: &'a PalmCfg,
    runner: Vec<String>,
    spec: &'a CellSpec,
    names: &'a Names,
    moves: &'a Moves,
    avoid: &'a [cells::Expr],
    /// key → score of the archive at the round's start.
    known: &'a HashMap<String, f64>,
}

fn cp_argv(ctx: &Ctx, extra: &[String]) -> Vec<String> {
    let mut a: Vec<String> = ctx.runner.clone();
    a.push(expand(&ctx.cfg.cp_uarm).to_string_lossy().into_owned());
    a.extend([
        "--deterministic".into(),
        "--headless".into(),
        "--mips".into(),
        ctx.cfg.mips.to_string(),
    ]);
    a.extend(extra.iter().cloned());
    a
}

fn why_new(before: Option<&[i64]>, now: &[i64], names: &Names) -> String {
    let Some(b) = before else {
        return "branch start".into();
    };
    let mut w = vec![];
    let g = |v: &[i64], n: &str| {
        names
            .find(n)
            .ok()
            .and_then(|i| v.get(i).copied())
            .unwrap_or(0)
    };
    if g(now, "map") != g(b, "map") {
        w.push(format!("map {}", g(now, "map")));
    }
    if g(now, "level") > g(b, "level") {
        w.push(format!("level {}", g(now, "level")));
    }
    if g(now, "kills") > g(b, "kills") {
        w.push(format!("victory ({} total)", g(now, "kills")));
    }
    for q in 0..QUEST_SLOTS {
        let (a, c) = (g(b, &format!("Q[{q}]")), g(now, &format!("Q[{q}]")));
        if a != c {
            w.push(if c == 255 {
                format!("quest {q} done")
            } else if a == 0 {
                format!("quest {q} taken (stage {c})")
            } else {
                format!("quest {q}: stage {c}")
            });
        }
    }
    if g(now, "gear") > g(b, "gear") {
        w.push(format!("items {}", g(now, "gear")));
    }
    if w.is_empty() {
        format!("tile ({}, {})", g(now, "x"), g(now, "y"))
    } else {
        w.join(", ")
    }
}

fn run_branch(ctx: &Ctx, job: BranchJob) -> BranchOut {
    let mut out = BranchOut {
        i: job.i,
        found: vec![],
        events: vec![],
        frames: 0,
        log: vec![],
        error: None,
    };
    let r = branch_inner(ctx, &job, &mut out);
    if let Err(e) = r {
        out.error = Some(e);
    }
    out
}

fn branch_inner(ctx: &Ctx, job: &BranchJob, out: &mut BranchOut) -> Result<(), String> {
    let _ = std::fs::remove_dir_all(&job.dir);
    std::fs::create_dir_all(&job.dir).map_err(|e| e.to_string())?;
    let rec = job.dir.join("record.json");
    let mut extra = vec!["--record".into(), rec.to_string_lossy().into_owned()];
    if !job.prefix.is_empty() {
        let s = job.dir.join("prefix.script");
        let mut text = job.prefix.join("\n");
        text.push_str(&format!(
            "\nuntil-frame {}\necho READY\n",
            job.fork - job.base
        ));
        std::fs::write(&s, text).map_err(|e| e.to_string())?;
        extra.extend(["--script".into(), s.to_string_lossy().into_owned()]);
    }
    extra.push(job.session.to_string_lossy().into_owned());
    let argv = cp_argv(ctx, &extra);
    let wall = Duration::from_secs(ctx.cfg.branch_wall_s);
    let mut m = Machine::spawn(
        &argv,
        &expand(&ctx.cfg.project),
        &job.dir.join("cp-uarm.log"),
    )?;
    m.started()?;
    let t0 = Instant::now();
    if !job.prefix.is_empty() {
        m.expect("READY", Duration::from_secs(3600), |l| {
            l.ends_with("] READY").then_some(())
        })?;
    }
    let f0 = m.sync()?;
    if !job.prefix.is_empty() && f0 + job.base > job.fork + 30 {
        return Err(format!(
            "the start came late: frame {} (from the root) instead of {}",
            f0 + job.base,
            job.fork
        ));
    }
    let mut rng = Rng(job.seed);
    let mut carry = job.carry;
    let mut look = m.look()?;
    if !look.in_game() {
        return Err(format!(
            "not in the game at the start (map {}, hero `{}`)",
            look.map, look.name
        ));
    }
    let mut prev_vals = values(&look, &carry);
    let mut last_hp = look.hp;
    let mut mine: HashMap<String, f64> = HashMap::new();
    for k in 0..job.actions {
        if t0.elapsed() > wall || super::service::stopping() {
            out.log
                .push(t!("branch: time limit", "ветка: предел времени"));
            break;
        }
        let hurt = (k > 0 && look.hp < last_hp) || (k == 0 && look.hp < look.max_hp);
        last_hp = look.hp;
        let before = look.clone();
        let what = play_action(&mut m, &look, ctx.moves, &mut rng, hurt)?;
        look = m.look()?;
        if look.map != before.map && look.in_game() {
            // a new map: its loading screen waits for DONE
            m.wait(200)?;
            m.tap(DONE_BUTTON, 90)?;
            look = m.look()?;
        }
        carry_step(&mut carry, Some(&before), &look);
        let v = values(&look, &carry);
        let foe = look
            .npcs
            .iter()
            .filter(|n| n.3 > 0)
            .map(|n| ((n.1 - look.x).abs().max((n.2 - look.y).abs()), n.3))
            .min();
        out.log.push(t!(
            "[{}] {what} → map {} ({}, {}) hp {}{}",
            "[{}] {what} → карта {} ({}, {}) hp {}{}",
            m.frame + job.base,
            look.map,
            look.x,
            look.y,
            look.hp,
            foe.map(|(d, hp)| t!(
                ", nearest creature: {d} tiles, hp {hp}",
                ", ближайшее существо: {d} кл., hp {hp}"
            ))
            .unwrap_or_default()
        ));
        if !look.in_game() {
            out.log.push(t!(
                "branch: not in the game (a menu or another screen)",
                "ветка: не в игре (меню/другой экран)"
            ));
            continue;
        }
        let cell = ctx.spec.cell(&v, "");
        let avoided = ctx.avoid.iter().any(|e| e.scalar(&v) != 0);
        let old = mine.get(&cell.key).or(ctx.known.get(&cell.key)).copied();
        let finale = ctx.spec.is_finale(&v);
        if !avoided && (old.is_none_or(|s| cell.score > s) || finale) {
            let p = job.dir.join(format!("s{k}.session"));
            let at = m.save_session(&p)?;
            mine.insert(cell.key.clone(), cell.score);
            out.found.push(Found {
                tick: at + job.base,
                values: v.clone(),
                session: p,
                why: why_new(Some(&prev_vals), &v, ctx.names),
            });
        }
        prev_vals = v;
        if look.hp == 0 || finale {
            break;
        }
    }
    out.frames = m.sync()? + job.base - job.fork;
    m.quit()?;
    let play: Value = serde_json::from_str(
        &std::fs::read_to_string(&rec).map_err(|e| format!("{}: {e}", rec.display()))?,
    )
    .map_err(|e| e.to_string())?;
    out.events = record_events(&play, job.base as i32)
        .into_iter()
        .filter(|e| e.tick as u64 >= job.fork)
        .collect();
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// The game: root, rounds, turn
// ─────────────────────────────────────────────────────────────────────────────

pub struct PalmGame {
    pub game: Game,
    pub cfg: PalmCfg,
    pub work: PathBuf,
    pub names: Names,
    pub spec: CellSpec,
    pub st: State,
    pub paths: Paths,
    pub runner: Vec<String>,
    pub boot: Vec<String>,
    pub boot_end: u64,
    /// key → why the cell was new (for the report).
    pub why: BTreeMap<String, String>,
}

fn sessions_dir(work: &Path) -> PathBuf {
    work.join("sessions")
}

pub fn session_of(work: &Path, c: &CellRec) -> PathBuf {
    sessions_dir(work).join(format!("n{}-t{}.session", c.node.unwrap_or(0), c.tick))
}

pub fn root_session(work: &Path) -> PathBuf {
    sessions_dir(work).join("root.session")
}

fn cell_spec(game: &Game, names: &Names) -> Result<CellSpec, String> {
    let p = |e: &String| cells::parse(e, names);
    Ok(CellSpec {
        fields: game.cells.fields.iter().map(p).collect::<Result<_, _>>()?,
        score: game
            .cells
            .score
            .iter()
            .map(|s| cells::parse(&s.expr, names).map(|e| (e, s.weight)))
            .collect::<Result<_, _>>()?,
        thumb_div: 0,
        finale: game.cells.finale.as_ref().map(p).transpose()?,
    })
}

pub fn open(game: &Game, queue: &Queue) -> Result<PalmGame, String> {
    let cfg = game.palm.clone().ok_or("[palm] is missing")?;
    let work = expand(&game.work);
    std::fs::create_dir_all(sessions_dir(&work)).map_err(|e| e.to_string())?;
    let names = Names::new(value_names());
    let spec = cell_spec(game, &names)?;
    let boot_path = expand(&cfg.project).join(&cfg.boot);
    let (boot, boot_end) = boot_lines(
        &std::fs::read_to_string(&boot_path)
            .map_err(|e| format!("{}: {e}", boot_path.display()))?,
    );
    let st = State::load(&work.join("state.json")).unwrap_or_else(|| State {
        game: game.name.clone(),
        names: names.list.clone(),
        ..Default::default()
    });
    let paths = Paths::open(&work.join("nodes.jsonl"));
    // milestones are stored in English; an older why.json has Russian ones
    let why: BTreeMap<String, String> = std::fs::read_to_string(work.join("why.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<BTreeMap<String, String>>(&t).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|(k, w)| (k, super::lang::to_en(&w)))
        .collect();
    Ok(PalmGame {
        game: game.clone(),
        cfg,
        work,
        names,
        spec,
        st,
        paths,
        runner: queue
            .tools
            .runner
            .iter()
            .map(|r| expand(r).to_string_lossy().into_owned())
            .collect(),
        boot,
        boot_end,
        why,
    })
}

impl PalmGame {
    fn ctx<'a>(
        &'a self,
        moves: &'a Moves,
        avoid: &'a [cells::Expr],
        known: &'a HashMap<String, f64>,
    ) -> Ctx<'a> {
        Ctx {
            cfg: &self.cfg,
            runner: self.runner.clone(),
            spec: &self.spec,
            names: &self.names,
            moves,
            avoid,
            known,
        }
    }

    /// The root session: the boot script from a cold start, saved at its end.
    pub fn ensure_root(&mut self) -> Result<(), String> {
        let root = root_session(&self.work);
        if root.exists() {
            return Ok(());
        }
        let dir = self.work.join("boot");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let s = dir.join("boot.script");
        let tmp = dir.join("root.session");
        let mut text = self.boot.join("\n");
        text.push_str(&format!(
            "\nuntil-frame {}\nsave-session {}\necho READY\n",
            self.boot_end,
            tmp.display()
        ));
        std::fs::write(&s, text).map_err(|e| e.to_string())?;
        let ctx_moves = Moves {
            actions: vec![],
            macros: vec![],
            targets: vec![],
        };
        let known = HashMap::new();
        let ctx = self.ctx(&ctx_moves, &[], &known);
        let argv = cp_argv(
            &ctx,
            &[
                "--ram-size".into(),
                "32".into(),
                "--script".into(),
                s.to_string_lossy().into_owned(),
                expand(&self.cfg.nor).to_string_lossy().into_owned(),
                "--nand".into(),
                expand(&self.cfg.nand).to_string_lossy().into_owned(),
            ],
        );
        println!(
            "autoplay: {}: the root — boot script to frame {} from a cold start …",
            self.game.name, self.boot_end
        );
        let mut m = Machine::spawn(&argv, &expand(&self.cfg.project), &dir.join("cp-uarm.log"))?;
        m.started()?;
        m.expect("READY", Duration::from_secs(7200), |l| {
            l.ends_with("] READY").then_some(())
        })?;
        let mut look = m.look()?;
        m.quit()?;
        if !look.in_game() {
            return Err(format!(
                "the boot script does not end in the game (map {}, hero `{}`)",
                look.map, look.name
            ));
        }
        std::fs::rename(&tmp, &root).map_err(|e| e.to_string())?;
        let mut c = Carry::default();
        carry_step(&mut c, None, &look);
        look.npcs.clear();
        let v = values(&look, &c);
        let cell = self.spec.cell(&v, "");
        let node = self.paths.add(None, 0, &[]);
        self.st.root_node = Some(node);
        self.st.root_tick = 0;
        let rec = CellRec {
            key: cell.key.clone(),
            node: Some(node),
            tick: 0,
            score: cell.score,
            fields: cell.fields,
            values: v,
            frame: String::new(),
            chosen: 0,
            seen: 0,
            found_round: 0,
            cov_new: 0,
            broken: false,
        };
        std::fs::copy(&root, session_of(&self.work, &rec)).map_err(|e| e.to_string())?;
        self.st.best_score = rec.score;
        self.st.best_key = Some(rec.key.clone());
        self.why
            .insert(rec.key.clone(), "root: end of the load script".into());
        self.st.cells.insert(rec.key.clone(), rec);
        self.st.last_new_unix = now_unix();
        self.save()
    }

    pub fn save(&self) -> Result<(), String> {
        self.st.save(&self.work.join("state.json"))?;
        std::fs::write(
            self.work.join("why.json"),
            serde_json::to_string_pretty(&self.why).unwrap_or_default(),
        )
        .map_err(|e| e.to_string())
    }

    /// A branch's start at cell `c`: its session, or the root with the path.
    fn start_of(&self, c: &CellRec) -> (PathBuf, Vec<String>, u64) {
        let s = session_of(&self.work, c);
        if s.exists() {
            return (s, vec![], c.tick as u64);
        }
        let ev = self.paths.events(c.node, c.tick);
        (root_session(&self.work), path_lines(&ev, 0), 0)
    }

    /// One round: up to `parallel` branches from one chosen cell.
    pub fn round(&mut self, hints: &CompiledHints) -> Result<explore::RoundResult, String> {
        let mut rng = self
            .st
            .rng
            .clone()
            .unwrap_or(Rng(self.game.search.seed ^ 0x9a1d));
        let mut avoid = hints.avoid.clone();
        if let Ok(e) = cells::parse("dead", &self.names) {
            avoid.push(e);
        }
        let ch = CompiledHints {
            prefer: hints.prefer.clone(),
            avoid: avoid.clone(),
            macros: hints.macros.clone(),
            raw: hints.raw.clone(),
            errors: vec![],
        };
        let chosen = explore::choose(
            &self.st,
            &mut rng,
            self.game.search.frontier,
            self.game.search.frontier_band,
            &ch,
            false,
        )
        .cloned()
        .ok_or("no cell to go on from")?;
        let moves = moves_of(&self.game, hints);
        let known: HashMap<String, f64> = self
            .st
            .cells
            .iter()
            .map(|(k, c)| (k.clone(), c.score))
            .collect();
        let (session, prefix, base) = self.start_of(&chosen);
        let par = self.cfg.parallel.clamp(1, 2);
        let jobs: Vec<BranchJob> = (0..par)
            .map(|i| BranchJob {
                i,
                session: session.clone(),
                prefix: prefix.clone(),
                fork: chosen.tick as u64,
                base,
                carry: Carry::from_values(&chosen.values),
                actions: rng
                    .range(self.cfg.actions[0] as i32, self.cfg.actions[1] as i32)
                    .max(1) as u32,
                seed: rng.next(),
                dir: self.work.join("run").join(format!("b{i}")),
            })
            .collect();
        self.st.rng = Some(rng);
        let t0 = Instant::now();
        let outs: Vec<BranchOut> = {
            let ctx = self.ctx(&moves, &avoid, &known);
            std::thread::scope(|s| {
                let hs: Vec<_> = jobs
                    .into_iter()
                    .map(|j| {
                        let ctx = &ctx;
                        s.spawn(move || run_branch(ctx, j))
                    })
                    .collect();
                hs.into_iter().filter_map(|h| h.join().ok()).collect()
            })
        };
        let mut rr = explore::RoundResult {
            secs: t0.elapsed().as_secs_f64(),
            ..Default::default()
        };
        self.st.rounds += 1;
        self.st.secs += rr.secs;
        if let Some(c) = self.st.cells.get_mut(&chosen.key) {
            c.chosen += 1;
        }
        let how = if prefix.is_empty() {
            t!("snapshot", "снимок")
        } else {
            t!("path replayed from the root", "повтор пути от корня")
        };
        let mut log = vec![t!(
            "round {}: from cell {} (frame {}, {})",
            "раунд {}: из ячейки {} (кадр {}, {})",
            self.st.rounds,
            chosen.key,
            chosen.tick,
            how
        )];
        for o in outs {
            self.st.branches += 1;
            self.st.ticks_run += o.frames;
            log.push(t!(
                "  branch {}: {} frames",
                "  ветка {}: {} кадров",
                o.i,
                o.frames
            ));
            log.extend(o.log.iter().map(|l| format!("    {l}")));
            if let Some(e) = &o.error {
                log.push(t!("    ERROR: {e}", "    ОШИБКА: {e}"));
                rr.prefix_failed = Some(e.clone());
                if e.contains("came late") || e.contains("not in the game at the start") {
                    if let Some(c) = self.st.cells.get_mut(&chosen.key) {
                        c.broken = true;
                        self.st.broken += 1;
                    }
                }
                continue;
            }
            if o.found.is_empty() {
                continue;
            }
            let node = self.paths.add(chosen.node, chosen.tick, &o.events);
            for f in o.found {
                let cell = self.spec.cell(&f.values, "");
                let better = match self.st.cells.get(&cell.key) {
                    None => true,
                    Some(old) => cell.score > old.score || old.broken,
                };
                let finale = self.spec.is_finale(&f.values);
                if !better && !finale {
                    let _ = std::fs::remove_file(&f.session);
                    if let Some(old) = self.st.cells.get_mut(&cell.key) {
                        old.seen += 1;
                    }
                    continue;
                }
                let is_new = !self.st.cells.contains_key(&cell.key);
                let (chosen_n, seen_n, found) = self
                    .st
                    .cells
                    .get(&cell.key)
                    .map(|o| (o.chosen, o.seen, o.found_round))
                    .unwrap_or((0, 0, self.st.rounds));
                let mut key = cell.key.clone();
                if finale && self.st.finale.is_none() {
                    key = format!("FINALE|{}", cell.key);
                    self.st.finale = Some(key.clone());
                    rr.finale = true;
                }
                let rec = CellRec {
                    key: key.clone(),
                    node: Some(node),
                    tick: f.tick as i32,
                    score: cell.score,
                    fields: cell.fields.clone(),
                    values: f.values.clone(),
                    frame: String::new(),
                    chosen: chosen_n,
                    seen: seen_n,
                    found_round: found,
                    cov_new: 0,
                    broken: false,
                };
                if let Some(old) = self.st.cells.get(&key) {
                    let _ = std::fs::remove_file(session_of(&self.work, old));
                }
                let dst = session_of(&self.work, &rec);
                if std::fs::rename(&f.session, &dst).is_err() {
                    let _ = std::fs::copy(&f.session, &dst);
                    let _ = std::fs::remove_file(&f.session);
                }
                if is_new {
                    rr.new_cells += 1;
                    self.st.last_new_round = self.st.rounds;
                    self.st.last_new_unix = now_unix();
                    log.push(format!("    НОВАЯ ячейка {key}: {}", f.why));
                    self.why.insert(key.clone(), f.why.clone());
                } else {
                    rr.better += 1;
                }
                if rec.score > self.st.best_score || self.st.best_key.is_none() {
                    self.st.best_score = rec.score;
                    self.st.best_key = Some(key.clone());
                }
                self.st.cells.insert(key, rec);
            }
        }
        // what is left of the branches' sessions
        for i in 0..par {
            let d = self.work.join("run").join(format!("b{i}"));
            if let Ok(rd) = std::fs::read_dir(&d) {
                for e in rd.flatten() {
                    if e.path().extension().is_some_and(|x| x == "session") {
                        let _ = std::fs::remove_file(e.path());
                    }
                }
            }
        }
        self.evict();
        if self.st.rounds % 5 == 0 || rr.new_cells > 0 {
            self.st
                .history
                .push((self.st.rounds, self.st.cells.len(), self.st.best_score, 0));
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.work.join("rounds.log"))
            .map_err(|e| e.to_string())?;
        let _ = writeln!(f, "{}", log.join("\n"));
        self.save()?;
        Ok(rr)
    }

    /// Keeps the session files of the `sessions_keep` best cells.
    fn evict(&mut self) {
        let mut have: Vec<&CellRec> = self
            .st
            .cells
            .values()
            .filter(|c| session_of(&self.work, c).exists())
            .collect();
        if have.len() <= self.cfg.sessions_keep {
            return;
        }
        have.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(b.found_round.cmp(&a.found_round))
        });
        for c in have.iter().skip(self.cfg.sessions_keep) {
            if Some(&c.key) != self.st.finale.as_ref() && c.node != self.st.root_node {
                let _ = std::fs::remove_file(session_of(&self.work, c));
            }
        }
    }
}

/// `brighella autoplay run` for a palm game.
pub fn turn(game: &Game, queue: &Queue, budget: Duration, max_rounds: u64) -> Result<Turn, String> {
    let mut g = open(game, queue)?;
    let _lock = lock_work(&g.work)?;
    g.ensure_root()?;
    let rep = super::service::reports_dir(queue, game);
    let mut tr = Turn {
        status: super::lang::status_searching(),
        ..Default::default()
    };
    let t0 = Instant::now();
    let mut last_report = Instant::now();
    let mut rounds = 0;
    while t0.elapsed() < budget && rounds < max_rounds && !super::service::stopping() {
        if queue.service.mains_only && !super::service::on_mains() {
            tr.status = t!(
                "stopped: the laptop is on battery",
                "остановлен: ноутбук от батареи"
            );
            break;
        }
        let hints = explore::load_hints(&g.game, &g.names);
        let r = g.round(&hints)?;
        rounds += 1;
        tr.turn_new_cells += r.new_cells;
        println!(
            "autoplay: {} round {} cells {} best {:.0} (+{} new, {:.0}s){}",
            game.name,
            g.st.rounds,
            g.st.cells.len(),
            g.st.best_score,
            r.new_cells,
            r.secs,
            r.prefix_failed
                .as_ref()
                .map(|e| format!(" — {e}"))
                .unwrap_or_default()
        );
        if last_report.elapsed() > Duration::from_secs(300) {
            tr.turn_secs = t0.elapsed().as_secs_f64();
            tr.turn_rounds = rounds;
            write_reports(&g, &rep, &tr)?;
            last_report = Instant::now();
        }
        if r.finale {
            tr.status = t!("FINALE FOUND", "ФИНАЛ НАЙДЕН");
            break;
        }
    }
    if super::service::stopping() {
        tr.status = t!("stopped (signal)", "остановлен (сигнал)");
    } else if tr.status == super::lang::status_searching() {
        tr.status = t!(
            "turn over (budget {} min)",
            "заход окончен (бюджет {} мин)",
            budget.as_secs() / 60
        );
    }
    tr.turn_secs = t0.elapsed().as_secs_f64();
    tr.turn_rounds = rounds;
    tr.stuck_minutes = now_unix().saturating_sub(g.st.last_new_unix) / 60;
    tr.chapters = etalon_lines(&g);
    write_reports(&g, &rep, &tr)?;
    Ok(tr)
}

/// One player per work folder (the service and a run by hand must not play
/// the same archive at once): an exclusive `flock` on `work/lock`, held
/// while the returned file lives.
pub fn lock_work(work: &Path) -> Result<std::fs::File, String> {
    let f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(work.join("lock"))
        .map_err(|e| e.to_string())?;
    // SAFETY: flock on an open descriptor.
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!(
            "{} is being played by another process (work/lock)",
            work.display()
        ));
    }
    Ok(f)
}

fn etalon_lines(g: &PalmGame) -> Vec<String> {
    std::fs::read_to_string(g.work.join("etalons.log"))
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect()
}

fn write_reports(g: &PalmGame, rep: &Path, tr: &Turn) -> Result<(), String> {
    let hints = explore::load_hints(&g.game, &g.names);
    report::write_progress(rep, &g.game, &g.st, &g.names, &hints, &[], tr)?;
    // the milestones: why each cell was new, in the order found
    let mut ms: Vec<(&CellRec, &String)> =
        g.st.cells
            .values()
            .filter_map(|c| g.why.get(&c.key).map(|w| (c, w)))
            .filter(|(_, w)| !w.starts_with("tile"))
            .collect();
    ms.sort_by_key(|(c, _)| (c.found_round, c.tick));
    let mut md = t!(
        "# Milestones of the player (EDGE, the original in cp-uarm)\n\n",
        "# Вехи автоигрока (EDGE, оригинал в cp-uarm)\n\n"
    );
    md.push_str(&t!(
        "| round | frame from the root | what is new | score | cell |\n|---|---|---|---|---|\n",
        "| раунд | кадр от корня | что нового | счёт | ячейка |\n|---|---|---|---|---|\n"
    ));
    for (c, w) in &ms {
        md.push_str(&format!(
            "| {} | {} | {} | {:.0} | `{}` |\n",
            c.found_round,
            c.tick,
            super::lang::show(w),
            c.score,
            c.key
        ));
    }
    let maps: Vec<i64> = {
        let mut m: Vec<i64> = g.st.cells.values().map(|c| c.values[ix("map")]).collect();
        m.sort();
        m.dedup();
        m
    };
    md.push_str(&t!(
        "\nMaps visited: {maps:?}\n",
        "\nКарты, где побывал: {maps:?}\n"
    ));
    let el = etalon_lines(g);
    if !el.is_empty() {
        md.push_str(&t!("\n## Etalons\n\n", "\n## Эталоны\n\n"));
        for l in el {
            md.push_str(&format!("- {l}\n"));
        }
    }
    std::fs::write(rep.join(super::lang::milestones_md()), md).map_err(|e| e.to_string())
}

// ─────────────────────────────────────────────────────────────────────────────
// Etalons
// ─────────────────────────────────────────────────────────────────────────────

/// The cell `which` names: `best`, `finale`, a key, or `new:N` (the N-th
/// milestone: a cell whose `why` is not just a tile).
pub fn pick_cell(g: &PalmGame, which: &str) -> Result<CellRec, String> {
    let key = match which {
        "best" => g.st.best_key.clone(),
        "finale" => g.st.finale.clone(),
        k => Some(k.to_string()),
    }
    .ok_or(format!("no `{which}` cell yet"))?;
    g.st.cells
        .get(&key)
        .cloned()
        .ok_or(format!("no cell `{key}`"))
}

/// Writes the path of cell `c` as an etalon NAME (cold start), records it
/// with `autoplay palm-record`, checks its end against the cell and two
/// replays; a line for the report.
/// The line for the report, and whether the end matched and the replay agreed.
pub fn make_etalon(
    g: &PalmGame,
    c: &CellRec,
    name: &str,
    title: &str,
) -> Result<(String, bool), String> {
    let dir = expand(&g.cfg.etalons);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let ev = g.paths.events(c.node, c.tick);
    let end = c.tick as u64 + 60;
    let script = dir.join(format!("{name}.script"));
    std::fs::write(&script, etalon_script(&g.boot, g.boot_end, &ev, end, title))
        .map_err(|e| e.to_string())?;
    let project = expand(&g.cfg.project);
    let out = dir.join(format!("{name}.json"));
    let argv = palm_tool(
        g,
        &[
            "palm-record".into(),
            script.to_string_lossy().into_owned(),
            "-o".into(),
            out.to_string_lossy().into_owned(),
        ],
    )?;
    let env: [(&str, String); 0] = [];
    let code = super::sh::run_logged(
        &argv,
        Some(&project),
        &env,
        &dir.join(format!("{name}.autoplay-record.log")),
        Duration::from_secs(14400),
    );
    if code != Some(0) {
        return Err(format!("record: exit {code:?}"));
    }
    // the end of the cold run against the cell
    let tl = crate::palm::read_timeline(&dir.join(format!("{name}.timeline.jsonl")))?;
    let last = tl
        .iter()
        .rev()
        .find(|r| r.get("hero").is_some())
        .ok_or("the timeline has no hero")?;
    let want = (c.values[ix("map")], c.values[ix("x")], c.values[ix("y")]);
    let got = (
        last["map_id"].as_i64().unwrap_or(-1),
        last["hero"]["tile_x"].as_i64().unwrap_or(-1),
        last["hero"]["tile_y"].as_i64().unwrap_or(-1),
    );
    let mut quests_ok = true;
    for q in 0..QUEST_SLOTS {
        let w = c.values[SCALARS.len() + q];
        let gq = last["quests"][q.to_string()].as_i64().unwrap_or(0);
        if w != gq {
            quests_ok = false;
        }
    }
    let end_ok =
        want.0 == got.0 && quests_ok && (want.1 - got.1).abs() <= 1 && (want.2 - got.2).abs() <= 1;
    let state = if end_ok {
        t!("the end matches the cell", "конец совпал с ячейкой")
    } else {
        let quests = if quests_ok {
            t!("the same", "те же")
        } else {
            t!("different", "другие")
        };
        t!(
            "WRONG END: cell map/tile {want:?}, cold run {got:?}, quests {}",
            "КОНЕЦ НЕ ТОТ: ячейка карта/клетка {want:?}, холодный прогон {got:?}, квесты {}",
            quests
        )
    };
    // two replays agree with the record and with each other
    let argv = palm_tool(
        g,
        &[
            "palm-replay".into(),
            out.to_string_lossy().into_owned(),
            "--times".into(),
            "2".into(),
        ],
    )?;
    let rlog = dir.join(format!("{name}.autoplay-replay.log"));
    let code = super::sh::run_logged(
        &argv,
        Some(&project),
        &env,
        &rlog,
        Duration::from_secs(14400),
    );
    let replay = std::fs::read_to_string(&rlog).unwrap_or_default();
    // the replay script's own verdict line
    let replay_ok = code == Some(0) && replay.contains("ИТОГ: совпало");
    let det = if replay_ok {
        t!("deterministic 2 of 2", "детерминизм 2 из 2")
    } else {
        t!(
            "REPLAY DIVERGES (exit {code:?}, see {})",
            "ПОВТОР РАСХОДИТСЯ (exit {code:?}, см. {})",
            rlog.display()
        )
    };
    let frames = read_ticks(&out);
    let line = t!(
        "{name}: {title} — {frames} frames, {} path events; {state}; {det} ({})",
        "{name}: {title} — {frames} кадров, {} событий пути; {state}; {det} ({})",
        ev.len(),
        out.display()
    );
    Ok((line, end_ok && replay_ok))
}

/// The command of a playthrough tool of this Brighella (`autoplay palm-…`,
/// `palm_record.rs`) for the game's machine, behind the queue's runner.
fn palm_tool(g: &PalmGame, args: &[String]) -> Result<Vec<String>, String> {
    let exe = std::env::current_exe().map_err(|e| format!("brighella: {e}"))?;
    let mut argv = g.runner.clone();
    argv.push(exe.to_string_lossy().into_owned());
    argv.push("autoplay".into());
    argv.extend(args.iter().cloned());
    for (k, v) in [
        ("--project", expand(&g.cfg.project)),
        ("--cp-uarm", expand(&g.cfg.cp_uarm)),
        ("--nor", expand(&g.cfg.nor)),
        ("--nand", expand(&g.cfg.nand)),
    ] {
        argv.push(k.into());
        argv.push(v.to_string_lossy().into_owned());
    }
    argv.push("--mips".into());
    argv.push(g.cfg.mips.to_string());
    Ok(argv)
}

fn read_ticks(p: &Path) -> u64 {
    std::fs::read_to_string(p)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["ticks"].as_u64())
        .unwrap_or(0)
}

/// The milestones worth an etalon: the first cell of each new map, quest
/// stage, level and victory — the shortest of each kind.
pub fn milestones(g: &PalmGame) -> Vec<(String, CellRec)> {
    let hints = explore::load_hints(&g.game, &g.names);
    let mut best: BTreeMap<String, CellRec> = BTreeMap::new();
    for c in g.st.cells.values() {
        let Some(w) = g.why.get(&c.key) else { continue };
        // a state the hints avoid (the hero dead, the game started over) is no milestone
        if c.broken
            || c.values.get(ix("dead")).copied().unwrap_or(0) != 0
            || hints.avoid.iter().any(|e| e.scalar(&c.values) != 0)
        {
            continue;
        }
        for part in w.split(", ") {
            let kind = if part.starts_with("map ") {
                part.to_string()
            } else if part.starts_with("quest ") {
                part.split(" (").next().unwrap_or(part).to_string()
            } else if part.starts_with("level ") {
                part.to_string()
            } else if part.starts_with("victory") {
                "victory".to_string()
            } else {
                continue;
            };
            let take = best.get(&kind).is_none_or(|o| c.tick < o.tick);
            if take {
                best.insert(kind, c.clone());
            }
        }
    }
    best.into_iter().collect()
}

/// `brighella autoplay export GAME.toml [--cell KEY|best|finale|milestones]
/// [--max N]` for a palm game.
pub fn export_cli(game: &Game, queue: &Queue, which: &str, max: usize) -> Result<i32, String> {
    let g = open(game, queue)?;
    let _lock = lock_work(&g.work)?;
    let list: Vec<(String, CellRec)> = if which == "milestones" {
        milestones(&g)
    } else {
        vec![(which.to_string(), pick_cell(&g, which)?)]
    };
    let mut bad = 0;
    for (n, (kind, c)) in list.into_iter().take(max).enumerate() {
        let title = super::lang::show(g.why.get(&c.key).unwrap_or(&kind));
        let name = format!("autoplay_{:02}_{}", n + 1, slug(&kind));
        match make_etalon(&g, &c, &name, &title) {
            Ok((line, ok)) => {
                println!("{line}");
                if !ok {
                    bad += 1;
                }
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(g.work.join("etalons.log"))
                    .map_err(|e| e.to_string())?;
                let _ = writeln!(f, "{line}");
            }
            Err(e) => {
                println!(
                    "{}",
                    t!("{name}: not recorded: {e}", "{name}: не записан: {e}")
                );
                bad += 1;
            }
        }
    }
    Ok(if bad == 0 { 0 } else { 3 })
}

/// `brighella autoplay edge-check GAME.toml`: the port (`[palm] port_bin`)
/// against the etalons the player wrote (`brighella edge-check`); its exit
/// code (3: a divergence — expected beyond what the port has).
pub fn edge_check_cli(game: &Game, _queue: &Queue, out: Option<&str>) -> Result<i32, String> {
    let cfg = game.palm.clone().ok_or("[palm] is missing")?;
    let bin = cfg.port_bin.clone().ok_or("[palm] port_bin is needed")?;
    let dir = expand(&cfg.etalons);
    let out = out
        .map(expand)
        .unwrap_or_else(|| expand(&game.work).join("edge-check"));
    let args: Vec<String> = vec![
        "--etalons".into(),
        dir.to_string_lossy().into_owned(),
        "--port-bin".into(),
        expand(&bin).to_string_lossy().into_owned(),
        "-o".into(),
        out.to_string_lossy().into_owned(),
    ];
    Ok(crate::palm::main(&args))
}

/// A file name from a milestone ("map 3" → "map3", "quest 2 taken" → "quest2_taken").
pub fn slug(kind: &str) -> String {
    let s = super::lang::to_en(kind)
        .replace("map ", "map")
        .replace("quest ", "quest")
        .replace("level ", "level")
        .replace(" done", "_done")
        .replace(" taken", "_taken")
        .replace(": stage ", "_stage");
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn globals() -> Vec<u8> {
        let mut g = vec![0u8; GLOBALS as usize];
        let at = |neg: u32| (GLOBALS - neg) as usize;
        let h = at(HERO);
        g[h + 6] = 10;
        g[h + 7] = 9;
        g[h + 8] = 12;
        g[h + 0x30] = 0;
        g[h + 0x31] = 50;
        g[h + 0x36] = 1;
        g[h + 0x14..h + 0x1a].copy_from_slice(b"Zodiax");
        g[at(MAP) + 1] = 3;
        g[at(QUESTS) + 2] = 1;
        g[at(QUESTS) + 11] = 0xff;
        g[at(VARS) + 5] = 7;
        // camera tile (10, 10), shift (0, -14)
        g[at(CAMERA) + 1] = 10;
        g[at(CAMERA) + 3] = 10;
        g[at(CAMERA) + 10] = 0xff;
        g[at(CAMERA) + 11] = 0xf2;
        g[at(GEAR_HDR) + 5] = 2;
        g
    }

    #[test]
    fn the_globals_are_decoded() {
        let l = decode_globals(&globals()).unwrap();
        assert_eq!(
            (l.map, l.x, l.y, l.hp, l.gold, l.level),
            (3, 10, 9, 12, 50, 1)
        );
        assert_eq!(l.name, "Zodiax");
        assert_eq!(l.quests[2], 1);
        assert_eq!(l.quests[11], 255);
        assert_eq!((l.vars, l.gear), (1, 2));
        assert_eq!(l.cam, [10, 10, 0, -14]);
        assert!(l.in_game());
        // the projection of etalon_macro.py
        assert_eq!(l.tile_point(10, 10), (160, 132));
        assert_eq!(l.tile_point(11, 10), (200, 160));
        assert_eq!(l.tile_point(10, 9), (200, 104));
    }

    #[test]
    fn values_name_every_quest_and_the_carried_counts() {
        let mut l = decode_globals(&globals()).unwrap();
        l.npcs = vec![(0x100, 11, 9, 5), (0x200, 12, 9, 0)];
        let mut c = Carry::default();
        carry_step(&mut c, None, &l);
        let mut l2 = l.clone();
        l2.npcs[0].3 = 0;
        carry_step(&mut c, Some(&l), &l2);
        assert_eq!(c.kills, 1);
        let v = values(&l2, &c);
        let names = Names::new(value_names());
        let e = |t: &str| cells::parse(t, &names).unwrap().scalar(&v);
        assert_eq!(e("map"), 3);
        assert_eq!(e("kills"), 1);
        assert_eq!(e("maps_seen"), 1);
        assert_eq!(e("bits: seen_lo"), 1);
        assert_eq!(e("Q[11] == 255"), 1);
        assert_eq!(e("nz: Q[0..96]"), 2);
        assert_eq!(e("npcs"), 0);
        assert_eq!(Carry::from_values(&v), c);
        assert_eq!(
            why_new(Some(&values(&l, &Carry::default())), &v, &names),
            "victory (1 total)"
        );
    }

    #[test]
    fn records_and_scripts_round_trip() {
        let play = json!({"events": [
            {"tick": 5, "cmd": ["pen", "160", "100"]},
            {"tick": 9, "cmd": ["pen", "up"]},
            {"tick": 30, "cmd": ["key", "up", "down"]}]});
        let ev = record_events(&play, 100);
        assert_eq!(ev[0].tick, 105);
        assert_eq!(cmd_of(&ev[0]), "pen 160 100");
        // the compact node form keeps a command as one token
        let c = explore::ev_compact(&ev[2]);
        assert_eq!(explore::ev_parse(&c).unwrap(), ev[2]);
        let (boot, end) = boot_lines(
            "# x\nuntil-frame 700\ntap 17 350\nwait-frames 50\nquit\nuntil-frame 9999\n",
        );
        assert_eq!(
            boot,
            vec!["until-frame 700", "tap 17 350", "wait-frames 50"]
        );
        assert_eq!(end, 750);
        let s = etalon_script(&boot, end, &ev[..2], 200, "проба");
        assert!(s.contains("until-frame 750\nuntil-frame 855\npen 160 100\nuntil-frame 859\npen up\nuntil-frame 950\nquit\n"));
    }

    #[test]
    fn macros_of_the_hints() {
        assert_eq!(
            parse_macro("tap 287 282; wait 90; answer 2; walk 18 7; done").unwrap(),
            vec![
                Step::Tap(287, 282, 60),
                Step::Wait(90),
                Step::Answer(2),
                Step::Walk(18, 7),
                Step::Done
            ]
        );
        assert!(parse_macro("fly 1 2").is_err());
        let h = super::super::config::parse_hints(
            "приём 2: tap 287 282; wait 90\nидти 3: 3 24 18\ntarget: 9 1\n",
        );
        assert_eq!(h.macros.len(), 1);
        assert_eq!(h.targets, vec![(3.0, [3, 24, 18])]);
        assert_eq!(h.bad.len(), 1);
    }

    #[test]
    fn toward_picks_the_farthest_tile_on_the_screen() {
        let l = decode_globals(&globals()).unwrap();
        // (10,9) → (30,9): the far tiles are off the screen
        let p = toward(&l, 30, 9).unwrap();
        assert!(Look::on_screen(p));
        assert!(p.0 > l.tile_point(11, 9).0);
        assert_eq!(slug("квест 2 выполнен"), "quest2_done");
        assert_eq!(slug("карта 3"), "map3");
    }
}
