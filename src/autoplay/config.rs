//! The files a person writes for the automatic player (outside git):
//!
//! * the **queue** `~/.config/brighella/autoplay-queue.toml`: the tools, the
//!   service's limits, and the games in order;
//! * a **game file** per game (`[[game]] config = …`): the jar, the port,
//!   where to start, which probe values make a cell and the score, the end of
//!   the game, the keys the search presses;
//! * a **hints file** per game: plain lines a person (or another agent) adds
//!   while the player runs — goals to prefer, states to avoid, key macros,
//!   notes. Read again at every round.

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub use crate::j2me::expand;

/// `autoplay-queue.toml`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Queue {
    #[serde(default)]
    pub tools: Tools,
    #[serde(default)]
    pub service: ServiceOpts,
    #[serde(default, rename = "game")]
    pub games: Vec<QueueEntry>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tools {
    /// `arlecchino` (check-chapters, names-observe).
    #[serde(default = "d_arlecchino")]
    pub arlecchino: String,
    /// midp-rt.jar (lib/asm-*.jar next to it).
    #[serde(default)]
    pub midp_rt: Option<String>,
    /// The `jrt` crate with the explore hooks.
    #[serde(default)]
    pub jrt: Option<String>,
    #[serde(default = "d_cargo_target")]
    pub cargo_target: String,
    /// What every heavy step is run through (the build queue and its slice).
    #[serde(default = "d_runner")]
    pub runner: Vec<String>,
    #[serde(default = "d_java")]
    pub java: String,
}

impl Default for Tools {
    fn default() -> Self {
        Tools {
            arlecchino: d_arlecchino(),
            midp_rt: None,
            jrt: None,
            cargo_target: d_cargo_target(),
            runner: d_runner(),
            java: d_java(),
        }
    }
}

fn d_arlecchino() -> String {
    "arlecchino".into()
}
fn d_cargo_target() -> String {
    "~/build/autoplay/target-ports".into()
}
fn d_runner() -> Vec<String> {
    vec!["~/.local/bin/heavy-run".into()]
}
fn d_java() -> String {
    "java".into()
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceOpts {
    /// One turn of a game, minutes; then the next game of the queue.
    #[serde(default = "d_turn")]
    pub turn_minutes: u64,
    /// No new cell for this long: the game is stuck; its next turn gets
    /// `stuck_budget_factor` × the budget.
    #[serde(default = "d_stuck")]
    pub stuck_minutes: u64,
    #[serde(default = "d_factor")]
    pub stuck_budget_factor: f64,
    /// Run only on mains power (laptops).
    #[serde(default = "yes")]
    pub mains_only: bool,
    /// Where the readable reports go: `<reports>/<game>/PROGRESS.md`.
    #[serde(default = "d_reports")]
    pub reports: String,
    /// The language of the reports and statuses: "en" (default) or "ru".
    #[serde(default = "d_language")]
    pub language: String,
}

impl Default for ServiceOpts {
    fn default() -> Self {
        ServiceOpts {
            turn_minutes: d_turn(),
            stuck_minutes: d_stuck(),
            stuck_budget_factor: d_factor(),
            mains_only: true,
            reports: d_reports(),
            language: d_language(),
        }
    }
}

fn d_turn() -> u64 {
    60
}
fn d_stuck() -> u64 {
    120
}
fn d_factor() -> f64 {
    2.0
}
fn yes() -> bool {
    true
}
fn d_language() -> String {
    "en".into()
}
fn d_reports() -> String {
    "~/.local/share/brighella/autoplay".into()
}

/// A game of the queue: its file, or a name with the reason it is skipped.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueEntry {
    #[serde(default)]
    pub config: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// Not played (e.g. "no port yet"); reported as such.
    #[serde(default)]
    pub skip: Option<String>,
}

impl Queue {
    pub fn load(path: &Path) -> Result<Queue, String> {
        let t = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let q: Queue = toml::from_str(&t).map_err(|e| format!("{}: {e}", path.display()))?;
        super::lang::set(&q.service.language);
        Ok(q)
    }
}

pub fn default_queue() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| expand("~/.config"));
    base.join("brighella/autoplay-queue.toml")
}

/// A game file.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Game {
    pub name: String,
    pub jar: String,
    /// `port` (Go-Explore on the explore build of the port) or `original`
    /// (on the original in midp-rt, slower).
    #[serde(default = "d_mode")]
    pub mode: String,
    /// The crate `port-rust` wrote (mode `port`).
    #[serde(default)]
    pub port_crate: Option<String>,
    /// A chapter folder (`p1.json`, `p1.end-rms/`, …) the player goes on
    /// from: its last chapter's end stores are where the search starts. Empty:
    /// from the first start of the game, with no stores.
    #[serde(default)]
    pub start: Option<String>,
    /// The playthrough whose header (screen, locale, idle ticks) a new chapter
    /// takes when there is no `start` (default: the jar's own, 240×320, en-US).
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default = "d_screen")]
    pub screen: [i32; 2],
    /// Where the player keeps its state (archive, chapters, runs).
    pub work: String,
    /// midp-rt.jar for this game (default: `[tools] midp_rt`).
    #[serde(default)]
    pub midp_rt: Option<String>,
    /// The hints file.
    #[serde(default)]
    pub hints: Option<String>,
    /// What the player optimises for: `finale` (the end of the game) or
    /// `coverage` (code of the port never run before).
    #[serde(default = "d_goal")]
    pub goal: String,
    #[serde(default)]
    pub search: Search,
    #[serde(default)]
    pub cells: CellsCfg,
    #[serde(default, rename = "action")]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub boot: Option<Boot>,
    /// Mode `palm`: the emulator of a Palm OS game (see `palm.rs`).
    #[serde(default)]
    pub palm: Option<super::palm::PalmCfg>,
}

fn d_mode() -> String {
    "port".into()
}
fn d_goal() -> String {
    "finale".into()
}
fn d_screen() -> [i32; 2] {
    [240, 320]
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Search {
    /// Branches forked from one chosen cell.
    #[serde(default = "d_branches")]
    pub branches: usize,
    /// The length of a branch, ticks (from … to).
    #[serde(default = "d_branch_ticks")]
    pub branch_ticks: [i32; 2],
    /// A sample (a possible new cell) every N ticks of a branch.
    #[serde(default = "d_sample")]
    pub sample_every: i32,
    /// Share of rounds that choose among the cells with the best score.
    #[serde(default = "d_frontier")]
    pub frontier: f64,
    /// The score band below the best that still counts as the frontier.
    #[serde(default = "d_band")]
    pub frontier_band: f64,
    /// Chance that the next action repeats the last one.
    #[serde(default = "d_sticky")]
    pub sticky: f64,
    /// Ticks between two actions (from … to).
    #[serde(default = "d_gap")]
    pub gap: [i32; 2],
    /// A wall-time limit of one branch, ms.
    #[serde(default = "d_wall")]
    pub branch_wall_ms: u64,
    /// The seed of the player's own random choices (the game has none).
    #[serde(default)]
    pub seed: u64,
}

impl Default for Search {
    fn default() -> Self {
        Search {
            branches: d_branches(),
            branch_ticks: d_branch_ticks(),
            sample_every: d_sample(),
            frontier: d_frontier(),
            frontier_band: d_band(),
            sticky: d_sticky(),
            gap: d_gap(),
            branch_wall_ms: d_wall(),
            seed: 0,
        }
    }
}

fn d_branches() -> usize {
    16
}
fn d_branch_ticks() -> [i32; 2] {
    [100, 400]
}
fn d_sample() -> i32 {
    10
}
fn d_frontier() -> f64 {
    0.6
}
fn d_band() -> f64 {
    0.0
}
fn d_sticky() -> f64 {
    0.7
}
fn d_gap() -> [i32; 2] {
    [2, 8]
}
fn d_wall() -> u64 {
    120_000
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CellsCfg {
    /// Expressions (see `cells.rs`) whose values make a cell's key.
    #[serde(default)]
    pub fields: Vec<String>,
    #[serde(default)]
    pub score: Vec<ScoreTerm>,
    /// The coarse screen in the key too: brightness levels (0: not used).
    #[serde(default)]
    pub thumb_levels: u32,
    /// An expression that is non-zero at the end of the game.
    #[serde(default)]
    pub finale: Option<String>,
    /// Named readable values for the report (`name = expression`).
    #[serde(default)]
    pub show: Vec<[String; 2]>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScoreTerm {
    pub expr: String,
    #[serde(default = "one")]
    pub weight: f64,
}

fn one() -> f64 {
    1.0
}

/// One kind of action of the search: one of `keys`, held `hold` ticks.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub keys: Vec<String>,
    #[serde(default = "d_hold")]
    pub hold: [i32; 2],
    #[serde(default = "one")]
    pub weight: f64,
}

fn d_hold() -> [i32; 2] {
    [2, 2]
}

/// How a chapter's start (the title screen) reaches the game: keys in the
/// key text form (`F w40 D F …`), or `chapter:N:TICK` — the keys of the start
/// folder's chapter N before tick TICK (what the person pressed to load).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Boot {
    pub keys: String,
}

impl Game {
    pub fn load(path: &Path) -> Result<Game, String> {
        let t = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let g: Game = toml::from_str(&t).map_err(|e| format!("{}: {e}", path.display()))?;
        if g.mode != "port" && g.mode != "original" && g.mode != "palm" {
            return Err(format!(
                "{}: mode must be \"port\", \"original\" or \"palm\"",
                path.display()
            ));
        }
        if g.mode == "palm" {
            match &g.palm {
                None => return Err(format!("{}: mode \"palm\" needs [palm]", path.display())),
                Some(p) if p.legacy_python.is_some() => {
                    return Err(format!(
                        "{}: [palm] python is gone: Brighella records and replays the \
                         playthroughs itself (`brighella autoplay palm-record`), \
                         edge-port's playthrough.py is not used; remove the line",
                        path.display()
                    ))
                }
                Some(_) => {}
            }
            for a in &g.actions {
                for k in &a.keys {
                    if !super::palm::ACTION_NAMES.contains(&k.as_str()) {
                        return Err(format!(
                            "{}: unknown palm action `{k}` (one of {})",
                            path.display(),
                            super::palm::ACTION_NAMES.join(", ")
                        ));
                    }
                }
            }
            return Ok(g);
        }
        if g.goal != "finale" && g.goal != "coverage" {
            return Err(format!(
                "{}: goal must be \"finale\" or \"coverage\"",
                path.display()
            ));
        }
        if g.mode == "port" && g.port_crate.is_none() {
            return Err(format!(
                "{}: mode \"port\" needs port_crate",
                path.display()
            ));
        }
        if g.actions.is_empty() {
            return Err(format!("{}: no [[action]]", path.display()));
        }
        Ok(g)
    }
}

/// A key event of a playthrough: tick, key name, press or release.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
pub struct Ev {
    pub tick: i32,
    pub key: String,
    pub action: String,
}

/// The key names a script may use.
pub const KEY_NAMES: [&str; 20] = [
    "UP",
    "DOWN",
    "LEFT",
    "RIGHT",
    "FIRE",
    "SOFT_LEFT",
    "SOFT_RIGHT",
    "STAR",
    "POUND",
    "CLEAR",
    "NUM0",
    "NUM1",
    "NUM2",
    "NUM3",
    "NUM4",
    "NUM5",
    "NUM6",
    "NUM7",
    "NUM8",
    "NUM9",
];

pub fn key_name(tok: &str) -> Option<String> {
    let k = tok.to_uppercase();
    let k = match k.as_str() {
        "L" => "LEFT".to_string(),
        "R" => "RIGHT".to_string(),
        "U" => "UP".to_string(),
        "D" => "DOWN".to_string(),
        "F" => "FIRE".to_string(),
        "SL" => "SOFT_LEFT".to_string(),
        "SR" => "SOFT_RIGHT".to_string(),
        d if d.len() == 1 && d.chars().all(|c| c.is_ascii_digit()) => format!("NUM{d}"),
        _ => k,
    };
    KEY_NAMES.contains(&k.as_str()).then_some(k)
}

/// The key text form (as Arlecchino's `drive.py`): `KEY` (held `hold`
/// ticks, then `gap` ticks), `KEY:h`, `KEY*n`, `KEY:h*n`, `wN` (wait),
/// `gap=N`, `hold=N`, `#` comments. Events from tick `t0`; returns them and
/// the tick after the last one.
pub fn parse_keys(text: &str, t0: i32) -> Result<(Vec<Ev>, i32), String> {
    let (mut t, mut hold, mut gap) = (t0, 2, 6);
    let mut ev = vec![];
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("");
        for tok in line.split_whitespace() {
            if let Some(n) = tok.strip_prefix("gap=") {
                gap = n.parse().map_err(|_| format!("bad `{tok}`"))?;
                continue;
            }
            if let Some(n) = tok.strip_prefix("hold=") {
                hold = n.parse().map_err(|_| format!("bad `{tok}`"))?;
                continue;
            }
            if let Some(n) = tok
                .strip_prefix('w')
                .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
            {
                t += n.parse::<i32>().unwrap_or(0);
                continue;
            }
            let (tok, n) = match tok.split_once('*') {
                Some((k, n)) => (k, n.parse::<i32>().map_err(|_| format!("bad `{tok}`"))?),
                None => (tok, 1),
            };
            let (k, h) = match tok.split_once(':') {
                Some((k, h)) => (k, h.parse::<i32>().map_err(|_| format!("bad `{tok}`"))?),
                None => (tok, hold),
            };
            let key = key_name(k).ok_or(format!("unknown key `{k}`"))?;
            for _ in 0..n {
                ev.push(Ev {
                    tick: t,
                    key: key.clone(),
                    action: "press".into(),
                });
                ev.push(Ev {
                    tick: t + h,
                    key: key.clone(),
                    action: "release".into(),
                });
                t += h + gap;
            }
        }
    }
    Ok((ev, t))
}

/// The hints file, read again at every round.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Hints {
    /// Cells where the expression is larger are chosen more often (× weight).
    pub prefer: Vec<(String, f64)>,
    /// Cells where the expression is non-zero are never chosen.
    pub avoid: Vec<String>,
    /// Extra actions: (weight, key text).
    pub macros: Vec<(f64, String)>,
    pub notes: Vec<String>,
    /// Mode `palm`: tiles to walk to, (weight, map, x, y).
    pub targets: Vec<(f64, [i64; 3])>,
    /// Lines that could not be read (reported, never fatal).
    pub bad: Vec<String>,
}

/// Lines (English or Russian keywords):
///
/// ```text
/// prefer: EXPR [xW]      / предпочитать: …   choose cells where EXPR is larger
/// avoid: EXPR            / избегать: …       never choose cells where EXPR ≠ 0
/// macro W: KEYS          / приём W: …        an extra action (key text), weight W
/// note: TEXT             / заметка: …        goes into the report
/// target W: MAP X Y        / идти W: …         (palm) walk to tile X Y when on map MAP
/// # …                                        a comment
/// ```
///
/// A macro is a J2ME key text, or (mode `palm`) steps of the Palm player
/// separated by `;` (`tap X Y`, `wait N`, `answer N`, `done`, `walk X Y`, …).
pub fn parse_hints(text: &str) -> Hints {
    let mut h = Hints::default();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((head, body)) = line.split_once(':') else {
            h.bad.push(raw.to_string());
            continue;
        };
        let body = body.trim().to_string();
        let mut words = head.split_whitespace();
        let kw = words.next().unwrap_or("").to_lowercase();
        let arg = words.next();
        match kw.as_str() {
            "prefer" | "предпочитать" | "цель" | "goal" => {
                let (e, w) = match body.rsplit_once(" x") {
                    Some((e, w)) if w.parse::<f64>().is_ok() => {
                        (e.trim().to_string(), w.parse().unwrap())
                    }
                    _ => (body, 1.0),
                };
                h.prefer.push((e, w));
            }
            "avoid" | "избегать" => h.avoid.push(body),
            "macro" | "приём" | "прием" => {
                let w = arg.and_then(|a| a.parse::<f64>().ok()).unwrap_or(1.0);
                match parse_keys(&body, 0) {
                    Ok(_) => h.macros.push((w, body)),
                    Err(_) if super::palm::parse_macro(&body).is_ok() => h.macros.push((w, body)),
                    Err(_) => h.bad.push(raw.to_string()),
                }
            }
            "target" | "идти" => {
                let w = arg.and_then(|a| a.parse::<f64>().ok()).unwrap_or(1.0);
                let n: Vec<i64> = body
                    .split_whitespace()
                    .filter_map(|x| x.parse().ok())
                    .collect();
                match n.as_slice() {
                    [m, x, y] => h.targets.push((w, [*m, *x, *y])),
                    _ => h.bad.push(raw.to_string()),
                }
            }
            "note" | "заметка" => h.notes.push(body),
            _ => h.bad.push(raw.to_string()),
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_text_form_gives_press_and_release_events() {
        let (ev, end) = parse_keys("w10 F 4:20 gap=2 D*2 # menu", 100).unwrap();
        let t: Vec<(i32, &str, &str)> = ev
            .iter()
            .map(|e| (e.tick, e.key.as_str(), e.action.as_str()))
            .collect();
        assert_eq!(
            t,
            vec![
                (110, "FIRE", "press"),
                (112, "FIRE", "release"),
                (118, "NUM4", "press"),
                (138, "NUM4", "release"),
                (144, "DOWN", "press"),
                (146, "DOWN", "release"),
                (148, "DOWN", "press"),
                (150, "DOWN", "release"),
            ]
        );
        assert_eq!(end, 152);
        assert!(parse_keys("JUMP", 0).is_err());
    }

    #[test]
    fn hints_in_english_and_russian() {
        let h = parse_hints(
            "# подсказки\nprefer: sum: S{0..76:4} & 0xffff x3\nизбегать: O[12] & 0xffff == 0\nприём 2: SL w20 D F\nзаметка: торговец в Хоринисе\nчепуха\n",
        );
        assert_eq!(
            h.prefer,
            vec![("sum: S{0..76:4} & 0xffff".to_string(), 3.0)]
        );
        assert_eq!(h.avoid, vec!["O[12] & 0xffff == 0".to_string()]);
        assert_eq!(h.macros, vec![(2.0, "SL w20 D F".to_string())]);
        assert_eq!(h.notes, vec!["торговец в Хоринисе".to_string()]);
        assert_eq!(h.bad, vec!["чепуха".to_string()]);
    }

    #[test]
    fn a_game_file_is_read_and_checked() {
        let t = r#"
name = "G"
jar = "/g.jar"
port_crate = "/port"
work = "/w"
[cells]
fields = ["SCREEN"]
finale = "S{64} & 0xffff == 2"
[[cells.score]]
expr = "sum: S{0..76:4} & 0xffff"
weight = 100
[[action]]
keys = ["NUM2", "NUM4"]
hold = [3, 30]
"#;
        let d = std::env::temp_dir().join(format!("brighella-autoplay-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("g.toml");
        std::fs::write(&p, t).unwrap();
        let g = Game::load(&p).unwrap();
        assert_eq!(g.mode, "port");
        assert_eq!(g.cells.score[0].weight, 100.0);
        assert_eq!(g.actions[0].hold, [3, 30]);
        assert_eq!(g.search.branches, 16);
        std::fs::write(
            &p,
            t.replace(
                "[[action]]\nkeys = [\"NUM2\", \"NUM4\"]\nhold = [3, 30]\n",
                "",
            ),
        )
        .unwrap();
        assert!(Game::load(&p).unwrap_err().contains("no [[action]]"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_palm_game_file_that_names_a_python_is_refused() {
        let t = r#"
name = "EDGE"
jar = "/e.prc"
mode = "palm"
work = "/w"
[palm]
nor = "/n"
nand = "/d"
project = "/p"
boot = "b.script"
etalons = "/e"
[cells]
fields = ["map"]
[[action]]
keys = ["walk"]
"#;
        let d = std::env::temp_dir().join(format!(
            "brighella-autoplay-palm-cfg-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("edge.toml");
        std::fs::write(&p, t).unwrap();
        assert!(Game::load(&p).is_ok());
        std::fs::write(
            &p,
            t.replace("etalons = ", "python = \"python3\"\netalons = "),
        )
        .unwrap();
        let e = Game::load(&p).unwrap_err();
        assert!(
            e.contains("[palm] python is gone") && e.contains("palm-record"),
            "{e}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
