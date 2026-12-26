//! Scenarios and the safety door of the accessibility robot
//! (`robot.rs`, `docs/scenarios.md`).
//!
//! The robot drives the application window from outside, through the accessibility
//! tree (AT-SPI2). Without a scenario it only does what cannot change
//! anything: section tabs, search fields, search buttons. A scenario is a
//! TOML file (`tools/robot-scenarios/*.toml`) — a list of steps (open a
//! section, press, choose, type, wait, assert, take a screenshot) and the
//! list of the "dangerous" controls it is allowed to press (`allow`): a
//! button whose name looks like install/remove/apply is pressed only when the
//! scenario names it there.
//!
//! Everything that decides lives here, without D-Bus, so it is tested by
//! `cargo test`: the scenario format and its checks, [`action_allowed`],
//! how an element is matched by role and name ([`Target::matches`]), how the
//! element of one card is picked ([`pick`]), when a run is a live one
//! ([`live_gate`]) and what looks like a password window
//! ([`looks_like_password_prompt`]). The binary only talks to the bus.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

use crate::app::app;

/// Words that mark a search control (English and Russian UI).
// i18n-exempt-begin: recognition data, words looked for in the names the window publishes
pub const SEARCH_WORDS: &[&str] = &["search", "find", "поиск", "найти", "искать"];

/// Words that mark a control that changes the system or the profile. A
/// match refuses the action unless the scenario allows the control by name.
pub const DENY_WORDS: &[&str] = &[
    "install",
    "reinstall",
    "remove",
    "uninstall",
    "delete",
    "apply",
    "reset",
    "restore",
    "update",
    "upgrade",
    "enable",
    "disable",
    "download",
    "upload",
    "save",
    "import",
    "export",
    "reboot",
    "log out",
    "logout",
    "clear",
    "set as",
    "switch to",
    "установ",
    "удал",
    "примен",
    "переустанов",
    "сброс",
    "восстанов",
    "обнов",
    "включ",
    "выключ",
    "скача",
    // "Load/upload" as an action: the verb ("Загрузить новые…", "Загрузите
    // части", "загружаем") and the thing being started ("Продолжить
    // загрузку"). Not the bare stem: "загрузки"/"загрузка" are nouns that
    // name things — "Заставка загрузки (Plymouth)" is a section, "Загрузка…"
    // a status line.
    "загрузит",
    "загружа",
    "загрузку",
    "сохран",
    "импорт",
    "экспорт",
    "перезагр",
    "выйти",
    "выход",
    "очист",
    "сделать",
];

/// Buttons that only close a window without doing anything: always allowed
/// in a scenario, even in a window whose title says "Apply theme".
pub const SAFE_EXITS: &[&str] = &[
    "cancel",
    "close",
    "no",
    "back",
    "отмена",
    "закрыть",
    "нет",
    "назад",
];

/// Words of a password prompt (polkit agents, sudo askpass) in window titles
/// and labels. The robot never acts in such a window.
pub const PASSWORD_WORDS: &[&str] = &[
    "polkit",
    "authenticat",
    "authorization",
    "password",
    "passphrase",
    "аутентиф",
    "авториз",
    "пароль",
];
// i18n-exempt-end

/// What the robot wants to do with an element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Intent {
    /// An AT-SPI action by name ("Press", "SetFocus", ...) or a mouse click
    /// on the element (checked as "Press").
    Action,
    /// Replace the text of an editable element.
    SetText,
}

/// What a run may do beyond the safe defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    /// A scenario runs: ordinary buttons (no deny word) may be pressed and
    /// ordinary fields may take text.
    pub scenario: bool,
    /// Controls the scenario allows although their names look dangerous.
    pub allow: Vec<String>,
    /// Live, a step that reads the screen (`ocr = true`) clicks only a line
    /// that is one of these (whole words, as `name` matches a line): the
    /// navigation the scenario needs, nothing that changes the application.
    pub live_allow: Vec<String>,
}

impl Policy {
    /// The rules of a run without a scenario: tabs, search fields, search buttons.
    pub fn safe() -> Policy {
        Policy::default()
    }

    pub fn for_scenario(s: &Scenario) -> Policy {
        Policy {
            scenario: true,
            allow: s.allow.clone(),
            live_allow: s.live_allow.clone(),
        }
    }

    /// Whether `name` is one of the allowed controls: the same text ignoring
    /// case, outer spaces and a trailing ellipsis; an entry ending with `*`
    /// is a prefix ("Apply without*").
    pub fn allows(&self, name: &str) -> bool {
        let core = core_name(name);
        if core.is_empty() {
            return false;
        }
        self.allow.iter().any(|a| {
            let a = a.trim();
            match a.strip_suffix('*') {
                Some(prefix) => core.starts_with(&core_name(prefix)),
                None => same_name(name, a),
            }
        })
    }
}

/// Lower case, no outer spaces, no trailing "…"/"..." — how names are compared.
pub fn normalize(s: &str) -> String {
    let t = s.trim().to_lowercase();
    let t = t.trim_end_matches('…').trim_end_matches("...").trim();
    t.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// [`normalize`] without the symbols around the words: "🎨 Appearance" and
/// "✅ Active" compare as "appearance" and "active" (the window puts icons
/// into its labels).
pub fn core_name(s: &str) -> String {
    let n = normalize(s);
    let t = n.trim_start_matches(|c: char| !c.is_alphanumeric());
    let t = t.trim_end_matches(|c: char| !c.is_alphanumeric() && !")]\"»".contains(c));
    t.trim().to_string()
}

/// Do two names mean the same control? Compared by [`core_name`]; names made
/// only of symbols ("☰") by [`normalize`].
/// Whether `word` stands in `hay` as a whole word: no letter, digit or `_`
/// right before or after it (case-sensitive).
pub fn has_word(hay: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let is_w = |c: char| c.is_alphanumeric() || c == '_';
    let mut from = 0;
    while let Some(i) = hay[from..].find(word) {
        let at = from + i;
        let end = at + word.len();
        let before = hay[..at].chars().next_back().is_some_and(is_w);
        let after = hay[end..].chars().next().is_some_and(is_w);
        if !before && !after {
            return true;
        }
        from = at + hay[at..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

pub fn same_name(a: &str, b: &str) -> bool {
    let (ca, cb) = (core_name(a), core_name(b));
    if ca.is_empty() || cb.is_empty() {
        let (na, nb) = (normalize(a), normalize(b));
        !na.is_empty() && na == nb
    } else {
        ca == cb
    }
}

/// The first deny word that starts a word of `s` ("save" in "Save" or
/// "Save as…", not in "Screensaver"; the Russian entries are stems, so a
/// word start is all they need too).
fn deny_word(s: &str) -> Option<&'static str> {
    let lower = s.to_lowercase();
    DENY_WORDS.iter().copied().find(|w| {
        lower.match_indices(w).any(|(i, _)| {
            lower[..i]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric())
        })
    })
}

fn is_focus(action: &str) -> bool {
    matches!(action, "SetFocus" | "Set Focus")
}

/// Actions that "press" an element: what a scenario's press/choose may use.
const PRESS_ACTIONS: &[&str] = &[
    "Press", "Toggle", "Click", "Activate", "Select", "click", "press", "toggle",
];

/// The single safety door: may this action be performed on this element?
///
/// * `role`, `name` — of the element (`name` is the name plus the
///   description, as the robot reads them);
/// * `context` — the title of the window the element is in when it is not
///   the main window (a dialog), otherwise empty;
/// * `policy` — [`Policy::safe`] without a scenario.
///
/// `Err` carries the reason for the report.
pub fn action_allowed(
    role: &str,
    name: &str,
    context: &str,
    intent: Intent,
    action: &str,
    policy: &Policy,
) -> Result<(), String> {
    if role == "password text" {
        return Err("a password field is never touched".to_string());
    }
    if looks_like_password_prompt(context) {
        return Err(format!(
            "the window \"{context}\" looks like a password prompt: never touched"
        ));
    }
    let allowed_by_name = policy.scenario && policy.allows(name);
    let safe_exit = policy.scenario && SAFE_EXITS.iter().any(|w| same_name(name, w));
    if let Some(w) = deny_word(name) {
        // Section tabs only switch pages; their labels may contain any word.
        let tab_switch = role == "page tab"
            && intent == Intent::Action
            && (is_focus(action) || action == "Press");
        if !tab_switch && !allowed_by_name {
            return Err(if policy.scenario {
                format!(
                    "deny word \"{w}\" in the name, and the scenario does not list it in `allow`"
                )
            } else {
                format!("deny word \"{w}\" in the name")
            });
        }
    }
    // A dialog that says it changes the system: only its exits and the
    // buttons the scenario names are pressed.
    if let Some(w) = deny_word(context) {
        if intent == Intent::Action
            && !is_focus(action)
            && !allowed_by_name
            && !safe_exit
            && policy.scenario
        {
            return Err(format!(
                "the window \"{context}\" changes the system (\"{w}\"): \"{}\" is not in the scenario's `allow`",
                name.trim()
            ));
        }
    }
    let searchy = SEARCH_WORDS.iter().any(|w| name.to_lowercase().contains(w));
    match intent {
        Intent::Action if is_focus(action) => Ok(()),
        // Scrolling only moves the view.
        Intent::Action if role == "scroll bar" && matches!(action, "Increase" | "Decrease") => {
            Ok(())
        }
        Intent::Action if role == "page tab" && action == "Press" => Ok(()),
        Intent::Action
            if matches!(role, "push button" | "button") && action == "Press" && searchy =>
        {
            Ok(())
        }
        Intent::Action if policy.scenario && PRESS_ACTIONS.contains(&action) => Ok(()),
        Intent::SetText if matches!(role, "text" | "entry") && (searchy || policy.scenario) => {
            Ok(())
        }
        Intent::SetText => Err("text goes only into a search field".to_string()),
        Intent::Action => Err(format!(
            "action \"{action}\" for role \"{role}\" is not on the safe list"
        )),
    }
}

/// Whether a window title, application name or label looks like a password
/// prompt (a polkit agent window, an askpass). The robot stops there.
pub fn looks_like_password_prompt(text: &str) -> bool {
    let lower = text.to_lowercase();
    !lower.is_empty() && PASSWORD_WORDS.iter().any(|w| lower.contains(w))
}

// ─────────────────────────────────────────────────────────────────────────────
// Live runs
// ─────────────────────────────────────────────────────────────────────────────

/// The flag a live run must carry besides `--live`.
pub const LIVE_CONFIRM_FLAG: &str = "--i-understand-this-changes-the-desktop";

/// May the run go to the live session? `Ok(false)` — a stand run, `Ok(true)` —
/// live, `Err` — `--live` without what it needs: a scenario (a live run only
/// does what a scenario lists) and the explicit confirmation flag.
pub fn live_gate(live: bool, confirmed: bool, has_scenario: bool) -> Result<bool, String> {
    match (live, confirmed, has_scenario) {
        (false, true, _) => Err(format!("{LIVE_CONFIRM_FLAG} without --live")),
        (false, false, _) => Ok(false),
        (true, _, false) => {
            Err("--live needs --scenario: a live run does only what a scenario lists".to_string())
        }
        (true, false, true) => Err(format!(
            "--live changes the live desktop: add {LIVE_CONFIRM_FLAG}"
        )),
        (true, true, true) => Ok(true),
    }
}

// ── All scenarios in one run (`--all`) ────────────────────────────────────

/// Where `--all` looks for scenarios: `tools/robot-scenarios` in the first
/// of `start` and its parents that has it (the robot runs from anywhere in
/// the tree or a worktree).
pub fn scenario_dir_from(start: &std::path::Path) -> Option<std::path::PathBuf> {
    start
        .ancestors()
        .map(|d| d.join("tools").join("robot-scenarios"))
        .find(|d| d.is_dir())
}

/// The scenario files of a folder, `*.toml` by name (`sub/x.toml` of a
/// folder one level down too), so every run goes in the same order.
pub fn scenario_files(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = names
        .into_iter()
        .filter(|n| {
            let file = n.rsplit('/').next().unwrap_or(n);
            file.ends_with(".toml") && !file.starts_with('.')
        })
        .collect();
    v.sort();
    v
}

/// What one scenario's exit code says, for the `--all` summary.
pub fn outcome_word(code: i32) -> &'static str {
    match code {
        0 => "PASS",
        3 => "FAIL",
        4 => "STOP (password prompt)",
        2 => "BAD SCENARIO",
        1 => "STAND FAILED",
        SKIPPED_CODE => "SKIPPED (not here)",
        // Killed by a signal or an unexpected exit: not a pass either.
        _ => "ABORTED",
    }
}

/// The `--all` summary: one line per scenario (`PASS`/`FAIL`/…, the name,
/// where its report is) and the exit code of the whole run: 0 only when
/// every scenario passed; otherwise the most telling one of them — a bad
/// scenario (2) before a stand that did not start (1) before a password
/// prompt (4) before a failed step (3). There are no scenarios — 2. Every
/// scenario skipped (nothing ran at all) — [`SKIPPED_CODE`]: a run that
/// checked nothing is not a pass.
pub fn all_summary(results: &[(String, i32, String)]) -> (String, i32) {
    all_summary_warned(results, &[])
}

/// The file of a scenario's `--out` folder that lists the warnings of its
/// steps (`log_limit` with `level = "warn"`), one per line; absent — none.
pub const STEP_WARNINGS_FILE: &str = "step-warnings.txt";

/// [`all_summary`] with the number of step warnings of each scenario
/// (`warned[i]` for `results[i]`, missing — 0): a scenario that passed
/// with warnings is `PASS (N warning(s))`, counted on a line of its own;
/// the exit code does not change (a warning is not a failure).
pub fn all_summary_warned(results: &[(String, i32, String)], warned: &[usize]) -> (String, i32) {
    use std::fmt::Write as _;
    let mut out = String::from("== All scenarios ==\n");
    let mut with_warnings = 0;
    for (i, (name, code, report)) in results.iter().enumerate() {
        // pre-review: allow unknown-as-zero — no entry is documented as no warnings (all_summary passes none)
        let w = warned.get(i).copied().unwrap_or(0);
        let word = if *code == 0 && w > 0 {
            with_warnings += 1;
            format!("PASS ({w} warning(s))")
        } else {
            outcome_word(*code).to_string()
        };
        let _ = writeln!(out, "  {word:<22} {name}  ({report})");
    }
    if with_warnings > 0 {
        let _ = writeln!(
            out,
            "  WARNINGS (yellow, not failures): {with_warnings} scenario(s) passed with warnings, see their {STEP_WARNINGS_FILE}"
        );
    }
    let passed = results.iter().filter(|(_, c, _)| *c == 0).count();
    let skipped = results
        .iter()
        .filter(|(_, c, _)| *c == SKIPPED_CODE)
        .count();
    let _ = writeln!(
        out,
        "  passed: {passed} of {}{}",
        results.len(),
        if skipped > 0 {
            format!(", skipped (this machine lacks their stand): {skipped}")
        } else {
            String::new()
        }
    );
    let code = if results.is_empty() {
        2
    } else if skipped == results.len() {
        SKIPPED_CODE
    } else {
        [2, 1, 4]
            .into_iter()
            .find(|w| results.iter().any(|(_, c, _)| c == w))
            .or_else(|| {
                results
                    .iter()
                    .map(|(_, c, _)| *c)
                    .find(|c| *c != 0 && *c != SKIPPED_CODE)
                    .map(|_| 3)
            })
            .unwrap_or(0)
    };
    (out, code)
}

/// Turns the session's accessibility switch back off when dropped, if the run
/// turned it on. It is made the moment the switch is turned on — before the
/// next step of the connection can fail — so every way out of a live run puts
/// the switch back, an early error included. `set` is how the switch is set
/// (the robot calls `org.a11y.Status.IsEnabled` over the session bus).
pub struct SwitchGuard<S: FnMut(bool)> {
    set: S,
    switched_on: bool,
}

impl<S: FnMut(bool)> SwitchGuard<S> {
    /// Did this run turn the switch on (and so will turn it off)?
    pub fn switched_on(&self) -> bool {
        self.switched_on
    }
}

impl<S: FnMut(bool)> Drop for SwitchGuard<S> {
    fn drop(&mut self) {
        if self.switched_on {
            (self.set)(false);
        }
    }
}

/// Turn the switch on for the run unless it `was_on`, then do the rest of the
/// connection (`then`) under the guard: when `then` fails the guard is
/// dropped and the switch goes back off; when it works the guard comes back
/// with its result and is to be kept for the whole run.
pub fn switch_on_for_run<S, T>(
    was_on: bool,
    turn_on: impl FnOnce() -> Result<(), String>,
    set: S,
    then: impl FnOnce() -> Result<T, String>,
) -> Result<(SwitchGuard<S>, T), String>
where
    S: FnMut(bool),
{
    if !was_on {
        turn_on()?;
    }
    let guard = SwitchGuard {
        set,
        switched_on: !was_on,
    };
    let value = then()?;
    Ok((guard, value))
}

// ─────────────────────────────────────────────────────────────────────────────
// Scenario format
// ─────────────────────────────────────────────────────────────────────────────

/// A string or a list of strings in TOML (`name = "A"` or `name = ["A", "B"]`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum OneOrMany {
    #[default]
    None,
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    pub fn list(&self) -> Vec<String> {
        match self {
            OneOrMany::None => Vec::new(),
            OneOrMany::One(s) => vec![s.clone()],
            OneOrMany::Many(v) => v.clone(),
        }
    }
}

/// The file as written. Checked and turned into [`Scenario`] by [`parse`].
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScenario {
    name: String,
    #[serde(default)]
    description: String,
    /// The interface language of the window on the stand (`LANGUAGE`), e.g.
    /// "en": the names in the steps are written in it.
    #[serde(default)]
    language: Option<String>,
    /// Which branch/build the scenario is written for (shown in the report).
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    allow: Vec<String>,
    /// Live, the only texts a step that reads the screen (`ocr = true`) may
    /// click: the navigation of the scenario. Empty: no click by OCR live.
    #[serde(default)]
    live_allow: Vec<String>,
    /// Pause after every action, seconds.
    #[serde(default)]
    settle: Option<f64>,
    /// A screenshot after every step (default: yes).
    #[serde(default)]
    shots: Option<bool>,
    /// Every step that looks for an element in the tree (press, choose,
    /// type, wait, assert) finds it only IN SIGHT, as `visible = true` does;
    /// a step that means to scroll there says `scroll = true`.
    #[serde(default)]
    require_visible: bool,
    #[serde(default)]
    stand: StandConfig,
    #[serde(default, rename = "step")]
    steps: Vec<RawStep>,
}

/// What the stand prepares for this scenario (ignored in a live run).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StandConfig {
    /// Environment of the window on the stand, e.g. `XDG_CURRENT_DESKTOP = "MATE"`.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Paths of the live HOME (`~/...`) shown to the stand window READ-ONLY
    /// at the same place of the stand HOME (bubblewrap bind): the Steam
    /// folder for the Steam sections. Nothing is written through them.
    #[serde(default)]
    pub share: Vec<String>,
    /// Programs of this machine the stand window must not find (`hide =
    /// ["plasmashell"]`): every folder of PATH that holds one is replaced by
    /// a stand folder of links to all its other programs, so the window runs
    /// as on a machine without them — "Plasma is not installed" checked on a
    /// machine with Plasma. Plain names, no slash.
    #[serde(default)]
    pub hide: Vec<String>,
    /// Files written into the stand profile before the window starts
    /// (`[[stand.file]]`): a widget in `~/.config/conky`, an install log.
    #[serde(default, rename = "file")]
    pub files: Vec<StandFile>,
    /// Store items the stand's catalog cache holds (`[[stand.store_item]]`):
    /// the store section shows them without the network.
    #[serde(default, rename = "store_item")]
    pub store_items: Vec<StandStoreItem>,
    /// No network for the window (`bwrap --unshare-net`): the store answers
    /// only from the seeded cache, the run does not depend on the KDE Store.
    #[serde(default)]
    pub offline: bool,
    /// The window is EXPECTED to reach a blocked command (`pkexec` and the
    /// other stubs of the stand): the scenario checks what the window shows
    /// when the privileged step fails (the progress window of a desktop
    /// install). The call is written into the report and the run goes on; see
    /// [`blocked_call_stops`]. A password WINDOW still stops every run.
    #[serde(default)]
    pub expect_blocked: bool,
    /// Programs of the stand (`[[stand.command]]`): put first in the window's
    /// `PATH` and, under bubblewrap, over `/usr/bin/<name>` — a package
    /// manager that answers from a made-up database (a desktop with some of
    /// its packages missing). Only the stand window sees them.
    #[serde(default, rename = "command")]
    pub commands: Vec<StandCommand>,
    /// What a blocked command answers instead of failing
    /// (`[[stand.privileged]]`): the stub runs NOTHING, it prints the canned
    /// `output` and writes it into the log files its arguments name, as the
    /// privileged package step would. See [`blocked_stub_script`].
    #[serde(default, rename = "privileged")]
    pub privileged: Vec<StandPrivileged>,
    /// A desktop on the stand INSTEAD of the Rexon window (`desktop =
    /// "mate"`, [`crate::desktop_stand::DESKTOP_KINDS`]): a compositing window
    /// manager, the file manager's desktop with its icons, and the waywallen
    /// daemon showing [`StandConfig::wallpaper`] through
    /// [`StandConfig::display_client`]. The steps act on the desktop: the
    /// file manager is the application looked into over AT-SPI, `click_at`
    /// clicks the screen. A machine without the desktop's programs skips the
    /// scenario (exit code [`SKIPPED_CODE`]).
    #[serde(default)]
    pub desktop: Option<String>,
    /// Desktop stand: the wallpaper the daemon shows, by its source id (the
    /// Workshop number of a `[[stand.file]]` package under
    /// `~/.steam/steam/steamapps/workshop/content/431960/`).
    #[serde(default)]
    pub wallpaper: Option<String>,
    /// Desktop stand: the application's own wallpaper host shows this page
    /// (a `~/` path of a `[[stand.file]]` in the stand HOME) instead of the
    /// waywallen daemon — a web wallpaper that is not a Wallpaper Engine
    /// package. The host's command line is a fact of the application
    /// ([`crate::app::App::web_page_host`]); its output is the `host` log.
    #[serde(default)]
    pub web_page: Option<String>,
    /// Desktop stand: the display client the daemon starts (a path; default:
    /// `waywallen-x11` next to the daemon). `--display-client` overrides it.
    /// [`crate::desktop_stand::PACKAGED`] (`"packaged"`): as a person has it —
    /// no manifest from the stand and nothing from the live HOME, only what
    /// the installed packages (and Rexon, with [`StandConfig::window`]) give
    /// the daemon; a missing client then FAILS the run instead of skipping it.
    #[serde(default)]
    pub display_client: Option<String>,
    /// Desktop stand: the Rexon window runs on that desktop too (above it,
    /// as a person opens it). The daemon is then started by Rexon itself and
    /// the wallpaper is picked in its interface (steps with `ocr = true`:
    /// the waywallen pages publish nothing to AT-SPI); `wallpaper` is not
    /// applied by the stand. The steps still look into the desktop's
    /// application over AT-SPI; `minimize` hides the Rexon window.
    #[serde(default)]
    pub window: bool,
    /// `[width, height]` of the Rexon window on the stand instead of the whole
    /// stand screen ([`STAND_SCREEN`]): what a maximized window gets on a
    /// smaller screen, e.g. `[1920, 1000]` — 1920×1080 minus a panel and the
    /// title bar. Checked with `do = "fits"`.
    #[serde(default)]
    pub window_size: Option<[u32; 2]>,
    /// The scenario is about one kind of window only ([`WindowKind`]:
    /// `"appimage"` or `"package"`): what only an AppImage does (its first-run
    /// wizard, add-ons it copies into the home) is not checked on a package,
    /// and the other way round. Another kind of `--window` skips the scenario
    /// (exit code [`SKIPPED_CODE`]).
    #[serde(default)]
    pub window_kind: Option<String>,
    /// `[width, height]` of the stand's screen (Xvfb) instead of
    /// [`STAND_SCREEN`]: a laptop's 1366×768, where a dialog taller than the
    /// screen hides its buttons. A window that does not fit is spread over it.
    #[serde(default)]
    pub screen: Option<[u32; 2]>,
    /// A desktop panel's strip at the bottom of the screen, pixels: the stand
    /// sets the screen's free area (`_NET_WORKAREA`) without it, as a panel
    /// does, so the window sees the space a person has. `on_screen` judges
    /// against that area.
    #[serde(default)]
    pub panel: Option<u32>,
    /// A window manager on the stand's screen (`"marco"`): frames, placement
    /// of dialogs over their parent and their moves as on a desktop. A
    /// machine without it skips the scenario (exit code [`SKIPPED_CODE`]).
    /// Not with `panel`: the window manager computes the free area itself.
    /// The environment variable `BRIGHELLA_A11Y_STAND_WM` overrides it.
    #[serde(default)]
    pub window_manager: Option<String>,
    /// The distribution the window believes it runs on: a name of
    /// [`crate::stand_system::DISTROS`] (`debian`, `lmde`, `fedora`…) whose
    /// `os-release` is shown READ-ONLY at `/etc/os-release` and
    /// `/usr/lib/os-release` inside the sandbox. The host's package manager
    /// stays where it is: a scenario that needs `apt-get`/`dpkg` gives them
    /// as `[[stand.command]]` fakes.
    #[serde(default)]
    pub distro: Option<String>,
    /// An `os-release` text of the scenario's own instead of a known
    /// [`StandConfig::distro`] (a release the table lacks).
    #[serde(default)]
    pub os_release: Option<String>,
    /// Files at absolute system paths (`[[stand.system_file]]`), read-only
    /// for the window: `/etc/debian_version`, `/etc/apt/sources.list`.
    #[serde(default, rename = "system_file")]
    pub system_files: Vec<crate::stand_system::SystemFile>,
    /// Locks the stand holds as another program would
    /// (`[[stand.hold_lock]]`): dpkg's `lock-frontend` taken by an update
    /// in the background. See [`crate::stand_system::HoldLock`].
    #[serde(default, rename = "hold_lock")]
    pub hold_locks: Vec<crate::stand_system::HoldLock>,
    /// The toolkit's warnings in the window's output
    /// ([`crate::window_log::WARNING_PATTERNS`]) at the end of the run:
    /// `"fail"` — any not in `warnings_allow` fails the scenario; `"report"`
    /// — they are listed in the report only.
    #[serde(default)]
    pub warnings: Option<String>,
    /// Parts of warning lines that are known and excused (each entry
    /// excuses every line containing it).
    #[serde(default)]
    pub warnings_allow: Vec<String>,
    /// A system tray on the stand: a StatusNotifierWatcher on its session
    /// bus before the window starts, so the window puts its icon there
    /// (`do = "tray"`). See [`crate::tray`].
    #[serde(default)]
    pub tray: bool,
    /// The window publishes nothing to AT-SPI (a toolkit without an
    /// accessibility bridge yet, e.g. a Vulkan UI): the stand waits for its
    /// X window of this `WM_CLASS` (instance or class) instead of the
    /// accessibility tree, and the steps are only those that do not read the
    /// tree ([`X_CLASS_STEPS`]): a property of the window is read with
    /// `stand_run` (`xprop`).
    #[serde(default)]
    pub x_class: Option<String>,
    /// A compositor session INSTEAD of the application window (`session =
    /// "sway-systemd"`, [`crate::session_stand::SESSION_KINDS`]): its own
    /// `systemd --user` manager and session bus, a headless compositor started
    /// the way the kind names, the stand's HOME. Before the session starts
    /// the stand runs the application's [`StandConfig::sync_args`] in the
    /// session's environment (the application writes its autostart files by
    /// its own rules); the steps count what started (`starts`), run the
    /// application (`run`), read notifications and the clipboard.
    #[serde(default)]
    pub session: Option<String>,
    /// Session stand: seconds the session runs before the first step
    /// (default [`crate::session_stand::DEFAULT_SESSION_WAIT_S`]); whole
    /// seconds.
    #[serde(default)]
    pub session_wait: Option<u32>,
    /// Session stand: arguments the application is started with before the
    /// session (empty: not started). Rexon: `["--autostart-sync"]`.
    #[serde(default)]
    pub sync_args: Vec<String>,
    /// Session stand: desktop ids (`rexon` for `~/.config/autostart/rexon.desktop`)
    /// whose PROGRAM is swapped for a beacon after the sync — in the record's
    /// `Exec=` and in the application's managed blocks of the compositor
    /// configs; arguments, guards and units stay as the application wrote
    /// them. The beacon writes down every start (`starts`).
    #[serde(default)]
    pub beacon: Vec<String>,
    /// The stand is a virtual machine (`vm = "lmde"`): the machine described
    /// in `<vms>/lmde/brighella-vm.toml` boots its live session and the
    /// robot runs the scenario inside it ([`crate::vm_stand`]). `--no-vm`
    /// (and `--all` without `--with-vm`) runs the same scenario on this
    /// machine's stand instead; `distro` then shows the window the guest's
    /// `os-release`.
    #[serde(default)]
    pub vm: Option<String>,
    /// `vm_only = true`: the scenario means something only in its machine
    /// (it installs or removes system packages, or needs the guest's
    /// repositories), so `--no-vm` and `--all` without `--with-vm` skip it
    /// instead of running it on this machine's stand.
    #[serde(default)]
    pub vm_only: bool,
    /// What goes into the machine (`[stand.deliver]`): the application as an
    /// AppImage or a package, and the guest files brought back.
    #[serde(default)]
    pub deliver: Option<crate::vm_stand::Deliver>,
    /// Desktop stand: who starts the display client. `"daemon"` (default):
    /// the daemon, as its child — it dies with the daemon. `"stand"`: the
    /// robot starts it as a process of its own (the manifest says `spawn =
    /// "external"`), so it outlives a daemon stopped by `stand_process` — a
    /// client started by the session or by hand, or one whose daemon went
    /// away. Its output is the `client` log.
    #[serde(default)]
    pub display_spawn: Option<String>,
    /// Desktop stand: the desktop's own background, `"#rrggbb"` — a root
    /// pixmap named in `_XROOTPMAP_ID`, as a desktop sets it (a compositing
    /// window manager paints the root black without one). What shows where
    /// no wallpaper window covers the screen.
    #[serde(default)]
    pub background: Option<String>,
    /// Command-line arguments of the window on the stand, e.g. `["-reverse"]`
    /// — Qt lays a window out right to left with it, the way a right-to-left
    /// language does, without that language's translation.
    #[serde(default)]
    pub window_args: Vec<String>,
    /// A slow and unreliable network for the window (`[stand.network]`): its
    /// connections go through a proxy of the stand that holds back and cuts
    /// those to some hosts, as a busy picture server does. See
    /// [`StandNetwork`]. Not with `offline`.
    #[serde(default)]
    pub network: Option<StandNetwork>,
}

/// `[stand.network]`: the stand's proxy between the window and the network.
///
/// Every connection of the window goes through a local proxy
/// (`HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` in its environment, `CONNECT`
/// tunnels). A connection to one of `slow` (a host or a parent domain; empty:
/// every host) waits `delay` seconds before it is opened, and a share of them
/// fails: `drop` — closed before the tunnel opens (a refused or reset
/// connection), `cut` — closed after the first [`NETWORK_CUT_BYTES`] of the
/// answer (a transfer broken half-way). Which connection fails is decided by
/// its number and `seed`, so a run can be repeated.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct StandNetwork {
    #[serde(default)]
    pub slow: Vec<String>,
    #[serde(default)]
    pub delay: f64,
    #[serde(default)]
    pub drop: f64,
    #[serde(default)]
    pub cut: f64,
    #[serde(default)]
    pub seed: u64,
}

// The shares and the wait are checked finite in [`StandNetwork::check`].
impl Eq for StandNetwork {}

/// What the stand's proxy does with one connection ([`StandNetwork::plan`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NetworkFate {
    /// Through, untouched.
    Pass,
    /// Closed before the tunnel opens.
    Drop,
    /// Closed after the first [`NETWORK_CUT_BYTES`] of the answer.
    Cut,
}

/// How much of an answer a `cut` connection lets through: more than a TLS
/// handshake, less than any picture.
pub const NETWORK_CUT_BYTES: usize = 12 * 1024;

impl StandNetwork {
    /// Is `host` one of the slow ones?
    pub fn is_slow(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.slow.is_empty()
            || self.slow.iter().any(|s| {
                let s = s.trim().trim_end_matches('.').to_ascii_lowercase();
                host == s || host.ends_with(&format!(".{s}"))
            })
    }

    /// The wait and the fate of connection number `n` to `host`.
    pub fn plan(&self, host: &str, n: u64) -> (std::time::Duration, NetworkFate) {
        if !self.is_slow(host) {
            return (std::time::Duration::ZERO, NetworkFate::Pass);
        }
        // splitmix64: an even spread from consecutive numbers.
        let mut z = self.seed ^ n.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        let u = (z >> 11) as f64 / (1u64 << 53) as f64;
        let fate = if u < self.drop {
            NetworkFate::Drop
        } else if u < self.drop + self.cut {
            NetworkFate::Cut
        } else {
            NetworkFate::Pass
        };
        (
            std::time::Duration::from_secs_f64(self.delay.max(0.0)),
            fate,
        )
    }

    fn check(&self, offline: bool) -> Result<(), String> {
        if offline {
            return Err("scenario: [stand.network] and offline together: an offline window has no network to slow down".into());
        }
        if !(0.0..=120.0).contains(&self.delay) {
            return Err(format!(
                "scenario: [stand.network] delay = {}: seconds, from 0 up to 120",
                self.delay
            ));
        }
        for (what, v) in [("drop", self.drop), ("cut", self.cut)] {
            if !(0.0..=1.0).contains(&v) {
                return Err(format!(
                    "scenario: [stand.network] {what} = {v}: a share 0…1"
                ));
            }
        }
        if self.drop + self.cut > 1.0 {
            return Err(
                "scenario: [stand.network] drop + cut is more than every connection".into(),
            );
        }
        if let Some(h) = self
            .slow
            .iter()
            .find(|h| h.trim().is_empty() || h.contains(['/', ':', ' ']))
        {
            return Err(format!(
                "scenario: [stand.network] slow: {h:?} is not a host name"
            ));
        }
        Ok(())
    }
}

impl StandConfig {
    /// The stand's screen, `width × height` ([`StandConfig::screen`] or
    /// [`STAND_SCREEN`]).
    pub fn screen_size(&self) -> (u32, u32) {
        self.screen.map(|[w, h]| (w, h)).unwrap_or(STAND_SCREEN)
    }

    /// The screen's free area `(x, y, width, height)`: the screen without
    /// the [`StandConfig::panel`] strip.
    pub fn work_area(&self) -> (i32, i32, i32, i32) {
        let (w, h) = self.screen_size();
        let panel = self.panel.unwrap_or(0).min(h);
        (0, 0, w as i32, (h - panel) as i32)
    }

    /// The `os-release` text the stand shows (`os_release`, else the
    /// `distro`'s), `None`: the machine's own.
    pub fn os_release_text(&self) -> Option<String> {
        self.os_release.clone().or_else(|| {
            self.distro
                .as_deref()
                .and_then(crate::stand_system::os_release_of)
                .map(str::to_string)
        })
    }

    /// Whether the stand changes what the window sees of the system (needs
    /// bubblewrap).
    pub fn changes_system(&self) -> bool {
        self.os_release_text().is_some()
            || !self.system_files.is_empty()
            || !self.hold_locks.is_empty()
    }
}

/// The stand's screen (Xvfb), `width × height`.
pub const STAND_SCREEN: (u32, u32) = (1920, 1200);

/// The exit code of a scenario that did not run because this machine lacks
/// what its stand needs (a desktop stand without MATE): not a failure.
pub const SKIPPED_CODE: i32 = 5;

/// Whether a call of a blocked command (a stub on the stand) stops the run.
///
/// The stub only writes the call down and fails: nothing is installed and no
/// password is asked for. So a scenario that declares the call
/// ([`StandConfig::expect_blocked`]) may watch the window handle that failure.
/// A live run has no stubs: there the real command would ask for a password,
/// and the run stops whatever the scenario says.
pub fn blocked_call_stops(stand: &StandConfig, live: bool) -> bool {
    live || !stand.expect_blocked
}

/// One file of `[[stand.file]]`.
///
/// `path` starts with `~/` (the stand HOME) or with `$XDG_CONFIG_HOME/`,
/// `$XDG_DATA_HOME/`, `$XDG_CACHE_HOME/`, `$XDG_STATE_HOME/` (the stand's own
/// folders: they are not under its HOME). In `text`, `{home}`, `{config}`,
/// `{data}`, `{cache}` and `{state}` become those folders' real paths, so an
/// install log can name the files it lists. `exec = true` makes the file
/// executable (mode 0755): a stub of an outside program the window starts
/// (a Conky Studio that answers `--version` and writes down its arguments).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StandFile {
    pub path: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub exec: bool,
    /// A file of the tree copied byte for byte instead of `text` (a picture,
    /// a video): a path from the root of the tree that holds the scenario,
    /// like a golden picture ([`golden_file`]). The robot makes it absolute
    /// before the stand starts ([`resolve_stand_files`]).
    #[serde(default)]
    pub from: Option<String>,
}

/// One item of `[[stand.store_item]]`: a store card of an Appearance section.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StandStoreItem {
    /// The Appearance section key (`conky`, `gtk`, `icons`…).
    pub section: String,
    /// The store number (content id) of the item.
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub description: String,
    /// The item's store picture: a file of the tree (a path from its root,
    /// like a golden picture), absolute after [`resolve_stand_files`]. The
    /// application puts it where its picture cache would hold the download,
    /// so the card shows it without the network.
    #[serde(default)]
    pub preview: Option<String>,
    /// The item's downloadable file (the file name is the store's), a file of
    /// the tree like `preview`: the application lays it out as a file it
    /// fetched earlier — the stand has no store server to download it from.
    #[serde(default)]
    pub file: Option<String>,
}

/// One program of `[[stand.command]]`: `name` (a plain command name, not
/// one of [`STAND_BLOCKED_COMMANDS`]) and its script `text` (mode 0755).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StandCommand {
    pub name: String,
    pub text: String,
}

/// One answer of `[[stand.privileged]]`: a call of a blocked command whose
/// arguments contain `contains` prints `output` and ends with `exit`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct StandPrivileged {
    pub contains: String,
    #[serde(default)]
    pub output: String,
    #[serde(default)]
    pub exit: i32,
}

/// Commands the stand window may not run: each is replaced by a stub that
/// writes the call down and fails (the polkit agent of the live session
/// would otherwise show a password window on the live screen).
pub const STAND_BLOCKED_COMMANDS: &[&str] = &[
    "pkexec", "sudo", "su", "run0", "doas", "paru", "yay", "pikaur", "trizen", "pamac",
];

/// The stub of the [`STAND_BLOCKED_COMMANDS`]. It writes every call into
/// `blocked_log`. Without an answer that fits it fails (126). An answer
/// (`replies`: the `contains` of a [`StandPrivileged`], the file holding its
/// output, the exit code) is printed and appended to every existing `*.log`
/// file an argument names — a whole argument or one word of a script passed
/// as an argument (`pkexec bash -c '… > /tmp/x.log'`), each file once. The
/// stub never runs what it was given.
pub fn blocked_stub_script(blocked_log: &str, replies: &[(String, String, i32)]) -> String {
    let q = crate::util::shell_quote;
    // Every call with its time (epoch seconds): `called … after_lock` tells
    // a call made while a lock was held from one made after.
    let mut out = format!(
        "#!/bin/sh\nprintf '%s %s %s\\n' \"$(date +%s.%N)\" \"$0\" \"$*\" >> {}\n",
        q(blocked_log)
    );
    if replies.is_empty() {
        out.push_str("echo \"brighella: $0 is blocked on the stand\" >&2\nexit 126\n");
        return out;
    }
    out.push_str("reply=\ncode=126\ncase \"$*\" in\n");
    for (contains, file, code) in replies {
        out.push_str(&format!(
            "  *{}*) reply={}; code={code} ;;\n",
            q(contains),
            q(file)
        ));
    }
    out.push_str(
        "esac\n\
         if [ -z \"$reply\" ]; then\n\
         \x20 echo \"brighella: $0 is blocked on the stand\" >&2\n\
         \x20 exit 126\n\
         fi\n\
         set -f\n\
         seen=' '\n\
         for arg in \"$@\"; do\n\
         \x20 for w in $arg; do\n\
         \x20   case \"$w\" in\n\
         \x20     /*.log)\n\
         \x20       case \"$seen\" in *\" $w \"*) continue ;; esac\n\
         \x20       seen=\"$seen$w \"\n\
         \x20       if [ -f \"$w\" ] && [ -w \"$w\" ]; then cat \"$reply\" >> \"$w\"; fi\n\
         \x20       ;;\n\
         \x20   esac\n\
         \x20 done\n\
         done\n\
         cat \"$reply\"\n\
         exit \"$code\"\n",
    );
    out
}

/// The program a `[[stand.command]]` named `name` is in the stand's PATH: a
/// guard that refuses a nested call of itself (a fake that reaches itself
/// instead of the real program) and otherwise runs the scenario's script
/// `script`.
pub fn stand_command_guard(name: &str, script: &str) -> String {
    let var: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!(
        "#!/bin/sh\n\
         if [ -n \"${{BRIGHELLA_STAND_IN_{var}:-}}\" ]; then\n\
         \x20 echo \"brighella: the stand's {name} called itself\" >&2\n\
         \x20 exit 125\n\
         fi\n\
         BRIGHELLA_STAND_IN_{var}=1\n\
         export BRIGHELLA_STAND_IN_{var}\n\
         exec {} \"$@\"\n",
        crate::util::shell_quote(script)
    )
}

/// The checks of `[[stand.command]]` and `[[stand.privileged]]`.
fn check_stand_fakes(stand: &StandConfig) -> Result<(), String> {
    check_stand_fakes_of(stand, app().own_command_prefix(), app().name())
}

/// [`check_stand_fakes`] for an application whose own programs start with
/// `own` (named `app` in the message).
fn check_stand_fakes_of(stand: &StandConfig, own: Option<&str>, app: &str) -> Result<(), String> {
    for c in &stand.commands {
        let plain = !c.name.is_empty()
            && c.name
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || "-_.+".contains(ch))
            && !c.name.starts_with('.');
        if !plain {
            return Err(format!(
                "scenario: [[stand.command]] name \"{}\" is not a plain command name",
                c.name
            ));
        }
        if STAND_BLOCKED_COMMANDS.contains(&c.name.as_str())
            || own.is_some_and(|own| c.name.starts_with(own))
        {
            return Err(format!(
                "scenario: [[stand.command]] cannot replace \"{}\" (a blocked command or {app}'s own)",
                c.name
            ));
        }
        if !c.text.starts_with("#!") {
            return Err(format!(
                "scenario: [[stand.command]] \"{}\": text must start with #!",
                c.name
            ));
        }
    }
    if !stand.privileged.is_empty() && !stand.expect_blocked {
        return Err(
            "scenario: [[stand.privileged]] needs [stand] expect_blocked = true (the window calls a blocked command)"
                .to_string(),
        );
    }
    for p in &stand.privileged {
        let ok = !p.contains.trim().is_empty()
            && p.contains
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || " -_./:".contains(ch));
        if !ok {
            return Err(format!(
                "scenario: [[stand.privileged]] contains \"{}\": letters, digits, space and -_./: only",
                p.contains
            ));
        }
        if !(0..=255).contains(&p.exit) {
            return Err("scenario: [[stand.privileged]] exit is 0…255".to_string());
        }
    }
    Ok(())
}

/// A `path` of `file`/`desktop_entry`: under `~/` or an XDG root of the
/// window, or absolute; plain; a `*` only in the last part.
fn check_step_path(path: &str) -> Result<(), String> {
    let (dir, _) = path.rsplit_once('/').unwrap_or(("", path));
    if dir.contains('*') {
        return Err(format!("\"{path}\": a * only in the last part"));
    }
    if let Some(rel) = path.strip_prefix('/') {
        return if plain_relative(rel) {
            Ok(())
        } else {
            Err(format!("\"{path}\" is not a plain path"))
        };
    }
    let probe = StandDirs {
        home: "/h".into(),
        config: "/c".into(),
        data: "/d".into(),
        cache: "/k".into(),
        state: "/s".into(),
    };
    probe.resolve(path).map(|_| ()).ok_or_else(|| {
        format!("\"{path}\" is not under ~/, $XDG_{{CONFIG,DATA,CACHE,STATE}}_HOME/ or absolute")
    })
}

/// The checks of `[stand] distro`, `os_release` and `[[stand.system_file]]`.
fn check_stand_system(stand: &StandConfig) -> Result<(), String> {
    use crate::stand_system as ss;
    if let Some(d) = &stand.distro {
        if stand.os_release.is_some() {
            return Err("scenario: [stand] distro or os_release, not both".to_string());
        }
        if ss::os_release_of(d).is_none() {
            return Err(format!(
                "scenario: [stand] distro = \"{d}\" ({})",
                ss::distro_names()
            ));
        }
    }
    if let Some(t) = &stand.os_release {
        if !t.lines().any(|l| l.trim_start().starts_with("ID=")) {
            return Err("scenario: [stand] os_release has no ID= line".to_string());
        }
    }
    let mut seen: Vec<&str> = Vec::new();
    for f in &stand.system_files {
        ss::check_system_path(&f.path)
            .map_err(|e| format!("scenario: [[stand.system_file]] {e}"))?;
        if stand.os_release_text().is_some() && ss::OS_RELEASE_PATHS.contains(&f.path.as_str()) {
            return Err(format!(
                "scenario: [[stand.system_file]] {}: given by [stand] distro/os_release",
                f.path
            ));
        }
        if seen.contains(&f.path.as_str()) {
            return Err(format!("scenario: [[stand.system_file]] {} twice", f.path));
        }
        seen.push(&f.path);
    }
    let mut locked: Vec<&str> = Vec::new();
    for l in &stand.hold_locks {
        ss::check_system_path(&l.path).map_err(|e| format!("scenario: [[stand.hold_lock]] {e}"))?;
        if let Some(k) = &l.kind {
            if ss::LockKind::parse(k).is_none() {
                return Err(format!(
                    "scenario: [[stand.hold_lock]] {}: kind = \"{k}\" (fcntl, flock or file)",
                    l.path
                ));
            }
        }
        if !(1..=3600).contains(&l.seconds) {
            return Err(format!(
                "scenario: [[stand.hold_lock]] {}: seconds is 1…3600",
                l.path
            ));
        }
        if locked.contains(&l.path.as_str())
            || stand.system_files.iter().any(|f| f.path == l.path)
            || ss::OS_RELEASE_PATHS.contains(&l.path.as_str())
        {
            return Err(format!(
                "scenario: [[stand.hold_lock]] {}: the path is given twice",
                l.path
            ));
        }
        locked.push(&l.path);
    }
    match stand.warnings.as_deref() {
        None | Some("fail") | Some("report") => {}
        Some(o) => {
            return Err(format!(
                "scenario: [stand] warnings = \"{o}\" (fail or report)"
            ))
        }
    }
    if stand.warnings_allow.iter().any(|a| a.trim().is_empty()) {
        return Err("scenario: an empty entry in [stand] warnings_allow".to_string());
    }
    if stand.warnings.is_none() && !stand.warnings_allow.is_empty() {
        return Err(
            "scenario: [stand] warnings_allow without warnings = \"fail\" or \"report\""
                .to_string(),
        );
    }
    if stand.vm_only && stand.vm.is_none() {
        return Err(
            "scenario: [stand] vm_only without [stand] vm: no machine to run in".to_string(),
        );
    }
    crate::vm_stand::check_stand(
        stand.vm.as_deref(),
        stand.deliver.as_ref(),
        stand.desktop.as_deref(),
    )
    .map_err(|e| format!("scenario: {e}"))?;
    if stand.desktop.is_some() && stand.changes_system() {
        return Err(
            "scenario: [stand] distro, os_release, system_file and hold_lock are for the application window, not a desktop stand"
                .to_string(),
        );
    }
    Ok(())
}

/// The stand profile's folders, the roots of [`StandFile::path`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandDirs {
    pub home: String,
    pub config: String,
    pub data: String,
    pub cache: String,
    pub state: String,
}

impl StandDirs {
    fn roots(&self) -> [(&'static str, &'static str, &str); 5] {
        [
            ("~/", "{home}", self.home.as_str()),
            ("$XDG_CONFIG_HOME/", "{config}", self.config.as_str()),
            ("$XDG_DATA_HOME/", "{data}", self.data.as_str()),
            ("$XDG_CACHE_HOME/", "{cache}", self.cache.as_str()),
            ("$XDG_STATE_HOME/", "{state}", self.state.as_str()),
        ]
    }

    /// The real path of a [`StandFile::path`] (checked by [`parse`]).
    pub fn resolve(&self, path: &str) -> Option<String> {
        let (dir, rel) = self
            .roots()
            .into_iter()
            .find_map(|(prefix, _, dir)| path.strip_prefix(prefix).map(|rel| (dir, rel)))?;
        plain_relative(rel).then(|| format!("{}/{rel}", dir.trim_end_matches('/')))
    }

    /// The person's own folders: `home` and the XDG base directories as the
    /// environment (`env`) sets them, else the defaults of the XDG spec. A
    /// relative value does not count (the spec says so).
    pub fn live(home: &str, env: impl Fn(&str) -> Option<String>) -> StandDirs {
        let home = home.trim_end_matches('/').to_string();
        let xdg = |k: &str, default: &str| {
            env(k)
                .filter(|v| v.starts_with('/'))
                .map(|v| v.trim_end_matches('/').to_string())
                .unwrap_or_else(|| format!("{home}/{default}"))
        };
        StandDirs {
            config: xdg("XDG_CONFIG_HOME", ".config"),
            data: xdg("XDG_DATA_HOME", ".local/share"),
            cache: xdg("XDG_CACHE_HOME", ".cache"),
            state: xdg("XDG_STATE_HOME", ".local/state"),
            home,
        }
    }

    /// [`StandFile::text`] with the folder placeholders filled in.
    pub fn expand(&self, text: &str) -> String {
        self.fill_with(text, None)
    }

    /// `text` with the folder placeholders and `{app}` (the application's
    /// binary, `app`) filled in: what a session stand does to its
    /// `[[stand.file]]` texts and `run` arguments.
    pub fn fill(&self, text: &str, app: &str) -> String {
        self.fill_with(text, Some(app))
    }

    /// [`StandDirs::fill`] for a `sh -c` command line (`stand_run`): each
    /// placeholder is quoted for the place it stands in. Bare, a value with
    /// a character the shell would read (a space, a quote) goes in single
    /// quotes, so `{app} --page settings` runs the binary whatever its path;
    /// inside the command's own quotes (`cat "{home}/a file"`, `'{app}' -v`)
    /// it is escaped for those quotes instead, so no quote of ours becomes
    /// part of the path. A value is never read again for placeholders.
    pub fn fill_shell(&self, text: &str, app: Option<&str>) -> String {
        let marks = self.marks(app);
        let mut ctx = ShellCtx::Bare;
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(c) = rest.chars().next() {
            if let Some((mark, value)) = marks.iter().find(|(m, _)| rest.starts_with(m)) {
                out.push_str(&match ctx {
                    ShellCtx::Bare => shell_word(value),
                    ShellCtx::Single => value.replace('\'', "'\\''"),
                    ShellCtx::Double => value.chars().fold(String::new(), |mut s, c| {
                        if matches!(c, '\\' | '"' | '$' | '`') {
                            s.push('\\');
                        }
                        s.push(c);
                        s
                    }),
                });
                rest = &rest[mark.len()..];
                continue;
            }
            let mut take = c.len_utf8();
            match (ctx, c) {
                (ShellCtx::Bare, '\'') => ctx = ShellCtx::Single,
                (ShellCtx::Bare, '"') => ctx = ShellCtx::Double,
                (ShellCtx::Single, '\'') | (ShellCtx::Double, '"') => ctx = ShellCtx::Bare,
                // Outside single quotes a backslash keeps the next character
                // as it is: an escaped quote opens or closes nothing.
                (ShellCtx::Bare | ShellCtx::Double, '\\') => {
                    take += rest[take..].chars().next().map_or(0, char::len_utf8);
                }
                _ => {}
            }
            out.push_str(&rest[..take]);
            rest = &rest[take..];
        }
        out
    }

    /// The placeholders and their values: the folders, and `{app}` when
    /// there is a binary.
    fn marks(&self, app: Option<&str>) -> Vec<(&'static str, String)> {
        let mut marks: Vec<(&'static str, String)> = self
            .roots()
            .into_iter()
            .map(|(_, mark, dir)| (mark, dir.trim_end_matches('/').to_string()))
            .collect();
        if let Some(app) = app {
            marks.push(("{app}", app.to_string()));
        }
        marks
    }

    fn fill_with(&self, text: &str, app: Option<&str>) -> String {
        self.marks(app)
            .into_iter()
            .fold(text.to_string(), |t, (mark, value)| t.replace(mark, &value))
    }
}

/// Where a `sh -c` command line stands at a character: outside quotes, in
/// single quotes or in double quotes ([`StandDirs::fill_shell`]).
#[derive(Clone, Copy, PartialEq)]
enum ShellCtx {
    Bare,
    Single,
    Double,
}

/// `s` as one word of a `sh -c` command line: as it is when the shell reads
/// it so, else in single quotes.
pub fn shell_word(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+,:=@%".contains(c));
    if plain {
        s.to_string()
    } else {
        crate::util::shell_quote(s)
    }
}

/// `[stand] share` as binds `(entry, live path, stand path)`: `~/x` is the
/// person's `~/x` shown at the stand HOME's `~/x`; `$XDG_CACHE_HOME/x` (and
/// the other XDG roots) is the person's cache folder `x` shown in the
/// stand's own cache folder, which is not under the stand HOME (Rexon's
/// inventory cache of a real Steam account). Entries [`parse`] would
/// refuse are left out.
pub fn share_binds<'a>(
    share: &'a [String],
    live: &StandDirs,
    stand: &StandDirs,
) -> Vec<(&'a str, String, String)> {
    share
        .iter()
        .filter_map(|sh| Some((sh.as_str(), live.resolve(sh)?, stand.resolve(sh)?)))
        .collect()
}

/// A file name against a `share` pattern whose only wildcard is `*` (any
/// run of characters): `steam_profile_inventory_*.json`.
pub fn name_matches(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if !name.starts_with(first) || name.len() < first.len() + last.len() || !name.ends_with(last) {
        return false;
    }
    let mut rest = &name[first.len()..name.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

/// A path below a folder: no `..`, `.`, empty parts or leading `/`.
fn plain_relative(rel: &str) -> bool {
    !rel.is_empty()
        && !rel
            .split('/')
            .any(|p| p == ".." || p.is_empty() || p == ".")
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStep {
    #[serde(rename = "do")]
    kind: String,
    #[serde(default)]
    name: OneOrMany,
    #[serde(default)]
    contains: OneOrMany,
    #[serde(default)]
    words: OneOrMany,
    #[serde(default)]
    role: OneOrMany,
    #[serde(default, rename = "in")]
    inside: OneOrMany,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    section: OneOrMany,
    #[serde(default)]
    sub: OneOrMany,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    state: OneOrMany,
    #[serde(default)]
    min_width: Option<i32>,
    #[serde(default)]
    max_width: Option<i32>,
    #[serde(default)]
    min_height: Option<i32>,
    #[serde(default)]
    max_height: Option<i32>,
    /// `assert`: the element stands right of the element with this name
    /// (its left edge at or past that one's right edge): side by side, not
    /// one above the other. `position`: a name or `{ name, role, in }`.
    #[serde(default)]
    right_of: Option<RawSide>,
    /// `assert`, `position`: … left of.
    #[serde(default)]
    left_of: Option<RawSide>,
    /// `assert`: at least this many match on screen; `script`: at least this
    /// many elements have the writing system.
    #[serde(default)]
    min_count: Option<usize>,
    /// `assert`: the element's whole rectangle lies in the stand screen's
    /// free area ([`StandConfig::work_area`]): a button pushed below the
    /// bottom edge by a dialog taller than the screen fails.
    #[serde(default)]
    on_screen: bool,
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    first: Option<String>,
    /// `align`: the widest allowed gap, pixels (default [`DEFAULT_ALIGN_GAP`]).
    #[serde(default)]
    max_gap: Option<i32>,
    /// `align`: names of the matched elements not judged (row actions of a list).
    #[serde(default)]
    except: Vec<String>,
    /// `rows`: the role(s) of the element inside every card (its action
    /// button) that stands on one line across a row of cards; `no_overlap`:
    /// the role(s) of the parts of a card judged.
    #[serde(default)]
    inner: OneOrMany,
    /// `rows`, `no_overlap`: how many pixels edges may differ by and still
    /// count as one line, or rectangles run into each other unnoticed
    /// (default [`ROW_SLACK`] for rows, [`DEFAULT_OVERLAP_SLACK`] for
    /// no_overlap).
    #[serde(default)]
    slack: Option<i32>,
    /// `no_overlap`: also read the screen (the stand only) — the text drawn
    /// over the cards stays inside its elements.
    #[serde(default)]
    ink: bool,
    /// `placeholders`: the names of the stand-in a window draws for a missing
    /// picture ("🧩"); a card holding one fails.
    #[serde(default)]
    placeholder: Vec<String>,
    /// `scroll_bars`: the shortest a scroll bar in view may be, pixels
    /// (default [`DEFAULT_SCROLL_BAR_LENGTH`]).
    #[serde(default)]
    min_length: Option<i32>,
    #[serde(default)]
    gone: bool,
    #[serde(default)]
    timeout: Option<f64>,
    #[serde(default)]
    seconds: Option<f64>,
    #[serde(default)]
    settle: Option<f64>,
    #[serde(default)]
    shot: Option<bool>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    only: Option<String>,
    /// `compare`: the golden picture, a path from the tree root.
    #[serde(default)]
    golden: Option<String>,
    /// `compare`: the element whose rectangle is compared (default: the window).
    #[serde(default)]
    region: Option<RawRegion>,
    #[serde(default)]
    tolerance: Option<f64>,
    #[serde(default)]
    pixel_threshold: Option<i64>,
    /// `color`: the colour must NOT cover `share` of the area, at any look
    /// during the step's timeout (`not_black` sets it).
    #[serde(default)]
    absent: bool,
    #[serde(default)]
    mask: Vec<RawMask>,
    /// `untranslated`: strings that may stay English on this page.
    #[serde(default)]
    allow_english: Vec<String>,
    /// Read the screen with OCR instead of the accessibility tree.
    #[serde(default)]
    ocr: bool,
    /// press, choose, type, wait, assert: the element counts as found only
    /// in sight — SHOWING and VISIBLE, a real rectangle inside the window and
    /// inside the visible part of its scrolled area — and nothing scrolls to
    /// it. See [`crate::in_sight`].
    #[serde(default)]
    visible: bool,
    /// Under `require_visible`: this step may scroll to its element (a long
    /// list read to its end), as every step does without the flag.
    #[serde(default)]
    scroll: bool,
    /// `scroll`: mouse wheel notches, down (negative: up); `no_text`: the
    /// notches down after each screen read.
    #[serde(default)]
    notches: Option<i32>,
    /// `no_text` with `notches`: at most this many screens (default 30).
    #[serde(default)]
    max_rounds: Option<u32>,
    /// `scroll` with `ocr = true`: keep turning the wheel, `notches` at a
    /// time, until a line containing this text is on screen.
    #[serde(default)]
    until: Option<String>,
    /// `click_at`: the point of the screen.
    #[serde(default)]
    x: Option<i32>,
    #[serde(default)]
    y: Option<i32>,
    /// `click_at`: a named point instead of x/y — `"empty"`, an empty spot of
    /// the desktop (desktop stand).
    #[serde(default)]
    point: Option<String>,
    /// `click_at` with `point = "empty"`: the spot nearest to `[x, y]`.
    #[serde(default)]
    near: Option<[i32; 2]>,
    #[serde(default)]
    dx: Option<i32>,
    #[serde(default)]
    dy: Option<i32>,
    /// `click_at`: `left` (default), `middle` or `right`.
    #[serde(default)]
    button: Option<String>,
    /// `click_at`: a double click.
    #[serde(default)]
    double: bool,
    /// `remember`: the name a later `changed`/`unchanged`/`log` refers to;
    /// in those steps, the `remember` they compare with.
    #[serde(default)]
    mark: Option<String>,
    /// `remember`: the area of the screen kept for a later comparison.
    #[serde(default)]
    area: Option<RawArea>,
    /// `log`: which log of the stand ([`STAND_LOGS`]).
    #[serde(default)]
    log: Option<String>,
    /// `stand_process`: which process of the stand ([`STAND_PROCESSES`]; the
    /// client only on a desktop stand).
    #[serde(default)]
    process: Option<String>,
    /// `stand_process`: stop it with this signal, `"TERM"` or `"KILL"`.
    #[serde(default)]
    stop: Option<String>,
    /// `stand_process`: start it again (the same command line).
    #[serde(default)]
    start: bool,
    /// `x_window`: the X windows whose `WM_CLASS` (instance or class) is this;
    /// `window_shot`: the X window pictured and read.
    #[serde(default)]
    x_class: Option<String>,
    /// `window_shot`: the tesseract models the window is read with
    /// (`"eng+rus"`; default: English and the window's language).
    #[serde(default)]
    ocr_lang: Option<String>,
    /// `color`: the wanted colour, `"#rrggbb"`.
    #[serde(default)]
    color: Option<String>,
    /// `color`: the share of the area (0…1) that must have it.
    #[serde(default)]
    share: Option<f64>,
    /// `pictures`: the part of each card that is its picture, as shares of
    /// the card's rectangle `[left, top, right, bottom]` (default: the whole
    /// card).
    #[serde(default)]
    part: Option<[f64; 4]>,
    /// `pictures`: names (or parts of names) of the stand-in a card shows
    /// while its picture is being made ("Preparing a preview…"): such a card
    /// is not judged by its pixels.
    #[serde(default)]
    waiting: Vec<String>,
    /// `pictures`: the share of the picture in one colour (0…1) from which a
    /// picture counts as empty (default [`DEFAULT_FLAT_SHARE`]).
    #[serde(default)]
    flat: Option<f64>,
    /// `own_pictures`: how far two fingerprints may be and still be one
    /// picture (default [`DEFAULT_PICTURE_ALIKE`]).
    #[serde(default)]
    alike: Option<f64>,
    /// `fits`: `vertical` (default), `horizontal` or `both`.
    #[serde(default)]
    axis: Option<String>,
    /// `position`: … above.
    #[serde(default)]
    above: Option<RawSide>,
    /// `position`: … below.
    #[serde(default)]
    below: Option<RawSide>,
    /// `position`: the least empty space between the two, pixels (default 0).
    #[serde(default)]
    min_gap: Option<i32>,
    /// `position`: `"window"` — the whole rectangle inside the main window.
    #[serde(default)]
    within: Option<String>,
    /// `script`: the writing system looked for (`cyrillic`, `latin`, `greek`, `cjk`).
    #[serde(default)]
    script: Option<String>,
    /// `script`: at most this many (0: none at all).
    #[serde(default)]
    max_count: Option<usize>,
    /// `focus`: at most this many key presses to bring the focus there.
    #[serde(default)]
    presses: Option<usize>,
    /// `not_blank`: the least number of distinct colours.
    #[serde(default)]
    min_colors: Option<usize>,
    /// `not_blank`: the largest share of the most common colour.
    #[serde(default)]
    max_share: Option<f64>,
    /// `full_text`: a cut text passes when hovering it shows its whole name
    /// in a tool tip.
    #[serde(default)]
    tooltip: bool,
    /// `wait`: the element must appear at most this many seconds after the
    /// PREVIOUS step began (its action and settle count): a message the
    /// window must show "at once" after a press.
    #[serde(default)]
    within_seconds: Option<f64>,
    /// `called`: the call came after this `[[stand.hold_lock]]` was released.
    #[serde(default)]
    after_lock: Option<String>,
    /// `relaunch`: the interface language of the new start.
    #[serde(default)]
    language: Option<String>,
    /// `relaunch`: keep the stand profile (default) or start from a fresh one.
    #[serde(default)]
    keep_profile: Option<bool>,
    /// `tray`: the entry of the item's menu to click, from the top (a
    /// submenu, then its entry).
    #[serde(default)]
    menu: OneOrMany,
    /// `file`: texts the file must NOT hold (an old line a migration removes).
    #[serde(default)]
    lacks: Vec<String>,
    /// `starts`: the desktop id of the program.
    #[serde(default)]
    program: Option<String>,
    /// `starts`: how many starts; `run`: the exit code.
    #[serde(default)]
    expect: Option<i64>,
    /// `starts`: every start went this way (`unit`, `direct`).
    #[serde(default)]
    how: Option<String>,
    /// `run`: the application's arguments.
    #[serde(default)]
    args: Vec<String>,
    /// `run`: do not wait for the application (it waits for a notification);
    /// `guest_run`: start the command and go on, it keeps running (a screen
    /// reader, a recorder) until the run ends.
    #[serde(default)]
    background: bool,
    /// `file`, `desktop_entry`: the file — `~/…`, `$XDG_{CONFIG,DATA,CACHE,
    /// STATE}_HOME/…` (the window's own folders) or an absolute path; a `*`
    /// in the last part matches any run of characters.
    #[serde(default)]
    path: Option<String>,
    /// `guest_run`: the shell command run in the VM stand's guest (`sh -c`).
    #[serde(default)]
    command: Option<String>,
    /// `fetch`: the page (`https://…`, `http://…` or `file://…`).
    #[serde(default)]
    url: Option<String>,
    /// `fetch`: judge the page's own text for English nobody translated.
    #[serde(default)]
    untranslated: bool,
    /// `wait`, `assert`, `log`: the expected number computed before the step
    /// and put in place of `{count}` in its texts ([`crate::live_numbers`]).
    #[serde(default)]
    count_from: Option<crate::live_numbers::RawCountSpec>,
    /// `"fixed"`: the numbers in the step's texts are constants of the
    /// program, not live data (`scenario-lint` leaves them alone).
    #[serde(default)]
    number_source: Option<String>,
    /// `log_limit`: the regular expression whose first group is the number.
    #[serde(default)]
    pattern: Option<String>,
    /// `log_limit`: the number may be at most this.
    #[serde(default)]
    max: Option<f64>,
    /// `log_limit`: `"warn"` (default: a warning, the run passes) or `"fail"`.
    #[serde(default)]
    level: Option<String>,
}

/// `area = { x = 600, y = 300, w = 400, h = 200 }`: screen pixels.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawArea {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}

/// `right_of` / `left_of`: the other element's name (`assert`, `position`)
/// or a region `{ name, role, in }` (`position` only).
#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawSide {
    Name(String),
    Region(RawRegion),
}

impl RawSide {
    /// The name `assert` compares with; a region is for `position` only.
    fn name(&self, n: usize) -> Result<Option<String>, String> {
        match self {
            RawSide::Name(s) => Ok(Some(s.clone()).filter(|s| !s.trim().is_empty())),
            RawSide::Region(_) => Err(format!(
                "step {n} (assert): right_of/left_of name the other element; {{ name, role, in }} is for position"
            )),
        }
    }

    /// The other element of a `position` step.
    fn region(&self, n: usize) -> Result<Target, String> {
        match self {
            RawSide::Name(s) => region_of(
                &RawRegion {
                    name: OneOrMany::One(s.clone()),
                    ..RawRegion::default()
                },
                n,
            ),
            RawSide::Region(r) => region_of(r, n),
        }
    }
}

/// `region = { name = "Menta", role = "list item" }` of a `compare` step.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRegion {
    #[serde(default)]
    name: OneOrMany,
    #[serde(default)]
    contains: OneOrMany,
    #[serde(default)]
    role: OneOrMany,
    #[serde(default, rename = "in")]
    inside: OneOrMany,
    #[serde(default)]
    window: Option<String>,
}

/// `mask = [{ x = 0, y = 0, w = 200, h = 40 }]`: in the region's pixels.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMask {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}

/// Which windows of the Rexon process a target is looked for in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowSel {
    /// Every window of the process, dialogs first (a modal window is where
    /// a person looks).
    #[default]
    Any,
    Main,
    Dialog,
    /// A window of a process Rexon started (the full-screen show, a preview host).
    Child,
}

/// An element described by role and name, as a person finds it on screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    /// The whole name, any of (compared by [`normalize`]).
    pub name: Vec<String>,
    /// A part of the name, the description or the text, any of.
    pub contains: Vec<String>,
    /// A whole word of the name, the description or the text, any of —
    /// case-sensitive, so `"du"` is the German informal "you" and not
    /// "Modul" or "Du" at a sentence start (list that one too when wanted).
    pub words: Vec<String>,
    /// AT-SPI role names ("push button", "radio button", "label"), any of.
    pub role: Vec<String>,
    /// The element belongs to the card/row of an element with this name.
    pub inside: Vec<String>,
    pub window: WindowSel,
}

impl Target {
    pub fn is_empty(&self) -> bool {
        self.name.is_empty()
            && self.contains.is_empty()
            && self.words.is_empty()
            && self.role.is_empty()
    }

    /// Does an element with this role, name, description and text match?
    pub fn matches(&self, role: &str, name: &str, description: &str, text: &str) -> bool {
        if !self.role.is_empty() && !self.role.iter().any(|r| r == role) {
            return false;
        }
        if !self.name.is_empty() && !self.name.iter().any(|x| same_name(x, name)) {
            return false;
        }
        if !self.contains.is_empty() {
            let hay = format!("{name}\n{description}\n{text}").to_lowercase();
            if !self
                .contains
                .iter()
                .any(|c| hay.contains(&c.to_lowercase()))
            {
                return false;
            }
        }
        if !self.words.is_empty() {
            let hay = format!("{name}\n{description}\n{text}");
            if !self.words.iter().any(|w| has_word(&hay, w)) {
                return false;
            }
        }
        true
    }

    /// How the target is written in the report.
    pub fn describe(&self) -> String {
        let mut s = String::new();
        if !self.role.is_empty() {
            s.push_str(&format!("[{}] ", self.role.join("|")));
        }
        if !self.name.is_empty() {
            s.push_str(&format!("\"{}\"", self.name.join("\" | \"")));
        }
        if !self.contains.is_empty() {
            s.push_str(&format!(
                " containing \"{}\"",
                self.contains.join("\" | \"")
            ));
        }
        if !self.words.is_empty() {
            s.push_str(&format!(
                " with the word \"{}\"",
                self.words.join("\" | \"")
            ));
        }
        if !self.inside.is_empty() {
            s.push_str(&format!(" in \"{}\"", self.inside.join("\" | \"")));
        }
        match self.window {
            WindowSel::Any => {}
            WindowSel::Main => s.push_str(" (main window)"),
            WindowSel::Dialog => s.push_str(" (dialog)"),
            WindowSel::Child => s.push_str(" (window of a child process)"),
        }
        s.trim().to_string()
    }
}

/// An element state a step may require: `checked`, `!checked`, ...
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateReq {
    pub state: String,
    pub present: bool,
}

/// Size limits an `assert` may require of the element's rectangle, in
/// pixels (`min_width`, `max_width`, `min_height`, `max_height`): a combo box
/// that does not run across a wide window, a button sized to its label.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SizeReq {
    pub min_width: Option<i32>,
    pub max_width: Option<i32>,
    pub min_height: Option<i32>,
    pub max_height: Option<i32>,
}

impl SizeReq {
    pub fn is_empty(&self) -> bool {
        *self == SizeReq::default()
    }

    /// The limits the rectangle `width` x `height` breaks, as
    /// "width 1700 > 420"; empty when it fits.
    pub fn check(&self, width: i32, height: i32) -> Vec<String> {
        let mut bad = Vec::new();
        let mut test = |what: &str, have: i32, min: Option<i32>, max: Option<i32>| {
            if let Some(m) = min.filter(|m| have < *m) {
                bad.push(format!("{what} {have} < {m}"));
            }
            if let Some(m) = max.filter(|m| have > *m) {
                bad.push(format!("{what} {have} > {m}"));
            }
        };
        test("width", width, self.min_width, self.max_width);
        test("height", height, self.min_height, self.max_height);
        bad
    }
}

/// How the rectangle `(x, y, w, h)` leaves the free area `(ax, ay, aw, ah)`
/// of the screen: "the bottom edge 912 is below the free area (728)"; empty
/// when the whole of it is inside.
pub fn outside_area(rect: (i32, i32, i32, i32), area: (i32, i32, i32, i32)) -> Vec<String> {
    let (x, y, w, h) = rect;
    let (ax, ay, aw, ah) = area;
    let mut bad = Vec::new();
    if x < ax {
        bad.push(format!("the left edge {x} is left of the free area ({ax})"));
    }
    if y < ay {
        bad.push(format!("the top edge {y} is above the free area ({ay})"));
    }
    if x + w > ax + aw {
        bad.push(format!(
            "the right edge {} is right of the free area ({})",
            x + w,
            ax + aw
        ));
    }
    if y + h > ay + ah {
        bad.push(format!(
            "the bottom edge {} is below the free area ({})",
            y + h,
            ay + ah
        ));
    }
    bad
}

/// Where an `assert` wants the element against another one on screen
/// (`right_of`, `left_of`: names of the other element, as `name` finds it):
/// a picture beside the text, not above it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Beside {
    pub right_of: Option<String>,
    pub left_of: Option<String>,
}

impl Beside {
    pub fn is_empty(&self) -> bool {
        self.right_of.is_none() && self.left_of.is_none()
    }

    /// What the rectangles break: `me` and `other` are `(x, width)` on
    /// screen; `right` — `me` must be right of `other` (else left of it).
    /// Empty when they stand as asked.
    pub fn check(
        right: bool,
        me: (i32, i32),
        other: (i32, i32),
        other_name: &str,
    ) -> Option<String> {
        let ok = if right {
            me.0 >= other.0 + other.1
        } else {
            me.0 + me.1 <= other.0
        };
        (!ok).then(|| {
            format!(
                "{} of \"{other_name}\" (x {}…{} against {}…{})",
                if right { "right" } else { "left" },
                me.0,
                me.0 + me.1,
                other.0,
                other.0 + other.1
            )
        })
    }
}

/// The states a step may name.
pub const KNOWN_STATES: &[&str] = &[
    "checked",
    "selected",
    "sensitive",
    "focused",
    "focusable",
    "showing",
    "visible",
    "enabled",
    "pressed",
    "expanded",
];

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Switch to a section tab, then (optionally) press a subsection.
    Open {
        section: Vec<String>,
        sub: Vec<String>,
    },
    /// Press a button (or click an element that has no action).
    Press(Target),
    /// Pick an option (a radio button, a list item) in a window.
    Choose(Target),
    /// Replace the text of a field and press Enter.
    Type {
        target: Target,
        text: String,
    },
    /// A key press: "Escape", "Return", "Tab", "BackTab" (Shift+Tab), "space".
    Key(String),
    /// Wait until the target appears (or, with `gone`, disappears).
    /// `hold` (`seconds`, with `gone` only): it must also stay away that
    /// long — a grid rebuilt on every update is empty for a moment, and that
    /// moment is not "gone".
    Wait {
        target: Target,
        gone: bool,
        hold: Duration,
        /// At most this long after the previous step began (`within_seconds`).
        within: Option<Duration>,
    },
    /// The target is on screen now (or is not, with `gone`) and has the states.
    /// `min_count`: at least that many elements match on screen (every card
    /// of a grid, not only the first one).
    Assert {
        target: Target,
        gone: bool,
        states: Vec<StateReq>,
        size: SizeReq,
        min_count: Option<usize>,
        beside: Beside,
        /// The whole rectangle in the screen's free area (stand only).
        on_screen: bool,
    },
    /// `first` comes before every other of `names` (empty: before every
    /// sibling of its role, e.g. the other cards); names not on screen are
    /// ignored, `first` must be on screen. See [`check_order`].
    Order {
        names: Vec<String>,
        first: String,
    },
    /// Every element of the main window that matches `target` (buttons) sits
    /// at the start of its line: flush with the text above it or right after
    /// the control before it, never pushed to the far edge by empty space.
    /// See [`check_left_aligned`].
    Align {
        target: Target,
        max_gap: i32,
        except: Vec<String>,
    },
    /// The cards (`target`) of the main window laid out in rows: the cards
    /// of one row have one height, and the `inner` element of each card (its
    /// action button) stands on one line across the row. See
    /// [`check_card_rows`].
    Rows {
        target: Target,
        inner: Option<Target>,
        slack: i32,
    },
    /// The cards (`target`) of the main window and their parts (`inner`;
    /// every named element without it) do not run into each other: each part
    /// inside its card, no two parts of a card overlapping, no two cards
    /// overlapping — by more than `slack` pixels. With `ink` (the stand
    /// only), the text read off the screen over the cards in view stays in
    /// the rectangles of its elements too. See [`check_no_overlap`] and
    /// [`check_ink`].
    NoOverlap {
        target: Target,
        inner: Option<Target>,
        slack: i32,
        ink: bool,
    },
    /// No card (`target`) of the main window holds a placeholder: an element
    /// named one of `placeholder`, the stand-in the window draws when the
    /// card's own picture is missing. See [`check_placeholders`].
    Placeholders {
        target: Target,
        placeholder: Vec<String>,
    },
    /// Every scroll bar of the main window in view runs along its view: at
    /// least `min_length` pixels long. See [`check_scroll_bars`].
    ScrollBars {
        min_length: i32,
    },
    /// A screenshot only.
    Shot,
    /// The picture of the element (`region`; `None` — the whole main window)
    /// compared with `golden` within `params` (see [`crate::visual_compare`]).
    Compare {
        region: Option<Target>,
        golden: String,
        params: crate::visual_compare::Params,
    },
    Sleep(Duration),
    /// A line into the report (what the scenario cannot check by itself).
    Note(String),
    /// The progress journal on screen (the text areas of the window: the
    /// steps and "Details" of an operation window) keeps the rules of
    /// [`crate::journal_lint`]: no raw package manager output, no runs of
    /// lines that differ only by a counter, numbers that agree with each
    /// other, numbers and nouns that agree in the interface language.
    Journal {
        window: WindowSel,
    },
    /// No path in a home folder spelled out on screen ([`home_path_in`]):
    /// names, descriptions and text areas of the window read `~/…`, not the
    /// window's HOME or `/home/<name>/…`.
    HomePaths {
        window: WindowSel,
    },
    /// No English left untranslated on screen (see [`find_untranslated`]);
    /// `allow` — strings that may stay English here, on top of the shared
    /// [`ENGLISH_ALLOW_FILE`]. Passes at once in an English window.
    Untranslated {
        window: WindowSel,
        allow: Vec<String>,
    },
    /// The page fits the window: no vertical scroll bar of the main window
    /// is shown (ours appear only when the content is taller than the area).
    /// With `[stand] window_size` this is "fits a maximized window on that
    /// screen". `axis`: which bars count — `vertical` (default),
    /// `horizontal` (a narrow window: nothing runs past the right edge) or
    /// `both`.
    Fits {
        vertical: bool,
        horizontal: bool,
    },
    /// The target is in view, or a scroll bar brings it into view: the robot
    /// moves the window's vertical scroll bars only (their action, else
    /// their value — a person dragging the bar), never the mouse wheel. A
    /// list without a bar, taller than its place, leaves its lower rows to
    /// the wheel alone: a touchpad without scrolling never gets there.
    Reachable {
        target: Target,
    },
    /// Every control on screen has a role and a name a person understands
    /// (see [`find_inaccessible`]); `except` — names not judged. In a window
    /// of another language an English name counts too (the shared
    /// [`ENGLISH_ALLOW_FILE`] and `allow_english` apply).
    Accessible {
        window: WindowSel,
        except: Vec<String>,
        allow: Vec<String>,
    },

    /// Where the target stands on screen: on one side of another element
    /// (`relation`; the two overlap on the other axis — side by side, not
    /// diagonal) and/or wholly inside the main window. See [`check_position`].
    Position {
        target: Target,
        relation: Option<(Side, Target)>,
        min_gap: i32,
        /// At most this many pixels from the other element (`max_gap`):
        /// a status or a button that belongs to a label stands next to it,
        /// not at the far edge of the window.
        max_gap: Option<i32>,
        within_window: bool,
    },
    /// The keyboard reaches the element: `key` (Tab, BackTab or an arrow) is
    /// pressed up to `presses` times until the element holds the focus; the
    /// focus must SHOW — the element's band of the screen changes when one
    /// more press moves the focus on (the robot moves it back after) — and
    /// the changed band is at most `max_width` pixels wide (a row's focus
    /// mark stays in the row, not across the window).
    Focus {
        target: Target,
        key: String,
        presses: usize,
        max_width: Option<i32>,
    },
    /// The picture of the element on the stand's screen is drawn: at least
    /// `min_colors` distinct colours and none covering more than
    /// `max_share` of it (see [`crate::visual_compare::variety`]) — a
    /// preview that stayed empty, black or a placeholder fails.
    NotBlank {
        target: Target,
        min_colors: usize,
        max_share: f64,
    },
    /// Every element `target` selects shows its whole name on the stand's
    /// screen: the text read (OCR) inside its rectangle is the name, not its
    /// beginning with an ellipsis ([`judge_reading`]). At least `min` such
    /// elements. With `tooltip`, a cut one passes when hovering it brings a
    /// tool tip with the whole name.
    FullText {
        target: Target,
        min: usize,
        tooltip: bool,
    },
    /// Elements on screen (those `target` selects by role, a part of the
    /// name, an ancestor named `in`; empty — all) whose name or description
    /// has a letter of `script`: at least `min` and at most `max` of them.
    /// An English window shows no Cyrillic item titles (`max = 0`); a
    /// Russian one shows the titles Steam translated (`min = N`).
    Script {
        target: Target,
        script: Script,
        min: usize,
        max: Option<usize>,
    },
    /// The mouse wheel over the target, `notches` down (negative: up): a list
    /// the tree does not publish a scroll bar for (the waywallen details
    /// panel). With `until`, the wheel turns `notches` at a time until that
    /// text is on screen (OCR) — a page whose length differs from run to run.
    Scroll {
        target: Target,
        notches: i32,
        until: Option<Target>,
    },
    /// No line on the stand's screen reads like the target (OCR, every
    /// scale, low-confidence lines included, a misread letter forgiven — see
    /// [`ocr_line_resembles`]): the stand-in title of an empty card nowhere in
    /// a grid. With `notches`, the wheel turns that many notches down over
    /// the main window after each screen until the screen stops changing
    /// (the end of the list) or `max_rounds` screens were read.
    NoText {
        target: Target,
        notches: Option<i32>,
        max_rounds: u32,
    },
    /// A mouse click at a point of the stand's screen (XTest), as a person's
    /// hand does it: not through AT-SPI, so whatever window is under the
    /// point gets it — the icon window, or the wallpaper under it.
    ClickAt {
        point: ClickPoint,
        button: MouseButton,
        double: bool,
    },
    /// Keeps the picture of `area` (when given) and where every log of the
    /// stand ends now, under `mark`.
    Remember {
        mark: String,
        area: Option<crate::visual_compare::Rect>,
    },
    /// The area of `mark` changed (`changed`, within the step's timeout) or
    /// did not (`!changed`, watched for `hold`), compared within `params`.
    Changed {
        mark: String,
        changed: bool,
        hold: Duration,
        params: crate::visual_compare::Params,
    },
    /// A log of the stand has a line with one of `contains` (or none, with
    /// `gone`) — counting only what was written after `since` (a `remember`).
    Log {
        log: String,
        contains: Vec<String>,
        gone: bool,
        since: Option<String>,
    },
    /// A number in the lines of a stand log (the first group of `pattern`)
    /// is above `max` — counting only what was written after `since` (a
    /// `remember`): a warning when `warn` (the run still passes), else a
    /// failure. See [`crate::live_numbers::over_limit`].
    LogLimit {
        log: String,
        pattern: String,
        max: f64,
        warn: bool,
        since: Option<String>,
    },
    /// At least `share` of the pixels of `area` are `rgb`, each channel
    /// within `threshold` (within the step's timeout): the wallpaper on the
    /// desktop is the one picked, not black, not the previous one.
    Color {
        area: crate::visual_compare::Rect,
        rgb: [u8; 3],
        threshold: u8,
        share: f64,
        /// Reversed: less than `share` of the area is that colour, at every
        /// look until the timeout (a black window over the wallpaper).
        absent: bool,
    },
    /// Stops (`stop`: `"TERM"`/`"KILL"` to that process only, not its
    /// group — the daemon's children go as they would on a person's
    /// machine) or starts again (`stop: None`) a process of the stand,
    /// [`STAND_PROCESSES`]. The daemon is the desktop stand's own, or else
    /// the one the application started (found under the robot, started again
    /// with its command line, environment and folder).
    StandProcess {
        process: String,
        stop: Option<String>,
    },
    /// Every X window of `WM_CLASS` `class` on the stand is in `state`
    /// ([`X_WINDOW_STATES`], from `WM_STATE`; none = withdrawn) within the
    /// timeout; a withdrawn one is also not viewable.
    XWindow {
        class: String,
        state: String,
    },
    /// A picture of one X window of `WM_CLASS` `class` (instance or class),
    /// cut from the stand's screen by the window's own place and size, saved
    /// as `<name>.png` (default `NN-<label>-window.png`, see
    /// [`window_shot_stem`]); with `contains`/`lacks` (or `ocr_lang`) the
    /// picture is read with tesseract and judged by the text of THAT window
    /// only (saved next to it as `<name>.txt`).
    /// Fails when no viewable window of the class appears within the
    /// timeout, when nothing is read, or when a text of `contains` is not
    /// read (or one of `lacks` is) within it. See [`judge_window_text`].
    WindowShot {
        class: String,
        name: Option<String>,
        contains: Vec<String>,
        lacks: Vec<String>,
        ocr_lang: Option<String>,
    },
    /// Every card (`target`) on screen shows something: a stand-in named one
    /// of `waiting`, or a picture (the `part` of the card) that is not one
    /// colour — less than `flat` of it within a few levels of its most common
    /// colour. See [`judge_pictures`].
    Pictures {
        target: Target,
        /// Only cards of this size (a grid card, not a side panel row).
        size: SizeReq,
        part: [f64; 4],
        waiting: Vec<String>,
        flat: f64,
    },
    /// No two cards (`target`) are one item: their accessible ids
    /// (`AccessibleId`, what a window gives each item for tools) differ. Two
    /// items may share a title; one item shown twice is a defect. See
    /// [`check_unique_ids`].
    Unique {
        target: Target,
        /// Only cards of this size.
        size: SizeReq,
    },
    /// Every card (`target`) on screen shows ITS OWN picture within the
    /// step's timeout, and no two items show one picture. `part` is the
    /// card's picture box (shares of the card), filled the way a picture
    /// fills its frame (scaled to cover it and cut in the middle, or a
    /// smaller one at its own size in the middle). The files a card's
    /// picture comes from are a fact of the application
    /// ([`crate::app::App::card_picture_sources`]); two cards that look the
    /// same while each shows its own file are the source's content, not a
    /// defect, and the report says so. See [`judge_own_pictures`].
    OwnPictures {
        target: Target,
        size: SizeReq,
        part: [f64; 4],
        waiting: Vec<String>,
        flat: f64,
        alike: f64,
    },
    /// A file the window wrote (or removed): it exists — every match of a
    /// `*` counts, at least `min_count` (default 1) holding every text of
    /// `contains` and none of `lacks` — or, with `gone`, nothing matches
    /// `path`. Polled within the step's timeout.
    File {
        path: String,
        contains: Vec<String>,
        gone: bool,
        min_count: Option<usize>,
        lacks: Vec<String>,
    },
    /// A shell command in the guest of a VM stand (`[stand] vm`): what the
    /// application is judged by from outside — a screen reader started
    /// before it, its speech log read after. It passes when `sh -c` exits
    /// with 0 within the step's timeout and its output (stdout and stderr)
    /// holds every text of `contains`; with `background` it is only started
    /// and keeps running until the run ends. Outside a guest (`--no-vm`) the
    /// step is skipped: the command is for the guest, never this machine.
    GuestRun {
        command: String,
        contains: Vec<String>,
        background: bool,
    },
    /// A web page without a window (`url`: `https://…`, `http://…` or
    /// `file://…`): it is served (HTTP 200; a file that exists), its HTML
    /// holds every text of `contains` and none of `lacks`, and with
    /// `untranslated` its text (the words between the tags, `alt`, `title`,
    /// `aria-label`, `<title>` and `content` of description metas — not
    /// scripts, styles or code) has no English nobody translated
    /// ([`looks_untranslated`], `allow_english` as for `untranslated`). The
    /// network is the robot's own (the site as people get it), the window is
    /// not involved: a project's site, a download page, a feed.
    Fetch {
        url: String,
        contains: Vec<String>,
        lacks: Vec<String>,
        untranslated: bool,
        allow: Vec<String>,
    },
    /// A shell command on a local stand, as the window's own programs run
    /// there: the stand's environment (its HOME, XDG folders, session bus,
    /// PATH) and its sandbox (the live HOME read-only, pkexec/sudo stubs).
    /// What a person runs in a terminal next to the application — `xdg-mime
    /// query default`, `gio info` — judged by its output: it passes when `sh
    /// -c` exits with 0 within the step's timeout, its output (stdout and
    /// stderr) holds every text of `contains` and none of `lacks`. A live run
    /// skips it: the command is for the stand, never the person's session.
    StandRun {
        command: String,
        contains: Vec<String>,
        lacks: Vec<String>,
    },
    /// A `.desktop` file as a menu reads it: every match of `path` has the
    /// `keys` (and, with `language`, their translations), its `Exec` starts
    /// a program that exists, and `desktop-file-validate` (when installed)
    /// finds no error. See [`crate::desktop_entry`].
    DesktopEntry {
        path: String,
        keys: Vec<String>,
        language: Option<String>,
        /// Findings containing one of these are excused (listed, not failed).
        except: Vec<String>,
    },
    /// The window's icon in the stand's tray (`[stand] tray`): the item whose
    /// id, title or tooltip is one of `item` (empty: the first). With `menu`,
    /// the entry at that path of its menu is clicked; else with `names`, its
    /// menu must hold those entries; else the item is activated as a left
    /// click does.
    Tray {
        item: Vec<String>,
        menu: Vec<String>,
        names: Vec<String>,
    },
    /// The window is closed and started again on the same stand: with the
    /// profile it wrote (`keep_profile`, default) or a fresh one, in
    /// `language` (default: the one it had). What one start left in its
    /// caches is then read by the next — a cache written in one language
    /// and shown in another.
    Relaunch {
        language: Option<String>,
        keep_profile: bool,
    },
    /// No warning of the toolkit in the window's output (`window.log`) —
    /// since the `remember` step `since`, else since the window started —
    /// but those containing an entry of `allow`. See
    /// [`crate::window_log::find_warnings`].
    NoWarnings {
        allow: Vec<String>,
        since: Option<String>,
    },
    /// The window called a blocked command (`pkexec` & co., the stubs of the
    /// stand) whose arguments hold every word of `contains` (`gone`: no such
    /// call). `after_lock`: the call came after that `[[stand.hold_lock]]` was
    /// released — the window waited for the lock instead of failing on it.
    Called {
        contains: Vec<String>,
        gone: bool,
        after_lock: Option<String>,
    },
    /// Minimizes the Rexon window of a desktop stand (`[stand] window`), as a
    /// person does to look at the desktop; `restore` (`do = "restore"`) brings
    /// the minimized window back.
    Minimize {
        restore: bool,
    },
    /// Session stand: the beacon of the desktop id `program` started
    /// `expect` times (`how`: every start went that way — `unit`, `direct`).
    Starts {
        program: String,
        expect: u32,
        how: Option<String>,
    },
    /// Session stand: the application run in the session with `args`;
    /// `expect` — its exit code, `contains` — words of its output.
    /// `background`: not waited for (it waits for a notification button).
    RunApp {
        args: Vec<String>,
        expect: Option<i32>,
        contains: Vec<String>,
        background: bool,
        /// Another program of the session instead of the application
        /// (`/bin/sh` with `args = ["-c", "…"]`); `{app}`, `{home}`,
        /// `{config}`, `{data}`… in the arguments are filled in.
        program: Option<String>,
    },
    /// Session stand: a notification whose title and text hold every word of
    /// `contains` came to the stand's notification service; `press` — the
    /// action key the stand then "clicks" (`ActionInvoked`). On the guest's
    /// own desktop (`session = "here"`) the notification is looked for on
    /// the screen (the desktop shell's accessibility tree) and `name` — the
    /// button's label, any of — is pressed there, as a person does.
    Notification {
        contains: Vec<String>,
        press: Option<String>,
        button: Vec<String>,
    },
    /// Session stand: the clipboard of the session holds every word.
    Clipboard {
        contains: Vec<String>,
    },
}

/// `color`: how far a channel may be from the wanted colour by default.
pub const DEFAULT_COLOR_THRESHOLD: u8 = 40;

/// `color`: the share of the area that must have the colour by default.
pub const DEFAULT_COLOR_SHARE: f64 = 0.9;

/// `not_black`: a pixel within this of black (per channel) counts as black —
/// a dark wallpaper's shadows are darker than its average, not this dark.
pub const DEFAULT_BLACK_THRESHOLD: u8 = 12;

/// `absent` (and `not_black`): the colour may cover less than this share.
pub const DEFAULT_ABSENT_SHARE: f64 = 0.5;
/// Default of `flat` (`pictures`): a picture with 99.8 % of it in one colour
/// is empty — a dark tile, a background with nothing drawn. A small throbber
/// on black (a few hundred pixels of a card) is still something.
pub const DEFAULT_FLAT_SHARE: f64 = 0.998;

/// Default of `alike` (`own_pictures`): the mean colour distance (0…255 per
/// channel) of two 8×8 fingerprints that are still one picture. Measured on
/// 160 store wallpapers (a search of the KDE Store, 11.12.2026): one picture
/// drawn again — scaled, moved by two pixels, recompressed — stays within
/// 4.2; two different pictures of one series by one author are 11.6 apart
/// and more.
pub const DEFAULT_PICTURE_ALIKE: f64 = 8.0;

/// `"#rrggbb"` → its three bytes.
pub fn parse_rgb(s: &str) -> Option<[u8; 3]> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.is_ascii() {
        return None;
    }
    let b = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    Some([b(0)?, b(2)?, b(4)?])
}

/// Where a `click_at` clicks.
#[derive(Clone, Debug, PartialEq)]
pub enum ClickPoint {
    At(i32, i32),
    /// An empty spot of the desktop nearest to the point (the icon window is
    /// transparent around it), see [`crate::desktop_stand::empty_point`].
    EmptyDesktop {
        near: Option<(i32, i32)>,
    },
    /// The middle of an element found over AT-SPI (an icon of the desktop).
    Element(Target),
    /// A point `dx`, `dy` pixels from the middle of a text read on screen
    /// (`ocr = true`): a control that reads neither over AT-SPI nor with
    /// OCR itself, next to a line that does.
    Text {
        target: Target,
        dx: i32,
        dy: i32,
    },
}

impl ClickPoint {
    pub fn describe(&self) -> String {
        match self {
            ClickPoint::At(x, y) => format!("{x},{y}"),
            ClickPoint::EmptyDesktop { near: None } => "an empty spot of the desktop".into(),
            ClickPoint::EmptyDesktop { near: Some((x, y)) } => {
                format!("the empty spot of the desktop nearest to {x},{y}")
            }
            ClickPoint::Element(t) => format!("the middle of {}", t.describe()),
            ClickPoint::Text { target, dx, dy } => {
                format!("{dx:+},{dy:+} from the text {} (OCR)", target.describe())
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

impl MouseButton {
    /// The X button number.
    pub fn number(self) -> u8 {
        match self {
            MouseButton::Left => 1,
            MouseButton::Middle => 2,
            MouseButton::Right => 3,
        }
    }
}

/// The logs of the stand a `log` step may read (files of the output folder):
/// the daemon's (with its display client's lines), the wallpaper host's
/// (`[stand] web_page`), the desktop's, the window manager's, the
/// application window's.
pub const STAND_LOGS: &[&str] = &[
    "daemon", "client", "host", "desktop", "wm", "window", "xvfb", "dbus",
];

/// The processes of a stand a `stand_process` step stops and starts.
pub const STAND_PROCESSES: &[&str] = &["daemon", "client"];

/// `x_window`: the states of an X window judged by its `WM_STATE`.
pub const X_WINDOW_STATES: &[&str] = &["normal", "iconic", "withdrawn"];
/// The steps of a stand whose window is not on the accessibility bus
/// ([`StandConfig::x_class`]): none of them reads the tree.
pub const X_CLASS_STEPS: &[&str] = &[
    "stand_run",
    "window_shot",
    "fetch",
    "file",
    "desktop_entry",
    "sleep",
    "note",
];

/// How long `unchanged` watches by default, seconds.
pub const DEFAULT_HOLD_S: f64 = 3.0;

/// The kind of window under test. Some builds of one application draw
/// differently or lack a part: an AppImage brings its own Qt, fonts and
/// antialiasing: a card differs from the package's by a few per cent. Golden
/// pictures follow the kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowKind {
    /// A binary of the tree or of a distribution package.
    #[default]
    Package,
    /// An AppImage file.
    AppImage,
}

impl WindowKind {
    /// The kind of the `--window` path: an AppImage is a FILE named
    /// `*.AppImage` (any case) — what an AppImage is run as, what
    /// `appimagetool` names it and what a release check passes. Known before
    /// the window starts, the same on the stand and in CI, nothing read from
    /// the running process.
    pub fn of_window(window: &std::path::Path) -> Self {
        let appimage = window
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("appimage"));
        if appimage {
            WindowKind::AppImage
        } else {
            WindowKind::Package
        }
    }

    /// The kind a scenario names (`[stand] window_kind`).
    pub fn named(name: &str) -> Option<Self> {
        match name.trim() {
            "appimage" => Some(WindowKind::AppImage),
            "package" => Some(WindowKind::Package),
            _ => None,
        }
    }

    /// The word in the journal and in golden file names.
    pub fn as_str(self) -> &'static str {
        match self {
            WindowKind::Package => "package",
            WindowKind::AppImage => "appimage",
        }
    }

    /// The suffix of this kind's own golden pictures (`<what>.appimage.png`);
    /// `None`: the common picture is this kind's.
    pub fn golden_suffix(self) -> Option<&'static str> {
        match self {
            WindowKind::Package => None,
            WindowKind::AppImage => Some("appimage"),
        }
    }
}

/// The golden picture a `compare` step uses for `kind`: `<what>.<kind>.png`
/// next to the common `<what>.png` when it `exists`, else the common one.
/// `--update-golden` writes the kind's own picture (a kind that draws
/// differently gets a picture of its own, the common one stays the package's).
pub fn golden_for_kind(
    common: &std::path::Path,
    kind: WindowKind,
    update: bool,
    exists: impl Fn(&std::path::Path) -> bool,
) -> std::path::PathBuf {
    let Some(suffix) = kind.golden_suffix() else {
        return common.to_path_buf();
    };
    let stem = common
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let own = common.with_file_name(format!("{stem}.{suffix}.png"));
    if update || exists(&own) {
        own
    } else {
        common.to_path_buf()
    }
}

/// Where a step runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Only {
    #[default]
    Both,
    Stand,
    Live,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub action: Action,
    /// Short title in the report and the screenshot file name.
    pub label: String,
    pub timeout: Duration,
    /// The pause after this step's action (default: the scenario's `settle`);
    /// 0 when the next step must catch something short-lived.
    pub settle: Option<Duration>,
    pub shot: bool,
    /// A failed optional step is reported but does not stop the run.
    pub optional: bool,
    pub only: Only,
    /// The step reads the screen with OCR (`press`, `wait`, `assert`,
    /// `untranslated`): for pages that publish nothing to AT-SPI.
    pub ocr: bool,
    /// The expected number of `{count}` in the step's texts, computed
    /// before it runs ([`Step::with_count`]).
    pub count_from: Vec<crate::live_numbers::CountFrom>,
    /// How the element of a tree lookup must be seen (`visible`, `scroll`,
    /// the scenario's `require_visible`).
    pub sight: Sight,
}

/// How a step that looks for an element in the tree takes what it finds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sight {
    /// As found: on screen by the toolkit's states, or scrolled to.
    #[default]
    Any,
    /// Only in sight, and never scrolled to (`visible = true`, or the
    /// scenario's `require_visible`): see [`crate::in_sight::out_of_sight`].
    InSight,
    /// Scrolling to it is meant (`scroll = true` under `require_visible`).
    MayScroll,
}

impl Step {
    /// The step with `{count}` replaced by `n` in its label and in the texts
    /// it looks for (`name`, `contains`, `words` of a `wait`/`assert`, the
    /// `contains` of a `log`).
    pub fn with_count(&self, n: i64) -> Step {
        use crate::live_numbers::fill;
        let all = |v: &[String]| v.iter().map(|s| fill(s, n)).collect::<Vec<_>>();
        let target = |t: &Target| Target {
            name: all(&t.name),
            contains: all(&t.contains),
            words: all(&t.words),
            ..t.clone()
        };
        let mut s = self.clone();
        s.label = fill(&s.label, n);
        match &mut s.action {
            Action::Wait { target: t, .. } | Action::Assert { target: t, .. } => *t = target(t),
            Action::Log { contains, .. } => *contains = all(contains),
            _ => {}
        }
        s
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scenario {
    pub name: String,
    pub description: String,
    pub language: Option<String>,
    pub branch: Option<String>,
    pub allow: Vec<String>,
    /// Live: the texts an OCR step may click (see [`Policy::live_allow`]).
    pub live_allow: Vec<String>,
    pub settle: Duration,
    /// Every tree lookup finds its element only in sight (see [`Sight`]).
    pub require_visible: bool,
    pub stand: StandConfig,
    pub steps: Vec<Step>,
}

/// Default wait of `wait` (and of the dialog steps), seconds.
pub const DEFAULT_TIMEOUT_S: f64 = 20.0;

fn secs(v: f64, what: &str) -> Result<Duration, String> {
    if !(0.0..=3600.0).contains(&v) {
        return Err(format!("{what}: {v} is not 0…3600 seconds"));
    }
    Ok(Duration::from_secs_f64(v))
}

/// The application's placeholders ([`crate::app::App::placeholders`], such
/// as `{rexon_version}`: the version of the tree the robot was built from, so
/// a release scenario checks the About window without being edited for every
/// release) filled in a name or text.
pub fn with_placeholders(list: Vec<String>) -> Vec<String> {
    let marks = app().placeholders();
    list.into_iter()
        .map(|s| {
            marks
                .iter()
                .fold(s, |s, (mark, value)| s.replace(mark.as_str(), value))
        })
        .collect()
}

fn target_of(raw: &RawStep, n: usize) -> Result<Target, String> {
    Ok(Target {
        name: with_placeholders(raw.name.list()),
        contains: with_placeholders(raw.contains.list()),
        words: raw.words.list(),
        role: raw.role.list(),
        inside: raw.inside.list(),
        window: window_of(raw.window.as_deref(), n)?,
    })
}

fn region_of(raw: &RawRegion, n: usize) -> Result<Target, String> {
    Ok(Target {
        name: raw.name.list(),
        contains: raw.contains.list(),
        words: Vec::new(),
        role: raw.role.list(),
        inside: raw.inside.list(),
        window: window_of(raw.window.as_deref(), n)?,
    })
}

fn window_of(window: Option<&str>, n: usize) -> Result<WindowSel, String> {
    Ok(match window {
        None | Some("any") => WindowSel::Any,
        Some("main") => WindowSel::Main,
        Some("dialog") => WindowSel::Dialog,
        Some("child") => WindowSel::Child,
        Some(other) => {
            return Err(format!(
                "step {n}: window = \"{other}\" (main | dialog | child | any)"
            ))
        }
    })
}

fn states_of(raw: &RawStep, n: usize) -> Result<Vec<StateReq>, String> {
    raw.state
        .list()
        .into_iter()
        .map(|s| {
            let (present, st) = match s.strip_prefix('!') {
                Some(rest) => (false, rest.trim().to_string()),
                None => (true, s.trim().to_string()),
            };
            if !KNOWN_STATES.contains(&st.as_str()) {
                return Err(format!(
                    "step {n}: unknown state \"{st}\" ({})",
                    KNOWN_STATES.join(", ")
                ));
            }
            Ok(StateReq { state: st, present })
        })
        .collect()
}

/// Reads and checks a scenario. Errors name the step (1-based).
pub fn parse(text: &str) -> Result<Scenario, String> {
    let raw: RawScenario = toml::from_str(text).map_err(|e| format!("scenario: {e}"))?;
    if raw.name.trim().is_empty() {
        return Err("scenario: `name` is empty".to_string());
    }
    if raw.steps.is_empty() {
        return Err("scenario: no [[step]]".to_string());
    }
    for a in &raw.allow {
        if a.trim().trim_end_matches('*').trim().is_empty() {
            return Err("scenario: an empty entry in `allow`".to_string());
        }
        if looks_like_password_prompt(a) {
            return Err(format!(
                "scenario: `allow` cannot list \"{a}\": password prompts are never touched"
            ));
        }
    }
    for k in raw.stand.env.keys() {
        // The stand's isolation lives in these: a scenario may not undo it.
        const LOCKED: &[&str] = &[
            "HOME",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "DBUS_SESSION_BUS_ADDRESS",
            "DBUS_SYSTEM_BUS_ADDRESS",
            "AT_SPI_BUS_ADDRESS",
            "XDG_RUNTIME_DIR",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "XDG_STATE_HOME",
            "PATH",
        ];
        if LOCKED.contains(&k.as_str()) {
            return Err(format!(
                "scenario: [stand] env cannot set {k} (the stand's isolation)"
            ));
        }
    }
    let probe = StandDirs {
        home: "/h".into(),
        config: "/c".into(),
        data: "/d".into(),
        cache: "/k".into(),
        state: "/s".into(),
    };
    for h in &raw.stand.hide {
        if h.is_empty() || h.contains('/') || h == "." || h == ".." {
            return Err(format!(
                "[stand] hide: \"{h}\" is not a program name (no slash)"
            ));
        }
    }
    for sh in &raw.stand.share {
        let (dir, _) = sh.rsplit_once('/').unwrap_or(("", sh));
        if dir.contains('*') || sh.ends_with("/*") {
            return Err(format!(
                "scenario: share \"{sh}\": a * only in the last part, with a fixed part beside it"
            ));
        }
        if probe.resolve(sh).is_none() {
            return Err(format!(
                "scenario: share \"{sh}\" is not a plain path under ~/ or $XDG_{{CONFIG,DATA,CACHE,STATE}}_HOME/"
            ));
        }
    }
    for f in &raw.stand.files {
        if probe.resolve(&f.path).is_none() {
            return Err(format!(
                "scenario: [[stand.file]] path \"{}\" is not a plain path under ~/ or $XDG_{{CONFIG,DATA,CACHE,STATE}}_HOME/",
                f.path
            ));
        }
        if let Some(from) = &f.from {
            if !f.text.is_empty() {
                return Err(format!(
                    "scenario: [[stand.file]] {}: text or from, not both",
                    f.path
                ));
            }
            // A file of the system the stand runs on — a VM guest's package
            // file (`/usr/share/hypr/hyprland.lua`), or on the ordinary stand
            // a package file of this machine (Wine's `aero.msstyles`) — is
            // taken as it is there, read only.
            let system = system_stand_file(from).is_some();
            if !plain_relative(from) && !system {
                return Err(format!(
                    "scenario: [[stand.file]] {}: from = \"{from}\" is not a plain path from the tree root",
                    f.path
                ));
            }
        }
    }
    for it in &raw.stand.store_items {
        if it.id.trim().is_empty() || it.name.trim().is_empty() {
            return Err("scenario: [[stand.store_item]] needs id and name".to_string());
        }
        for (key, value) in [("preview", &it.preview), ("file", &it.file)] {
            if let Some(path) = value {
                if !plain_relative(path) {
                    return Err(format!(
                        "scenario: [[stand.store_item]] {}: {key} = \"{path}\" is not a plain path from the tree root",
                        it.id
                    ));
                }
            }
        }
        if !app().store_section_ok(&it.section) {
            return Err(format!(
                "scenario: [[stand.store_item]] section \"{}\" is not a section with a store in {}",
                it.section,
                app().name()
            ));
        }
    }
    check_stand_fakes(&raw.stand)?;
    check_stand_system(&raw.stand)?;
    if let Some(net) = &raw.stand.network {
        net.check(raw.stand.offline)?;
    }
    if let Some([w, h]) = raw.stand.screen {
        if !(640..=7680).contains(&w) || !(480..=4320).contains(&h) {
            return Err(format!(
                "scenario: [stand] screen = [{w}, {h}]: from 640×480 up to 7680×4320"
            ));
        }
    }
    if let Some(p) = raw.stand.panel {
        let (_, sh) = raw.stand.screen_size();
        if p == 0 || p > sh / 4 {
            return Err(format!(
                "scenario: [stand] panel = {p}: from 1 up to a quarter of the screen height ({})",
                sh / 4
            ));
        }
    }
    if let Some(wm) = raw.stand.window_manager.as_deref() {
        if !WINDOW_MANAGERS.contains(&wm) {
            return Err(format!(
                "scenario: [stand] window_manager = {wm:?}: one of {}",
                WINDOW_MANAGERS.join(", ")
            ));
        }
        if raw.stand.panel.is_some() {
            return Err(
                "scenario: [stand] window_manager and panel together: the window manager \
                        computes the free area itself"
                    .into(),
            );
        }
        if raw.stand.desktop.is_some() {
            return Err(
                "scenario: [stand] window_manager and desktop together: a desktop stand \
                        brings its own"
                    .into(),
            );
        }
    }
    if let Some(a) = raw
        .stand
        .window_args
        .iter()
        .find(|a| a.is_empty() || a.contains('\0'))
    {
        return Err(format!(
            "scenario: [stand] window_args: {a:?} is not an argument"
        ));
    }
    if let Some([w, h]) = raw.stand.window_size {
        let (sw, sh) = raw.stand.screen_size();
        if w < 320 || h < 240 || w > sw || h > sh {
            return Err(format!(
                "scenario: [stand] window_size = [{w}, {h}]: from 320×240 up to the stand screen {sw}×{sh}"
            ));
        }
    }
    if let Some(k) = raw.stand.window_kind.as_deref() {
        if WindowKind::named(k).is_none() {
            return Err(format!(
                "scenario: [stand] window_kind = \"{k}\" (appimage or package)"
            ));
        }
    }
    let desktop = raw.stand.desktop.as_deref();
    if let Some(d) = desktop {
        let session = crate::desktop_stand::SESSION_KINDS.contains(&d);
        if raw.stand.vm.is_some() != session
            || !(session || crate::desktop_stand::DESKTOP_KINDS.contains(&d))
        {
            return Err(format!(
                "scenario: [stand] desktop = \"{d}\" ({} on this machine's stand; {} with [stand] vm: the guest session's own)",
                crate::desktop_stand::DESKTOP_KINDS.join(", "),
                crate::desktop_stand::SESSION_KINDS.join(", ")
            ));
        }
        let web_page = raw.stand.web_page.as_deref().map(str::trim);
        if !raw.stand.window
            && web_page.is_none()
            && raw
                .stand
                .wallpaper
                .as_deref()
                .is_none_or(|w| w.trim().is_empty())
        {
            return Err(
                format!("scenario: [stand] desktop needs wallpaper (the source id the daemon shows), web_page (the wallpaper host shows it) or window = true ({} picks it)", app().name()),
            );
        }
        if let Some(page) = web_page {
            if !page.starts_with("~/") {
                return Err(format!(
                    "scenario: [stand] web_page = \"{page}\": a ~/ path of the stand HOME"
                ));
            }
            if raw.stand.window
                || raw.stand.wallpaper.is_some()
                || raw.stand.display_client.is_some()
            {
                return Err(
                    "scenario: [stand] web_page is shown by the wallpaper host: no wallpaper, display_client or window"
                        .to_string(),
                );
            }
        }
        if raw.stand.window && raw.stand.wallpaper.is_some() {
            return Err(
                format!("scenario: [stand] window = true: the wallpaper is picked in {}, not by the stand (no wallpaper)", app().name()),
            );
        }
        if !raw.stand.store_items.is_empty() {
            return Err("scenario: [stand] desktop: no store_item".to_string());
        }
        match raw.stand.display_spawn.as_deref() {
            None | Some("daemon") => {}
            Some("stand") => {
                if web_page.is_some() || raw.stand.window {
                    return Err("scenario: [stand] display_spawn = \"stand\": the stand starts the display client of the daemon it starts (no web_page, no window)".to_string());
                }
                if raw.stand.display_client.as_deref() == Some(crate::desktop_stand::PACKAGED) {
                    return Err("scenario: [stand] display_spawn = \"stand\" writes a display manifest; display_client = \"packaged\" writes none".to_string());
                }
            }
            Some(o) => {
                return Err(format!(
                    "scenario: [stand] display_spawn = \"{o}\" (daemon, stand)"
                ))
            }
        }
        if let Some(b) = raw.stand.background.as_deref() {
            if parse_rgb(b).is_none() {
                return Err(format!(
                    "scenario: [stand] background = \"{b}\" is not #rrggbb"
                ));
            }
        }
        // `share` is bound into the application window's view of HOME: only
        // a desktop stand with the window has someone to show it to.
        if !raw.stand.window && !raw.stand.share.is_empty() {
            return Err(format!(
                "scenario: [stand] desktop has no {} window: share needs window = true",
                app().name()
            ));
        }
    } else if raw.stand.wallpaper.is_some()
        || raw.stand.web_page.is_some()
        || raw.stand.display_client.is_some()
        || raw.stand.window
        || raw.stand.display_spawn.is_some()
        || raw.stand.background.is_some()
    {
        return Err(
            "scenario: [stand] wallpaper, web_page, display_client, display_spawn, background and window are for a desktop stand (desktop = ...)"
                .to_string(),
        );
    }
    if let Some(k) = raw.stand.session.as_deref() {
        if !crate::session_stand::kind_ok(k) {
            return Err(format!(
                "scenario: [stand] session = \"{k}\" ({}, or login:<command> in a VM stand)",
                crate::session_stand::SESSION_KINDS.join(", ")
            ));
        }
        if desktop.is_some()
            || raw.stand.tray
            || !raw.stand.share.is_empty()
            || !raw.stand.store_items.is_empty()
        {
            return Err(
                "scenario: [stand] session: no desktop, tray, share or store_item".to_string(),
            );
        }
        for b in &raw.stand.beacon {
            let (b, block) = crate::session_stand::beacon_spec(b);
            if block.is_some_and(|m| m.trim().is_empty() || m.contains(char::is_whitespace)) {
                return Err(format!(
                    "scenario: [stand] beacon \"{b}@…\": the block name is one word"
                ));
            }
            if b.is_empty()
                || !b
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.@".contains(c))
            {
                return Err(format!(
                    "scenario: [stand] beacon \"{b}\" is not a desktop id"
                ));
            }
        }
        const SESSION_STEPS: &[&str] = &[
            "starts",
            "run",
            "notification",
            "clipboard",
            "sleep",
            "note",
            "file",
        ];
        for (i, r) in raw.steps.iter().enumerate() {
            if !SESSION_STEPS.contains(&r.kind.as_str()) {
                return Err(format!(
                    "step {}: do = \"{}\" needs the application window; a session stand has {}",
                    i + 1,
                    r.kind,
                    SESSION_STEPS.join(", ")
                ));
            }
        }
    } else if raw.stand.session_wait.is_some()
        || !raw.stand.sync_args.is_empty()
        || !raw.stand.beacon.is_empty()
    {
        return Err("scenario: [stand] session_wait, sync_args and beacon are for a session stand (session = ...)".to_string());
    }
    if let Some(class) = raw.stand.x_class.as_deref() {
        if class.trim().is_empty() {
            return Err(
                "scenario: [stand] x_class is empty (the WM_CLASS of the window)".to_string(),
            );
        }
        if desktop.is_some() || raw.stand.session.is_some() || raw.stand.vm.is_some() {
            return Err(
                "scenario: [stand] x_class is for the plain stand (no desktop, session or vm)"
                    .to_string(),
            );
        }
        for (i, r) in raw.steps.iter().enumerate() {
            if !X_CLASS_STEPS.contains(&r.kind.as_str()) {
                return Err(format!(
                    "step {}: do = \"{}\" reads the accessibility tree; with [stand] x_class: {}",
                    i + 1,
                    r.kind,
                    X_CLASS_STEPS.join(", ")
                ));
            }
        }
    }
    let with_window = desktop.is_some() && raw.stand.window;
    let default_timeout = Duration::from_secs_f64(DEFAULT_TIMEOUT_S);
    let mut steps = Vec::new();
    // Marks of the `remember` steps so far, and whether each kept an area.
    let mut marks: Vec<(String, bool)> = Vec::new();
    for (i, r) in raw.steps.iter().enumerate() {
        let n = i + 1;
        let target = target_of(r, n)?;
        let need_target = |t: &Target| -> Result<(), String> {
            if t.is_empty() {
                Err(format!(
                    "step {n} ({}): needs name, contains or role",
                    r.kind
                ))
            } else {
                Ok(())
            }
        };
        let action = match r.kind.as_str() {
            "open" => {
                let section = r.section.list();
                if section.is_empty() {
                    return Err(format!("step {n} (open): needs section"));
                }
                Action::Open { section, sub: r.sub.list() }
            }
            "press" => {
                need_target(&target)?;
                Action::Press(target)
            }
            "choose" => {
                need_target(&target)?;
                Action::Choose(target)
            }
            "type" => {
                need_target(&target)?;
                let text = r.text.clone().ok_or_else(|| format!("step {n} (type): needs text"))?;
                Action::Type { target, text }
            }
            "key" => {
                let key = r.key.clone().ok_or_else(|| format!("step {n} (key): needs key"))?;
                if keysym(&key).is_none() {
                    return Err(format!("step {n} (key): unknown key \"{key}\" ({})", KEYS.iter().map(|k| k.0).collect::<Vec<_>>().join(", ")));
                }
                Action::Key(key)
            }
            "wait" => {
                need_target(&target)?;
                if r.seconds.is_some() && !r.gone {
                    return Err(format!(
                        "step {n} (wait): seconds is how long it stays gone (gone = true)"
                    ));
                }
                let hold = secs(r.seconds.unwrap_or(0.0), &format!("step {n}: seconds"))?;
                let within = r
                    .within_seconds
                    .map(|v| secs(v, &format!("step {n}: within_seconds")))
                    .transpose()?;
                if within.is_some() && r.gone {
                    return Err(format!("step {n} (wait): within_seconds is for an element that appears, not gone"));
                }
                if within.is_some() && i == 0 {
                    return Err(format!("step {n} (wait): within_seconds counts from the previous step; this is the first"));
                }
                Action::Wait { target, gone: r.gone, hold, within }
            }
            "assert" => {
                need_target(&target)?;
                let size = size_of(r, n)?;
                let beside = Beside {
                    right_of: r.right_of.as_ref().map(|x| x.name(n)).transpose()?.flatten(),
                    left_of: r.left_of.as_ref().map(|x| x.name(n)).transpose()?.flatten(),
                };
                if r.gone && !beside.is_empty() {
                    return Err(format!(
                        "step {n} (assert): right_of/left_of are checked on screen, not with gone"
                    ));
                }
                if r.gone && !size.is_empty() {
                    return Err(format!(
                        "step {n} (assert): a size is checked on screen, not with gone"
                    ));
                }
                if r.min_count == Some(0) {
                    return Err(format!("step {n} (assert): min_count is at least 1"));
                }
                if r.gone && r.min_count.is_some() {
                    return Err(format!(
                        "step {n} (assert): min_count counts on screen, not with gone"
                    ));
                }
                if r.gone && r.on_screen {
                    return Err(format!(
                        "step {n} (assert): on_screen is checked on screen, not with gone"
                    ));
                }
                Action::Assert {
                    target,
                    gone: r.gone,
                    states: states_of(r, n)?,
                    size,
                    min_count: r.min_count,
                    beside,
                    on_screen: r.on_screen,
                }
            }
            "order" => {
                let first = r.first.clone().ok_or_else(|| format!("step {n} (order): needs first"))?;
                Action::Order { names: r.names.clone(), first }
            }
            "align" => {
                need_target(&target)?;
                let max_gap = r.max_gap.unwrap_or(DEFAULT_ALIGN_GAP);
                if max_gap < 0 {
                    return Err(format!("step {n} (align): max_gap is negative"));
                }
                Action::Align { target, max_gap, except: r.except.clone() }
            }
            "pictures" => {
                need_target(&target)?;
                let part = r.part.unwrap_or([0.0, 0.0, 1.0, 1.0]);
                let [l, t, rt, b] = part;
                if !(0.0..=1.0).contains(&l)
                    || !(0.0..=1.0).contains(&t)
                    || !(0.0..=1.0).contains(&rt)
                    || !(0.0..=1.0).contains(&b)
                    || rt <= l
                    || b <= t
                {
                    return Err(format!(
                        "step {n} (pictures): part = [left, top, right, bottom], shares 0…1, right > left, bottom > top"
                    ));
                }
                let flat = r.flat.unwrap_or(DEFAULT_FLAT_SHARE);
                if !(flat > 0.0 && flat <= 1.0) {
                    return Err(format!("step {n} (pictures): flat is a share 0…1"));
                }
                Action::Pictures {
                    target,
                    size: size_of(r, n)?,
                    part,
                    waiting: r.waiting.clone(),
                    flat,
                }
            }
            "unique" => {
                need_target(&target)?;
                Action::Unique {
                    target,
                    size: size_of(r, n)?,
                }
            }
            "own_pictures" => {
                need_target(&target)?;
                let part = r.part.unwrap_or([0.0, 0.0, 1.0, 1.0]);
                let [l, t, rt, b] = part;
                if ![l, t, rt, b].iter().all(|v| (0.0..=1.0).contains(v)) || rt <= l || b <= t {
                    return Err(format!(
                        "step {n} (own_pictures): part = [left, top, right, bottom], shares 0…1, right > left, bottom > top"
                    ));
                }
                let flat = r.flat.unwrap_or(DEFAULT_FLAT_SHARE);
                if !(flat > 0.0 && flat <= 1.0) {
                    return Err(format!("step {n} (own_pictures): flat is a share 0…1"));
                }
                let alike = r.alike.unwrap_or(DEFAULT_PICTURE_ALIKE);
                if !(alike > 0.0 && alike < 255.0) {
                    return Err(format!(
                        "step {n} (own_pictures): alike is a colour distance, above 0 and below 255"
                    ));
                }
                Action::OwnPictures {
                    target,
                    size: size_of(r, n)?,
                    part,
                    waiting: r.waiting.clone(),
                    flat,
                    alike,
                }
            }
            "rows" => {
                need_target(&target)?;
                let inner = r.inner.list();
                Action::Rows {
                    target,
                    inner: (!inner.is_empty()).then(|| Target {
                        role: inner,
                        ..Target::default()
                    }),
                    slack: slack_of(r, ROW_SLACK, n)?,
                }
            }
            "no_overlap" => {
                need_target(&target)?;
                let inner = r.inner.list();
                let mut target = target;
                if r.window.is_none() {
                    target.window = WindowSel::Main;
                }
                Action::NoOverlap {
                    target,
                    inner: (!inner.is_empty()).then(|| Target {
                        role: inner,
                        ..Target::default()
                    }),
                    slack: slack_of(r, DEFAULT_OVERLAP_SLACK, n)?,
                    ink: r.ink,
                }
            }
            "placeholders" => {
                need_target(&target)?;
                if r.placeholder.iter().all(|p| p.trim().is_empty()) {
                    return Err(format!("step {n} (placeholders): needs placeholder"));
                }
                Action::Placeholders {
                    target,
                    placeholder: r.placeholder.clone(),
                }
            }
            "scroll_bars" => {
                if !target.is_empty() {
                    return Err(format!(
                        "step {n} (scroll_bars): judges every scroll bar of the main window; give only min_length"
                    ));
                }
                let min_length = r.min_length.unwrap_or(DEFAULT_SCROLL_BAR_LENGTH);
                if min_length <= 0 {
                    return Err(format!("step {n} (scroll_bars): min_length is positive"));
                }
                Action::ScrollBars { min_length }
            }
            "shot" => Action::Shot,
            "compare" => compare_of(r, &target, n)?,
            "sleep" => Action::Sleep(secs(r.seconds.ok_or_else(|| format!("step {n} (sleep): needs seconds"))?, "sleep")?),
            "note" => Action::Note(r.message.clone().ok_or_else(|| format!("step {n} (note): needs message"))?),
            "scroll" => {
                need_target(&target)?;
                let notches = r.notches.ok_or_else(|| format!("step {n} (scroll): needs notches"))?;
                if notches == 0 || notches.abs() > 50 {
                    return Err(format!("step {n} (scroll): notches is 1…50 down or -1…-50 up"));
                }
                let until = match r.until.as_deref().map(str::trim) {
                    None => None,
                    Some("") => return Err(format!("step {n} (scroll): until is empty")),
                    Some(_) if !r.ocr => {
                        return Err(format!("step {n} (scroll): until reads the screen, needs ocr = true"))
                    }
                    Some(u) => Some(Target {
                        contains: vec![u.to_string()],
                        window: target.window,
                        ..Target::default()
                    }),
                };
                Action::Scroll { target, notches, until }
            }
            "no_text" => {
                need_target(&target)?;
                if !r.ocr {
                    return Err(format!(
                        "step {n} (no_text): reads the screen, needs ocr = true"
                    ));
                }
                let notches = match r.notches {
                    None => None,
                    Some(k) if (1..=50).contains(&k) => Some(k),
                    Some(_) => {
                        return Err(format!(
                            "step {n} (no_text): notches is 1…50 (down, after each screen)"
                        ))
                    }
                };
                let max_rounds = match r.max_rounds {
                    None => 30,
                    Some(_) if notches.is_none() => {
                        return Err(format!(
                            "step {n} (no_text): max_rounds needs notches (one screen is read without them)"
                        ))
                    }
                    Some(k) if (1..=200).contains(&k) => k,
                    Some(_) => return Err(format!("step {n} (no_text): max_rounds is 1…200")),
                };
                Action::NoText {
                    target,
                    notches,
                    max_rounds,
                }
            }
            "journal" => {
                if !target.name.is_empty() || !target.contains.is_empty() || !target.role.is_empty() || !target.inside.is_empty() {
                    return Err(format!("step {n} (journal): reads every text area of the window; give only window"));
                }
                Action::Journal { window: if r.window.is_some() { target.window } else { WindowSel::Main } }
            }
            "home_paths" => {
                if !target.name.is_empty() || !target.contains.is_empty() || !target.role.is_empty() || !target.inside.is_empty() {
                    return Err(format!("step {n} (home_paths): reads the whole window; give only window"));
                }
                Action::HomePaths { window: if r.window.is_some() { target.window } else { WindowSel::Main } }
            }
            "untranslated" => {
                if !target.name.is_empty() || !target.contains.is_empty() || !target.role.is_empty() || !target.inside.is_empty() {
                    return Err(format!("step {n} (untranslated): looks at the whole window; give only window and allow_english"));
                }
                if r.allow_english.iter().any(|a| a.trim().trim_matches('*').trim().is_empty()) {
                    return Err(format!("step {n} (untranslated): an empty entry in allow_english"));
                }
                Action::Untranslated {
                    window: if r.window.is_some() { target.window } else { WindowSel::Main },
                    allow: r.allow_english.clone(),
                }
            }
            "fits" => {
                if !target.is_empty() || r.window.is_some() {
                    return Err(format!("step {n} (fits): looks at the whole main window; give no name, role or window"));
                }
                let (vertical, horizontal) = match r.axis.as_deref() {
                    None | Some("vertical") => (true, false),
                    Some("horizontal") => (false, true),
                    Some("both") => (true, true),
                    Some(o) => {
                        return Err(format!(
                            "step {n} (fits): axis = \"{o}\": vertical, horizontal or both"
                        ))
                    }
                };
                Action::Fits {
                    vertical,
                    horizontal,
                }
            }
            "accessible" => {
                if !target.name.is_empty() || !target.contains.is_empty() || !target.role.is_empty() || !target.inside.is_empty() {
                    return Err(format!("step {n} (accessible): looks at the whole window; give only window, except and allow_english"));
                }
                if r.except.iter().chain(&r.allow_english).any(|a| a.trim().trim_matches('*').trim().is_empty()) {
                    return Err(format!("step {n} (accessible): an empty entry in except or allow_english"));
                }
                Action::Accessible {
                    window: if r.window.is_some() { target.window } else { WindowSel::Main },
                    except: r.except.clone(),
                    allow: r.allow_english.clone(),
                }
            }

            "position" => position_of(r, target, n)?,
            "reachable" => {
                need_target(&target)?;
                Action::Reachable { target }
            }
            "focus" => {
                need_target(&target)?;
                let key = r.key.clone().unwrap_or_else(|| "Tab".to_string());
                if focus_back_key(&key).is_none() {
                    return Err(format!(
                        "step {n} (focus): key = \"{key}\" (Tab, BackTab, Up, Down, Left, Right)"
                    ));
                }
                let presses = r.presses.unwrap_or(30);
                if presses == 0 || presses > 200 {
                    return Err(format!("step {n} (focus): presses is 1…200"));
                }
                if r.max_width.is_some_and(|w| w <= 0) {
                    return Err(format!("step {n} (focus): max_width must be positive"));
                }
                Action::Focus { target, key, presses, max_width: r.max_width }
            }
            "script" => {
                if !target.name.is_empty() {
                    return Err(format!("step {n} (script): select elements by role, contains or in, not by name"));
                }
                let script = match r.script.as_deref() {
                    Some(w) => Script::parse(w).ok_or_else(|| format!("step {n} (script): script = \"{w}\" (cyrillic | latin | greek | cjk)"))?,
                    None => return Err(format!("step {n} (script): needs script")),
                };
                let (min, max) = (r.min_count.unwrap_or(0), r.max_count);
                if r.min_count.is_none() && max.is_none() {
                    return Err(format!("step {n} (script): needs min_count or max_count"));
                }
                if max.is_some_and(|m| m < min) {
                    return Err(format!("step {n} (script): max_count is below min_count"));
                }
                let mut target = target;
                if r.window.is_none() {
                    target.window = WindowSel::Main;
                }
                Action::Script { target, script, min, max }
            }
            "full_text" => {
                need_target(&target)?;
                if r.min_count == Some(0) {
                    return Err(format!("step {n} (full_text): min_count is at least 1"));
                }
                let mut target = target;
                if r.window.is_none() {
                    target.window = WindowSel::Main;
                }
                Action::FullText { target, min: r.min_count.unwrap_or(1), tooltip: r.tooltip }
            }
            "not_blank" => {
                need_target(&target)?;
                let min_colors = r.min_colors.unwrap_or(DEFAULT_MIN_COLORS);
                let max_share = r.max_share.unwrap_or(DEFAULT_MAX_SHARE);
                if min_colors < 2 {
                    return Err(format!("step {n} (not_blank): min_colors is at least 2"));
                }
                if !(max_share > 0.0 && max_share < 1.0) {
                    return Err(format!("step {n} (not_blank): max_share {max_share} is not in (0, 1)"));
                }
                Action::NotBlank { target, min_colors, max_share }
            }
            "click_at" => click_of(r, &target, desktop.is_some(), n)?,
            "remember" => {
                let mark = r.mark.clone().filter(|m| !m.trim().is_empty()).ok_or_else(|| format!("step {n} (remember): needs mark"))?;
                if marks.iter().any(|(m, _)| *m == mark) {
                    return Err(format!("step {n} (remember): mark \"{mark}\" is used twice"));
                }
                let area = match &r.area {
                    Some(a) if a.w <= 0 || a.h <= 0 || a.x < 0 || a.y < 0 => {
                        return Err(format!("step {n} (remember): area needs x, y >= 0 and positive w, h"))
                    }
                    Some(a) => Some(crate::visual_compare::Rect { x: a.x, y: a.y, w: a.w, h: a.h }),
                    None => None,
                };
                marks.push((mark.clone(), area.is_some()));
                Action::Remember { mark, area }
            }
            "changed" | "unchanged" => {
                let mark = r.mark.clone().ok_or_else(|| format!("step {n} ({}): needs mark (a remember step before it)", r.kind))?;
                match marks.iter().find(|(m, _)| *m == mark) {
                    None => return Err(format!("step {n} ({}): no remember step with mark \"{mark}\" before it", r.kind)),
                    Some((_, false)) => return Err(format!("step {n} ({}): remember \"{mark}\" kept no area", r.kind)),
                    Some(_) => {}
                }
                let changed = r.kind == "changed";
                if changed && r.seconds.is_some() {
                    return Err(format!("step {n} (changed): waits by timeout; seconds is for unchanged"));
                }
                let hold = secs(r.seconds.unwrap_or(DEFAULT_HOLD_S), &format!("step {n}: seconds"))?;
                Action::Changed { mark, changed, hold, params: params_of(r, n)? }
            }
            "log" => {
                let log = r.log.clone().ok_or_else(|| format!("step {n} (log): needs log ({})", STAND_LOGS.join(", ")))?;
                if !STAND_LOGS.contains(&log.as_str()) {
                    return Err(format!("step {n} (log): log = \"{log}\" ({})", STAND_LOGS.join(", ")));
                }
                if desktop.is_none() && matches!(log.as_str(), "daemon" | "client" | "host" | "desktop") {
                    return Err(format!("step {n} (log): the {log} log is a desktop stand's"));
                }
                if log == "client" && raw.stand.display_spawn.as_deref() != Some("stand") {
                    return Err(format!("step {n} (log): the client log is the stand's display client's, with [stand] display_spawn = \"stand\""));
                }
                let contains = r.contains.list();
                if contains.is_empty() {
                    return Err(format!("step {n} (log): needs contains"));
                }
                if let Some(m) = &r.mark {
                    if !marks.iter().any(|(k, _)| k == m) {
                        return Err(format!("step {n} (log): no remember step with mark \"{m}\" before it"));
                    }
                }
                Action::Log { log, contains, gone: r.gone, since: r.mark.clone() }
            }
            "log_limit" => {
                let log = r.log.clone().unwrap_or_else(|| "window".to_string());
                if !STAND_LOGS.contains(&log.as_str()) {
                    return Err(format!("step {n} (log_limit): log = \"{log}\" ({})", STAND_LOGS.join(", ")));
                }
                if desktop.is_none() && matches!(log.as_str(), "daemon" | "client" | "host" | "desktop") {
                    return Err(format!("step {n} (log_limit): the {log} log is a desktop stand's"));
                }
                if !target.is_empty() || r.window.is_some() || r.gone {
                    return Err(format!("step {n} (log_limit): reads a log; give log, pattern, max, level and mark"));
                }
                let pattern = r.pattern.clone().ok_or_else(|| format!("step {n} (log_limit): needs pattern (a group around the number)"))?;
                crate::live_numbers::limit_pattern(&pattern).map_err(|e| format!("step {n} (log_limit): {e}"))?;
                let max = r.max.ok_or_else(|| format!("step {n} (log_limit): needs max"))?;
                if !max.is_finite() {
                    return Err(format!("step {n} (log_limit): max = {max} is not a number"));
                }
                let warn = match r.level.as_deref() {
                    None | Some("warn") => true,
                    Some("fail") => false,
                    Some(o) => return Err(format!("step {n} (log_limit): level = \"{o}\" (warn or fail)")),
                };
                if let Some(m) = &r.mark {
                    if !marks.iter().any(|(k, _)| k == m) {
                        return Err(format!("step {n} (log_limit): no remember step with mark \"{m}\" before it"));
                    }
                }
                Action::LogLimit { log, pattern, max, warn, since: r.mark.clone() }
            }
            "color" | "not_black" => {
                let k = r.kind.as_str();
                if desktop.is_none() {
                    return Err(format!("step {n} ({k}): needs a desktop stand"));
                }
                let area = match &r.area {
                    Some(a) if a.w > 0 && a.h > 0 && a.x >= 0 && a.y >= 0 => {
                        crate::visual_compare::Rect { x: a.x, y: a.y, w: a.w, h: a.h }
                    }
                    _ => return Err(format!("step {n} ({k}): needs area with x, y >= 0 and positive w, h")),
                };
                let black = k == "not_black";
                if black && (r.color.is_some() || r.absent) {
                    return Err(format!("step {n} (not_black): is color = \"#000000\" with absent = true already"));
                }
                let rgb = if black {
                    [0, 0, 0]
                } else {
                    let raw_rgb = r.color.as_deref().ok_or_else(|| format!("step {n} (color): needs color = \"#rrggbb\""))?;
                    parse_rgb(raw_rgb).ok_or_else(|| format!("step {n} (color): color = \"{raw_rgb}\" is not #rrggbb"))?
                };
                let threshold = match r.pixel_threshold {
                    None if black => DEFAULT_BLACK_THRESHOLD,
                    None => DEFAULT_COLOR_THRESHOLD,
                    Some(v) if (0..=255).contains(&v) => v as u8,
                    Some(v) => return Err(format!("step {n} ({k}): pixel_threshold {v} is not 0…255")),
                };
                let absent = black || r.absent;
                let share = r.share.unwrap_or(if absent { DEFAULT_ABSENT_SHARE } else { DEFAULT_COLOR_SHARE });
                if !(share > 0.0 && share <= 1.0) {
                    return Err(format!("step {n} ({k}): share {share} is not in (0, 1]"));
                }
                Action::Color { area, rgb, threshold, share, absent }
            }
            "stand_process" => {
                let process = r.process.clone().ok_or_else(|| format!("step {n} (stand_process): needs process ({})", STAND_PROCESSES.join(", ")))?;
                if !STAND_PROCESSES.contains(&process.as_str()) {
                    return Err(format!("step {n} (stand_process): process = \"{process}\" ({})", STAND_PROCESSES.join(", ")));
                }
                // The daemon may be the one the application started on any
                // stand; the client is the desktop stand's.
                if process != "daemon" && desktop.is_none() {
                    return Err(format!("step {n} (stand_process): the {process} needs a desktop stand"));
                }
                if process == "client" && raw.stand.display_spawn.as_deref() != Some("stand") {
                    return Err(format!("step {n} (stand_process): the client is the stand's with [stand] display_spawn = \"stand\" only"));
                }
                match (&r.stop, r.start) {
                    (Some(sig), false) if sig == "TERM" || sig == "KILL" => {}
                    (Some(sig), false) => return Err(format!("step {n} (stand_process): stop = \"{sig}\" (TERM, KILL)")),
                    (None, true) => {}
                    _ => return Err(format!("step {n} (stand_process): one of stop = \"TERM\"|\"KILL\" or start = true")),
                }
                Action::StandProcess { process, stop: r.stop.clone() }
            }
            "window_shot" => {
                if raw.stand.vm.is_some() || raw.stand.session.is_some() {
                    return Err(format!("step {n} (window_shot): pictures an X window of the stand's own display (not with vm or session)"));
                }
                let class = r.x_class.clone().filter(|c| !c.trim().is_empty()).ok_or_else(|| format!("step {n} (window_shot): needs x_class (the WM_CLASS)"))?;
                if !target.role.is_empty() || !target.inside.is_empty() || r.window.is_some() || r.ocr {
                    return Err(format!("step {n} (window_shot): pictures a window by its WM_CLASS; give x_class, name, contains, lacks, ocr_lang"));
                }
                let name = match target.name.as_slice() {
                    [] => None,
                    [one] if window_shot_stem(0, "", Some(one)).is_some() => Some(one.clone()),
                    _ => return Err(format!("step {n} (window_shot): name is one name of the picture (letters or digits)")),
                };
                if target.contains.iter().chain(&r.lacks).any(|t| t.trim().is_empty()) {
                    return Err(format!("step {n} (window_shot): an empty entry in contains or lacks"));
                }
                if let Some(l) = &r.ocr_lang {
                    let models: Vec<&str> = l.split('+').collect();
                    if models.iter().any(|m| m.is_empty() || !m.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
                        return Err(format!("step {n} (window_shot): ocr_lang = \"{l}\" (tesseract models joined by +, as \"eng+rus\")"));
                    }
                }
                Action::WindowShot { class, name, contains: target.contains.clone(), lacks: r.lacks.clone(), ocr_lang: r.ocr_lang.clone() }
            }
            "x_window" => {
                if desktop.is_none() {
                    return Err(format!("step {n} (x_window): needs a desktop stand"));
                }
                let class = r.x_class.clone().filter(|c| !c.trim().is_empty()).ok_or_else(|| format!("step {n} (x_window): needs x_class (the WM_CLASS)"))?;
                let state = r.state.list();
                let [state] = state.as_slice() else {
                    return Err(format!("step {n} (x_window): needs one state ({})", X_WINDOW_STATES.join(", ")));
                };
                if !X_WINDOW_STATES.contains(&state.as_str()) {
                    return Err(format!("step {n} (x_window): state = \"{state}\" ({})", X_WINDOW_STATES.join(", ")));
                }
                Action::XWindow { class, state: state.clone() }
            }
            "file" | "desktop_entry" => {
                let path = r.path.clone().ok_or_else(|| format!("step {n} ({}): needs path", r.kind))?;
                check_step_path(&path).map_err(|e| format!("step {n} ({}): path {e}", r.kind))?;
                if !target.name.is_empty() || !target.role.is_empty() || !target.inside.is_empty() || r.window.is_some() {
                    return Err(format!("step {n} ({}): looks at a file; give path{}", r.kind, if r.kind == "file" { ", contains, gone, min_count" } else { ", names, language" }));
                }
                if r.kind == "file" {
                    if r.gone && (!target.contains.is_empty() || r.min_count.is_some() || !r.lacks.is_empty()) {
                        return Err(format!("step {n} (file): gone means no such file; contains and min_count judge files that are there"));
                    }
                    if r.min_count == Some(0) {
                        return Err(format!("step {n} (file): min_count is at least 1 (gone = true: none)"));
                    }
                    if r.lacks.iter().any(|l| l.trim().is_empty()) {
                        return Err(format!("step {n} (file): an empty entry in lacks"));
                    }
                    Action::File { path, contains: target.contains.clone(), gone: r.gone, min_count: r.min_count, lacks: r.lacks.clone() }
                } else {
                    if !target.contains.is_empty() || r.gone {
                        return Err(format!("step {n} (desktop_entry): give path, names (the keys), language"));
                    }
                    let keys = if r.names.is_empty() {
                        vec!["Name".to_string(), "Comment".to_string(), "Exec".to_string()]
                    } else {
                        r.names.clone()
                    };
                    if r.except.iter().any(|e| e.trim().is_empty()) {
                        return Err(format!("step {n} (desktop_entry): an empty entry in except"));
                    }
                    Action::DesktopEntry { path, keys, language: r.language.clone(), except: r.except.clone() }
                }
            }
            "fetch" => {
                let url = r.url.clone().unwrap_or_default();
                if !["https://", "http://", "file://"].iter().any(|s| url.starts_with(s)) {
                    return Err(format!("step {n} (fetch): needs url (https://, http:// or file://)"));
                }
                if !target.name.is_empty() || !target.role.is_empty() || !target.inside.is_empty() || r.window.is_some() || r.ocr {
                    return Err(format!("step {n} (fetch): reads a page, not the window; give url, contains, lacks, untranslated, allow_english"));
                }
                if r.lacks.iter().any(|l| l.trim().is_empty()) {
                    return Err(format!("step {n} (fetch): an empty entry in lacks"));
                }
                if !r.untranslated && !r.allow_english.is_empty() {
                    return Err(format!("step {n} (fetch): allow_english goes with untranslated = true"));
                }
                Action::Fetch {
                    url,
                    contains: target.contains.clone(),
                    lacks: r.lacks.clone(),
                    untranslated: r.untranslated,
                    allow: r.allow_english.clone(),
                }
            }
            "stand_run" => {
                let command = r.command.clone().unwrap_or_default();
                if command.trim().is_empty() {
                    return Err(format!("step {n} (stand_run): needs command"));
                }
                if raw.stand.vm.is_some() {
                    return Err(format!("step {n} (stand_run): a VM stand runs commands with guest_run"));
                }
                if !target.name.is_empty() || !target.role.is_empty() || !target.inside.is_empty() || r.window.is_some() || r.background {
                    return Err(format!("step {n} (stand_run): runs a command; give command, contains, lacks"));
                }
                if r.lacks.iter().any(|l| l.trim().is_empty()) {
                    return Err(format!("step {n} (stand_run): an empty entry in lacks"));
                }
                Action::StandRun { command, contains: target.contains.clone(), lacks: r.lacks.clone() }
            }
            "guest_run" => {
                let command = r.command.clone().unwrap_or_default();
                if command.trim().is_empty() {
                    return Err(format!("step {n} (guest_run): needs command"));
                }
                if raw.stand.vm.is_none() {
                    return Err(format!(
                        "step {n} (guest_run): runs in the guest of a VM stand; the scenario has no [stand] vm"
                    ));
                }
                if !target.name.is_empty() || !target.role.is_empty() || !target.inside.is_empty() || r.window.is_some() {
                    return Err(format!("step {n} (guest_run): runs a command; give command, contains, background"));
                }
                if r.background && !target.contains.is_empty() {
                    return Err(format!(
                        "step {n} (guest_run): a background command is not waited for; contains judges a command that ends"
                    ));
                }
                Action::GuestRun { command, contains: target.contains.clone(), background: r.background }
            }
            "tray" => {
                if !raw.stand.tray {
                    return Err(format!("step {n} (tray): needs [stand] tray = true (a tray on the stand)"));
                }
                if !target.contains.is_empty() || !target.role.is_empty() || !target.inside.is_empty() || r.window.is_some() {
                    return Err(format!("step {n} (tray): finds the item by name (its id, title or tooltip); give name, menu, names"));
                }
                let menu = r.menu.list();
                if menu.iter().any(|m| m.trim().is_empty()) {
                    return Err(format!("step {n} (tray): an empty entry in menu"));
                }
                if !menu.is_empty() && !r.names.is_empty() {
                    return Err(format!("step {n} (tray): menu clicks an entry, names checks entries: one of them"));
                }
                Action::Tray { item: target.name.clone(), menu, names: r.names.clone() }
            }
            "relaunch" => {
                if !target.is_empty() || r.window.is_some() {
                    return Err(format!("step {n} (relaunch): starts the window again; give language and keep_profile"));
                }
                if desktop.is_some() {
                    return Err(format!("step {n} (relaunch): a desktop stand starts its own programs; not here"));
                }
                if let Some(l) = &r.language {
                    let ok = !l.is_empty()
                        && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@');
                    if !ok {
                        return Err(format!("step {n} (relaunch): language = \"{l}\" is not a language code (en, ru, pt_BR)"));
                    }
                }
                Action::Relaunch { language: r.language.clone(), keep_profile: r.keep_profile.unwrap_or(true) }
            }
            "no_warnings" => {
                if !target.is_empty() || r.window.is_some() {
                    return Err(format!("step {n} (no_warnings): reads the window's output; give except and mark"));
                }
                if r.except.iter().any(|e| e.trim().is_empty()) {
                    return Err(format!("step {n} (no_warnings): an empty entry in except"));
                }
                if let Some(m) = &r.mark {
                    if !marks.iter().any(|(k, _)| k == m) {
                        return Err(format!("step {n} (no_warnings): no remember step with mark \"{m}\" before it"));
                    }
                }
                Action::NoWarnings { allow: r.except.clone(), since: r.mark.clone() }
            }
            "called" => {
                let contains = r.contains.list();
                if contains.iter().all(|c| c.trim().is_empty()) {
                    return Err(format!("step {n} (called): needs contains (words of the call)"));
                }
                if !target.name.is_empty() || !target.role.is_empty() || !target.inside.is_empty() {
                    return Err(format!("step {n} (called): reads the calls of blocked commands; give contains, gone, after_lock"));
                }
                if let Some(l) = &r.after_lock {
                    if r.gone {
                        return Err(format!("step {n} (called): after_lock judges a call that came, not gone"));
                    }
                    if !raw.stand.hold_locks.iter().any(|h| h.path == *l) {
                        return Err(format!("step {n} (called): after_lock = \"{l}\" is not a [[stand.hold_lock]] path"));
                    }
                }
                Action::Called { contains, gone: r.gone, after_lock: r.after_lock.clone() }
            }
            "starts" | "run" | "notification" | "clipboard" => {
                if raw.stand.session.is_none() {
                    return Err(format!("step {n} ({}): needs a session stand ([stand] session = ...)", r.kind));
                }
                // `name` of a notification: its button's label on the guest's own desktop.
                let name_ok = r.kind == "notification" && raw.stand.session.as_deref() == Some(crate::session_stand::HERE);
                if (!target.name.is_empty() && !name_ok) || !target.role.is_empty() || !target.inside.is_empty() || r.window.is_some() {
                    return Err(format!("step {n} ({}): a session step has no window elements (no name, role, in, window; a notification's name only with session = \"here\")", r.kind));
                }
                match r.kind.as_str() {
                    "starts" => {
                        let program = r.program.clone().filter(|p| !p.trim().is_empty()).ok_or_else(|| format!("step {n} (starts): needs program (a desktop id)"))?;
                        if !raw.stand.beacon.iter().any(|b| crate::session_stand::beacon_spec(b).0 == program) {
                            return Err(format!("step {n} (starts): program \"{program}\" is not in [stand] beacon"));
                        }
                        let expect = r.expect.ok_or_else(|| format!("step {n} (starts): needs expect (how many starts)"))?;
                        if !(0..=100).contains(&expect) {
                            return Err(format!("step {n} (starts): expect = {expect}: 0…100"));
                        }
                        if let Some(h) = &r.how {
                            if h != "unit" && h != "direct" {
                                return Err(format!("step {n} (starts): how = \"{h}\" (unit, direct)"));
                            }
                        }
                        Action::Starts { program, expect: expect as u32, how: r.how.clone() }
                    }
                    "run" => {
                        if r.args.is_empty() {
                            return Err(format!("step {n} (run): needs args (the application's arguments)"));
                        }
                        if r.background && r.expect.is_some() {
                            return Err(format!("step {n} (run): background is not waited for: no expect"));
                        }
                        Action::RunApp {
                            args: r.args.clone(),
                            expect: r.expect.map(|e| e as i32),
                            contains: target.contains.clone(),
                            background: r.background,
                            program: r.program.clone().filter(|p| !p.trim().is_empty()),
                        }
                    }
                    "notification" => Action::Notification { contains: target.contains.clone(), press: r.key.clone(), button: target.name.clone() },
                    _ => {
                        if target.contains.is_empty() {
                            return Err(format!("step {n} (clipboard): needs contains"));
                        }
                        Action::Clipboard { contains: target.contains.clone() }
                    }
                }
            }
            "minimize" | "restore" => {
                if !with_window {
                    return Err(format!("step {n} ({}): needs a desktop stand with window = true", r.kind));
                }
                Action::Minimize { restore: r.kind == "restore" }
            }
            other => {
                return Err(format!(
                    "step {n}: unknown do = \"{other}\" (open, press, choose, type, key, wait, assert, position, not_blank, full_text, script, order, align, pictures, unique, own_pictures, rows, no_overlap, placeholders, scroll_bars, shot, compare, sleep, note, journal, home_paths, untranslated, fits, reachable, accessible, scroll, focus, click_at, remember, changed, unchanged, log, log_limit, color, not_black, stand_process, x_window, called, no_warnings, relaunch, tray, file, desktop_entry, minimize, restore, starts, run, notification, clipboard, guest_run, stand_run, fetch)"
                ))
            }
        };
        if !matches!(action, Action::Pictures { .. } | Action::OwnPictures { .. })
            && (r.part.is_some() || !r.waiting.is_empty() || r.flat.is_some())
        {
            return Err(format!(
                "step {n} ({}): part, waiting and flat are only for pictures and own_pictures",
                r.kind
            ));
        }
        if !matches!(action, Action::OwnPictures { .. }) && r.alike.is_some() {
            return Err(format!(
                "step {n} ({}): alike is only for own_pictures",
                r.kind
            ));
        }
        if !matches!(action, Action::Color { .. }) && r.absent {
            return Err(format!("step {n} ({}): absent is only for color", r.kind));
        }
        if !matches!(action, Action::Color { .. }) && (r.color.is_some() || r.share.is_some()) {
            return Err(format!(
                "step {n} ({}): color and share are only for color",
                r.kind
            ));
        }
        if !matches!(action, Action::Scroll { .. } | Action::NoText { .. }) && r.notches.is_some() {
            return Err(format!(
                "step {n} ({}): notches is only for scroll and no_text",
                r.kind
            ));
        }
        if !matches!(action, Action::Scroll { .. }) && r.until.is_some() {
            return Err(format!("step {n} ({}): until is only for scroll", r.kind));
        }
        if r.axis.is_some() && r.kind != "fits" {
            return Err(format!("step {n} ({}): axis is only for fits", r.kind));
        }
        if !matches!(
            action,
            Action::Untranslated { .. } | Action::Accessible { .. } | Action::Fetch { .. }
        ) && !r.allow_english.is_empty()
        {
            return Err(format!(
                "step {n} ({}): allow_english is only for untranslated, accessible and fetch",
                r.kind
            ));
        }
        if desktop.is_some()
            && matches!(
                action,
                Action::Open { .. } | Action::Order { .. } | Action::Compare { region: None, .. }
            )
        {
            return Err(format!(
                "step {n} ({}): a desktop stand has no {} window",
                r.kind,
                app().name()
            ));
        }
        let click = matches!(action, Action::ClickAt { .. });
        if !click
            && (r.x.is_some()
                || r.y.is_some()
                || r.point.is_some()
                || r.near.is_some()
                || r.button.is_some()
                || r.double)
        {
            return Err(format!(
                "step {n} ({}): x, y, point, near, button and double are only for click_at",
                r.kind
            ));
        }
        if !matches!(action, Action::Remember { .. } | Action::Color { .. }) && r.area.is_some() {
            return Err(format!(
                "step {n} ({}): area is only for remember and color",
                r.kind
            ));
        }
        if !matches!(
            action,
            Action::Remember { .. }
                | Action::Changed { .. }
                | Action::Log { .. }
                | Action::LogLimit { .. }
                | Action::NoWarnings { .. }
        ) && r.mark.is_some()
        {
            return Err(format!(
                "step {n} ({}): mark is only for remember, changed, unchanged, log, log_limit and no_warnings",
                r.kind
            ));
        }
        if !matches!(action, Action::Wait { .. }) && r.within_seconds.is_some() {
            return Err(format!(
                "step {n} ({}): within_seconds is only for wait",
                r.kind
            ));
        }
        if !matches!(action, Action::Tray { .. }) && !r.menu.list().is_empty() {
            return Err(format!("step {n} ({}): menu is only for tray", r.kind));
        }
        if !matches!(action, Action::Fetch { .. }) && (r.url.is_some() || r.untranslated) {
            return Err(format!(
                "step {n} ({}): url and untranslated are only for fetch",
                r.kind
            ));
        }
        if !matches!(action, Action::GuestRun { .. } | Action::StandRun { .. })
            && r.command.is_some()
        {
            return Err(format!(
                "step {n} ({}): command is only for guest_run and stand_run",
                r.kind
            ));
        }
        if !matches!(action, Action::GuestRun { .. } | Action::RunApp { .. }) && r.background {
            return Err(format!(
                "step {n} ({}): background is only for guest_run and run",
                r.kind
            ));
        }
        if !matches!(action, Action::File { .. } | Action::DesktopEntry { .. }) && r.path.is_some()
        {
            return Err(format!(
                "step {n} ({}): path is only for file and desktop_entry",
                r.kind
            ));
        }
        if (!matches!(action, Action::Relaunch { .. }) && r.keep_profile.is_some())
            || (!matches!(
                action,
                Action::Relaunch { .. } | Action::DesktopEntry { .. }
            ) && r.language.is_some())
        {
            return Err(format!(
                "step {n} ({}): language is only for relaunch and desktop_entry, keep_profile for relaunch (the scenario's language is a top-level key)",
                r.kind
            ));
        }
        if !matches!(action, Action::Called { .. }) && r.after_lock.is_some() {
            return Err(format!(
                "step {n} ({}): after_lock is only for called",
                r.kind
            ));
        }
        if !matches!(action, Action::Log { .. } | Action::LogLimit { .. }) && r.log.is_some() {
            return Err(format!(
                "step {n} ({}): log is only for log and log_limit",
                r.kind
            ));
        }
        if !matches!(action, Action::Assert { .. }) && r.on_screen {
            return Err(format!(
                "step {n} ({}): on_screen is only for assert",
                r.kind
            ));
        }
        if !matches!(action, Action::Assert { .. } | Action::XWindow { .. })
            && !r.state.list().is_empty()
        {
            return Err(format!(
                "step {n} ({}): state is only for assert and x_window",
                r.kind
            ));
        }
        if !matches!(action, Action::StandProcess { .. })
            && (r.process.is_some() || r.stop.is_some() || r.start)
        {
            return Err(format!(
                "step {n} ({}): process, stop and start are only for stand_process",
                r.kind
            ));
        }
        if !matches!(action, Action::XWindow { .. } | Action::WindowShot { .. })
            && r.x_class.is_some()
        {
            return Err(format!(
                "step {n} ({}): x_class is only for x_window and window_shot",
                r.kind
            ));
        }
        if !matches!(action, Action::WindowShot { .. }) && r.ocr_lang.is_some() {
            return Err(format!(
                "step {n} ({}): ocr_lang is only for window_shot",
                r.kind
            ));
        }
        if !matches!(
            action,
            Action::Assert { .. }
                | Action::Pictures { .. }
                | Action::Unique { .. }
                | Action::OwnPictures { .. }
        ) && [r.min_width, r.max_width, r.min_height, r.max_height]
            .iter()
            .any(Option::is_some)
            && !(matches!(action, Action::Focus { .. })
                && [r.min_width, r.min_height, r.max_height]
                    .iter()
                    .all(Option::is_none))
        {
            return Err(format!(
                "step {n} ({}): min_/max_width and _height are only for assert, pictures, unique and own_pictures (max_width also for focus)",
                r.kind
            ));
        }
        if !matches!(
            action,
            Action::Assert { .. }
                | Action::Script { .. }
                | Action::FullText { .. }
                | Action::File { .. }
        ) && r.min_count.is_some()
        {
            return Err(format!(
                "step {n} ({}): min_count is only for assert, script, full_text and file",
                r.kind
            ));
        }
        if !matches!(action, Action::Assert { .. } | Action::Position { .. })
            && (r.right_of.is_some() || r.left_of.is_some())
        {
            return Err(format!(
                "step {n} ({}): right_of and left_of are only for assert and position",
                r.kind
            ));
        }
        if (!matches!(action, Action::Align { .. } | Action::Position { .. })
            && r.max_gap.is_some())
            || (!matches!(
                action,
                Action::Align { .. }
                    | Action::Accessible { .. }
                    | Action::NoWarnings { .. }
                    | Action::DesktopEntry { .. }
            ) && !r.except.is_empty())
        {
            return Err(format!(
                "step {n} ({}): max_gap is only for align and position, except for align, accessible, no_warnings and desktop_entry",
                r.kind
            ));
        }
        if !matches!(action, Action::Rows { .. } | Action::NoOverlap { .. })
            && (!r.inner.list().is_empty() || r.slack.is_some())
        {
            return Err(format!(
                "step {n} ({}): inner and slack are only for rows and no_overlap",
                r.kind
            ));
        }
        if !matches!(action, Action::NoOverlap { .. }) && r.ink {
            return Err(format!("step {n} ({}): ink is only for no_overlap", r.kind));
        }
        if !matches!(action, Action::Placeholders { .. }) && !r.placeholder.is_empty() {
            return Err(format!(
                "step {n} ({}): placeholder is only for placeholders",
                r.kind
            ));
        }
        if !matches!(action, Action::Focus { .. }) && r.presses.is_some() {
            return Err(format!("step {n} ({}): presses is only for focus", r.kind));
        }
        if !matches!(action, Action::ScrollBars { .. }) && r.min_length.is_some() {
            return Err(format!(
                "step {n} ({}): min_length is only for scroll_bars",
                r.kind
            ));
        }
        if !matches!(action, Action::Position { .. })
            && (r.above.is_some() || r.below.is_some() || r.min_gap.is_some() || r.within.is_some())
        {
            return Err(format!(
                "step {n} ({}): above, below, min_gap and within are only for position",
                r.kind
            ));
        }
        if !matches!(action, Action::Script { .. }) && (r.script.is_some() || r.max_count.is_some())
        {
            return Err(format!(
                "step {n} ({}): script and max_count are only for script",
                r.kind
            ));
        }
        if !matches!(action, Action::FullText { .. }) && r.tooltip {
            return Err(format!(
                "step {n} ({}): tooltip is only for full_text",
                r.kind
            ));
        }
        if !matches!(action, Action::NotBlank { .. })
            && (r.min_colors.is_some() || r.max_share.is_some())
        {
            return Err(format!(
                "step {n} ({}): min_colors and max_share are only for not_blank",
                r.kind
            ));
        }
        let compare = matches!(action, Action::Compare { .. });
        let pictured = compare || matches!(action, Action::Changed { .. });
        let colour = matches!(action, Action::Color { .. });
        if (!compare && (r.golden.is_some() || r.region.is_some()))
            || (!pictured && (r.tolerance.is_some() || !r.mask.is_empty()))
            || (!pictured && !colour && r.pixel_threshold.is_some())
        {
            return Err(format!(
                "step {n} ({}): golden, region, tolerance, pixel_threshold and mask are only for compare",
                r.kind
            ));
        }
        if r.ocr {
            let fits = match &action {
                Action::Press(t)
                | Action::Wait { target: t, .. }
                | Action::Scroll { target: t, .. } => {
                    t.role.is_empty()
                        && t.inside.is_empty()
                        && !(t.name.is_empty() && t.contains.is_empty())
                }
                Action::Assert {
                    target: t,
                    states,
                    size,
                    min_count,
                    beside,
                    on_screen,
                    ..
                } => {
                    t.role.is_empty()
                        && t.inside.is_empty()
                        && states.is_empty()
                        && size.is_empty()
                        && min_count.is_none()
                        && beside.is_empty()
                        && !on_screen
                        && !(t.name.is_empty() && t.contains.is_empty())
                }
                Action::Untranslated { .. } => true,
                Action::NoText { target: t, .. } => {
                    t.role.is_empty()
                        && t.inside.is_empty()
                        && !(t.name.is_empty() && t.contains.is_empty())
                }
                Action::ClickAt {
                    point: ClickPoint::Text { target: t, .. },
                    ..
                } => t.role.is_empty() && t.inside.is_empty(),
                _ => false,
            };
            if !fits {
                return Err(format!(
                    "step {n} ({}): ocr is for press, wait, assert, scroll, no_text and untranslated, by name/contains only (no role, in, state or size: the screen has text, not elements)",
                    r.kind
                ));
            }
            // Live, OCR reads a picture of the application's own active
            // window, never the screen, and clicks only `live_allow` texts
            // inside it: a step opts in with `only = "both"` or `"live"`.
            if r.only
                .as_deref()
                .is_some_and(|o| o == "live" || o == "both")
                && matches!(action, Action::ClickAt { .. })
            {
                return Err(format!(
                    "step {n} ({}): a click at a screen point runs on the stand only",
                    r.kind
                ));
            }
        }
        // Clicks at screen points, pictures of screen areas and the stand's
        // logs exist only on the stand: a live run never clicks blindly at
        // the person's screen.
        let stand_only = matches!(
            action,
            Action::ClickAt { .. }
                | Action::Remember { .. }
                | Action::Changed { .. }
                | Action::Log { .. }
                | Action::LogLimit { .. }
                | Action::Color { .. }
                | Action::StandProcess { .. }
                | Action::XWindow { .. }
                | Action::WindowShot { .. }
                | Action::Minimize { .. }
                | Action::NotBlank { .. }
                | Action::FullText { .. }
                | Action::Called { .. }
                | Action::NoWarnings { .. }
                | Action::Relaunch { .. }
                | Action::Tray { .. }
                | Action::Starts { .. }
                | Action::RunApp { .. }
                | Action::Notification { .. }
                | Action::Clipboard { .. }
                | Action::Focus { .. }
        );
        let only = match r.only.as_deref() {
            // Golden pictures are taken on the stand (its screen, fonts and
            // theme); a live desktop draws differently, so compare is stand-only.
            None if compare || stand_only => Only::Stand,
            None if r.ocr || r.ink => Only::Stand,
            Some("live") | Some("both") if r.ink => {
                return Err(format!(
                    "step {n} ({}): ink reads the stand's screen only",
                    r.kind
                ))
            }
            Some("live") | Some("both") if compare => {
                return Err(format!(
                    "step {n} (compare): runs on the stand only (golden pictures are the stand's)"
                ))
            }
            Some("live") | Some("both") if stand_only => {
                return Err(format!(
                    "step {n} ({}): runs on the stand only (it clicks or reads the stand's screen and logs)",
                    r.kind
                ))
            }
            None => Only::Both,
            Some("stand") => Only::Stand,
            Some("live") => Only::Live,
            Some("both") if r.ocr => Only::Both,
            Some(o) => {
                return Err(format!(
                    "step {n}: only = \"{o}\" (stand | live; both for an ocr step)"
                ))
            }
        };
        let count_from = match &r.count_from {
            Some(c) => c.check(n)?,
            None => Vec::new(),
        };
        if !matches!(action, Action::LogLimit { .. })
            && (r.pattern.is_some() || r.max.is_some() || r.level.is_some())
        {
            return Err(format!(
                "step {n} ({}): pattern, max and level are only for log_limit",
                r.kind
            ));
        }
        match r.number_source.as_deref() {
            None => {}
            Some("fixed") if count_from.is_empty() => {}
            Some("fixed") => {
                return Err(format!(
                    "step {n} ({}): number_source = \"fixed\" and count_from together: a number is either a constant or computed",
                    r.kind
                ))
            }
            Some(o) => {
                return Err(format!(
                    "step {n} ({}): number_source = \"{o}\" (fixed; a computed number is count_from)",
                    r.kind
                ))
            }
        }
        let looked_for: Vec<&String> = match &action {
            Action::Wait { target: t, .. } | Action::Assert { target: t, .. } => {
                t.name.iter().chain(&t.contains).chain(&t.words).collect()
            }
            Action::Log { contains, .. } => contains.iter().collect(),
            _ => Vec::new(),
        };
        let placeholder = |s: &String| s.contains(crate::live_numbers::COUNT_PLACEHOLDER);
        if !count_from.is_empty() {
            if !matches!(
                action,
                Action::Wait { .. } | Action::Assert { .. } | Action::Log { .. }
            ) {
                return Err(format!(
                    "step {n} ({}): count_from is only for wait, assert and log",
                    r.kind
                ));
            }
            if !looked_for.iter().any(|s| placeholder(s)) {
                return Err(format!(
                    "step {n} ({}): count_from: put {{count}} where the number goes (name, contains or words)",
                    r.kind
                ));
            }
        } else if looked_for.iter().any(|s| placeholder(s))
            || r.label.as_ref().is_some_and(placeholder)
        {
            return Err(format!(
                "step {n} ({}): {{count}} needs count_from = {{ … }}",
                r.kind
            ));
        }
        // A tree lookup that may be bound to what is in sight: not a
        // screen read (in sight already) and not a `gone` (away from sight
        // is away).
        let finds = !r.ocr
            && matches!(
                action,
                Action::Press(_)
                    | Action::Choose(_)
                    | Action::Type { .. }
                    | Action::Wait { gone: false, .. }
                    | Action::Assert { gone: false, .. }
            );
        if r.visible && r.scroll {
            return Err(format!(
                "step {n} ({}): visible = true or scroll = true, not both",
                r.kind
            ));
        }
        if (r.visible || r.scroll) && !finds {
            return Err(format!(
                "step {n} ({}): visible and scroll are for press, choose, type, wait and assert that look for an element in the tree (not gone; an ocr step reads what is in sight already)",
                r.kind
            ));
        }
        if r.scroll && !raw.require_visible {
            return Err(format!(
                "step {n} ({}): scroll = true undoes the scenario's require_visible, which is not set (every step scrolls without it)",
                r.kind
            ));
        }
        let sight = if r.scroll {
            Sight::MayScroll
        } else if finds && (r.visible || raw.require_visible) {
            Sight::InSight
        } else {
            Sight::Any
        };
        let label = r.label.clone().unwrap_or_else(|| default_label(&action));
        let timeout = match r.timeout {
            Some(t) => secs(t, &format!("step {n}: timeout"))?,
            None => default_timeout,
        };
        let shot = r.shot.unwrap_or(raw.shots.unwrap_or(true))
            && !matches!(
                action,
                Action::Note(_)
                    | Action::Sleep(_)
                    | Action::Remember { .. }
                    | Action::Log { .. }
                    | Action::LogLimit { .. }
                    | Action::Called { .. }
                    | Action::NoWarnings { .. }
            );
        let settle = r
            .settle
            .map(|v| secs(v, &format!("step {n}: settle")))
            .transpose()?;
        steps.push(Step {
            action,
            label,
            timeout,
            settle,
            shot: shot || matches!(r.kind.as_str(), "shot"),
            optional: r.optional,
            only,
            ocr: r.ocr,
            count_from,
            sight,
        });
    }
    for l in &raw.stand.hold_locks {
        if let Some(after) = &l.after {
            if !steps.iter().any(|s| s.label == *after) {
                return Err(format!(
                    "scenario: [[stand.hold_lock]] {}: after = \"{after}\" is not the label of a step",
                    l.path
                ));
            }
        }
    }
    Ok(Scenario {
        name: raw.name,
        description: raw.description,
        language: raw.language,
        branch: raw.branch,
        allow: raw.allow,
        live_allow: raw.live_allow,
        settle: secs(raw.settle.unwrap_or(1.5), "settle")?,
        require_visible: raw.require_visible,
        stand: raw.stand,
        steps,
    })
}

fn default_label(a: &Action) -> String {
    match a {
        Action::Open { section, sub } => format!(
            "open {}{}",
            section.join("|"),
            sub.first().map(|s| format!(" / {s}")).unwrap_or_default()
        ),
        Action::Press(t) => format!("press {}", t.describe()),
        Action::Choose(t) => format!("choose {}", t.describe()),
        Action::Type { target, text } => format!("type \"{text}\" into {}", target.describe()),
        Action::Key(k) => format!("key {k}"),
        Action::Wait { target, gone, .. } => format!(
            "wait {}{}",
            if *gone { "until gone " } else { "" },
            target.describe()
        ),
        Action::Assert { target, gone, .. } => format!(
            "assert {}{}",
            if *gone { "not " } else { "" },
            target.describe()
        ),
        Action::Order { first, .. } => format!("assert \"{first}\" comes first"),
        Action::Align { target, .. } => {
            format!("assert {} sit at the start of the line", target.describe())
        }
        Action::Pictures { target, .. } => {
            format!("assert no {} shows an empty picture", target.describe())
        }
        Action::Unique { target, .. } => {
            format!("assert no two {} are one item", target.describe())
        }
        Action::OwnPictures { target, .. } => {
            format!("assert every {} shows its own picture", target.describe())
        }
        Action::Rows { target, .. } => {
            format!("assert the rows of {} are even", target.describe())
        }
        Action::NoOverlap { target, .. } => {
            format!("assert nothing of {} runs into anything", target.describe())
        }
        Action::Placeholders { target, .. } => {
            format!("assert no {} shows a placeholder", target.describe())
        }
        Action::ScrollBars { .. } => "assert every scroll bar runs along its view".to_string(),
        Action::Position {
            target,
            relation,
            max_gap,
            within_window,
            ..
        } => {
            let mut parts = Vec::new();
            if let Some((side, b)) = relation {
                parts.push(format!("{} {}", side.words(), b.describe()));
            }
            if let Some(m) = max_gap {
                parts.push(format!("at most {m} px apart"));
            }
            if *within_window {
                parts.push("inside the window".to_string());
            }
            format!("assert {} stands {}", target.describe(), parts.join(", "))
        }
        Action::Script {
            script, min, max, ..
        } => match max {
            Some(0) => format!("no {} text on screen", script.word()),
            Some(m) => format!("{min}…{m} {} texts on screen", script.word()),
            None => format!("at least {min} {} texts on screen", script.word()),
        },
        Action::NotBlank { target, .. } => format!("{} shows a picture", target.describe()),
        Action::Focus {
            target,
            key,
            max_width,
            ..
        } => match max_width {
            Some(w) => format!(
                "{key} reaches {}, its focus shows, at most {w} px wide",
                target.describe()
            ),
            None => format!("{key} reaches {}, its focus shows", target.describe()),
        },
        Action::FullText { target, .. } => format!("{} reads whole on screen", target.describe()),
        Action::Shot => "screenshot".to_string(),
        Action::Compare { region, golden, .. } => format!(
            "compare {} with {golden}",
            region
                .as_ref()
                .map(Target::describe)
                .unwrap_or_else(|| "the window".to_string())
        ),
        Action::Sleep(d) => format!("sleep {:.1} s", d.as_secs_f64()),
        Action::Note(_) => "note".to_string(),
        Action::Journal { .. } => "the progress journal reads well".to_string(),
        Action::HomePaths { .. } => "home paths on screen are written from ~".to_string(),
        Action::Untranslated { .. } => "no untranslated English on screen".to_string(),
        Action::NoText {
            target, notches, ..
        } => format!(
            "nothing on screen reads like {}{}",
            target.describe(),
            if notches.is_some() {
                " (the whole list, scrolled)"
            } else {
                ""
            }
        ),
        Action::Fits { .. } => "the page fits the window without scrolling".to_string(),
        Action::Reachable { target } => {
            format!(
                "{} is in view or a scroll bar reaches it (no wheel)",
                target.describe()
            )
        }
        Action::Accessible { .. } => {
            "every control on screen has a role and a readable name".to_string()
        }
        Action::Scroll {
            target,
            notches,
            until,
        } => format!(
            "scroll {} {} over {}{}",
            notches.abs(),
            if *notches > 0 { "down" } else { "up" },
            target.describe(),
            until
                .as_ref()
                .map(|u| format!(" until {} is on screen", u.describe()))
                .unwrap_or_default()
        ),
        Action::ClickAt {
            point,
            button,
            double,
        } => format!(
            "{}{} click at {}",
            if *double { "double " } else { "" },
            match button {
                MouseButton::Left => "left",
                MouseButton::Middle => "middle",
                MouseButton::Right => "right",
            },
            point.describe()
        ),
        Action::Remember { mark, .. } => format!("remember \"{mark}\""),
        Action::Changed { mark, changed, .. } => format!(
            "the area of \"{mark}\" {}",
            if *changed {
                "changed"
            } else {
                "did not change"
            }
        ),
        Action::File {
            path,
            contains,
            gone,
            ..
        } => {
            if *gone {
                format!("no file {path}")
            } else if contains.is_empty() {
                format!("the file {path}")
            } else {
                format!("the file {path} has \"{}\"", contains.join("\" + \""))
            }
        }
        Action::GuestRun {
            command,
            background,
            ..
        } => {
            let line = command.lines().next().unwrap_or_default();
            let short: String = line.chars().take(60).collect();
            let more = if short.len() < command.trim_end().len() {
                "…"
            } else {
                ""
            };
            if *background {
                format!("in the guest, start: {short}{more}")
            } else {
                format!("in the guest: {short}{more}")
            }
        }
        Action::StandRun { command, .. } => {
            let line = command.lines().next().unwrap_or_default();
            let short: String = line.chars().take(60).collect();
            let more = if short.len() < command.trim_end().len() {
                "…"
            } else {
                ""
            };
            format!("on the stand: {short}{more}")
        }
        Action::Fetch { url, .. } => format!("the page {url}"),
        Action::DesktopEntry { path, language, .. } => format!(
            "the shortcut {path}{}",
            language
                .as_deref()
                .map(|l| format!(" ({l})"))
                .unwrap_or_default()
        ),
        Action::Starts {
            program,
            expect,
            how,
        } => format!(
            "{program} started {expect} time(s){}",
            how.as_deref()
                .map(|h| format!(", by {h}"))
                .unwrap_or_default()
        ),
        Action::RunApp { args, program, .. } => format!(
            "run {} {}",
            program.clone().unwrap_or_else(|| app().name().to_string()),
            args.join(" ")
        ),
        Action::Notification {
            contains, press, ..
        } => format!(
            "notification «{}»{}",
            contains.join(" … "),
            press
                .as_deref()
                .map(|k| format!(", press {k}"))
                .unwrap_or_default()
        ),
        Action::Clipboard { contains } => format!("clipboard has «{}»", contains.join("», «")),
        Action::Tray { item, menu, names } => {
            let which = if item.is_empty() {
                "the tray icon".to_string()
            } else {
                format!("the tray icon \"{}\"", item.join("\" | \""))
            };
            if !menu.is_empty() {
                format!("{which}: menu → {}", menu.join(" → "))
            } else if !names.is_empty() {
                format!("{which}: the menu has {}", names.join(", "))
            } else {
                format!("{which}: activate")
            }
        }
        Action::Relaunch {
            language,
            keep_profile,
        } => format!(
            "start the window again{}, {}",
            language
                .as_deref()
                .map(|l| format!(" in {l}"))
                .unwrap_or_default(),
            if *keep_profile {
                "same profile"
            } else {
                "fresh profile"
            }
        ),
        Action::NoWarnings { since, .. } => format!(
            "no toolkit warnings in the window's output{}",
            since
                .as_deref()
                .map(|m| format!(" since \"{m}\""))
                .unwrap_or_default()
        ),
        Action::Called {
            contains,
            gone,
            after_lock,
        } => format!(
            "{} call with \"{}\"{}",
            if *gone { "no blocked" } else { "a blocked" },
            contains.join("\" + \""),
            after_lock
                .as_deref()
                .map(|l| format!(" after {l} was released"))
                .unwrap_or_default()
        ),
        Action::Log {
            log,
            contains,
            gone,
            ..
        } => format!(
            "the {log} log {} \"{}\"",
            if *gone { "has no" } else { "has" },
            contains.join("\" | \"")
        ),
        Action::LogLimit { log, max, .. } => format!("the numbers of the {log} log at most {max}"),
        Action::Color {
            area,
            rgb,
            absent: false,
            ..
        } => format!(
            "the area {}x{} at {},{} is #{:02x}{:02x}{:02x}",
            area.w, area.h, area.x, area.y, rgb[0], rgb[1], rgb[2]
        ),
        Action::Color {
            area,
            rgb: [0, 0, 0],
            absent: true,
            ..
        } => format!(
            "the area {}x{} at {},{} is not black",
            area.w, area.h, area.x, area.y
        ),
        Action::Color { area, rgb, .. } => format!(
            "the area {}x{} at {},{} is not #{:02x}{:02x}{:02x}",
            area.w, area.h, area.x, area.y, rgb[0], rgb[1], rgb[2]
        ),
        Action::StandProcess {
            process,
            stop: Some(sig),
        } => format!("SIG{sig} to the stand's {process}"),
        Action::StandProcess {
            process,
            stop: None,
        } => format!("start the stand's {process} again"),
        Action::XWindow { class, state } => format!("X windows of class {class} are {state}"),
        Action::WindowShot { class, .. } => format!("a picture of the X window of class {class}"),
        Action::Minimize { restore: false } => format!("minimize the {} window", app().name()),
        Action::Minimize { restore: true } => format!("restore the {} window", app().name()),
    }
}

/// A `click_at` step: x/y, `point = "empty"` (with `near`), or an element
/// (name/role/contains) — exactly one of them.
fn click_of(r: &RawStep, own: &Target, desktop: bool, n: usize) -> Result<Action, String> {
    let xy = match (r.x, r.y) {
        (Some(x), Some(y)) => Some((x, y)),
        (None, None) => None,
        _ => return Err(format!("step {n} (click_at): give both x and y")),
    };
    let element = !own.is_empty();
    let point = match (xy, r.point.as_deref(), element) {
        (Some((x, y)), None, false) => {
            if x < 0 || y < 0 {
                return Err(format!(
                    "step {n} (click_at): x and y are screen pixels, >= 0"
                ));
            }
            ClickPoint::At(x, y)
        }
        (None, Some("empty"), false) => {
            if !desktop {
                return Err(format!(
                    "step {n} (click_at): point = \"empty\" needs a desktop stand"
                ));
            }
            ClickPoint::EmptyDesktop {
                near: r.near.map(|[x, y]| (x, y)),
            }
        }
        (None, Some(p), false) => {
            return Err(format!("step {n} (click_at): point = \"{p}\" (empty)"))
        }
        (None, None, true) if r.ocr => ClickPoint::Text {
            target: own.clone(),
            dx: r.dx.unwrap_or(0),
            dy: r.dy.unwrap_or(0),
        },
        (None, None, true) => ClickPoint::Element(own.clone()),
        (None, None, false) => {
            return Err(format!(
                "step {n} (click_at): needs x and y, point, or an element (name, contains, role)"
            ))
        }
        _ => {
            return Err(format!(
                "step {n} (click_at): give x/y, point or an element — one of them"
            ))
        }
    };
    if (r.dx.is_some() || r.dy.is_some()) && !matches!(point, ClickPoint::Text { .. }) {
        return Err(format!(
            "step {n} (click_at): dx/dy are for a text read with ocr = true"
        ));
    }
    if matches!(point, ClickPoint::Text { .. })
        && (r.double || r.button.as_deref().is_some_and(|b| b != "left"))
    {
        return Err(format!(
            "step {n} (click_at): a click by a read text is a single left click"
        ));
    }
    if r.near.is_some() && !matches!(point, ClickPoint::EmptyDesktop { .. }) {
        return Err(format!(
            "step {n} (click_at): near is for point = \"empty\""
        ));
    }
    let button = match r.button.as_deref() {
        None | Some("left") => MouseButton::Left,
        Some("middle") => MouseButton::Middle,
        Some("right") => MouseButton::Right,
        Some(b) => {
            return Err(format!(
                "step {n} (click_at): button = \"{b}\" (left | middle | right)"
            ))
        }
    };
    Ok(Action::ClickAt {
        point,
        button,
        double: r.double,
    })
}

/// The comparison limits of a `compare` or `changed`/`unchanged` step.
fn params_of(r: &RawStep, n: usize) -> Result<crate::visual_compare::Params, String> {
    use crate::visual_compare::{Params, Rect};
    let mut params = Params::default();
    if let Some(t) = r.tolerance {
        if !(0.0..=1.0).contains(&t) {
            return Err(format!(
                "step {n} ({}): tolerance {t} is a share of the pixels, 0.0…1.0",
                r.kind
            ));
        }
        params.tolerance = t;
    }
    if let Some(p) = r.pixel_threshold {
        params.pixel_threshold = u8::try_from(p)
            .map_err(|_| format!("step {n} ({}): pixel_threshold {p} is not 0…255", r.kind))?;
    }
    for m in &r.mask {
        if m.w <= 0 || m.h <= 0 {
            return Err(format!(
                "step {n} ({}): a mask needs a positive w and h",
                r.kind
            ));
        }
        params.mask.push(Rect {
            x: m.x,
            y: m.y,
            w: m.w,
            h: m.h,
        });
    }
    Ok(params)
}

/// A writing system a `script` step looks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Cyrillic,
    Latin,
    Greek,
    Cjk,
}

impl Script {
    pub fn parse(w: &str) -> Option<Script> {
        Some(match w.trim().to_ascii_lowercase().as_str() {
            "cyrillic" => Script::Cyrillic,
            "latin" => Script::Latin,
            "greek" => Script::Greek,
            "cjk" => Script::Cjk,
            _ => return None,
        })
    }

    pub fn word(self) -> &'static str {
        match self {
            Script::Cyrillic => "Cyrillic",
            Script::Latin => "Latin",
            Script::Greek => "Greek",
            Script::Cjk => "CJK",
        }
    }

    /// Is `c` a letter of this writing system?
    pub fn has_letter(self, c: char) -> bool {
        let u = c as u32;
        match self {
            Script::Cyrillic => {
                matches!(u, 0x0400..=0x052F | 0x1C80..=0x1C8F | 0x2DE0..=0x2DFF | 0xA640..=0xA69F)
            }
            Script::Latin => {
                c.is_ascii_alphabetic()
                    || (c.is_alphabetic() && matches!(u, 0x00C0..=0x024F | 0x1E00..=0x1EFF))
            }
            Script::Greek => matches!(u, 0x0370..=0x03FF | 0x1F00..=0x1FFF),
            Script::Cjk => {
                matches!(u, 0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF)
            }
        }
    }

    /// Does the text have at least one letter of this writing system?
    pub fn in_text(self, text: &str) -> bool {
        text.chars().any(|c| self.has_letter(c))
    }
}

/// `not_blank`: distinct colours a drawn picture has at least by default.
pub const DEFAULT_MIN_COLORS: usize = 64;
/// `not_blank`: the most common colour covers at most this share by default
/// (a Steam profile background fades to black at the bottom: 57 % one
/// colour, 155 colours — drawn; a one-colour fill or a placeholder glyph is
/// over 90 %).
pub const DEFAULT_MAX_SHARE: f64 = 0.9;

/// Which side of another element a `position` step wants its target on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    RightOf,
    LeftOf,
    Above,
    Below,
}

impl Side {
    pub fn words(self) -> &'static str {
        match self {
            Side::RightOf => "right of",
            Side::LeftOf => "left of",
            Side::Above => "above",
            Side::Below => "below",
        }
    }
}

/// A `position` step: the target, one of `right_of`/`left_of`/`above`/
/// `below` and/or `within = "window"`.
fn position_of(r: &RawStep, target: Target, n: usize) -> Result<Action, String> {
    if target.is_empty() {
        return Err(format!("step {n} (position): needs name, contains or role"));
    }
    let sides = [
        (Side::RightOf, &r.right_of),
        (Side::LeftOf, &r.left_of),
        (Side::Above, &r.above),
        (Side::Below, &r.below),
    ];
    let given: Vec<_> = sides
        .iter()
        .filter_map(|(side, raw)| raw.as_ref().map(|raw| (*side, raw)))
        .collect();
    if given.len() > 1 {
        return Err(format!(
            "step {n} (position): one of right_of, left_of, above, below per step"
        ));
    }
    let relation = match given.first() {
        Some((side, raw)) => {
            let b = raw.region(n)?;
            if b.is_empty() {
                return Err(format!(
                    "step {n} (position): {} needs name, contains or role",
                    side.words()
                ));
            }
            Some((*side, b))
        }
        None => None,
    };
    let within_window = match r.within.as_deref() {
        None => false,
        Some("window") => true,
        Some(o) => {
            return Err(format!(
                "step {n} (position): within = \"{o}\": only \"window\""
            ))
        }
    };
    if relation.is_none() && !within_window {
        return Err(format!(
            "step {n} (position): needs right_of, left_of, above, below or within = \"window\""
        ));
    }
    let min_gap = r.min_gap.unwrap_or(0);
    if min_gap < 0 {
        return Err(format!("step {n} (position): min_gap is negative"));
    }
    if let Some(m) = r.max_gap {
        if relation.is_none() {
            return Err(format!(
                "step {n} (position): max_gap needs right_of, left_of, above or below"
            ));
        }
        if m < min_gap {
            return Err(format!(
                "step {n} (position): max_gap {m} is less than min_gap {min_gap}"
            ));
        }
    }
    Ok(Action::Position {
        target: target.clone(),
        relation,
        min_gap,
        max_gap: r.max_gap,
        within_window,
    })
}

/// The judgement of a `position` step on rectangles `(x, y, w, h)` of the
/// screen: `a` on `side` of `b` with at least `min_gap` pixels between
/// them (and at most `max_gap`, when given), the two overlapping on the other axis (side by side, not one
/// diagonally away from the other); `window` — `a` wholly inside it.
/// Returns what was measured, or every rule broken.
/// The key that undoes a `focus` step's key (moves the focus back), or
/// `None` for a key the step does not take.
pub fn focus_back_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "Tab" => "BackTab",
        "BackTab" => "Tab",
        "Up" => "Down",
        "Down" => "Up",
        "Left" => "Right",
        "Right" => "Left",
        _ => return None,
    })
}

/// What a `focus` step reads from the two pictures of the element's band
/// (focused, then with the focus moved on): the pixels whose colour moved by
/// more than `threshold` in any channel, and the columns they span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FocusMark {
    pub changed: usize,
    pub left: i64,
    pub right: i64,
}

pub fn focus_mark(
    a: &crate::visual_compare::Rgba,
    b: &crate::visual_compare::Rgba,
    threshold: u8,
) -> FocusMark {
    let mut m = FocusMark {
        changed: 0,
        left: i64::MAX,
        right: -1,
    };
    if a.width != b.width || a.height != b.height {
        return m;
    }
    let w = a.width as usize;
    for (i, (p, q)) in a
        .data
        .chunks_exact(4)
        .zip(b.data.chunks_exact(4))
        .enumerate()
    {
        let moved = (0..3).any(|c| p[c].abs_diff(q[c]) > threshold);
        if moved {
            let x = (i % w) as i64;
            m.changed += 1;
            m.left = m.left.min(x);
            m.right = m.right.max(x);
        }
    }
    m
}

/// The verdict of a `focus` step on a [`FocusMark`]: the focus shows (at
/// least `min_changed` pixels changed) and its mark is at most `max_width`
/// wide. `band_x` is the screen x of the band's left edge.
pub fn check_focus_mark(
    m: FocusMark,
    band_x: i64,
    min_changed: usize,
    max_width: Option<i32>,
) -> Result<String, String> {
    if m.changed < min_changed {
        return Err(format!(
            "the focus does not show: {} pixel(s) of the element's band change when the focus leaves it (wanted at least {min_changed})",
            m.changed
        ));
    }
    let width = m.right - m.left + 1;
    let said = format!(
        "the focus shows: {} pixels change, the mark spans x {}…{} ({width} px)",
        m.changed,
        band_x + m.left,
        band_x + m.right
    );
    match max_width {
        Some(w) if width > i64::from(w) => Err(format!("{said}: wider than {w} px")),
        _ => Ok(said),
    }
}

pub fn check_position(
    a: (i32, i32, i32, i32),
    b: Option<(Side, (i32, i32, i32, i32))>,
    min_gap: i32,
    max_gap: Option<i32>,
    window: Option<(i32, i32, i32, i32)>,
) -> Result<String, String> {
    let (ax, ay, aw, ah) = a;
    let mut said = vec![format!("{aw}x{ah} at {ax},{ay}")];
    let mut bad = Vec::new();
    if let Some((side, (bx, by, bw, bh))) = b {
        let (gap, overlap, axis) = match side {
            Side::RightOf => (ax - (bx + bw), ay < by + bh && by < ay + ah, "vertically"),
            Side::LeftOf => (bx - (ax + aw), ay < by + bh && by < ay + ah, "vertically"),
            Side::Below => (ay - (by + bh), ax < bx + bw && bx < ax + aw, "horizontally"),
            Side::Above => (by - (ay + ah), ax < bx + bw && bx < ax + aw, "horizontally"),
        };
        said.push(format!(
            "{} {bw}x{bh} at {bx},{by} with a gap of {gap} px",
            side.words()
        ));
        if gap < min_gap {
            bad.push(format!(
                "not {} the other ({bw}x{bh} at {bx},{by}): gap {gap} px, wanted at least {min_gap}",
                side.words()
            ));
        }
        if let Some(max_gap) = max_gap.filter(|m| gap > *m) {
            bad.push(format!(
                "too far {} the other ({bw}x{bh} at {bx},{by}): gap {gap} px, wanted at most {max_gap}",
                side.words()
            ));
        }
        if !overlap {
            bad.push(format!(
                "does not overlap the other ({bw}x{bh} at {bx},{by}) {axis}: not side by side"
            ));
        }
    }
    if let Some((wx, wy, ww, wh)) = window {
        let mut out = Vec::new();
        if ax < wx {
            out.push(format!("left edge {} px out", wx - ax));
        }
        if ay < wy {
            out.push(format!("top edge {} px out", wy - ay));
        }
        if ax + aw > wx + ww {
            out.push(format!("right edge {} px out", ax + aw - (wx + ww)));
        }
        if ay + ah > wy + wh {
            out.push(format!(
                "bottom edge {} px below the window",
                ay + ah - (wy + wh)
            ));
        }
        if out.is_empty() {
            said.push(format!("inside the window {ww}x{wh} at {wx},{wy}"));
        } else {
            bad.push(format!(
                "not inside the window {ww}x{wh} at {wx},{wy}: {}",
                out.join(", ")
            ));
        }
    }
    if bad.is_empty() {
        Ok(said.join("; "))
    } else {
        Err(format!("{}: {}", said[0], bad.join("; ")))
    }
}

/// A `compare` step: the region (a `region = { ... }` table or the step's own
/// name/contains/role/in, not both), the golden path and the limits.
fn compare_of(r: &RawStep, own: &Target, n: usize) -> Result<Action, String> {
    let region = match (&r.region, own.is_empty() && own.inside.is_empty()) {
        (Some(_), false) => {
            return Err(format!(
                "step {n} (compare): give the element either as region = {{ ... }} or as name/role, not both"
            ))
        }
        (Some(reg), true) => {
            let t = region_of(reg, n)?;
            if t.is_empty() {
                return Err(format!(
                    "step {n} (compare): region needs name, contains or role"
                ));
            }
            Some(t)
        }
        (None, false) => {
            if own.is_empty() {
                return Err(format!("step {n} (compare): needs name, contains or role"));
            }
            Some(own.clone())
        }
        (None, true) => None,
    };
    let golden = r.golden.clone().ok_or_else(|| {
        format!("step {n} (compare): needs golden (a .png path from the tree root)")
    })?;
    if !golden_path_ok(&golden) {
        return Err(format!(
            "step {n} (compare): golden \"{golden}\" must be a relative .png path without .."
        ));
    }
    let params = params_of(r, n)?;
    Ok(Action::Compare {
        region,
        golden,
        params,
    })
}

/// A golden path is relative, under the tree, and a PNG.
fn golden_path_ok(p: &str) -> bool {
    let path = std::path::Path::new(p);
    !p.trim().is_empty()
        && path.is_relative()
        && path.extension().and_then(|e| e.to_str()) == Some("png")
        && !path
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
}

/// Where the golden picture of a scenario lies: `golden` is a path from the
/// root of the tree that holds the scenario (the folder above
/// `tools/robot-scenarios`), else from the scenario's own folder.
pub fn golden_file(scenario: &std::path::Path, golden: &str) -> std::path::PathBuf {
    let dir = scenario.parent().unwrap_or(std::path::Path::new("."));
    dir.ancestors()
        .find(|d| d.join("tools").join("robot-scenarios").is_dir())
        .unwrap_or(dir)
        .join(golden)
}

/// Makes the `from` of every `[[stand.file]]` an absolute path of the tree
/// that holds `scenario` (the same root as [`golden_file`]).
pub fn resolve_stand_files(scenario: &std::path::Path, stand: &mut StandConfig) {
    for f in &mut stand.files {
        if let Some(from) = &f.from {
            if system_stand_file(from).is_some() {
                continue;
            }
            f.from = Some(golden_file(scenario, from).to_string_lossy().into_owned());
        }
    }
    for it in &mut stand.store_items {
        for value in [&mut it.preview, &mut it.file] {
            if let Some(path) = value.as_deref() {
                *value = Some(golden_file(scenario, path).to_string_lossy().into_owned());
            }
        }
    }
}

/// Folders a `[[stand.file]]` may copy a file of this system from: the
/// packages' own files, never the person's.
pub const SYSTEM_FILE_ROOTS: &[&str] = &["/usr/share/", "/usr/lib/"];

/// `from` names a package file of the system (under [`SYSTEM_FILE_ROOTS`],
/// no `..`): its root.
pub fn system_stand_file(from: &str) -> Option<&'static str> {
    SYSTEM_FILE_ROOTS
        .iter()
        .copied()
        .find(|r| from.starts_with(r) && plain_relative(&from[r.len()..]))
}

/// The system files the stand copies that this machine does not have: the
/// scenario is skipped there (a package it reads is not installed). A VM's
/// files are the guest's, looked for there.
pub fn missing_system_files(stand: &StandConfig) -> Vec<String> {
    if stand.vm.is_some() {
        return Vec::new();
    }
    stand
        .files
        .iter()
        .filter_map(|f| f.from.as_deref())
        .filter(|from| system_stand_file(from).is_some() && !std::path::Path::new(from).is_file())
        .map(str::to_string)
        .collect()
}

/// Keys a step may press, with their X keysyms.
pub const KEYS: &[(&str, i32)] = &[
    ("Escape", 0xff1b),
    ("Return", 0xff0d),
    ("Enter", 0xff0d),
    ("Tab", 0xff09),
    // Shift+Tab: the keysym the server gives Tab with Shift held.
    ("BackTab", 0xfe20),
    ("space", 0x20),
    ("Up", 0xff52),
    ("Down", 0xff54),
    ("Left", 0xff51),
    ("Right", 0xff53),
];

pub fn keysym(name: &str) -> Option<i32> {
    KEYS.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| *v)
}

/// What a key press may set off besides moving the focus or closing a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyEffect {
    /// Presses the focused element (Space).
    Focused,
    /// Presses the focused element or, in a dialog, its default button
    /// (Return, Enter of the keypad).
    FocusedOrDefault,
}

/// What a walk with Tab through one page found (the audit, per section).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TabWalk {
    /// Presses until the focus came back to the first stop; `None`: it never
    /// did within the walk (a trap, or more stops than presses).
    pub cycle: Option<usize>,
    /// Stops where no element showed the focus over AT-SPI.
    pub lost: usize,
    /// Stops on a control without a name.
    pub unnamed: usize,
    /// Focusable controls on screen Tab never reached, "[role] name", with
    /// how many of the same were missed.
    pub unreached: Vec<(String, usize)>,
}

/// Judges a Tab walk: `stops` — what held the focus after each press,
/// `(role, name)` or `None` when nothing did; `controls` — the focusable,
/// enabled controls on screen before the walk. Two controls of the same role
/// and name count as two: each needs a stop of its own.
pub fn judge_tab_walk(
    stops: &[Option<(String, String)>],
    controls: &[(String, String)],
) -> TabWalk {
    let mut w = TabWalk::default();
    let first = stops.first().cloned().flatten();
    if first.is_some() {
        w.cycle = (1..stops.len()).find(|&j| stops[j] == first);
    }
    let walked = &stops[..w.cycle.unwrap_or(stops.len())];
    w.lost = walked.iter().filter(|s| s.is_none()).count();
    w.unnamed = walked
        .iter()
        .flatten()
        .filter(|(_, n)| n.trim().is_empty())
        .count();
    let mut want: Vec<((String, String), usize)> = Vec::new();
    for c in controls {
        match want.iter_mut().find(|(k, _)| k == c) {
            Some((_, n)) => *n += 1,
            None => want.push((c.clone(), 1)),
        }
    }
    for ((role, name), n) in want {
        let seen = walked
            .iter()
            .flatten()
            .filter(|(r, m)| *r == role && *m == name)
            .count();
        if seen < n {
            w.unreached.push((format!("[{role}] \"{name}\""), n - seen));
        }
    }
    w
}

/// Keys that activate something, by X keysym: Return, KP_Enter, ISO_Enter,
/// space, KP_Space. Escape, Tab and the arrows only move or close.
pub const ACTIVATING_KEYSYMS: &[(i32, KeyEffect)] = &[
    (0xff0d, KeyEffect::FocusedOrDefault),
    (0xff8d, KeyEffect::FocusedOrDefault),
    (0xfe34, KeyEffect::FocusedOrDefault),
    (0x20, KeyEffect::Focused),
    (0xff80, KeyEffect::Focused),
];

/// What the key `keysym` sets off; `None` — it does not activate anything.
pub fn key_effect(keysym: i32) -> Option<KeyEffect> {
    ACTIVATING_KEYSYMS
        .iter()
        .find(|(k, _)| *k == keysym)
        .map(|(_, e)| *e)
}

/// An element an activating key would act on: the focused one or a default
/// button. `context` — the title of its window when it is not the main one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyTarget<'a> {
    pub role: &'a str,
    pub name: &'a str,
    pub context: &'a str,
}

/// The safety door for a key press. A key that activates something (see
/// [`ACTIVATING_KEYSYMS`]) is the same as pressing what it lands on, so it
/// passes only when [`action_allowed`] would let the robot press the focused
/// element — or type into it, when it is a text field — and, for Return, every
/// default button on screen. With no focused element seen nothing is known
/// about where the key goes, and it is refused.
///
/// * `focused` — the focused element of the window that takes the key (of
///   every Rexon window when the active one is not known);
/// * `defaults` — the buttons marked "default" in those windows.
pub fn key_allowed(
    name: &str,
    keysym: i32,
    focused: &[KeyTarget],
    defaults: &[KeyTarget],
    policy: &Policy,
) -> Result<(), String> {
    let Some(effect) = key_effect(keysym) else {
        return Ok(());
    };
    if focused.is_empty() {
        return Err(format!("no focused element is seen: \"{name}\" could press anything (a default button the scenario does not allow)"));
    }
    for f in focused {
        let res = if matches!(f.role, "text" | "entry") {
            action_allowed(f.role, f.name, f.context, Intent::SetText, "", policy)
        } else {
            action_allowed(f.role, f.name, f.context, Intent::Action, "Press", policy)
        };
        res.map_err(|e| {
            format!(
                "\"{name}\" would press the focused [{}] \"{}\": {e}",
                f.role,
                f.name.trim()
            )
        })?;
    }
    if effect == KeyEffect::FocusedOrDefault {
        for d in defaults {
            action_allowed(d.role, d.name, d.context, Intent::Action, "Press", policy).map_err(
                |e| {
                    format!(
                        "\"{name}\" would press the default button \"{}\": {e}",
                        d.name.trim()
                    )
                },
            )?;
        }
    }
    Ok(())
}

/// A file name piece for a step: `03-press-apply`.
pub fn file_slug(index: usize, label: &str) -> String {
    let mut s = String::new();
    for c in label.chars() {
        if c.is_alphanumeric() {
            s.extend(c.to_lowercase());
        } else if !s.ends_with('-') {
            s.push('-');
        }
        if s.chars().count() >= 40 {
            break;
        }
    }
    format!("{index:02}-{}", s.trim_matches('-'))
}

/// The file stem of a `window_shot` picture (and its text): the step's
/// `name` as it is written, slugged (`"03-settings"` → `03-settings`), else
/// `NN-<label>-window`. `None` for a name with no letter or digit.
pub fn window_shot_stem(index: usize, label: &str, name: Option<&str>) -> Option<String> {
    match name {
        Some(n) => {
            let s = file_slug(0, n);
            let s = s.strip_prefix("00-").unwrap_or(&s);
            (!s.is_empty()).then(|| s.to_string())
        }
        None => Some(format!("{}-window", file_slug(index, label))),
    }
}

/// A hint for a failed step: the window shows no text in the script of the
/// scenario's language. Scenarios name controls by their translated labels, so
/// a window that fell back to English (no catalog installed, as in a container
/// image that drops `/usr/share/locale`) fails every step with a bare
/// "not found"; this says why. Only languages with their own script are
/// judged (Latin-script languages share letters with English); `names` are the
/// labels on screen at the failure.
pub fn language_mismatch(language: &str, names: &[String]) -> Option<String> {
    let base = language.split(['_', '-', '.']).next().unwrap_or("");
    let in_script: fn(char) -> bool = match base {
        "ru" | "uk" | "be" | "bg" | "sr" => |c| ('\u{0400}'..='\u{04FF}').contains(&c),
        "zh" | "ja" => |c| ('\u{3040}'..='\u{9FFF}').contains(&c),
        _ => return None,
    };
    let lettered: Vec<&String> = names
        .iter()
        .filter(|n| n.chars().any(char::is_alphabetic))
        .collect();
    if lettered.len() < 3 || lettered.iter().any(|n| n.chars().any(in_script)) {
        return None;
    }
    Some(format!(
        "the window shows no {base} text ({} labels, e.g. \"{}\"): it is not in the \
         scenario language; is the translation catalog installed?",
        lettered.len(),
        lettered[0].trim()
    ))
}

// ─────────────────────────────────────────────────────────────────────────────
// Picking the element of one card
// ─────────────────────────────────────────────────────────────────────────────

/// What [`pick`] needs to know about one element of a tree walk (in reading
/// order, depth-first, as the robot reads the tree).
#[derive(Clone, Debug, Default)]
pub struct NodeView {
    pub depth: usize,
    pub role: String,
    pub name: String,
    pub description: String,
    pub text: String,
    pub showing: bool,
    /// Screen position (x, y) when the robot read it.
    pub pos: Option<(i32, i32)>,
}

/// The end (exclusive) of the subtree that starts at `i`.
fn subtree_end(nodes: &[NodeView], i: usize) -> usize {
    let d = nodes[i].depth;
    (i + 1..nodes.len())
        .find(|&j| nodes[j].depth <= d)
        .unwrap_or(nodes.len())
}

fn parent_of(nodes: &[NodeView], i: usize) -> Option<usize> {
    let d = nodes[i].depth;
    (0..i).rev().find(|&j| nodes[j].depth < d)
}

/// Every element that matches `target` and is on screen, in reading order,
/// limited to the card of an element named by `target.inside`.
///
/// "The card" of an anchor: climbing from the anchor through its ancestors,
/// the first ancestor whose subtree has matches. Matches are kept only when
/// no PEER of the anchor — an element with the anchor's role at the anchor's
/// depth whose name is the name of another card, i.e. another anchor-like
/// title — lies between the anchor and them in reading order. That keeps
/// both shapes Qt Quick publishes right: a card container with the title and
/// its buttons inside, and a flat list where the cards' items are siblings
/// (an `Item` without an accessible role is skipped, its children move up).
///
/// `peers` are the names that mark other cards (every title the scenario
/// does NOT mean); when empty, every element with the anchor's role and
/// depth and a non-empty name other than the anchor's counts as a peer
/// unless it matches the target itself.
pub fn pick(nodes: &[NodeView], target: &Target) -> Vec<usize> {
    let matches: Vec<usize> = (0..nodes.len())
        .filter(|&i| {
            nodes[i].showing
                && target.matches(
                    &nodes[i].role,
                    &nodes[i].name,
                    &nodes[i].description,
                    &nodes[i].text,
                )
        })
        .collect();
    if target.inside.is_empty() {
        return matches;
    }
    // "Title (description)" picks one of two cards with the same title.
    let anchor = |i: usize, x: &str| {
        same_name(x, &nodes[i].name)
            || (!nodes[i].description.is_empty()
                && normalize(x)
                    == normalize(&format!("{} ({})", nodes[i].name, nodes[i].description)))
    };
    let anchors: Vec<usize> = (0..nodes.len())
        .filter(|&i| nodes[i].showing && target.inside.iter().any(|x| anchor(i, x)))
        .collect();
    let mut out = Vec::new();
    for &a in &anchors {
        // An element of the same kind as the anchor (same role, same depth),
        // named, not the anchor itself and not a match: another card's title.
        let is_peer = |j: usize| {
            j != a
                && nodes[j].showing
                && nodes[j].role == nodes[a].role
                && nodes[j].depth == nodes[a].depth
                && !nodes[j].name.trim().is_empty()
                && !matches.contains(&j)
                && looks_like_title(&nodes[j].name)
        };
        let between_clear = |c: usize| {
            let (lo, hi) = if c > a { (a + 1, c) } else { (c + 1, a) };
            !(lo..hi).any(is_peer)
        };
        // The branch of `anc` that holds the match: when it is not the
        // anchor's own branch, it must not hold another card's title.
        let branch_clear = |anc: usize, m: usize| {
            let mut c = m;
            while let Some(p) = parent_of(nodes, c) {
                if p == anc {
                    break;
                }
                c = p;
            }
            let end = subtree_end(nodes, c);
            (c <= a && a < end) || !(c..end).any(is_peer)
        };
        let mut p = parent_of(nodes, a);
        while let Some(anc) = p {
            let end = subtree_end(nodes, anc);
            let inside: Vec<usize> = matches
                .iter()
                .copied()
                .filter(|&m| m > anc && m < end)
                .collect();
            if !inside.is_empty() {
                // Nearest after the anchor first, then before it.
                let mut ok: Vec<usize> = inside
                    .iter()
                    .copied()
                    .filter(|&m| m > a && between_clear(m) && branch_clear(anc, m))
                    .collect();
                if ok.is_empty() {
                    // Before the anchor: only when no other card's title comes
                    // first in this container (in a flat list that element
                    // belongs to the card above).
                    ok = inside
                        .iter()
                        .copied()
                        .rev()
                        .filter(|&m| {
                            m < a
                                && between_clear(m)
                                && branch_clear(anc, m)
                                && !(anc + 1..m).any(is_peer)
                        })
                        .collect();
                }
                out.extend(ok);
                break;
            }
            p = parent_of(nodes, anc);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// A name that can be the title of a card: not a status word or a number.
/// Badges like "Active", "Installed", "AUR" sit next to the title at the same
/// depth; they must not end the card.
fn looks_like_title(name: &str) -> bool {
    // i18n-exempt-begin: recognition data, status badges of the cards
    const BADGES: &[&str] = &[
        "active",
        "installed",
        "aur",
        "kde store",
        "new",
        "update",
        "активна",
        "активно",
        "активен",
        "установлено",
        "установлена",
    ];
    // i18n-exempt-end
    let n = core_name(name);
    // A paragraph is not a title: the body text of a pop-up question sits
    // between its title and its buttons and must not end that "card" (a
    // card title is a few words; a question is sentences).
    let paragraph = n.split_whitespace().count() > TITLE_MAX_WORDS;
    !paragraph && !BADGES.contains(&n.as_str()) && n.chars().any(char::is_alphabetic)
}

/// The longest name, in words, that still reads as a card title in
/// [`looks_like_title`]: long game names ("The Elder Scrolls V: Skyrim Special
/// Edition") fit, the sentences of a question's text do not.
const TITLE_MAX_WORDS: usize = 12;

/// `Ok(())` when `first` is on screen and comes before the others: the
/// elements named in `names`, or — when `names` is empty — every sibling of
/// the same role (the other cards of the grid). "Before" is the screen
/// position (top to bottom, then left to right) when it is known, otherwise
/// the reading order: a grid's delegates are published in the order they
/// were created, not in the order they are shown.
pub fn check_order(nodes: &[NodeView], names: &[String], first: &str) -> Result<(), String> {
    let named = |i: usize, name: &str| nodes[i].showing && same_name(&nodes[i].name, name);
    // A card is a list item; its title text carries the same name.
    let f = (0..nodes.len())
        .find(|&i| named(i, first) && nodes[i].role == "list item")
        .or_else(|| (0..nodes.len()).find(|&i| named(i, first)))
        .ok_or_else(|| format!("\"{first}\" is not on screen"))?;
    let others: Vec<usize> = if names.is_empty() {
        let d = nodes[f].depth;
        let parent = (0..f).rev().find(|&j| nodes[j].depth < d);
        let lo = parent.map_or(0, |p| p + 1);
        let hi = parent.map_or(nodes.len(), |p| subtree_end(nodes, p));
        (lo..hi)
            .filter(|&j| {
                j != f && nodes[j].depth == d && nodes[j].role == nodes[f].role && nodes[j].showing
            })
            .collect()
    } else {
        names
            .iter()
            .filter(|n| !same_name(n, first))
            .filter_map(|n| {
                (0..nodes.len())
                    .find(|&i| named(i, n) && nodes[i].role == nodes[f].role)
                    .or_else(|| (0..nodes.len()).find(|&i| named(i, n)))
            })
            .collect()
    };
    let before = |j: usize| match (nodes[j].pos, nodes[f].pos) {
        (Some((xj, yj)), Some((xf, yf))) => (yj, xj) < (yf, xf),
        _ => j < f,
    };
    let ahead: Vec<String> = others
        .into_iter()
        .filter(|&j| before(j))
        .map(|j| format!("\"{}\"", nodes[j].name))
        .collect();
    if ahead.is_empty() {
        Ok(())
    } else {
        Err(format!("\"{first}\" comes after {}", ahead.join(", ")))
    }
}

/// The widest gap `align` allows before a button by default, pixels: a layout
/// spacing (8) and a margin, far below the empty stretch a spacer leaves.
pub const DEFAULT_ALIGN_GAP: i32 = 24;

/// A label wider than this on the button's own line is a text stretched over
/// the row (`Layout.fillWidth`): its words start at its LEFT edge, the space
/// up to the button is empty. A narrower one ("Quality:") ends where its
/// text ends.
pub const ALIGN_WIDE_LABEL: i32 = 400;

/// How far above a button the text it stands under may end, pixels.
pub const ALIGN_REACH: i32 = 120;

/// One element of a window for [`check_left_aligned`]: role, name and the
/// rectangle on screen (x, y, width, height).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Placed {
    pub role: String,
    pub name: String,
    pub rect: (i32, i32, i32, i32),
}

/// Roles whose edges a button lines up with: texts and controls. Containers
/// (panels, scroll areas, the window) are no reference — they hold the
/// button.
const ALIGN_REFERENCE_ROLES: &[&str] = &[
    "label",
    "static",
    "heading",
    "paragraph",
    "push button",
    "toggle button",
    "combo box",
    "text",
    "entry",
    "password text",
    "spin button",
    "slider",
    "check box",
    "radio button",
    "link",
];

/// Where the line of `b` starts: the right edge of the control just before
/// it on the same line (a narrow label counts, a wide one by its left edge),
/// or the left edge of the text or control standing above it within
/// [`ALIGN_REACH`]. `None` when nothing is there to compare with.
fn line_start(items: &[Placed], b: usize) -> Option<i32> {
    const SLACK: i32 = 2;
    let (bx, by, bw, bh) = items[b].rect;
    let mut start: Option<i32> = None;
    for (j, e) in items.iter().enumerate() {
        let (ex, ey, ew, eh) = e.rect;
        if j == b || ew <= 0 || eh <= 0 || !ALIGN_REFERENCE_ROLES.contains(&e.role.as_str()) {
            continue;
        }
        // Something that holds the button (a card) is not before it.
        if ex <= bx && ex + ew >= bx + bw && ey <= by && ey + eh >= by + bh {
            continue;
        }
        // On one line when they overlap in height: a short label aligned to
        // the top of a taller button ("Quick choice: [Monochrome]") does not
        // cover the button's middle, yet it is the line the button follows.
        let same_line = ey < by + bh - SLACK && by < ey + eh - SLACK;
        let edge = if same_line && ex + ew <= bx + SLACK {
            let label = matches!(
                e.role.as_str(),
                "label" | "static" | "heading" | "paragraph"
            );
            if label && ew > ALIGN_WIDE_LABEL {
                ex
            } else {
                ex + ew
            }
        } else if !same_line
            && ey + eh <= by + SLACK
            && by - (ey + eh) <= ALIGN_REACH
            && ex <= bx + SLACK
        {
            ex
        } else {
            continue;
        };
        start = Some(start.map_or(edge, |s: i32| s.max(edge)));
    }
    start
}

/// The elements of `items` that match `target` (and are not named in
/// `except`) and do NOT sit at the start of their line: the empty space
/// between the line start ([`line_start`]) and the button is wider than
/// `max_gap`. A button pushed to the far edge by a spacer, or standing
/// after a text stretched over the row, is reported as
/// "\"Apply\" is 912 px from the start of its line (x 1640, line starts at 728)".
/// Left-to-right layouts only. Returns the number of elements judged and the
/// complaints.
/// An `except` entry of `align`: a name, or a prefix ending in `*` for row
/// actions whose names carry the row ("Disable · Bold", "Disable · Italic")
/// while a button of the same caption outside the list is still judged.
fn excused(entry: &str, name: &str) -> bool {
    match entry.strip_suffix('*') {
        Some(prefix) => {
            let p = normalize(prefix);
            !p.is_empty() && normalize(name).starts_with(&p)
        }
        None => same_name(entry, name),
    }
}

pub fn check_left_aligned(
    items: &[Placed],
    target: &Target,
    max_gap: i32,
    except: &[String],
) -> (usize, Vec<String>) {
    let mut judged = 0;
    let mut bad = Vec::new();
    for (i, it) in items.iter().enumerate() {
        if it.rect.2 <= 0
            || it.rect.3 <= 0
            || !target.matches(&it.role, &it.name, "", "")
            || except.iter().any(|x| excused(x, &it.name))
        {
            continue;
        }
        let Some(start) = line_start(items, i) else {
            continue;
        };
        judged += 1;
        let gap = it.rect.0 - start;
        if gap > max_gap {
            bad.push(format!(
                "\"{}\" is {gap} px from the start of its line (x {}, line starts at {start})",
                it.name, it.rect.0
            ));
        }
    }
    (judged, bad)
}

/// One element of a window for the layout checks ([`check_card_rows`],
/// [`check_placeholders`], [`check_scroll_bars`]): its depth in the tree
/// (the elements of a card follow it in reading order, deeper), role, name,
/// rectangle on screen (x, y, width, height; `None` when the toolkit gave
/// none), whether the toolkit draws it (VISIBLE: a stand-in hidden behind
/// the real picture is in the tree too) and whether it is in view (SHOWING).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Laid {
    pub depth: usize,
    pub role: String,
    pub name: String,
    pub rect: Option<(i32, i32, i32, i32)>,
    pub visible: bool,
    pub showing: bool,
}

/// How many pixels two edges may differ by and still count as one line.
pub const ROW_SLACK: i32 = 2;

/// How many pixels two rectangles of `no_overlap` may run into each other
/// unnoticed: Qt rounds a fractional layout to whole pixels both ways.
pub const DEFAULT_OVERLAP_SLACK: i32 = 1;

/// `slack` of a `rows` or `no_overlap` step: `default` when not given,
/// never negative.
fn slack_of(r: &RawStep, default: i32, n: usize) -> Result<i32, String> {
    match r.slack {
        None => Ok(default),
        Some(v) if v >= 0 => Ok(v),
        Some(v) => Err(format!("step {n} ({}): slack {v} is negative", r.kind)),
    }
}

/// The cards among `items`: every NAMED element that matches `target` and is
/// not inside another match, with the end (exclusive) of its subtree. A card
/// carries its title as its name; an unnamed container of the same role (the
/// page around the cards) is no card.
fn cards_of(items: &[Laid], target: &Target) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let d = items[i].depth;
        let end = (i + 1..items.len())
            .find(|&j| items[j].depth <= d)
            .unwrap_or(items.len());
        if !items[i].name.trim().is_empty()
            && target.matches(&items[i].role, &items[i].name, "", "")
        {
            out.push((i, end));
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// The cards (`target`) of `items` grouped in rows — the cards whose top
/// edges are within `slack` pixels ([`ROW_SLACK`] by default) — and judged:
/// the cards of a row have one
/// height (a short card next to a tall one is a ragged row), and the first
/// `inner` element of each card (its action button) has one top edge across
/// the row (a button right under its text jumps up and down along the row).
/// Cards without a rectangle are not judged; a card without an `inner`
/// element is judged by its height only. Two such rows that stand side by
/// side — the next one starts above the middle of the shortest card of the
/// one before — are one row of the screen whose cards do not share a top
/// edge (one card pushed down by a few pixels would otherwise make a row of
/// its own, never compared). Returns the number of cards judged,
/// the number of rows with more than one card and the complaints, e.g.
/// "row at y 412: the cards differ in height: \"Weather\" 180 px, \"Radio\" 204 px".
pub fn check_card_rows(
    items: &[Laid],
    target: &Target,
    inner: Option<&Target>,
    slack: i32,
) -> (usize, usize, Vec<String>) {
    struct Card {
        name: String,
        rect: (i32, i32, i32, i32),
        inner: Option<(String, i32)>,
    }
    let mut cards: Vec<Card> = cards_of(items, target)
        .into_iter()
        .filter_map(|(i, end)| {
            let rect = items[i].rect.filter(|r| r.2 > 0 && r.3 > 0)?;
            let inner = inner.and_then(|t| {
                items[i + 1..end].iter().find_map(|e| {
                    let r = e.rect.filter(|r| r.2 > 0 && r.3 > 0)?;
                    t.matches(&e.role, &e.name, "", "")
                        .then(|| (e.name.clone(), r.1))
                })
            });
            Some(Card {
                name: items[i].name.clone(),
                rect,
                inner,
            })
        })
        .collect();
    cards.sort_by_key(|c| (c.rect.1, c.rect.0));
    let judged = cards.len();
    let mut rows = 0;
    let mut bad = Vec::new();
    let mut start = 0;
    // The row before: its top edge and the middle of its shortest card.
    let mut before: Option<(i32, i32, String)> = None;
    while start < cards.len() {
        let top = cards[start].rect.1;
        let end = (start..cards.len())
            .find(|&j| cards[j].rect.1 - top > slack)
            .unwrap_or(cards.len());
        let row = &cards[start..end];
        start = end;
        let list = |v: Vec<String>| v.join(", ");
        if let Some((btop, middle, bname)) = before.take() {
            if top < middle {
                bad.push(format!(
                    "row at y {btop}: the tops are not on one line: \"{bname}\" at y {btop}, {}",
                    list(
                        row.iter()
                            .map(|c| format!("\"{}\" at y {}", c.name, c.rect.1))
                            .collect()
                    )
                ));
            }
        }
        let shortest = row.iter().map(|c| c.rect.3).min().unwrap_or(0);
        before = Some((top, top + shortest / 2, row[0].name.clone()));
        if row.len() < 2 {
            continue;
        }
        rows += 1;
        let (lo, hi) = row.iter().fold((i32::MAX, i32::MIN), |(lo, hi), c| {
            (lo.min(c.rect.3), hi.max(c.rect.3))
        });
        if hi - lo > slack {
            bad.push(format!(
                "row at y {top}: the cards differ in height: {}",
                list(
                    row.iter()
                        .map(|c| format!("\"{}\" {} px", c.name, c.rect.3))
                        .collect()
                )
            ));
        }
        let tops: Vec<(&Card, &(String, i32))> = row
            .iter()
            .filter_map(|c| c.inner.as_ref().map(|x| (c, x)))
            .collect();
        let (lo, hi) = tops
            .iter()
            .fold((i32::MAX, i32::MIN), |(lo, hi), (_, (_, y))| {
                (lo.min(*y), hi.max(*y))
            });
        if tops.len() > 1 && hi - lo > slack {
            bad.push(format!(
                "row at y {top}: the buttons are not on one line: {}",
                list(
                    tops.iter()
                        .map(|(c, (n, y))| format!("\"{}\" of \"{}\" at y {y}", n, c.name))
                        .collect()
                )
            ));
        }
    }
    (judged, rows, bad)
}

/// One card of a `no_overlap` step: its title, its rectangle and the parts
/// judged inside it, with the index of the card in `items`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaidCard {
    pub index: usize,
    pub name: String,
    pub rect: (i32, i32, i32, i32),
    pub parts: Vec<LaidPart>,
}

/// One part of a [`LaidCard`]: its role, name and rectangle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaidPart {
    pub role: String,
    pub name: String,
    pub rect: (i32, i32, i32, i32),
}

/// Roles of text: nothing may lie on a text, not even wholly inside it.
const TEXT_ROLES: &[&str] = &["label", "text", "static", "heading", "paragraph"];

/// The cards (`target`) of `items` with a rectangle, and in each the drawn
/// (VISIBLE) elements that have a rectangle and match `inner` — every
/// named one without it. A part inside another part (the label of a
/// button) is left out: it lies in its holder by design.
pub fn laid_cards(items: &[Laid], target: &Target, inner: Option<&Target>) -> Vec<LaidCard> {
    let real = |r: Option<(i32, i32, i32, i32)>| r.filter(|r| r.2 > 0 && r.3 > 0);
    cards_of(items, target)
        .into_iter()
        .filter_map(|(i, end)| {
            let rect = real(items[i].rect)?;
            let mut parts = Vec::new();
            // The subtree end of the last part taken: what lies before it is
            // inside that part.
            let mut inside_until = 0;
            for j in i + 1..end {
                let e = &items[j];
                if j < inside_until {
                    continue;
                }
                let Some(r) = real(e.rect) else { continue };
                let wanted = match inner {
                    Some(t) => t.matches(&e.role, &e.name, "", ""),
                    None => !e.name.trim().is_empty(),
                };
                if !e.visible || !wanted {
                    continue;
                }
                inside_until = (j + 1..end)
                    .find(|&k| items[k].depth <= e.depth)
                    .unwrap_or(end);
                parts.push(LaidPart {
                    role: e.role.clone(),
                    name: e.name.clone(),
                    rect: r,
                });
            }
            Some(LaidCard {
                index: i,
                name: items[i].name.clone(),
                rect,
                parts,
            })
        })
        .collect()
}

/// The same cards laid out the same way: names, rectangles and drawn parts
/// (the index in a walk of the tree may differ). `no_overlap` with `ink`
/// reads the screen again while they keep changing.
pub fn same_cards(a: &[LaidCard], b: &[LaidCard]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| (&x.name, x.rect, &x.parts) == (&y.name, y.rect, &y.parts))
}

/// How far two rectangles run into each other: the overlap along x and
/// along y, pixels (negative: the gap between them).
fn overlap(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> (i32, i32) {
    (
        (a.0 + a.2).min(b.0 + b.2) - a.0.max(b.0),
        (a.1 + a.3).min(b.1 + b.3) - a.1.max(b.1),
    )
}

/// `inner` lies in `outer`, give or take `slack` pixels on every side.
fn lies_in(inner: (i32, i32, i32, i32), outer: (i32, i32, i32, i32), slack: i32) -> bool {
    inner.0 >= outer.0 - slack
        && inner.1 >= outer.1 - slack
        && inner.0 + inner.2 <= outer.0 + outer.2 + slack
        && inner.1 + inner.3 <= outer.1 + outer.3 + slack
}

fn rect_words(r: (i32, i32, i32, i32)) -> String {
    format!("{}x{} at {},{}", r.2, r.3, r.0, r.1)
}

/// The layout of the cards (`target`) of `items` holds together: every
/// judged part of a card ([`laid_cards`]) lies inside its card, no two parts
/// of one card run into each other, and no two cards run into each other —
/// each by more than `slack` pixels. A part wholly inside another one that
/// is not a text (a stand-in icon under the "open large" button laid over
/// the whole picture) is laid on it by design; on a text nothing may lie. A title that took a second line and
/// pushed the source badge out of the bottom of its card, a badge drawn over
/// the title, a card that grew into the row below: each is a complaint with
/// both rectangles. Cards scrolled out of view are judged by their
/// rectangles too. Returns the number of cards judged, the number of parts
/// judged and the complaints.
pub fn check_no_overlap(
    items: &[Laid],
    target: &Target,
    inner: Option<&Target>,
    slack: i32,
) -> (usize, usize, Vec<String>) {
    let cards = laid_cards(items, target, inner);
    let mut bad = Vec::new();
    let mut parts = 0;
    for c in &cards {
        parts += c.parts.len();
        for LaidPart { name, rect: r, .. } in &c.parts {
            if !lies_in(*r, c.rect, slack) {
                bad.push(format!(
                    "\"{name}\" ({}) runs out of its card \"{}\" ({})",
                    rect_words(*r),
                    c.name,
                    rect_words(c.rect)
                ));
            }
        }
        for (k, pa) in c.parts.iter().enumerate() {
            for pb in &c.parts[k + 1..] {
                let (a, ra, b, rb) = (&pa.name, &pa.rect, &pb.name, &pb.rect);
                let laid_on = |inner: &LaidPart, outer: &LaidPart| {
                    !TEXT_ROLES.contains(&outer.role.as_str())
                        && lies_in(inner.rect, outer.rect, slack)
                };
                if laid_on(pa, pb) || laid_on(pb, pa) {
                    continue;
                }
                let (ox, oy) = overlap(*ra, *rb);
                if ox > slack && oy > slack {
                    bad.push(format!(
                        "in \"{}\": \"{a}\" ({}) and \"{b}\" ({}) overlap by {ox}×{oy} px",
                        c.name,
                        rect_words(*ra),
                        rect_words(*rb)
                    ));
                }
            }
        }
    }
    for (k, a) in cards.iter().enumerate() {
        for b in &cards[k + 1..] {
            let (ox, oy) = overlap(a.rect, b.rect);
            if ox > slack && oy > slack {
                bad.push(format!(
                    "the cards \"{}\" ({}) and \"{}\" ({}) overlap by {ox}×{oy} px",
                    a.name,
                    rect_words(a.rect),
                    b.name,
                    rect_words(b.rect)
                ));
            }
        }
    }
    (cards.len(), parts, bad)
}

/// A line read off the screen is (a piece of) `name`: at least half of its
/// words of three letters or more are words of the name (or the beginning of
/// one, cut by "…"), compared without case and punctuation. A misread letter
/// here and there still leaves most words; two letters read off a logo are no
/// word at all.
fn words_of(line: &str, name: &str) -> bool {
    let norm = |t: &str| -> String {
        t.chars()
            .map(|c| {
                if c.is_alphanumeric() {
                    c.to_lowercase().next().unwrap_or(c)
                } else {
                    ' '
                }
            })
            .collect()
    };
    let name = norm(name);
    let own: Vec<&str> = name.split_whitespace().collect();
    let words: Vec<String> = norm(line)
        .split_whitespace()
        .filter(|w| w.chars().count() >= 3)
        .map(str::to_string)
        .collect();
    if words.is_empty() {
        return true;
    }
    // A whole word of the name, or its beginning (a word cut by "…").
    let found = words
        .iter()
        .filter(|w| own.iter().any(|o| o.starts_with(w.as_str())))
        .count();
    found * 2 >= words.len()
}

/// How many pixels a line of text read off the screen may stand out of the
/// rectangle of its element: tesseract's box is cut to the ink, but the
/// picture it reads is enlarged and rounded back.
pub const INK_SLACK: i32 = 3;

/// How far a line read off the screen may stand out of its element above or
/// below: [`INK_ALLOWANCE`] of one line of the element's text, at least
/// `slack`. One line is the element's height shared among the lines read
/// with their middle in it (a title on two lines is two lines of half its
/// height). Measured on the stand: an accent over a capital («Spécial»)
/// grew the box of a 19 px line by 10 px above (0.53 of the line); the
/// rounded edges of a badge grew the box of a 14 px line by 7 px (0.5). A
/// text drawn past its element by a whole line — the real defect — stands
/// out by a whole line or more.
fn ink_allowance(lines: &[OcrLine], r: (i32, i32, i32, i32), slack: i32) -> i32 {
    // The screen is read several times (one picture prepared four ways), so
    // one line of text comes back as several reads at nearly one height:
    // reads that share most of their height are one line.
    let mut rows: Vec<(i32, i32)> = Vec::new();
    for l in lines.iter().filter(|l| l.conf >= OCR_MIN_CONF).filter(|l| {
        let (cx, cy) = l.center();
        cx >= r.0 && cy >= r.1 && cx < r.0 + r.2 && cy < r.1 + r.3
    }) {
        let (top, bottom) = (l.y, l.y + l.h);
        let same = rows.iter().any(|&(t, b)| {
            let shared = bottom.min(b) - top.max(t);
            shared * 2 >= (bottom - top).min(b - t)
        });
        if !same {
            rows.push((top, bottom));
        }
    }
    let held = rows.len().max(1) as f64;
    slack.max((r.3 as f64 / held * INK_ALLOWANCE).round() as i32)
}

/// A row of a line's box holds ink when one of its pixels stands out of the
/// box's background by more than this in R, G or B.
pub const INK_CONTRAST: u8 = 40;

/// So many empty rows, or more, part two bands of ink in a line's box.
pub const INK_GAP: i32 = 2;

/// The line `l` cut, up and down, to the ink of its text in `pic` (a picture
/// of the screen whose top left corner stands at `origin` in screen pixels).
/// tesseract's box of a line takes in specks near the text that are no
/// letters: the rounded corner of the button below a title, the bottom edge
/// of the picture above it (measured on the stand: the box of a 15 px line
/// of a card title 26 px high, the button's corner glued to its first word
/// by the read of the top-hat picture; the Latin line 9 px and a 4 px edge
/// of the picture above in one box 25 px high). Those stand apart from the
/// text by empty rows of the background, so the rows of the box are parted
/// into bands of ink at [`INK_GAP`] empty rows and the tallest band — the
/// letters — is kept. A text that really runs past its element runs with
/// its letters, which stay in the band. A box over no plain background (a
/// caption over a picture: no background to tell ink from) is kept as read.
pub fn ink_band(pic: &crate::visual_compare::Rgba, origin: (i32, i32), l: &OcrLine) -> OcrLine {
    use crate::visual_compare as vc;
    let area = vc::Rect {
        x: (l.x - origin.0) as i64,
        y: (l.y - origin.1) as i64,
        w: l.w as i64,
        h: l.h as i64,
    };
    let Ok(cut) = vc::crop(pic, area) else {
        return l.clone();
    };
    let Some(bg) = vc::dominant_color(&cut) else {
        return l.clone();
    };
    let top = area.y.max(0) as i32 + origin.1;
    let width = cut.width as usize;
    let stands_out = |p: &[u8]| (0..3).any(|c| p[c].abs_diff(bg[c]) > INK_CONTRAST);
    // A row that stands out from edge to edge is no letter: the bottom of a
    // picture above a title fills whole rows of the box (12 of 38 over a
    // Wallhaven tile, as tall as the letters). It parts bands like an empty
    // row, and the background is the plain one of the box when it holds
    // most of the other rows. A box with no such background is kept as read.
    let inked: Vec<bool> = cut
        .data
        .chunks_exact(width * 4)
        .map(|row| row.chunks_exact(4).any(stands_out) && !row.chunks_exact(4).all(stands_out))
        .collect();
    let (mut near, mut total) = (0usize, 0usize);
    for row in cut.data.chunks_exact(width * 4) {
        if row.chunks_exact(4).all(stands_out) {
            continue;
        }
        total += width;
        near += row
            .chunks_exact(4)
            .filter(|p| (0..3).all(|c| p[c].abs_diff(bg[c]) <= vc::DEFAULT_PIXEL_THRESHOLD))
            .count();
    }
    if total == 0 || (near as f64) < total as f64 * 0.5 {
        return l.clone();
    }
    // Bands of ink rows: (first row, rows), bridging gaps under INK_GAP.
    let mut bands: Vec<(i32, i32)> = Vec::new();
    let mut last_ink: Option<i32> = None;
    for (i, &ink) in inked.iter().enumerate() {
        let i = i as i32;
        if !ink {
            continue;
        }
        match (last_ink, bands.last_mut()) {
            (Some(prev), Some(b)) if i - prev - 1 < INK_GAP => b.1 = i - b.0 + 1,
            _ => bands.push((i, 1)),
        }
        last_ink = Some(i);
    }
    let Some(&(first, rows)) = bands.iter().rev().max_by_key(|b| b.1) else {
        return l.clone();
    };
    OcrLine {
        y: top + first,
        h: rows,
        ..l.clone()
    }
}

/// The share of one line of text a line read off the screen may stand out
/// of its element: see [`ink_allowance`].
pub const INK_ALLOWANCE: f64 = 0.6;

/// Is `inner` wholly within `outer`?
fn contains_rect(outer: (i32, i32, i32, i32), inner: (i32, i32, i32, i32)) -> bool {
    inner.0 >= outer.0
        && inner.1 >= outer.1
        && inner.0 + inner.2 <= outer.0 + outer.2
        && inner.1 + inner.3 <= outer.1 + outer.3
}

/// The text the screen really shows over the `cards` (OCR `lines`; only
/// cards wholly in view are passed) stays where the tree says it is. The
/// tree has the rectangle a text item was GIVEN; a text squeezed by its
/// layout draws past it, over the element below, and the tree never knows.
/// Judged up and down only (sideways, a line may run on into the star after
/// a title — tesseract joins what stands close): a line whose middle is in
/// a card must not stand out of it above or below; a line whose middle is
/// in a part must not stand out of that part above or below by more than
/// [`ink_allowance`] — 0.6 of one line of its text (an accent over a capital,
/// the rounded edges of a badge); a line whose middle is in no part must not run
/// into one. The words a text part holds must be (a piece of) its own name,
/// not another part's of the card — the second line of a squeezed title read
/// where the badge is; a picture may show any words. Lines below
/// [`OCR_MIN_CONF`] are left out (a picture read as letters). Returns the
/// lines judged and the complaints.
pub fn check_ink(lines: &[OcrLine], cards: &[LaidCard], slack: i32) -> (usize, Vec<String>) {
    let mut judged = 0;
    let mut bad = Vec::new();
    let sticks_out = |l: (i32, i32, i32, i32), r: (i32, i32, i32, i32), by: i32| {
        l.1 < r.1 - by || l.1 + l.3 > r.1 + r.3 + by
    };
    for l in lines.iter().filter(|l| l.conf >= OCR_MIN_CONF) {
        let lr = (l.x, l.y, l.w, l.h);
        let (cx, cy) = l.center();
        let inside =
            |r: (i32, i32, i32, i32)| cx >= r.0 && cy >= r.1 && cx < r.0 + r.2 && cy < r.1 + r.3;
        let touched: Vec<&LaidCard> = cards
            .iter()
            .filter(|c| {
                let (ox, oy) = overlap(lr, c.rect);
                ox > 0 && oy > 0
            })
            .collect();
        if touched.is_empty() {
            continue;
        }
        judged += 1;
        for c in touched {
            if inside(c.rect) && sticks_out(lr, c.rect, slack) {
                bad.push(format!(
                    "\"{}\" ({}) is drawn across the edge of the card \"{}\" ({})",
                    l.text,
                    rect_words(lr),
                    c.name,
                    rect_words(c.rect)
                ));
                continue;
            }
            // The smallest part holding the middle of the line is its own.
            let own = c
                .parts
                .iter()
                .filter(|p| inside(p.rect))
                .min_by_key(|p| p.rect.2 as i64 * p.rect.3 as i64)
                .map(|p| (&p.name, &p.rect, TEXT_ROLES.contains(&p.role.as_str())));
            // A badge's own words over a picture (the «Wallhaven» mark on a
            // wallpaper): the line's ink runs on into the photo around it,
            // which is no text drawn past its place. The line must hold the
            // part's own words and lie wholly on a picture part (not a text)
            // that holds the part.
            let on_picture = |name: &str, r: &(i32, i32, i32, i32)| {
                words_of(&l.text, name)
                    && c.parts.iter().any(|p| {
                        !TEXT_ROLES.contains(&p.role.as_str())
                            && contains_rect(p.rect, *r)
                            && contains_rect(p.rect, lr)
                    })
            };
            match own {
                Some((name, r, true))
                    if sticks_out(lr, *r, ink_allowance(lines, *r, slack))
                        && on_picture(name, r) => {}
                Some((name, r, _)) if sticks_out(lr, *r, ink_allowance(lines, *r, slack)) => bad
                    .push(format!(
                        "\"{}\" ({}) is drawn past its own element \"{name}\" ({}) in \"{}\"",
                        l.text,
                        rect_words(lr),
                        rect_words(*r),
                        c.name
                    )),
                // The words of another part of the card where this one is:
                // a text drawn past its own rectangle onto the next one.
                // Only a text has words of its own: a picture may show any.
                Some((name, r, true)) if !words_of(&l.text, name) => {
                    if let Some(other) = c
                        .parts
                        .iter()
                        .map(|p| &p.name)
                        .find(|n| *n != name && words_of(&l.text, n))
                    {
                        bad.push(format!(
                            "\"{}\" ({}) of \"{other}\" is drawn over \"{name}\" ({}) in \"{}\"",
                            l.text,
                            rect_words(lr),
                            rect_words(*r),
                            c.name
                        ));
                    }
                }
                Some(_) => {}
                None => {
                    if let Some(LaidPart { name, rect: r, .. }) = c.parts.iter().find(|p| {
                        let (ox, oy) = overlap(lr, p.rect);
                        ox > slack && oy > slack
                    }) {
                        bad.push(format!(
                            "\"{}\" ({}) is drawn over \"{name}\" ({}) in \"{}\"",
                            l.text,
                            rect_words(lr),
                            rect_words(*r),
                            c.name
                        ));
                    }
                }
            }
        }
    }
    (judged, bad)
}

/// The cards (`target`) of `items` that hold a placeholder: a drawn
/// (VISIBLE) element whose name is one of `placeholder` (compared trimmed,
/// as written, and by [`same_name`]) — the stand-in a window draws for a
/// card's missing picture; a hidden stand-in behind a real picture does not
/// count. Only the cards whose contents are in the tree are judged (a list
/// publishes the contents of the cards in view). Returns the number of cards judged and the complaints, e.g.
/// "\"Internet radio\" shows the placeholder \"🧩\" instead of its picture".
pub fn check_placeholders(
    items: &[Laid],
    target: &Target,
    placeholder: &[String],
) -> (usize, Vec<String>) {
    let cards: Vec<(usize, usize)> = cards_of(items, target)
        .into_iter()
        .filter(|&(i, end)| end > i + 1)
        .collect();
    let mut bad = Vec::new();
    for &(i, end) in &cards {
        let hit = items[i + 1..end]
            .iter()
            .filter(|e| e.visible)
            .find_map(|e| {
                placeholder
                    .iter()
                    .find(|p| {
                        let p = p.trim();
                        !p.is_empty() && (e.name.trim() == p || same_name(p, &e.name))
                    })
                    .cloned()
            });
        if let Some(p) = hit {
            bad.push(format!(
                "\"{}\" shows the placeholder \"{}\" instead of its picture",
                items[i].name,
                p.trim()
            ));
        }
    }
    (cards.len(), bad)
}

/// The shortest a scroll bar in view may be, pixels: a real one runs along
/// the side of its view; a bar nobody laid out keeps its own small size and
/// sits in a corner of the view (12×12 px over the first heading).
pub const DEFAULT_SCROLL_BAR_LENGTH: i32 = 40;

/// The scroll bars among `items` that are in view (SHOWING) yet shorter than
/// `min_length` along their longer side: bars left at their own small size
/// in a corner of the view instead of along its edge. Returns the number of
/// scroll bars judged and the complaints, e.g. "a scroll bar of 12×12 px at
/// 243,262: not along the edge of its view".
pub fn check_scroll_bars(items: &[Laid], min_length: i32) -> (usize, Vec<String>) {
    let mut judged = 0;
    let mut bad = Vec::new();
    for e in items {
        if e.role != "scroll bar" || !e.showing {
            continue;
        }
        let Some((x, y, w, h)) = e.rect else {
            continue;
        };
        judged += 1;
        if w.max(h) < min_length {
            bad.push(format!(
                "a scroll bar of {w}×{h} px at {x},{y}: not along the edge of its view"
            ));
        }
    }
    (judged, bad)
}

// ============================================================================
// Cards: their pictures and their identities
// ============================================================================

/// An element of the main window in reading order, for the card checks.
#[derive(Debug, Clone, Default)]
pub struct Seen {
    pub depth: usize,
    pub role: String,
    pub name: String,
    /// `AccessibleId`: the window's own id of the element (empty — none).
    pub id: String,
    /// The rectangle on screen: x, y, width, height.
    pub rect: Option<(i32, i32, i32, i32)>,
    /// On screen as a person sees it.
    pub shown: bool,
}

/// One card of a `pictures` step: its name and what to judge.
#[derive(Debug, Clone, PartialEq)]
pub enum CardPicture {
    /// It shows a stand-in named one of `waiting` (the picture is on its way).
    Waiting { name: String },
    /// The area of its picture on screen (x, y, width, height).
    Area {
        name: String,
        rect: (i32, i32, i32, i32),
    },
}

/// The size limits of a step (`min_width`, `max_width`, `min_height`,
/// `max_height`), none negative.
fn size_of(r: &RawStep, n: usize) -> Result<SizeReq, String> {
    let size = SizeReq {
        min_width: r.min_width,
        max_width: r.max_width,
        min_height: r.min_height,
        max_height: r.max_height,
    };
    for (what, v) in [
        ("min_width", size.min_width),
        ("max_width", size.max_width),
        ("min_height", size.min_height),
        ("max_height", size.max_height),
    ] {
        if v.is_some_and(|v| v < 0) {
            return Err(format!("step {n} ({}): {what} is negative", r.kind));
        }
    }
    Ok(size)
}

/// Is `it` a card of `target` within `size`? With a size, a card without a
/// rectangle is not one.
fn is_card(it: &Seen, target: &Target, size: &SizeReq) -> bool {
    target.matches(&it.role, &it.name, "", "")
        && (size.is_empty()
            || it
                .rect
                .is_some_and(|(_, _, w, h)| size.check(w, h).is_empty()))
}

/// The cards (`target`, on screen, with a place) of `items` and what to judge
/// on each: a card holding an element whose name has one of `waiting` in it
/// waits; else its `part` (shares of its rectangle) is its picture.
pub fn judge_pictures(
    items: &[Seen],
    target: &Target,
    size: &SizeReq,
    part: [f64; 4],
    waiting: &[String],
) -> Vec<CardPicture> {
    let mut out = Vec::new();
    for (i, it) in items.iter().enumerate() {
        if !it.shown || !is_card(it, target, size) {
            continue;
        }
        let Some((x, y, w, h)) = it.rect.filter(|r| r.2 > 0 && r.3 > 0) else {
            continue;
        };
        let inside = items[i + 1..].iter().take_while(|d| d.depth > it.depth);
        let waits = inside.clone().any(|d| {
            let name = d.name.to_lowercase();
            !name.is_empty()
                && waiting
                    .iter()
                    .any(|w| !w.trim().is_empty() && name.contains(&w.trim().to_lowercase()))
        });
        if waits {
            out.push(CardPicture::Waiting {
                name: it.name.clone(),
            });
            continue;
        }
        let at = |share: f64, len: i32| (share * len as f64).round() as i32;
        let (l, t) = (at(part[0], w), at(part[1], h));
        let (r, b) = (at(part[2], w), at(part[3], h));
        out.push(CardPicture::Area {
            name: it.name.clone(),
            rect: (x + l, y + t, (r - l).max(1), (b - t).max(1)),
        });
    }
    out
}

/// The cards (`target`) of `items` that are one item shown more than once:
/// the number judged and a line per repeated id. Cards without an id cannot
/// be told apart, and say so.
pub fn check_unique_ids(items: &[Seen], target: &Target, size: &SizeReq) -> (usize, Vec<String>) {
    let cards: Vec<&Seen> = items
        .iter()
        .filter(|it| is_card(it, target, size))
        .collect();
    let mut bad = Vec::new();
    let nameless = cards.iter().filter(|c| c.id.trim().is_empty()).count();
    if nameless > 0 {
        bad.push(format!(
            "{nameless} of {} × {} carry no accessible id: the window does not tell its items apart",
            cards.len(),
            target.describe()
        ));
    }
    let mut seen: Vec<(&str, Vec<&str>)> = Vec::new();
    for c in cards.iter().filter(|c| !c.id.trim().is_empty()) {
        match seen.iter_mut().find(|(id, _)| *id == c.id) {
            Some((_, names)) => names.push(&c.name),
            None => seen.push((&c.id, vec![&c.name])),
        }
    }
    for (id, names) in seen.iter().filter(|(_, n)| n.len() > 1) {
        bad.push(format!(
            "\"{}\" is shown {} times (id {id})",
            names[0],
            names.len()
        ));
    }
    (cards.len(), bad)
}

/// One card of an `own_pictures` step as it is on screen: the rectangle of
/// its picture box, or the stand-in it shows.
#[derive(Debug, Clone, PartialEq)]
pub struct CardBox {
    pub name: String,
    /// `AccessibleId`: what the application knows the item by.
    pub id: String,
    /// It shows a stand-in named one of `waiting`.
    pub waiting: bool,
    /// The picture box on screen (x, y, width, height).
    pub rect: (i32, i32, i32, i32),
}

/// The cards (`target`, on screen, with a place) of `items` and their
/// picture boxes (`part`, shares of the card), as [`judge_pictures`] finds
/// them, with their ids.
pub fn card_boxes(
    items: &[Seen],
    target: &Target,
    size: &SizeReq,
    part: [f64; 4],
    waiting: &[String],
) -> Vec<CardBox> {
    let pictures = judge_pictures(items, target, size, part, waiting);
    let ids: Vec<&Seen> = items
        .iter()
        .filter(|it| {
            it.shown && is_card(it, target, size) && it.rect.is_some_and(|r| r.2 > 0 && r.3 > 0)
        })
        .collect();
    pictures
        .into_iter()
        .zip(ids)
        .map(|(p, it)| match p {
            CardPicture::Waiting { name } => CardBox {
                name,
                id: it.id.clone(),
                waiting: true,
                rect: it.rect.unwrap_or_default(),
            },
            CardPicture::Area { name, rect } => CardBox {
                name,
                id: it.id.clone(),
                waiting: false,
                rect,
            },
        })
        .collect()
}

/// What a card of an `own_pictures` step shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// The stand-in of a picture on its way.
    Waiting,
    /// Nothing: one colour.
    Empty,
    /// A picture.
    Picture,
}

/// One file a card's picture may come from, as it is on disk now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnSource {
    pub file: String,
    /// A digest of its bytes: two files with one digest are one picture.
    pub digest: u64,
}

/// A card of an `own_pictures` step with what the robot found for it.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnCard {
    pub name: String,
    pub id: String,
    pub shown: Shown,
    /// The application names the files of this card's picture (some may not
    /// be on disk yet): its picture can be checked against them.
    pub known: bool,
    /// Those of them that are on disk and are pictures.
    pub sources: Vec<OwnSource>,
}

/// The verdict of an `own_pictures` step.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OwnVerdict {
    /// What is wrong, one line each; empty — the step passes.
    pub bad: Vec<String>,
    /// What the report should know but is no defect: items whose pictures
    /// look alike in the source itself.
    pub notes: Vec<String>,
    /// Cards whose picture matched one of their own files.
    pub own: usize,
    /// Cards the application names no files for.
    pub unknown: usize,
}

/// Judges the cards of an `own_pictures` step (`near`: its `alike`).
///
/// `shows(i, j, s)` — how far the picture card `i` shows is from source `s`
/// of card `j` drawn into card `i`'s box; `alike(i, k)` — how far the
/// pictures of cards `i` and `k` are on screen. Both are mean colour
/// distances of fingerprints ([`crate::visual_compare::print_distance`]);
/// `near` and less is one picture.
///
/// A card fails when it shows no picture (a stand-in, one colour), when its
/// application names files for it but none of them is there, or when what
/// it shows is none of its own files — and then, if it is the file of
/// another card on screen, the report names that card: a picture that went
/// to the wrong card. Two cards that show one picture while each shows its
/// own file are the source's content (two items with one file, or pictures
/// of one series) — a note, not a failure; without the application's facts
/// for one of them they fail, as nothing tells the source from a defect.
pub fn judge_own_pictures(
    cards: &[OwnCard],
    near: f64,
    shows: impl Fn(usize, usize, usize) -> f64,
    alike: impl Fn(usize, usize) -> f64,
) -> OwnVerdict {
    let mut v = OwnVerdict::default();
    let label = |c: &OwnCard| {
        if c.id.trim().is_empty() {
            format!("\"{}\"", c.name)
        } else {
            format!("\"{}\" (id {})", c.name, c.id)
        }
    };
    // Which of its own files each card shows (index into its sources).
    let mut own: Vec<Option<usize>> = vec![None; cards.len()];
    for (i, c) in cards.iter().enumerate() {
        match c.shown {
            Shown::Waiting => {
                v.bad
                    .push(format!("{}: still the stand-in, no picture", label(c)));
                continue;
            }
            Shown::Empty => {
                v.bad.push(format!("{}: an empty picture", label(c)));
                continue;
            }
            Shown::Picture => {}
        }
        if !c.known {
            v.unknown += 1;
            continue;
        }
        if c.sources.is_empty() {
            v.bad.push(format!(
                "{}: shows something, but no file of its own picture is there",
                label(c)
            ));
            continue;
        }
        let (best, d) = (0..c.sources.len())
            .map(|s| (s, shows(i, i, s)))
            .fold((0, f64::INFINITY), |a, b| if b.1 < a.1 { b } else { a });
        if d <= near {
            own[i] = Some(best);
            v.own += 1;
            continue;
        }
        let other = cards.iter().enumerate().find_map(|(j, o)| {
            (j != i && o.id != c.id)
                .then(|| (0..o.sources.len()).find(|&s| shows(i, j, s) <= near))
                .flatten()
                .map(|s| (j, s))
        });
        match other {
            Some((j, s)) => v.bad.push(format!(
                "{} shows the picture of {} ({})",
                label(c),
                label(&cards[j]),
                cards[j].sources[s].file
            )),
            None => v.bad.push(format!(
                "{}: the picture on screen is none of its own files (closest {d:.1}, one picture is {near} or less)",
                label(c)
            )),
        }
    }
    // Cards that look the same: groups of one picture.
    let shown: Vec<usize> = (0..cards.len())
        .filter(|&i| cards[i].shown == Shown::Picture)
        .collect();
    let mut group: Vec<usize> = (0..cards.len()).collect();
    fn root(g: &mut [usize], mut i: usize) -> usize {
        while g[i] != i {
            g[i] = g[g[i]];
            i = g[i];
        }
        i
    }
    for (a, &i) in shown.iter().enumerate() {
        for &k in &shown[a + 1..] {
            if cards[i].id != cards[k].id && alike(i, k) <= near {
                let (ri, rk) = (root(&mut group, i), root(&mut group, k));
                group[rk] = ri;
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &i in &shown {
        let r = root(&mut group, i);
        groups.entry(r).or_default().push(i);
    }
    for members in groups.values().filter(|m| m.len() > 1) {
        let names: Vec<String> = members.iter().map(|&i| label(&cards[i])).collect();
        let names = names.join(", ");
        if members.iter().all(|&i| own[i].is_some()) {
            let digests: Vec<u64> = members
                .iter()
                .map(|&i| cards[i].sources[own[i].unwrap_or(0)].digest)
                .collect();
            if digests.iter().all(|d| *d == digests[0]) {
                v.notes.push(format!(
                    "{names}: one picture — the source gives these items one and the same file (the source's content, not a defect)"
                ));
            } else {
                v.notes.push(format!(
                    "{names}: look alike — each shows its own file, and the files themselves are alike (the source's content, not a defect)"
                ));
            }
        } else if let Some(&u) = members.iter().find(|&&i| !cards[i].known) {
            v.bad.push(format!(
                "{names} show one picture; {} names no picture file for {}, so the source cannot be told from a defect",
                app().name(),
                label(&cards[u])
            ));
        }
        // A member that shows a wrong file is already reported above.
    }
    v
}

// ============================================================================
// Home paths spelled out: `/home/<name>/…` where a person reads `~/…`
// ============================================================================

/// One string on screen that spells out a path in a home folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HomePathFinding {
    /// Index into the texts given to [`find_home_paths`].
    pub at: usize,
    /// The path as it stands in the text.
    pub path: String,
    /// The whole string (for the report).
    pub text: String,
}

/// A character that continues a path or a file name.
fn path_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '~' | '/' | '+' | '@')
}

/// The first home path spelled out in `text`: `home` (the window's HOME, as
/// a whole path: not `/home/uX` next to `/home/u`, not inside `/srv/home/u`
/// or `file:///home/u`) or any `/home/<name>` — a person reads their home
/// as `~`, and a path of `/home` on screen is the same mistake on another
/// machine. `None` — nothing of the kind.
pub fn home_path_in(text: &str, home: &str) -> Option<String> {
    let home = home.trim_end_matches('/');
    let mut heads: Vec<&str> = vec!["/home/"];
    if !home.is_empty() && home != "/home" {
        heads.push(home);
    }
    let mut best: Option<(usize, String)> = None;
    for head in heads {
        let mut from = 0;
        while let Some(pos) = text[from..].find(head).map(|p| p + from) {
            from = pos + head.len();
            if text[..pos].chars().next_back().is_some_and(path_char) {
                continue;
            }
            let rest = &text[pos + head.len()..];
            if head == "/home/" {
                // `/home/` alone (a folder of the system) is not a person's home.
                if !rest
                    .chars()
                    .next()
                    .is_some_and(|c| path_char(c) && c != '/')
                {
                    continue;
                }
            } else {
                let mut after = rest.chars();
                let whole = match after.next() {
                    None | Some('/') => true,
                    Some('.' | ',') => after.next().is_none_or(|c| !path_char(c)),
                    Some(c) => !path_char(c),
                };
                if !whole {
                    continue;
                }
            }
            let len = rest.find(|c: char| !path_char(c)).unwrap_or(rest.len());
            let path = format!("{head}{}", &rest[..len]);
            let path = path.trim_end_matches(['.', ',']).to_string();
            if best.as_ref().is_none_or(|(p, _)| pos < *p) {
                best = Some((pos, path));
            }
            break;
        }
    }
    best.map(|(_, p)| p)
}

/// Every string of `texts` with a home path spelled out ([`home_path_in`]);
/// the same string repeated (a label in every card) is reported once.
pub fn find_home_paths(texts: &[String], home: &str) -> Vec<HomePathFinding> {
    let mut out: Vec<HomePathFinding> = Vec::new();
    for (at, text) in texts.iter().enumerate() {
        let Some(path) = home_path_in(text, home) else {
            continue;
        };
        if out.iter().any(|f| f.text == *text) {
            continue;
        }
        out.push(HomePathFinding {
            at,
            path,
            text: text.clone(),
        });
    }
    out
}

// ============================================================================
// Untranslated text: English left in a window of another language
// ============================================================================
//
// The `untranslated` step (and the audit with a non-English `--language`)
// collects the visible text of the tree — names, descriptions — and flags
// the strings that look like English nobody translated. The check is a
// heuristic: an interface also shows names that are English by nature
// (brands, wallpaper and game titles, files, units), so it flags only what
// carries English INTERFACE words, and both the scenario (`allow_english`)
// and the shared file `tools/robot-scenarios/untranslated-allow.txt` may
// let a string through.

/// English words that are interface vocabulary rather than names: a string
/// made of them is a label someone forgot to translate. Lower case.
pub const ENGLISH_UI_WORDS: &[&str] = &[
    "about",
    "account",
    "accounts",
    "action",
    "actions",
    "active",
    "add",
    "added",
    "advanced",
    "all",
    "allow",
    "appearance",
    "apply",
    "applied",
    "audio",
    "auto",
    "automatic",
    "available",
    "back",
    "background",
    "browse",
    "brightness",
    "built-in",
    "busy",
    "cancel",
    "cancelled",
    "canceled",
    "category",
    "change",
    "changes",
    "check",
    "choose",
    "clear",
    "click",
    "close",
    "color",
    "colour",
    "configure",
    "confirm",
    "connect",
    "connected",
    "contrast",
    "copy",
    "create",
    "current",
    "custom",
    "debugging",
    "decoding",
    "default",
    "defaults",
    "delete",
    "description",
    "details",
    "disable",
    "disabled",
    "display",
    "displays",
    "done",
    "download",
    "downloads",
    "edit",
    "empty",
    "enable",
    "enabled",
    "error",
    "errors",
    "export",
    "failed",
    "favorite",
    "favorites",
    "favourites",
    "file",
    "files",
    "fill",
    "filter",
    "filters",
    "find",
    "flip",
    "folder",
    "folders",
    "frame",
    "general",
    "hardware",
    "help",
    "hidden",
    "hide",
    "history",
    "horizontal",
    "image",
    "images",
    "import",
    "install",
    "installed",
    "item",
    "items",
    "language",
    "latest",
    "layout",
    "library",
    "libraries",
    "list",
    "load",
    "loading",
    "local",
    "log",
    "login",
    "manage",
    "mode",
    "monitor",
    "monitors",
    "more",
    "mouse",
    "move",
    "mute",
    "muted",
    "name",
    "network",
    "new",
    "next",
    "none",
    "nothing",
    "ok",
    "open",
    "options",
    "output",
    "overview",
    "page",
    "parallax",
    "path",
    "pause",
    "paused",
    "play",
    "playback",
    "playlist",
    "playlists",
    "plugin",
    "plugins",
    "popular",
    "position",
    "preferences",
    "preset",
    "presets",
    "preview",
    "previous",
    "properties",
    "property",
    "quality",
    "random",
    "rate",
    "rating",
    "recent",
    "refresh",
    "reload",
    "remove",
    "rename",
    "render",
    "renderer",
    "rendering",
    "required",
    "rescan",
    "reset",
    "resolution",
    "restart",
    "restore",
    "retry",
    "rotation",
    "running",
    "save",
    "saved",
    "scale",
    "scan",
    "scene",
    "scheme",
    "screen",
    "screens",
    "search",
    "select",
    "selected",
    "send",
    "set",
    "settings",
    "share",
    "shared",
    "show",
    "shuffle",
    "sign",
    "size",
    "skip",
    "slider",
    "sort",
    "source",
    "sources",
    "speed",
    "start",
    "status",
    "stop",
    "stopped",
    "submit",
    "subscribe",
    "subscribed",
    "subscriptions",
    "support",
    "sync",
    "tags",
    "texture",
    "theme",
    "themes",
    "timeline",
    "toggle",
    "type",
    "uninstall",
    "unknown",
    "unsubscribe",
    "update",
    "updates",
    "upload",
    "user",
    "vertical",
    "video",
    "videos",
    "view",
    "visible",
    "volume",
    "wallpaper",
    "wallpapers",
    "warning",
    "web",
    "window",
    "workshop",
    "zoom",
];

/// Short English words that glue a sentence together ("Nothing TO show",
/// "Enable audio FOR this wallpaper"). Lower case.
pub const ENGLISH_FUNCTION_WORDS: &[&str] = &[
    "a", "an", "and", "are", "be", "by", "can", "for", "from", "has", "have", "in", "is", "it",
    "no", "not", "of", "on", "or", "that", "the", "this", "to", "with", "your",
];

/// English function words that are also words of other Latin-script
/// interface languages: «in» (German, Italian, Dutch), «a» (Spanish, Italian,
/// Portuguese, French), «no» (Spanish, Italian, Portuguese), «on» (French),
/// «an» (German). One of them does not make a phrase English — «Der Reiter
/// „Desktops“ in Bewegung» is German — and is counted only with an
/// unambiguous one beside it.
pub const SHARED_FUNCTION_WORDS: &[&str] = &["a", "an", "in", "no", "on"];

/// Does the window speak a language that is not English? An English (or
/// unset, "C") interface has nothing to translate.
pub fn language_needs_translation(language: &str) -> bool {
    let l = language.trim().to_lowercase();
    let primary = l.split(['_', '-', '.', '@', ':']).next().unwrap_or("");
    !(primary.is_empty() || primary == "en" || primary == "c" || primary == "posix")
}

/// A whitespace token that is not words: a URL, a mail address, a path, a
/// file name, a number with its unit, an acronym ("FPS", "MSAA", "4K"), an
/// identifier ("enable_audio", "SteamCMD").
fn non_word_token(token: &str) -> bool {
    let t = token.trim_matches(|c: char| !c.is_alphanumeric());
    if t.is_empty() {
        return true;
    }
    let lower = token.to_lowercase();
    if lower.contains("://") || lower.starts_with("www.") || token.contains('@') {
        return true;
    }
    if t.contains('/') || t.contains('\\') || t.contains('_') {
        return true;
    }
    // "scene.pkg", "project.json", "org.waywallen.image".
    if let Some((stem, ext)) = t.rsplit_once('.') {
        if !stem.is_empty() && !ext.is_empty() && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
            return true;
        }
    }
    if t.chars().any(|c| c.is_ascii_digit()) {
        return true;
    }
    let letters: Vec<char> = t.chars().filter(|c| c.is_alphabetic()).collect();
    // An acronym: "FPS", "GPU", "VAAPI".
    if letters.len() >= 2 && letters.iter().all(|c| c.is_uppercase()) {
        return true;
    }
    // camelCase inside a word: an identifier or a brand ("SteamCMD", "iPhone").
    let mut prev_lower = false;
    for c in t.chars() {
        if c.is_uppercase() && prev_lower {
            return true;
        }
        prev_lower = c.is_lowercase();
    }
    false
}

/// The texts a reader of HTML page `html` reads: the runs of text between
/// the tags (entities decoded, whitespace folded), the `<title>`, and the
/// `alt`, `title`, `aria-label` and `placeholder` attributes, plus the
/// `content` of `<meta name="description">` and `og:`/`twitter:` titles and
/// descriptions. Scripts, styles, `<code>`, `<pre>`, `<kbd>` and `<svg>` are
/// not read: commands and file names are not interface text.
pub fn page_texts(html: &str) -> Vec<String> {
    fn decode(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(i) = rest.find('&') {
            out.push_str(&rest[..i]);
            let tail = &rest[i..];
            let Some(end) = tail.find(';').filter(|e| *e <= 10) else {
                out.push('&');
                rest = &tail[1..];
                continue;
            };
            let ent = &tail[1..end];
            let ch = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "mdash" => Some('—'),
                "ndash" => Some('–'),
                "hellip" => Some('…'),
                "laquo" => Some('«'),
                "raquo" => Some('»'),
                e if e.starts_with("#x") => u32::from_str_radix(&e[2..], 16)
                    .ok()
                    .and_then(char::from_u32),
                e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
                _ => None,
            };
            match ch {
                Some(c) => {
                    out.push(c);
                    rest = &tail[end + 1..];
                }
                None => {
                    out.push('&');
                    rest = &tail[1..];
                }
            }
        }
        out.push_str(rest);
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }
    fn attr(tag: &str, name: &str) -> Option<String> {
        let lower = tag.to_ascii_lowercase();
        let mut from = 0;
        while let Some(i) = lower[from..].find(name) {
            let at = from + i;
            from = at + name.len();
            let before_ok = at > 0 && lower.as_bytes()[at - 1].is_ascii_whitespace();
            let rest = lower[at + name.len()..].trim_start();
            if !before_ok || !rest.starts_with('=') {
                continue;
            }
            let start = tag.len() - rest.len() + 1;
            let v = tag[start..].trim_start();
            let q = v.chars().next()?;
            if q == '"' || q == '\'' {
                let body = &v[1..];
                return body.find(q).map(|e| body[..e].to_string());
            }
            return Some(
                v.split(|c: char| c.is_whitespace() || c == '>')
                    .next()?
                    .to_string(),
            );
        }
        None
    }
    const SKIP: &[&str] = &["script", "style", "code", "pre", "kbd", "svg", "noscript"];
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: String| {
        let s = decode(&s);
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };
    let mut skip: Option<String> = None;
    let mut rest = html;
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            if skip.is_none() {
                push(rest.to_string());
            }
            break;
        };
        if skip.is_none() {
            push(rest[..lt].to_string());
        }
        let after = &rest[lt..];
        if after.starts_with("<!--") {
            rest = after.find("-->").map_or("", |e| &after[e + 3..]);
            continue;
        }
        let Some(gt) = after.find('>') else { break };
        let tag = &after[1..gt];
        rest = &after[gt + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag
            .trim_start_matches('/')
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        if let Some(open) = &skip {
            if closing && &name == open {
                skip = None;
            }
            continue;
        }
        if closing {
            continue;
        }
        if SKIP.contains(&name.as_str()) && !tag.trim_end().ends_with('/') {
            skip = Some(name);
            continue;
        }
        for a in ["alt", "title", "aria-label", "placeholder"] {
            if let Some(v) = attr(tag, a) {
                push(v);
            }
        }
        if name == "meta" {
            let key = attr(tag, "name")
                .or_else(|| attr(tag, "property"))
                .unwrap_or_default();
            if [
                "description",
                "og:title",
                "og:description",
                "twitter:title",
                "twitter:description",
            ]
            .contains(&key.as_str())
            {
                if let Some(v) = attr(tag, "content") {
                    push(v);
                }
            }
        }
    }
    out
}

/// Why `text` looks like English nobody translated, or `None`.
///
/// Only Latin strings are judged: one letter of another script (Cyrillic,
/// CJK, an accented letter) means a translation or a foreign name. Of the
/// words left after dropping URLs, files, numbers, acronyms and identifiers
/// ([`non_word_token`]), a string is flagged when:
///
/// * it is ONE interface word ([`ENGLISH_UI_WORDS`]): "Presets", "Apply";
/// * it is a sentence — a later word starts with a lower-case letter — and
///   has an interface word ("Enable audio", "Mouse parallax") or, from four
///   words up, three function words ([`ENGLISH_FUNCTION_WORDS`]; two would
///   take "The beauty of Skyrim" — a title — for a sentence);
/// * every word is an interface or function word ("Frame Rate").
///
/// Title Case made of other words ("Deep Space", "Neon Sunset") is a name —
/// a wallpaper, a game, a theme — and is left alone.
pub fn looks_untranslated(text: &str) -> Option<&'static str> {
    if text.chars().any(|c| c.is_alphabetic() && !c.is_ascii()) {
        return None;
    }
    let words: Vec<&str> = text
        .split_whitespace()
        .filter(|t| !non_word_token(t))
        .flat_map(|t| t.split(|c: char| !(c.is_ascii_alphabetic() || c == '\'' || c == '-')))
        .map(|w| w.trim_matches(|c: char| c == '\'' || c == '-'))
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return None;
    }
    let lower: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    let ui = lower
        .iter()
        .filter(|w| ENGLISH_UI_WORDS.contains(&w.as_str()))
        .count();
    let function_words: Vec<&String> = lower
        .iter()
        .filter(|w| ENGLISH_FUNCTION_WORDS.contains(&w.as_str()))
        .collect();
    // Only words shared with other languages: no proof of English — unless
    // one opens the phrase as English does («No wallpapers found»); inside a
    // phrase («Der Reiter „Desktops“ in Bewegung») it says nothing.
    let opens = lower
        .first()
        .is_some_and(|w| SHARED_FUNCTION_WORDS.contains(&w.as_str()));
    let function = if !opens
        && function_words
            .iter()
            .all(|w| SHARED_FUNCTION_WORDS.contains(&w.as_str()))
    {
        0
    } else {
        function_words.len()
    };
    if words.len() == 1 {
        return (ui == 1 && words[0].len() >= 3).then_some("an English interface word");
    }
    let sentence = words[1..]
        .iter()
        .any(|w| w.chars().next().is_some_and(|c| c.is_ascii_lowercase()));
    // A phrase of another Latin-script language can hold one word an English
    // interface also uses («Bei jeder Anmeldung ein neues Video», «Mostrar ao
    // fazer login»): it is English when it has an English function word too,
    // or when interface words are at least half of it.
    if sentence && ui >= 1 && (function >= 1 || ui * 2 >= words.len()) {
        return Some("an English phrase with interface words");
    }
    if sentence && words.len() >= 4 && function >= 3 {
        return Some("an English sentence");
    }
    if ui >= 1 && ui + function == words.len() {
        return Some("English interface words only");
    }
    None
}

/// Strings that may stay English: one per entry, compared as names
/// ([`core_name`]); `*` at the start or the end matches any prefix or
/// suffix ("Wallpaper Engine*").
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EnglishAllow {
    entries: Vec<String>,
}

impl EnglishAllow {
    pub fn new(entries: impl IntoIterator<Item = String>) -> Self {
        Self {
            entries: entries
                .into_iter()
                .map(|e| e.trim().to_string())
                .filter(|e| !e.is_empty())
                .collect(),
        }
    }

    /// The shared file: one entry per line, `#` starts a comment line.
    pub fn parse_file(text: &str) -> Self {
        Self::new(
            text.lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(str::to_string),
        )
    }

    pub fn extend(&mut self, other: &EnglishAllow) {
        self.entries.extend(other.entries.iter().cloned());
    }

    pub fn allows(&self, text: &str) -> bool {
        let t = core_name(text);
        self.entries.iter().any(|e| {
            let head = e.starts_with('*');
            let tail = e.ends_with('*') && e.len() > 1;
            let body = core_name(e.trim_matches('*'));
            match (head, tail) {
                (true, true) => t.contains(&body),
                (true, false) => t.ends_with(&body),
                (false, true) => t.starts_with(&body),
                (false, false) => t == body,
            }
        })
    }
}

/// The shared allow file next to the scenarios.
pub const ENGLISH_ALLOW_FILE: &str = "untranslated-allow.txt";

/// One string the robot takes for untranslated English.
#[derive(Clone, Debug, PartialEq)]
pub struct UntranslatedFinding {
    /// Index into the walked nodes.
    pub node: usize,
    /// `name` or `description`.
    pub field: &'static str,
    pub text: String,
    pub reason: &'static str,
}

/// Every on-screen string of `nodes` that [`looks_untranslated`] and
/// `allow` does not let through; a string repeated on screen (a label in
/// every card) is reported once.
pub fn find_untranslated(nodes: &[NodeView], allow: &EnglishAllow) -> Vec<UntranslatedFinding> {
    let mut out: Vec<UntranslatedFinding> = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        if !n.showing {
            continue;
        }
        for (field, text) in [("name", &n.name), ("description", &n.description)] {
            let text = text.trim();
            if text.is_empty() || (field == "description" && text == n.name.trim()) {
                continue;
            }
            let Some(reason) = looks_untranslated(text) else {
                continue;
            };
            if allow.allows(text) || out.iter().any(|f| f.text == text) {
                continue;
            }
            out.push(UntranslatedFinding {
                node: i,
                field,
                text: text.to_string(),
                reason,
            });
        }
    }
    out
}

// ============================================================================
// Accessible names: every control has a role and a name a person understands
// ============================================================================
//
// The audit (no `--scenario`) counts such controls per section tab; the
// `accessible` step fails on them on the page a scenario has opened, so a
// sub-page, a dialog or a card a person reaches only by clicks is judged
// too. A screen reader says a control's role and name and nothing else: a
// clickable item without a role is read as text ("filler" — nothing),
// a nameless button as "button", and a name from the code ("btn_apply",
// "QQuickMouseArea", "undefined") is read aloud as it is.

/// Roles of what a person operates: buttons, fields, toggles, tabs, menus.
pub const CONTROL_ROLES: &[&str] = &[
    "push button",
    "toggle button",
    "check box",
    "radio button",
    "page tab",
    "combo box",
    "text",
    "entry",
    "password text",
    "slider",
    "spin button",
    "menu item",
    "check menu item",
    "radio menu item",
    "link",
    "button",
];

/// Window managers a plain stand may run (`[stand] window_manager`).
pub const WINDOW_MANAGERS: &[&str] = &["marco", "xfwm4", "openbox"];

/// Roles that say "this is not a control": something with a press action
/// and one of these roles is clickable, but a screen reader does not say so.
const NOT_A_CONTROL_ROLES: &[&str] = &[
    "unknown",
    "filler",
    "invalid",
    "redundant object",
    "",
    "panel",
    "label",
    "static",
    "image",
    "icon",
];

/// One element on screen as the `accessible` step judges it.
#[derive(Clone, Debug, Default)]
pub struct ControlView {
    pub role: String,
    pub name: String,
    pub description: String,
    pub showing: bool,
    /// Has an action other than setting the focus (a press, a toggle).
    pub acts: bool,
    pub sensitive: bool,
    pub focusable: bool,
}

/// One control a screen reader user cannot make out.
#[derive(Clone, Debug, PartialEq)]
pub struct AccessFinding {
    /// Index into the judged elements.
    pub node: usize,
    /// "no role", "no name", "only a description", "symbols only",
    /// "technical name", "English", "no keyboard focus".
    pub problem: &'static str,
    /// Why, in words ("an identifier", "a Qt type name").
    pub why: String,
    /// "no keyboard focus" does not fail the step: the robot lists it.
    pub blocking: bool,
}

/// Why `name` reads as code rather than words, if it does: a file or a path,
/// an identifier ("btn_apply", "iconButton"), a toolkit type
/// ("QQuickMouseArea", "ToolButton"), the role itself ("button"), an
/// unfilled placeholder ("undefined", "%1", "{name}").
pub fn looks_technical(name: &str) -> Option<&'static str> {
    let t = core_name(name);
    let raw = name.trim();
    if t.is_empty() {
        return None;
    }
    const PLACEHOLDERS: &[&str] = &[
        "undefined",
        "null",
        "nan",
        "[object object]",
        "none",
        "true",
        "false",
    ];
    if PLACEHOLDERS.contains(&t.as_str())
        || raw.contains("%1")
        || raw.contains("%s")
        || (raw.contains('{') && raw.contains('}'))
    {
        return Some("an unfilled placeholder");
    }
    if raw.contains("::") || raw.contains("qrc:") || raw.contains("file:/") {
        return Some("a code or resource path");
    }
    let one_token = !raw.contains(char::is_whitespace);
    if one_token {
        let lower = raw.to_lowercase();
        for ext in [".qml", ".png", ".svg", ".jpg", ".ui", ".rs", ".js"] {
            if lower.ends_with(ext) {
                return Some("a file name");
            }
        }
        let chars: Vec<char> = raw.chars().collect();
        let underscore_inside = chars
            .windows(3)
            .any(|w| w[0].is_alphanumeric() && w[1] == '_' && w[2].is_alphanumeric());
        if underscore_inside {
            return Some("an identifier");
        }
        let ascii_word = raw.chars().all(|c| c.is_ascii_alphanumeric());
        if ascii_word
            && chars[0].is_ascii_lowercase()
            && chars.iter().skip(1).any(char::is_ascii_uppercase)
        {
            return Some("an identifier");
        }
        if ascii_word
            && chars.len() > 2
            && chars[0] == 'Q'
            && chars[1].is_ascii_uppercase()
            && chars.iter().skip(2).any(char::is_ascii_lowercase)
        {
            return Some("a Qt type name");
        }
        const QT_TYPES: &[&str] = &[
            "mousearea",
            "rectangle",
            "item",
            "toolbutton",
            "roundbutton",
            "tabbutton",
            "itemdelegate",
            "delegate",
            "control",
            "abstractbutton",
            "flickable",
            "listview",
            "gridview",
            "repeater",
            "loader",
            "image",
            "icon",
        ];
        if QT_TYPES.contains(&t.as_str()) {
            return Some("a Qt type name");
        }
    }
    if CONTROL_ROLES.contains(&t.as_str()) && t != "text" && t != "link" {
        return Some("the role, not a name");
    }
    None
}

/// The controls of `nodes` a screen reader user cannot make out: on screen,
/// operated (a control role, or a press action), not named by `except`.
/// `english` — in a window of another language, the allowed English: a
/// name [`looks_untranslated`] flags and it does not allow is a finding.
pub fn find_inaccessible(
    nodes: &[ControlView],
    except: &[String],
    english: Option<&EnglishAllow>,
) -> Vec<AccessFinding> {
    let mut out = Vec::new();
    for (i, n) in nodes.iter().enumerate() {
        if !n.showing {
            continue;
        }
        let control = CONTROL_ROLES.contains(&n.role.as_str());
        let disguised = !control && n.acts && NOT_A_CONTROL_ROLES.contains(&n.role.as_str());
        if !control && !disguised {
            continue;
        }
        if !n.name.trim().is_empty() && except.iter().any(|x| excused(x, &n.name)) {
            continue;
        }
        let mut push = |problem: &'static str, why: String, blocking: bool| {
            out.push(AccessFinding {
                node: i,
                problem,
                why,
                blocking,
            });
        };
        if disguised {
            let role = if n.role.is_empty() {
                "none"
            } else {
                n.role.as_str()
            };
            push(
                "no role",
                format!("clickable, but its role is \"{role}\": read as not a control"),
                true,
            );
        }
        let name = n.name.trim();
        if name.is_empty() {
            if n.description.trim().is_empty() {
                push("no name", "a screen reader says only the role".into(), true);
            } else {
                push(
                    "only a description",
                    format!(
                        "no name; the description \"{}\" is read late, after the role",
                        n.description.trim()
                    ),
                    true,
                );
            }
        } else if !name.chars().any(char::is_alphanumeric) {
            push(
                "symbols only",
                format!("\"{name}\" is read as the symbol's name, not what it does"),
                true,
            );
        } else if let Some(why) = looks_technical(name) {
            push("technical name", format!("\"{name}\" is {why}"), true);
        } else if let Some(allow) = english {
            if let Some(reason) = looks_untranslated(name) {
                if !allow.allows(name) {
                    push("English", format!("\"{name}\" ({reason})"), true);
                }
            }
        }
        if control && n.sensitive && !n.focusable && n.role != "page tab" {
            push(
                "no keyboard focus",
                "enabled, but Tab never reaches it".into(),
                false,
            );
        }
    }
    out
}

// ============================================================================
// Text read off the screen (OCR)
// ============================================================================
//
// The waywallen pages are QmlMaterial controls that publish nothing to
// AT-SPI (see docs/testing.md): to the tree a whole page is a few nameless
// fillers. Steps with `ocr = true` read the stand's screen with tesseract
// instead — find a line of text, click it, wait for it, check it for
// untranslated English. The robot runs the programs; reading their output
// and every decision is here.

/// One line of text tesseract found, in screen pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrLine {
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    /// The lowest word confidence of the line, 0…100.
    pub conf: f32,
}

impl OcrLine {
    pub fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
}

/// Lines below this confidence are noise (a picture read as letters).
pub const OCR_MIN_CONF: f32 = 60.0;

/// How the text read inside an element's rectangle compares with its name
/// (`full_text`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    /// The whole name is on screen.
    Whole,
    /// Only its beginning: an ellipsis at the end, or the start of the name
    /// and nothing after it — the toolkit elided or clipped the text.
    Cut,
    /// Something else (nothing read, another text): OCR could not tell.
    Other,
}

/// Letters and digits only, lower case: OCR drops or misreads spaces,
/// punctuation and the icons a window puts into its labels.
fn ocr_letters(s: &str) -> Vec<char> {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The edit distance of two strings of characters.
fn edit_distance(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            cur[j + 1] = (prev[j] + usize::from(ca != cb))
                .min(prev[j + 1] + 1)
                .min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

/// Does the text read on screen (`read`, OCR, the lines joined) show the
/// whole `name`? OCR is forgiven a misread letter in eight, but not a
/// missing tail. A trailing
/// ellipsis the name has not is always a cut, however close the rest; the
/// beginning of the name alone is a cut too (a clipped text, no ellipsis).
pub fn judge_reading(name: &str, read: &str) -> Reading {
    let n = ocr_letters(name);
    if n.is_empty() {
        return Reading::Whole;
    }
    let r = ocr_letters(read);
    let ends_cut = |s: &str| {
        let t = s.trim_end();
        t.ends_with('…') || t.ends_with("..") || t.ends_with('‥')
    };
    let ellipsis = ends_cut(read) && !ends_cut(name);
    let tolerance = (n.len() / 8).max(1);
    let whole = edit_distance(&n, &r);
    // A shorter beginning of the name read closer than the whole of it: the
    // tail is missing, not misread ("логот" for "логотип").
    let prefix = (1..n.len())
        .map(|k| edit_distance(&n[..k], &r))
        .min()
        .unwrap_or(usize::MAX);
    if !ellipsis && whole <= tolerance && whole <= prefix {
        return Reading::Whole;
    }
    if r.is_empty() {
        return Reading::Other;
    }
    // The beginning of the name: as long as what was read, give or take
    // the tolerance.
    let begins = (r.len().saturating_sub(tolerance)..=(r.len() + tolerance).min(n.len()))
        .any(|k| edit_distance(&n[..k], &r) <= tolerance);
    if (ellipsis || prefix < whole) && begins {
        Reading::Cut
    } else {
        Reading::Other
    }
}

/// Parse tesseract's TSV (`-c tessedit_create_tsv=1`) into lines; `scale` —
/// how much the picture was enlarged before reading (coordinates are
/// divided back into screen pixels). Words of one (block, paragraph, line)
/// make one line, in reading order.
pub fn parse_ocr_tsv(tsv: &str, scale: f32) -> Vec<OcrLine> {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let mut out: Vec<((i64, i64, i64), OcrLine)> = Vec::new();
    for row in tsv.lines().skip(1) {
        let c: Vec<&str> = row.split('\t').collect();
        if c.len() < 12 || c[0] != "5" {
            continue;
        }
        let text = c[11].trim();
        let conf: f32 = c[10].parse().unwrap_or(-1.0);
        if text.is_empty() || conf < 0.0 {
            continue;
        }
        let num = |i: usize| c[i].parse::<i64>().unwrap_or(0);
        let key = (num(2), num(3), num(4));
        let (x, y, w, h) = (num(6), num(7), num(8), num(9));
        let px = |v: i64| (v as f32 / scale).round() as i32;
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some((_, line)) => {
                let right = (line.x + line.w).max(px(x + w));
                let bottom = (line.y + line.h).max(px(y + h));
                line.x = line.x.min(px(x));
                line.y = line.y.min(px(y));
                line.w = right - line.x;
                line.h = bottom - line.y;
                line.text.push(' ');
                line.text.push_str(text);
                line.conf = line.conf.min(conf);
            }
            None => out.push((
                key,
                OcrLine {
                    text: text.to_string(),
                    x: px(x),
                    y: px(y),
                    w: px(w),
                    h: px(h),
                    conf,
                },
            )),
        }
    }
    out.into_iter().map(|(_, l)| l).collect()
}

/// tesseract languages for a window language: English always (the check
/// looks for it), plus the window's own when tesseract knows it.
/// A text in Latin letters only (accents included): read with the English
/// model alone, which a second model of another script would only confuse.
pub fn latin_only(text: &str) -> bool {
    text.chars().any(char::is_alphabetic)
        && text
            .chars()
            .all(|c| !c.is_alphabetic() || (c as u32) < 0x250)
}

/// Does `text` mix Latin letters with letters of another script («Шпалери
/// HD», «GTK-теми»)? tesseract with the window's model first reads the Latin
/// word in that script («НО» for «HD»), with English first the other words in
/// Latin («Wnanepu»): such a name is read both ways and judged by its words
/// ([`whole_by_words`]).
pub fn mixed_script(text: &str) -> bool {
    let latin = |c: char| c.is_alphabetic() && (c as u32) < 0x250;
    text.chars().any(latin) && text.chars().any(|c| c.is_alphabetic() && !latin(c))
}

/// Is every word of `name` (split at spaces and hyphens) read in one of
/// `reads`, its last word included? A name cut short loses its tail; a
/// mixed-script name is whole when each of its words came out right in the
/// read of its own script. Words are compared as letters and digits, case
/// ignored, one misread letter in eight allowed.
pub fn whole_by_words(name: &str, reads: &[String]) -> bool {
    let words: Vec<Vec<char>> = name
        .split(|c: char| c.is_whitespace() || c == '-')
        .map(ocr_letters)
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return true;
    }
    let read_words: Vec<Vec<char>> = reads
        .iter()
        .flat_map(|r| r.split(|c: char| c.is_whitespace() || c == '-'))
        .filter(|w| !w.trim_end().ends_with('…'))
        .map(ocr_letters)
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().all(|w| {
        let tolerance = w.len() / 8;
        read_words.iter().any(|r| edit_distance(w, r) <= tolerance)
    })
}

/// How much a crop of `height` px is enlarged for tesseract, in the order
/// tried: four times first, six first for the small text of a badge (a crop
/// under 20 px: an 11 px font, which at four times is read as nothing on the
/// stand); then the other sizes, while no read is the whole name.
pub fn ocr_scales(height: i32) -> [&'static str; 3] {
    if height < 20 {
        ["600%", "500%", "400%"]
    } else {
        ["400%", "500%", "300%"]
    }
}

/// The tesseract model of a window language (`de_DE.UTF-8` → `deu`), or ""
/// for English and the languages without one here.
pub fn ocr_model(language: &str) -> &'static str {
    let primary = language
        .trim()
        .to_lowercase()
        .split(['_', '-', '.', '@', ':'])
        .next()
        .unwrap_or("")
        .to_string();
    match primary.as_str() {
        "ru" => "rus",
        "uk" => "ukr",
        "de" => "deu",
        "fr" => "fra",
        "es" => "spa",
        "it" => "ita",
        "pl" => "pol",
        "pt" => "por",
        "zh" => "chi_sim",
        _ => "",
    }
}

/// A model of a Latin-script language: it reads Latin names (with their
/// accents — «Configurações», «Apparence») better than English alone, and
/// never turns them into another script the way `rus` does («SteamOS» →
/// «Зеато$»).
pub fn latin_script_model(model: &str) -> bool {
    matches!(model, "deu" | "fra" | "spa" | "ita" | "pol" | "por")
}

/// The window language has a model of its own that is not installed: the
/// model's name. A step that judges the window's own words by OCR cannot
/// do it honestly with another language's model — it is skipped and says
/// which model to install, never read with English instead.
pub fn ocr_model_missing(language: &str, installed: &[String]) -> Option<&'static str> {
    let own = ocr_model(language);
    (!own.is_empty() && !installed.iter().any(|l| l == own)).then_some(own)
}

pub fn ocr_languages(language: &str, installed: &[String]) -> String {
    let own = ocr_model(language);
    if !own.is_empty() && installed.iter().any(|l| l == own) {
        format!("{own}+eng")
    } else {
        "eng".to_string()
    }
}

/// The text of a `window_shot` picture as read: its lines of at least
/// [`OCR_MIN_CONF`], one per line, in reading order.
pub fn window_text(lines: &[OcrLine]) -> String {
    lines
        .iter()
        .filter(|l| l.conf >= OCR_MIN_CONF)
        .map(|l| format!("{}\n", l.text))
        .collect()
}

/// Judges the text read in ONE window (`window_shot`): every entry of
/// `contains` and none of `lacks` in it, case and runs of spaces ignored
/// ([`normalize`]); a phrase may span two lines OCR split. Nothing read at
/// all fails whatever the lists say: an empty picture is no window.
pub fn judge_window_text(
    lines: &[OcrLine],
    contains: &[String],
    lacks: &[String],
) -> Result<String, String> {
    let text = window_text(lines);
    if text.trim().is_empty() {
        return Err("no text read in the window".into());
    }
    let flat = normalize(&text.replace('\n', " "));
    let missing: Vec<&str> = contains
        .iter()
        .filter(|c| !flat.contains(&normalize(c)))
        .map(String::as_str)
        .collect();
    let found: Vec<&str> = lacks
        .iter()
        .filter(|l| flat.contains(&normalize(l)))
        .map(String::as_str)
        .collect();
    let n = text.lines().count();
    match (missing.is_empty(), found.is_empty()) {
        (true, true) => Ok(format!(
            "{n} line(s) read{}",
            if contains.is_empty() {
                String::new()
            } else {
                format!(", all of {contains:?} there")
            }
        )),
        (false, _) => Err(format!("{n} line(s) read, not there: {missing:?}")),
        (true, false) => Err(format!(
            "{n} line(s) read, there but must not be: {found:?}"
        )),
    }
}

/// Does an OCR line show `target` (its `name` — the whole line or a run of
/// whole words in it, OCR glues neighbours into one line — or its
/// `contains`)? Case, icons and outer punctuation do not count.
pub fn ocr_line_matches(line: &OcrLine, target: &Target) -> bool {
    let text = core_name(&line.text);
    let padded = format!(" {text} ");
    target.name.iter().any(|n| {
        let n = core_name(n);
        !n.is_empty() && (text == n || padded.contains(&format!(" {n} ")))
    }) || target.contains.iter().any(|c| {
        let c = normalize(c);
        !c.is_empty() && normalize(&line.text).contains(&c)
    })
}

/// Does an OCR line read like the target, a misread letter forgiven? For
/// `no_text`, where a miss is a false pass: [`ocr_line_matches`], or the
/// words of a `name`/`contains` phrase found in a row among the line's words
/// (letters and digits only, any case), each word of four letters or more
/// at most one edit per six letters away ("Untitied" is "Untitled"), a
/// shorter word exactly.
pub fn ocr_line_resembles(line: &OcrLine, target: &Target) -> bool {
    if ocr_line_matches(line, target) {
        return true;
    }
    /// The words of a text (letters and digits, any case), each with the
    /// punctuation right before it (spaces left out), and the punctuation
    /// after the last word.
    fn parts(s: &str) -> (Vec<(String, Vec<char>)>, String) {
        let (mut out, mut gap, mut word) = (Vec::new(), String::new(), Vec::new());
        for c in s.chars() {
            if c.is_alphanumeric() {
                word.extend(c.to_lowercase());
                continue;
            }
            if !word.is_empty() {
                out.push((std::mem::take(&mut gap), std::mem::take(&mut word)));
            }
            if !c.is_whitespace() {
                gap.push(c);
            }
        }
        if !word.is_empty() {
            out.push((std::mem::take(&mut gap), word));
        }
        (out, gap)
    }
    fn close(a: &[char], b: &[char]) -> bool {
        if a.len() < 4 || b.len() < 4 {
            return a == b;
        }
        let allowed = (a.len().max(b.len()) / 6).max(1);
        if a.len().abs_diff(b.len()) > allowed {
            return false;
        }
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        for (i, ca) in a.iter().enumerate() {
            let mut cur = vec![i + 1; b.len() + 1];
            for (j, cb) in b.iter().enumerate() {
                cur[j + 1] = (prev[j] + usize::from(ca != cb))
                    .min(prev[j + 1] + 1)
                    .min(cur[j] + 1);
            }
            prev = cur;
        }
        prev[b.len()] <= allowed
    }
    let (seen, seen_tail) = parts(&line.text);
    // The punctuation of the line after its word `j` (before the next one).
    let after = |j: usize| -> &str {
        seen.get(j + 1)
            .map_or(seen_tail.as_str(), |(gap, _)| gap.as_str())
    };
    target
        .name
        .iter()
        .chain(target.contains.iter())
        .any(|phrase| {
            let (want, want_tail) = parts(phrase);
            !want.is_empty()
                && seen.len() >= want.len()
                && (0..=seen.len() - want.len()).any(|j| {
                    // A misread letter is forgiven, the punctuation the phrase
                    // has is not: "](http" is a raw Markdown link, and without
                    // its brackets it is every "https" on the screen. Where the
                    // phrase has none, the line may have any.
                    want.iter().enumerate().all(|(i, (gap, word))| {
                        let (line_gap, line_word) = &seen[j + i];
                        close(line_word, word)
                            && (gap.is_empty()
                                || if i == 0 {
                                    line_gap.ends_with(gap.as_str())
                                } else {
                                    line_gap == gap
                                })
                    }) && (want_tail.is_empty()
                        || after(j + want.len() - 1).starts_with(want_tail.as_str()))
                })
        })
}

/// A top-level X window as a live run sees it: its id, whether it belongs
/// to the application (its process or one the application started) and its
/// rectangle on the screen.
#[derive(Clone, Debug, PartialEq)]
pub struct XWin {
    pub id: String,
    pub pid: Option<u32>,
    pub app: bool,
    pub rect: (i32, i32, i32, i32),
}

/// Live: may the robot click (or turn the wheel) at `point` now? Only when
/// the active window is the application's and the point lies inside it. A
/// window of another program in front (a terminal raised over the
/// application, 10.12.2026) fails the step: nothing is clicked.
pub fn live_point_allowed(active: Option<&XWin>, point: (i32, i32)) -> Result<(), String> {
    let Some(w) = active else {
        return Err("live: no window is active: nothing is clicked".into());
    };
    if !w.app {
        return Err(format!(
            "live: the active window {} (pid {}) is not the application's: nothing is clicked",
            w.id,
            w.pid.map(|p| p.to_string()).unwrap_or_else(|| "?".into())
        ));
    }
    let (x, y, ww, wh) = w.rect;
    let (px, py) = point;
    if ww <= 0 || wh <= 0 || px < x || py < y || px >= x + ww || py >= y + wh {
        return Err(format!(
            "live: the point {px},{py} is outside the application window {} ({x},{y} {ww}×{wh}): nothing is clicked",
            w.id
        ));
    }
    Ok(())
}

/// Live: may an OCR step click this line? Only a text of the scenario's
/// `live_allow` (whole words, as a `name` matches a line).
pub fn live_ocr_click_allowed(policy: &Policy, line: &OcrLine) -> Result<(), String> {
    let allowed = Target {
        name: policy.live_allow.clone(),
        ..Target::default()
    };
    if !policy.live_allow.is_empty() && ocr_line_matches(line, &allowed) {
        return Ok(());
    }
    Err(format!(
        "live: \"{}\" is not in the scenario's live_allow (the navigation a live run may click): nothing is clicked",
        line.text
    ))
}

/// The lines of an OCR read that [`looks_untranslated`] flags (confident
/// lines only, see [`OCR_MIN_CONF`]), each text once.
pub fn find_untranslated_ocr(
    lines: &[OcrLine],
    allow: &EnglishAllow,
) -> Vec<(OcrLine, &'static str)> {
    let mut out: Vec<(OcrLine, &'static str)> = Vec::new();
    for l in lines {
        if l.conf < OCR_MIN_CONF {
            continue;
        }
        let Some(reason) = looks_untranslated(&l.text) else {
            continue;
        };
        if allow.allows(&l.text) || out.iter().any(|(o, _)| o.text == l.text) {
            continue;
        }
        out.push((l.clone(), reason));
    }
    out
}

#[cfg(test)]
mod tests {
    // i18n-exempt-begin: recognition data, Russian interface names the safety door judges
    use super::*;

    const TSV: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext
1\t1\t0\t0\t0\t0\t0\t0\t5760\t3600\t-1\t
4\t1\t1\t1\t1\t0\t290\t138\t383\t41\t-1\t
5\t1\t1\t1\t1\t1\t300\t150\t150\t30\t95.5\tEnable
5\t1\t1\t1\t1\t2\t480\t150\t120\t36\t91.0\taudio
5\t1\t2\t1\t1\t1\t900\t600\t300\t30\t97.0\tСкорость
5\t1\t2\t1\t1\t2\t1230\t600\t420\t30\t96.0\tвоспроизведения
5\t1\t3\t1\t1\t1\t30\t30\t60\t30\t20.0\tSettings
";

    #[test]
    fn language_mismatch_names_an_english_window_in_a_russian_scenario() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        // The case of the release check: the deb went into a container image
        // that dropped /usr/share/locale, and the window came up in English.
        let english = s(&["🖥️ Desktops", "🎨 Appearance", "⚙️ Settings", "☰"]);
        let hint = language_mismatch("ru", &english).expect("a hint");
        assert!(
            hint.contains("no ru text") && hint.contains("Desktops"),
            "{hint}"
        );
        // A Russian window, or one Russian label among others: no hint.
        assert_eq!(
            language_mismatch("ru", &s(&["🖥️ Рабочие столы", "Classic", "XFCE"])),
            None
        );
        // Latin-script languages cannot be told from English by letters.
        assert_eq!(language_mismatch("de", &english), None);
        // Too little text to judge (a window still loading).
        assert_eq!(language_mismatch("ru", &s(&["☰", "OK"])), None);
        assert!(language_mismatch("zh_CN", &english).is_some());
    }

    fn safe(role: &str, name: &str, intent: Intent, action: &str) -> Result<(), String> {
        action_allowed(role, name, "", intent, action, &Policy::safe())
    }

    fn scen(allow: &[&str]) -> Policy {
        Policy {
            scenario: true,
            allow: allow.iter().map(|s| s.to_string()).collect(),
            live_allow: Vec::new(),
        }
    }

    #[test]
    fn tabs_switch_whatever_their_label() {
        assert!(safe("page tab", "Рабочие столы", Intent::Action, "Press").is_ok());
        assert!(safe("page tab", "Установка", Intent::Action, "Press").is_ok());
    }

    #[test]
    fn only_search_buttons_are_pressed_without_a_scenario() {
        assert!(safe("push button", "Найти", Intent::Action, "Press").is_ok());
        assert!(safe("push button", "Search", Intent::Action, "Press").is_ok());
        assert!(safe("push button", "Применить", Intent::Action, "Press").is_err());
        assert!(safe("push button", "OK", Intent::Action, "Press").is_err());
        assert!(safe("check box", "Поиск", Intent::Action, "Toggle").is_err());
    }

    #[test]
    fn deny_word_beats_search_word() {
        assert!(safe("push button", "Найти и установить", Intent::Action, "Press").is_err());
        assert!(safe("push button", "Search and install", Intent::Action, "Press").is_err());
        assert!(safe("text", "Поиск и удаление", Intent::SetText, "").is_err());
    }

    #[test]
    fn text_goes_only_into_search_fields() {
        assert!(safe("text", "Поиск тем…", Intent::SetText, "").is_ok());
        assert!(safe("entry", "Search", Intent::SetText, "").is_ok());
        assert!(safe("text", "Имя профиля", Intent::SetText, "").is_err());
        assert!(safe("password text", "Search", Intent::SetText, "").is_err());
    }

    #[test]
    fn scrolling_is_always_allowed() {
        assert!(safe("scroll bar", "", Intent::Action, "Increase").is_ok());
        assert!(safe("scroll bar", "", Intent::Action, "Decrease").is_ok());
        assert!(
            safe("slider", "Volume", Intent::Action, "Increase").is_err(),
            "a slider changes a setting"
        );
    }

    #[test]
    fn deny_words_start_a_word() {
        let p = scen(&[]);
        assert!(action_allowed(
            "check box",
            "🌙 Screensaver",
            "",
            Intent::Action,
            "Press",
            &p
        )
        .is_ok());
        assert!(
            action_allowed("push button", "Save Panel", "", Intent::Action, "Press", &p).is_err()
        );
        assert!(action_allowed("push button", "🛟 Save", "", Intent::Action, "Press", &p).is_err());
        assert!(action_allowed(
            "push button",
            "Переустановить",
            "",
            Intent::Action,
            "Press",
            &p
        )
        .is_err());
        assert!(
            action_allowed("push button", "Установить", "", Intent::Action, "Press", &p).is_err()
        );
        assert!(
            action_allowed("push button", "Reinstall", "", Intent::Action, "Press", &p).is_err()
        );
    }

    #[test]
    fn loading_is_denied_as_an_action_not_as_a_name() {
        let p = scen(&[]);
        let press = |role: &str, name: &str| {
            action_allowed(role, name, "", Intent::Action, "Press", &p).is_ok()
        };
        // Sections and status lines that only name the boot or a load.
        assert!(press("list item", "Заставка загрузки (Plymouth)"));
        assert!(press("list item", "Загрузочный экран"));
        assert!(press("list item", "Система: загрузка и вход"));
        // Buttons that start a load or an upload.
        assert!(!press("push button", "Загрузить новые…"));
        assert!(!press("push button", "Шаг 1. Загрузите части"));
        assert!(!press(
            "push button",
            "Продолжить загрузку прежнего набора:"
        ));
        assert!(!press("push button", "Загружаем"));
        assert!(!press("push button", "Upload"));
        assert!(!press("push button", "Перезагрузить"));
    }

    #[test]
    fn focus_is_harmless_unless_the_name_is_dangerous() {
        assert!(
            safe("push button", "Удалить", Intent::Action, "SetFocus").is_err(),
            "Enter/Space after it would act"
        );
        assert!(safe("push button", "OK", Intent::Action, "SetFocus").is_ok());
    }

    #[test]
    fn a_scenario_presses_ordinary_buttons_and_only_the_listed_dangerous_ones() {
        let p = scen(&["Apply", "Apply without*"]);
        assert!(action_allowed(
            "push button",
            "Global Themes",
            "",
            Intent::Action,
            "Press",
            &p
        )
        .is_ok());
        assert!(action_allowed("push button", "Apply", "", Intent::Action, "Press", &p).is_ok());
        assert!(
            action_allowed("push button", "apply …", "", Intent::Action, "Press", &p).is_ok(),
            "case and ellipsis"
        );
        assert!(action_allowed(
            "push button",
            "Apply without the cursor",
            "",
            Intent::Action,
            "Press",
            &p
        )
        .is_ok());
        assert!(action_allowed(
            "push button",
            "Install from AUR",
            "",
            Intent::Action,
            "Press",
            &p
        )
        .is_err());
        assert!(
            action_allowed(
                "push button",
                "Apply and reboot",
                "",
                Intent::Action,
                "Press",
                &p
            )
            .is_err(),
            "exact, not a part"
        );
        assert!(action_allowed(
            "push button",
            "Remove",
            "",
            Intent::Action,
            "Press",
            &scen(&[])
        )
        .is_err());
    }

    #[test]
    fn the_same_names_without_a_scenario_stay_refused() {
        let no = Policy {
            scenario: false,
            allow: vec!["Apply".into()],
            live_allow: Vec::new(),
        };
        assert!(
            action_allowed("push button", "Apply", "", Intent::Action, "Press", &no).is_err(),
            "allow works only in a scenario"
        );
        assert!(action_allowed(
            "push button",
            "Global Themes",
            "",
            Intent::Action,
            "Press",
            &Policy::safe()
        )
        .is_err());
    }

    #[test]
    fn a_dialog_that_changes_the_system_needs_its_buttons_listed() {
        let p = scen(&["Keep mine"]);
        assert!(action_allowed(
            "push button",
            "Keep mine",
            "Apply the theme",
            Intent::Action,
            "Press",
            &p
        )
        .is_ok());
        assert!(action_allowed(
            "push button",
            "Use the theme's icons",
            "Apply the theme",
            Intent::Action,
            "Press",
            &p
        )
        .is_err());
        assert!(
            action_allowed(
                "push button",
                "Cancel",
                "Apply the theme",
                Intent::Action,
                "Press",
                &p
            )
            .is_ok(),
            "exits always"
        );
        assert!(action_allowed("push button", "OK", "About", Intent::Action, "Press", &p).is_ok());
    }

    #[test]
    fn password_prompts_are_never_touched() {
        let p = scen(&["OK", "Authenticate"]);
        assert!(action_allowed("password text", "", "", Intent::SetText, "", &p).is_err());
        assert!(action_allowed(
            "push button",
            "OK",
            "Authentication Required",
            Intent::Action,
            "Press",
            &p
        )
        .is_err());
        assert!(action_allowed(
            "push button",
            "OK",
            "Требуется аутентификация",
            Intent::Action,
            "Press",
            &p
        )
        .is_err());
        assert!(looks_like_password_prompt(
            "polkit-mate-authentication-agent-1"
        ));
        assert!(!looks_like_password_prompt("Rexon"));
        assert!(
            parse("name = \"x\"\nallow = [\"Authenticate\"]\n[[step]]\ndo = \"shot\"\n").is_err()
        );
    }

    #[test]
    fn scenario_text_goes_into_ordinary_fields() {
        let p = scen(&[]);
        assert!(action_allowed("text", "Profile name", "", Intent::SetText, "", &p).is_ok());
        assert!(action_allowed("text", "Download folder", "", Intent::SetText, "", &p).is_err());
    }

    #[test]
    fn live_needs_a_scenario_and_the_confirmation() {
        assert_eq!(live_gate(false, false, false), Ok(false));
        assert_eq!(live_gate(false, false, true), Ok(false));
        assert!(live_gate(true, true, false).is_err());
        assert!(live_gate(true, false, true).is_err());
        assert!(live_gate(false, true, true).is_err());
        assert_eq!(live_gate(true, true, true), Ok(true));
    }

    const SAMPLE: &str = r#"
name = "sample"
language = "en"
allow = ["Apply"]
settle = 0.5
[stand]
env = { XDG_CURRENT_DESKTOP = "MATE" }
share = ["~/.local/share/Steam"]

[[step]]
do = "open"
section = "Appearance"
sub = "Global Themes"

[[step]]
do = "press"
name = "Apply"
in = "Blue-Submarine"
role = "push button"

[[step]]
do = "choose"
name = ["Keep mine", "Оставить мои"]
window = "dialog"
timeout = 30

[[step]]
do = "assert"
name = "Active"
in = "Blue-Submarine"
state = ["showing", "!checked"]

[[step]]
do = "wait"
contains = "Startup movies available: 9"
timeout = 60
shot = false
settle = 0

[[step]]
do = "order"
first = "Blue-Submarine"
names = ["Yaru-MATE-dark", "Blue-Submarine"]

[[step]]
do = "key"
key = "Escape"
only = "stand"

[[step]]
do = "note"
message = "window borders are returned separately"
"#;

    #[test]
    fn a_scenario_parses() {
        let s = parse(SAMPLE).unwrap();
        assert_eq!(s.name, "sample");
        assert_eq!(s.language.as_deref(), Some("en"));
        assert_eq!(s.settle, Duration::from_millis(500));
        assert_eq!(
            s.stand.env.get("XDG_CURRENT_DESKTOP").map(String::as_str),
            Some("MATE")
        );
        assert_eq!(s.steps.len(), 8);
        assert_eq!(
            s.steps[0].action,
            Action::Open {
                section: vec!["Appearance".into()],
                sub: vec!["Global Themes".into()]
            }
        );
        match &s.steps[1].action {
            Action::Press(t) => {
                assert_eq!(t.inside, vec!["Blue-Submarine".to_string()]);
                assert_eq!(t.role, vec!["push button".to_string()]);
            }
            a => panic!("{a:?}"),
        }
        match &s.steps[2].action {
            Action::Choose(t) => {
                assert_eq!(t.name.len(), 2);
                assert_eq!(t.window, WindowSel::Dialog);
            }
            a => panic!("{a:?}"),
        }
        assert_eq!(s.steps[2].timeout, Duration::from_secs(30));
        match &s.steps[3].action {
            Action::Assert { states, .. } => assert_eq!(
                states[1],
                StateReq {
                    state: "checked".into(),
                    present: false
                }
            ),
            a => panic!("{a:?}"),
        }
        assert!(!s.steps[4].shot);
        assert_eq!(s.steps[4].settle, Some(Duration::ZERO));
        assert_eq!(s.steps[3].settle, None);
        assert!(s.steps[3].shot, "screenshots by default");
        assert_eq!(s.steps[6].only, Only::Stand);
        assert!(!s.steps[7].shot, "a note takes no screenshot");
        assert_eq!(Policy::for_scenario(&s).allow, vec!["Apply".to_string()]);
    }

    #[test]
    fn share_patterns() {
        let p = "steam_profile_inventory_*.json";
        assert!(name_matches(p, "steam_profile_inventory_7656.json"));
        assert!(!name_matches(p, "steam_profile_inventory_7656.json.tmp"));
        assert!(!name_matches(p, "steam_splash_items_7656.json"));
        assert!(name_matches("a*b*c", "a-b-c"));
        assert!(!name_matches("ab*ba", "aba"));
        assert!(name_matches("plain", "plain"));
        let bad = |sh: &str| {
            parse(&format!(
                "name = \"x\"\n[stand]\nshare = [\"{sh}\"]\n[[step]]\ndo = \"shot\"\n"
            ))
            .unwrap_err()
        };
        assert!(bad("$XDG_CACHE_HOME/re*/x").contains("last part"));
        assert!(bad("$XDG_CACHE_HOME/rexon/*").contains("last part"));
        assert!(parse("name = \"x\"\n[stand]\nshare = [\"$XDG_CACHE_HOME/rexon/a_*.json\"]\n[[step]]\ndo = \"shot\"\n").is_ok());
    }

    #[test]
    fn share_binds_the_person_s_folders_into_the_stand_s() {
        let env = |k: &str| match k {
            "XDG_CACHE_HOME" => Some("/fast/cache/".to_string()),
            "XDG_CONFIG_HOME" => Some("relative/config".to_string()),
            _ => None,
        };
        let live = StandDirs::live("/home/p/", env);
        assert_eq!(live.home, "/home/p");
        assert_eq!(live.cache, "/fast/cache");
        assert_eq!(
            live.config, "/home/p/.config",
            "a relative value does not count"
        );
        assert_eq!(live.data, "/home/p/.local/share");
        assert_eq!(live.state, "/home/p/.local/state");
        let stand = StandDirs {
            home: "/t/home".into(),
            config: "/t/config".into(),
            data: "/t/data".into(),
            cache: "/t/cache".into(),
            state: "/t/state".into(),
        };
        let share = vec![
            "~/.local/share/Steam".to_string(),
            "$XDG_CACHE_HOME/rexon/steam_profile_bg".to_string(),
            "$XDG_CACHE_HOME/../x".to_string(),
        ];
        assert_eq!(
            share_binds(&share, &live, &stand),
            vec![
                (
                    "~/.local/share/Steam",
                    "/home/p/.local/share/Steam".to_string(),
                    "/t/home/.local/share/Steam".to_string()
                ),
                (
                    "$XDG_CACHE_HOME/rexon/steam_profile_bg",
                    "/fast/cache/rexon/steam_profile_bg".to_string(),
                    "/t/cache/rexon/steam_profile_bg".to_string()
                ),
            ]
        );
        let ok = |body: &str| parse(&format!("name = \"x\"\n{body}")).map(|s| s.stand.share);
        assert_eq!(
            ok("[stand]\nshare = [\"$XDG_CACHE_HOME/rexon/a.json\"]\n[[step]]\ndo = \"shot\"\n")
                .unwrap(),
            vec!["$XDG_CACHE_HOME/rexon/a.json".to_string()]
        );
        assert!(ok("[stand]\nshare = [\"$HOME/x\"]\n[[step]]\ndo = \"shot\"\n").is_err());
    }

    #[test]
    fn position_judges_sides_overlap_and_the_window() {
        let card = (55, 331, 800, 250);
        let settings = (884, 331, 981, 19);
        assert!(check_position(settings, Some((Side::RightOf, card)), 0, None, None).is_ok());
        assert!(check_position(settings, Some((Side::RightOf, card)), 29, None, None).is_ok());
        let e = check_position(settings, Some((Side::RightOf, card)), 30, None, None).unwrap_err();
        assert!(e.contains("gap 29 px"), "{e}");
        // Under the card, not beside it.
        let under = (55, 600, 800, 200);
        let e = check_position(under, Some((Side::RightOf, card)), 0, None, None).unwrap_err();
        assert!(
            e.contains("not right of") && e.contains("does not overlap"),
            "{e}"
        );
        // Right of it but lower down: diagonal.
        let e = check_position(
            (900, 600, 100, 50),
            Some((Side::RightOf, card)),
            0,
            None,
            None,
        )
        .unwrap_err();
        assert!(
            e.contains("does not overlap") && e.contains("vertically"),
            "{e}"
        );
        assert!(check_position(card, Some((Side::LeftOf, settings)), 0, None, None).is_ok());
        assert!(check_position(under, Some((Side::Below, card)), 0, None, None).is_ok());
        assert!(check_position(card, Some((Side::Above, under)), 0, None, None).is_ok());
        let win = (0, 0, 1920, 1000);
        assert!(check_position((1000, 300, 900, 700), None, 0, None, Some(win)).is_ok());
        let e = check_position((1000, 300, 900, 760), None, 0, None, Some(win)).unwrap_err();
        assert!(e.contains("bottom edge 60 px below"), "{e}");
        // `max_gap`: a status next to its label, not at the window edge.
        let label = (300, 400, 180, 30);
        assert!(check_position(
            (500, 400, 120, 30),
            Some((Side::RightOf, label)),
            0,
            Some(40),
            None
        )
        .is_ok());
        let e = check_position(
            (1700, 400, 120, 30),
            Some((Side::RightOf, label)),
            0,
            Some(40),
            None,
        )
        .unwrap_err();
        assert!(
            e.contains("too far right of") && e.contains("gap 1220 px"),
            "{e}"
        );
    }

    #[test]
    fn focus_step_parses_and_reads_the_mark() {
        let one = |body: &str| parse(&format!("name = \"x\"\n[[step]]\ndo = \"focus\"\n{body}"));
        match &one("name = \"A\"\nkey = \"Down\"\npresses = 5\nmax_width = 820\n")
            .unwrap()
            .steps[0]
            .action
        {
            Action::Focus {
                key,
                presses: 5,
                max_width: Some(820),
                ..
            } if key == "Down" => {}
            a => panic!("{a:?}"),
        }
        match &one("name = \"A\"\n").unwrap().steps[0].action {
            Action::Focus {
                key,
                presses: 30,
                max_width: None,
                ..
            } if key == "Tab" => {}
            a => panic!("{a:?}"),
        }
        assert!(one("name = \"A\"\nkey = \"Return\"\n")
            .unwrap_err()
            .contains("BackTab"));
        assert!(one("key = \"Tab\"\n").is_err());
        assert!(one("name = \"A\"\nmin_width = 3\n").is_err());
        let e = parse("name = \"x\"\n[[step]]\ndo = \"press\"\nname = \"A\"\npresses = 3\n")
            .unwrap_err();
        assert!(e.contains("only for focus"), "{e}");
        assert_eq!(focus_back_key("Tab"), Some("BackTab"));
        assert_eq!(focus_back_key("Up"), Some("Down"));

        let pic = |w: u32, h: u32, lit: &[(u32, u32)]| {
            let mut data = vec![20u8; (w * h * 4) as usize];
            for &(x, y) in lit {
                let i = ((y * w + x) * 4) as usize;
                data[i..i + 3].copy_from_slice(&[90, 140, 220]);
            }
            crate::visual_compare::Rgba {
                width: w,
                height: h,
                data,
            }
        };
        let off = pic(1000, 4, &[]);
        // A mark across columns 10…809 of two rows: shows, 800 px wide.
        let lit: Vec<(u32, u32)> = (10..810).flat_map(|x| [(x, 1), (x, 2)]).collect();
        let m = focus_mark(&pic(1000, 4, &lit), &off, 24);
        assert_eq!((m.changed, m.left, m.right), (1600, 10, 809));
        assert!(check_focus_mark(m, 100, 20, Some(820))
            .unwrap()
            .contains("x 110…909 (800 px)"));
        assert!(check_focus_mark(m, 100, 20, Some(600))
            .unwrap_err()
            .contains("wider than 600"));
        // Nothing changes: the focus does not show.
        let none = focus_mark(&off, &off, 24);
        assert!(check_focus_mark(none, 0, 20, None)
            .unwrap_err()
            .contains("does not show"));
    }

    #[test]
    fn script_letters_and_steps() {
        assert!(Script::Cyrillic.in_text("Last Autumn (Фон профиля)"));
        assert!(!Script::Cyrillic.in_text("Special Delivery — 2024, №5"));
        assert!(Script::Latin.in_text("Специальная доставка (Steam)"));
        assert!(!Script::Latin.in_text("Специальная доставка — 2024"));
        assert!(Script::Latin.in_text("Café"));
        assert!(Script::Greek.in_text("Ωmega"));
        assert!(Script::Cjk.in_text("桜"));
        let one = |body: &str| parse(&format!("name = \"x\"\n[[step]]\ndo = \"script\"\n{body}"));
        let s = one("script = \"cyrillic\"\nrole = \"list item\"\nmax_count = 0\n").unwrap();
        match &s.steps[0].action {
            Action::Script {
                target,
                script: Script::Cyrillic,
                min: 0,
                max: Some(0),
            } => {
                assert_eq!(target.window, WindowSel::Main);
                assert_eq!(target.role, vec!["list item".to_string()]);
            }
            a => panic!("{a:?}"),
        }
        assert!(one("script = \"klingon\"\nmax_count = 0\n")
            .unwrap_err()
            .contains("cyrillic"));
        assert!(one("script = \"latin\"\n")
            .unwrap_err()
            .contains("min_count or max_count"));
        assert!(one("script = \"latin\"\nname = \"A\"\nmin_count = 1\n")
            .unwrap_err()
            .contains("not by name"));
        assert!(one("script = \"latin\"\nmin_count = 3\nmax_count = 1\n")
            .unwrap_err()
            .contains("below"));
        assert!(
            parse("name = \"x\"\n[[step]]\ndo = \"shot\"\nmax_count = 0\n")
                .unwrap_err()
                .contains("only for script")
        );
    }

    #[test]
    fn full_text_judges_what_was_read() {
        use Reading::*;
        // The live defect of 08.12: the third screensaver card.
        assert_eq!(
            judge_reading("Отскакивающий логотип", "Отскакивающий логот…"),
            Cut
        );
        assert_eq!(
            judge_reading("Отскакивающий логотип", "Отскакивающий логот..."),
            Cut
        );
        assert_eq!(
            judge_reading("Отскакивающий логотип", "Отскакивающий логот"),
            Cut
        );
        assert_eq!(
            judge_reading("Отскакивающий логотип", "Отскакивающий логотип"),
            Whole
        );
        // Two lines, a misread letter, the icon OCR does not read.
        assert_eq!(
            judge_reading("Отскакивающий логотип", "Отскакивающий\nлогогип"),
            Whole
        );
        assert_eq!(judge_reading("🎬 Bouncing Logo", "Bouncing Logo"), Whole);
        // One letter off, but an ellipsis: still a cut.
        assert_eq!(judge_reading("Bouncing Logo", "Bouncing Log…"), Cut);
        // A name that ends with an ellipsis itself.
        assert_eq!(
            judge_reading("Choose a Picture…", "Choose a Picture…"),
            Whole
        );
        assert_eq!(judge_reading("Game Slideshow", ""), Other);
        assert_eq!(judge_reading("Game Slideshow", "Wallpaper"), Other);
        assert_eq!(judge_reading("", "anything"), Whole);
    }

    #[test]
    fn full_text_steps_parse() {
        let one = |body: &str| {
            parse(&format!(
                "name = \"x\"\n[[step]]\ndo = \"full_text\"\n{body}"
            ))
        };
        let s = one("role = \"label\"\nin = \"Cards\"\nmin_count = 3\ntooltip = true\n").unwrap();
        assert_eq!(s.steps[0].only, Only::Stand, "it reads the stand's screen");
        match &s.steps[0].action {
            Action::FullText {
                target,
                min,
                tooltip,
            } => {
                assert_eq!((*min, *tooltip), (3, true));
                assert_eq!(target.window, WindowSel::Main);
            }
            a => panic!("{a:?}"),
        }
        match &one("name = \"A\"\n").unwrap().steps[0].action {
            Action::FullText { min, tooltip, .. } => assert_eq!((*min, *tooltip), (1, false)),
            a => panic!("{a:?}"),
        }
        assert!(one("").unwrap_err().contains("needs"));
        assert!(one("name = \"A\"\nmin_count = 0\n")
            .unwrap_err()
            .contains("at least 1"));
        assert!(one("name = \"A\"\nonly = \"live\"\n")
            .unwrap_err()
            .contains("stand only"));
        let other =
            parse("name = \"x\"\n[[step]]\ndo = \"assert\"\nname = \"A\"\ntooltip = true\n")
                .unwrap_err();
        assert!(other.contains("only for full_text"), "{other}");
    }

    #[test]
    fn not_blank_steps_parse() {
        let one = |body: &str| {
            parse(&format!(
                "name = \"x\"\n[[step]]\ndo = \"not_blank\"\n{body}"
            ))
        };
        let s = one("name = \"Preview\"\nrole = \"graphic\"\n").unwrap();
        assert_eq!(s.steps[0].only, Only::Stand, "it reads the stand's screen");
        match &s.steps[0].action {
            Action::NotBlank {
                min_colors,
                max_share,
                ..
            } => {
                assert_eq!(
                    (*min_colors, *max_share),
                    (DEFAULT_MIN_COLORS, DEFAULT_MAX_SHARE)
                );
            }
            a => panic!("{a:?}"),
        }
        assert!(one("").unwrap_err().contains("needs"));
        assert!(one("name = \"P\"\nmax_share = 1.0\n")
            .unwrap_err()
            .contains("max_share"));
        assert!(one("name = \"P\"\nonly = \"live\"\n")
            .unwrap_err()
            .contains("stand only"));
        let other = parse("name = \"x\"\n[[step]]\ndo = \"shot\"\nmin_colors = 3\n").unwrap_err();
        assert!(other.contains("only for not_blank"), "{other}");
    }

    #[test]
    fn position_steps_parse() {
        let one = |body: &str| {
            parse(&format!(
                "name = \"x\"\n[[step]]\ndo = \"position\"\n{body}"
            ))
        };
        let s = one("name = \"Settings\"\nright_of = { name = \"Card\", role = \"label\" }\nmin_gap = 8\nwithin = \"window\"\n").unwrap();
        match &s.steps[0].action {
            Action::Position {
                target,
                relation: Some((Side::RightOf, b)),
                min_gap: 8,
                max_gap: None,
                within_window: true,
            } => {
                assert_eq!(target.name, vec!["Settings".to_string()]);
                assert_eq!(b.role, vec!["label".to_string()]);
            }
            a => panic!("{a:?}"),
        }
        assert!(one("name = \"A\"\n")
            .unwrap_err()
            .contains("needs right_of"));
        assert!(
            one("name = \"A\"\nright_of = { name = \"B\" }\nbelow = { name = \"C\" }\n")
                .unwrap_err()
                .contains("one of")
        );
        assert!(one("right_of = { name = \"B\" }\n")
            .unwrap_err()
            .contains("needs name"));
        assert!(one("name = \"A\"\nwithin = \"screen\"\n")
            .unwrap_err()
            .contains("window"));
        let other = parse("name = \"x\"\n[[step]]\ndo = \"assert\"\nname = \"A\"\nmin_gap = 3\n")
            .unwrap_err();
        assert!(other.contains("only for position"), "{other}");
        match &one("name = \"A\"\nright_of = \"B\"\nmax_gap = 40\n")
            .unwrap()
            .steps[0]
            .action
        {
            Action::Position {
                max_gap: Some(40), ..
            } => {}
            a => panic!("{a:?}"),
        }
        assert!(one("name = \"A\"\nwithin = \"window\"\nmax_gap = 40\n")
            .unwrap_err()
            .contains("max_gap needs"));
        assert!(
            one("name = \"A\"\nright_of = \"B\"\nmin_gap = 50\nmax_gap = 40\n")
                .unwrap_err()
                .contains("less than min_gap")
        );
        // `right_of` is one key for both steps: a plain name for `assert`
        // and `position`, a region only for `position`.
        match &one("name = \"A\"\nleft_of = \"B\"\n").unwrap().steps[0].action {
            Action::Position {
                relation: Some((Side::LeftOf, b)),
                ..
            } => assert_eq!(b.name, vec!["B".to_string()]),
            a => panic!("{a:?}"),
        }
        let s = parse("name = \"x\"\n[[step]]\ndo = \"assert\"\nname = \"A\"\nright_of = \"B\"\n")
            .unwrap();
        assert!(
            matches!(&s.steps[0].action, Action::Assert { beside, .. } if beside.right_of.as_deref() == Some("B"))
        );
        let e = parse(
            "name = \"x\"\n[[step]]\ndo = \"assert\"\nname = \"A\"\nright_of = { name = \"B\" }\n",
        )
        .unwrap_err();
        assert!(e.contains("is for position"), "{e}");
    }

    #[test]
    fn scenario_errors_name_the_step() {
        let bad = |body: &str| parse(&format!("name = \"x\"\n{body}")).unwrap_err();
        assert!(bad("[[step]]\ndo = \"fly\"\n").contains("step 1"));
        assert!(bad("[[step]]\ndo = \"press\"\n").contains("needs name"));
        assert!(bad("[[step]]\ndo = \"key\"\nkey = \"F13\"\n").contains("unknown key"));
        assert!(
            bad("[[step]]\ndo = \"assert\"\nname = \"a\"\nstate = \"shiny\"\n")
                .contains("unknown state")
        );
        assert!(
            bad("[[step]]\ndo = \"press\"\nname = \"a\"\nwindow = \"top\"\n").contains("window")
        );
        assert!(
            bad("[[step]]\ndo = \"press\"\nname = \"a\"\nbogus = 1\n").contains("bogus"),
            "unknown keys are refused"
        );
        assert!(bad("[stand]\nenv = { HOME = \"/\" }\n[[step]]\ndo = \"shot\"\n").contains("HOME"));
        assert!(bad("[stand]\nshare = [\"/etc\"]\n[[step]]\ndo = \"shot\"\n").contains("~/"));
        assert!(parse(
            "name = \"s\"\n[stand]\nshare = [\"$XDG_CACHE_HOME/app/sources\"]\n[[step]]\ndo = \"shot\"\n"
        )
        .is_ok());
        assert!(
            bad("[stand]\nshare = [\"~/../x\"]\n[[step]]\ndo = \"shot\"\n").contains("plain path")
        );
        assert!(bad("").contains("no [[step]]"));
    }

    #[test]
    fn all_scenarios_summary_and_code() {
        let r = |name: &str, code: i32| (name.to_string(), code, format!("{name}/report.txt"));
        let (text, code) = all_summary(&[r("a", 0), r("b", 0)]);
        assert_eq!(code, 0);
        assert!(text.contains("PASS") && text.contains("passed: 2 of 2"));
        let (text, code) = all_summary(&[r("a", 0), r("b", 3)]);
        assert_eq!(code, 3);
        assert!(text.contains("FAIL") && text.contains("b/report.txt"));
        assert_eq!(all_summary(&[r("a", 3), r("b", 1)]).1, 1);
        assert_eq!(all_summary(&[r("a", 1), r("b", 2)]).1, 2);
        assert_eq!(all_summary(&[r("a", 3), r("b", 4)]).1, 4);
        assert_eq!(all_summary(&[r("a", 137)]).1, 3, "a killed run fails too");
        assert_eq!(all_summary(&[]).1, 2, "no scenarios is not a pass");
        assert_eq!(
            scenario_files(
                [
                    "b.toml",
                    "a.toml",
                    "x.md",
                    ".h.toml",
                    "g/c.toml",
                    "g/.d.toml",
                    "g/e.png"
                ]
                .map(String::from)
            ),
            ["a.toml", "b.toml", "g/c.toml"]
        );
        let tree = std::env::temp_dir().join(format!("brighella-dir-{}", std::process::id()));
        std::fs::create_dir_all(tree.join("tools/robot-scenarios")).unwrap();
        std::fs::create_dir_all(tree.join("src/deep")).unwrap();
        assert!(scenario_dir_from(&tree.join("src/deep"))
            .is_some_and(|d| d.ends_with("tools/robot-scenarios")));
        std::fs::remove_dir_all(&tree).unwrap();
    }

    fn dirs() -> StandDirs {
        StandDirs {
            home: "/p/home".into(),
            config: "/p/config/".into(),
            data: "/p/data".into(),
            cache: "/p/cache".into(),
            state: "/p/state".into(),
        }
    }

    #[test]
    fn assert_checks_the_size_of_the_element() {
        let s = parse(
            "name = \"x\"\n[[step]]\ndo = \"assert\"\nrole = \"combo box\"\nmax_width = 420\nmin_height = 20\n",
        )
        .unwrap();
        let Action::Assert { size, .. } = &s.steps[0].action else {
            panic!("not an assert");
        };
        assert_eq!(size.max_width, Some(420));
        assert!(size.check(420, 32).is_empty(), "the limit itself fits");
        assert_eq!(
            size.check(1700, 10),
            vec!["width 1700 > 420", "height 10 < 20"]
        );
        assert!(SizeReq::default().check(5000, 0).is_empty());
        let bad = |step: &str| parse(&format!("name = \"x\"\n[[step]]\n{step}\n")).unwrap_err();
        assert!(bad("do = \"wait\"\nname = \"a\"\nmax_width = 1").contains("only for assert"));
        assert!(bad("do = \"assert\"\nname = \"a\"\nmax_width = -1").contains("negative"));
        assert!(bad("do = \"assert\"\nname = \"a\"\ngone = true\nmax_width = 9").contains("gone"));
        assert!(bad("do = \"wait\"\nname = \"a\"\nmin_count = 2").contains("only for assert"));
        assert!(bad("do = \"wait\"\nname = \"a\"\nseconds = 2").contains("gone = true"));
        let held = parse(
            "name = \"x\"\n[[step]]\ndo = \"wait\"\nname = \"a\"\ngone = true\nseconds = 2\n",
        )
        .unwrap();
        assert!(matches!(
            held.steps[0].action,
            Action::Wait { gone: true, hold, .. } if hold == Duration::from_secs(2)
        ));
        assert!(bad("do = \"assert\"\nname = \"a\"\nmin_count = 0").contains("at least 1"));
        assert!(bad("do = \"assert\"\nname = \"a\"\ngone = true\nmin_count = 2").contains("gone"));
        let counted =
            parse("name = \"x\"\n[[step]]\ndo = \"assert\"\ncontains = \"a\"\nmin_count = 20\n")
                .unwrap();
        assert!(matches!(
            counted.steps[0].action,
            Action::Assert {
                min_count: Some(20),
                ..
            }
        ));
    }

    #[test]
    fn a_smaller_screen_with_a_panel_and_on_screen() {
        let s = parse(
            "name = \"x\"\n[stand]\nscreen = [1366, 768]\npanel = 40\nwindow_size = [1366, 728]\n\
             [[step]]\ndo = \"assert\"\nname = \"Yes\"\non_screen = true\n",
        )
        .unwrap();
        assert_eq!(s.stand.screen_size(), (1366, 768));
        assert_eq!(s.stand.work_area(), (0, 0, 1366, 728));
        assert!(matches!(
            s.steps[0].action,
            Action::Assert {
                on_screen: true,
                ..
            }
        ));
        let wm = parse("name = \"x\"\n[stand]\nscreen = [1366, 768]\nwindow_manager = \"marco\"\n[[step]]\ndo = \"note\"\nmessage = \"m\"\n").unwrap();
        assert_eq!(wm.stand.window_manager.as_deref(), Some("marco"));
        // The default screen is unchanged.
        let plain = parse("name = \"x\"\n[[step]]\ndo = \"note\"\nmessage = \"m\"\n").unwrap();
        assert_eq!(plain.stand.screen_size(), STAND_SCREEN);
        assert_eq!(plain.stand.work_area(), (0, 0, 1920, 1200));
        // A window larger than the screen, a panel of half the screen, a tiny
        // screen, on_screen with gone or on another step: refused.
        for bad in [
            "[stand]\nscreen = [1366, 768]\nwindow_size = [1920, 1000]\n",
            "[stand]\nscreen = [1366, 768]\npanel = 400\n",
            "[stand]\nscreen = [320, 200]\n",
            "[stand]\nwindow_manager = \"kwin\"\n",
            "[stand]\nwindow_manager = \"marco\"\npanel = 40\n",
            "[[step]]\ndo = \"assert\"\nname = \"Yes\"\non_screen = true\ngone = true\n",
            "[[step]]\ndo = \"wait\"\nname = \"Yes\"\non_screen = true\n",
        ] {
            assert!(parse(&format!("name = \"x\"\n{bad}")).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_rectangle_outside_the_free_area_is_named() {
        let area = (0, 0, 1366, 728);
        assert!(outside_area((100, 200, 300, 40), area).is_empty());
        assert_eq!(
            outside_area((600, 880, 96, 40), area),
            vec!["the bottom edge 920 is below the free area (728)".to_string()]
        );
        assert_eq!(outside_area((-5, -3, 10, 10), area).len(), 2);
        assert_eq!(outside_area((1300, 0, 100, 10), area).len(), 1);
    }

    #[test]
    fn the_window_kind_is_read_from_the_window_path() {
        use std::path::Path;
        for w in [
            "/rexon.AppImage",
            "/home/u/out/Rexon-0.1.3-g32509251-x86_64.AppImage",
            "Tool.appimage",
        ] {
            assert_eq!(
                WindowKind::of_window(Path::new(w)),
                WindowKind::AppImage,
                "{w}"
            );
        }
        for w in [
            "/usr/lib/rexon/rexon-main-window",
            "target/release/rexon-main-window",
            "/opt/AppImage/bin/app",
            "/x/app.AppImage.d/app",
        ] {
            assert_eq!(
                WindowKind::of_window(Path::new(w)),
                WindowKind::Package,
                "{w}"
            );
        }
    }

    #[test]
    fn an_appimage_takes_its_own_golden_picture_when_there_is_one() {
        use std::path::{Path, PathBuf};
        let common = Path::new("/t/tools/robot-scenarios/golden/s/menta.png");
        let own = PathBuf::from("/t/tools/robot-scenarios/golden/s/menta.appimage.png");
        let kind = WindowKind::AppImage;
        assert_eq!(golden_for_kind(common, kind, false, |p| p == own), own);
        assert_eq!(
            golden_for_kind(common, kind, false, |_| false),
            common,
            "none: the common one"
        );
        // --update-golden on an AppImage writes the AppImage's own picture.
        assert_eq!(golden_for_kind(common, kind, true, |_| false), own);
        // A package never takes the AppImage's picture.
        let pkg = WindowKind::Package;
        assert_eq!(golden_for_kind(common, pkg, false, |_| true), common);
        assert_eq!(golden_for_kind(common, pkg, true, |_| true), common);
    }

    #[test]
    fn compare_reads_region_golden_and_limits() {
        let one = |step: &str| {
            parse(&format!("name = \"x\"\n[[step]]\n{step}\n")).map(|s| s.steps[0].clone())
        };
        let s = one(
            "do = \"compare\"\ngolden = \"g/a.png\"\nregion = { name = \"Menta\", role = \"list item\" }\ntolerance = 0.02\npixel_threshold = 30\nmask = [ { x = 0, y = 0, w = 200, h = 40 } ]",
        )
        .unwrap();
        let Action::Compare {
            region,
            golden,
            params,
        } = &s.action
        else {
            panic!("not a compare");
        };
        let r = region.as_ref().unwrap();
        assert_eq!(
            (r.name.clone(), r.role.clone()),
            (vec!["Menta".into()], vec!["list item".into()])
        );
        assert_eq!(golden, "g/a.png");
        assert_eq!((params.tolerance, params.pixel_threshold), (0.02, 30));
        assert_eq!(
            params.mask,
            vec![crate::visual_compare::Rect {
                x: 0,
                y: 0,
                w: 200,
                h: 40
            }]
        );
        assert_eq!(s.only, Only::Stand, "golden pictures are the stand's");
        assert!(s.label.starts_with("compare [list item] \"Menta\""));
        // The step's own name/role is the region too; none — the whole window.
        let s = one("do = \"compare\"\ngolden = \"g/a.png\"\nname = \"Menta\"").unwrap();
        assert!(
            matches!(&s.action, Action::Compare { region: Some(t), .. } if t.name == ["Menta"])
        );
        let s = one("do = \"compare\"\ngolden = \"g/a.png\"").unwrap();
        let Action::Compare {
            region: None,
            params,
            ..
        } = &s.action
        else {
            panic!("the window");
        };
        assert_eq!(*params, crate::visual_compare::Params::default());
        let bad = |step: &str| one(step).unwrap_err();
        assert!(bad("do = \"compare\"").contains("needs golden"));
        assert!(bad("do = \"compare\"\ngolden = \"../a.png\"").contains("without .."));
        assert!(bad("do = \"compare\"\ngolden = \"/a.png\"").contains("relative"));
        assert!(bad("do = \"compare\"\ngolden = \"a.jpg\"").contains(".png"));
        assert!(bad("do = \"compare\"\ngolden = \"a.png\"\ntolerance = 2").contains("0.0…1.0"));
        assert!(
            bad("do = \"compare\"\ngolden = \"a.png\"\npixel_threshold = 256").contains("0…255")
        );
        assert!(
            bad("do = \"compare\"\ngolden = \"a.png\"\nmask = [{x=0,y=0,w=0,h=1}]")
                .contains("positive")
        );
        assert!(bad(
            "do = \"compare\"\ngolden = \"a.png\"\nname = \"A\"\nregion = { name = \"B\" }"
        )
        .contains("not both"));
        assert!(
            bad("do = \"compare\"\ngolden = \"a.png\"\nregion = { in = \"B\" }")
                .contains("region needs")
        );
        assert!(bad("do = \"compare\"\ngolden = \"a.png\"\nonly = \"live\"").contains("stand only"));
        assert!(bad("do = \"shot\"\ngolden = \"a.png\"").contains("only for compare"));
        assert!(bad("do = \"wait\"\nname = \"a\"\ntolerance = 0.1").contains("only for compare"));
    }

    #[test]
    fn golden_files_are_found_from_the_tree_root() {
        let here = std::env::temp_dir().join(format!("brighella-golden-{}", std::process::id()));
        std::fs::create_dir_all(here.join("tools/robot-scenarios")).unwrap();
        let scen = here.join("tools/robot-scenarios/release.toml");
        let g = golden_file(&scen, "tools/robot-scenarios/golden/x.png");
        assert!(g.ends_with("tools/robot-scenarios/golden/x.png"));
        assert!(g.starts_with(&here));
        std::fs::remove_dir_all(&here).unwrap();
        // Outside a tree: from the scenario's own folder.
        let g = golden_file(std::path::Path::new("/nowhere/s.toml"), "g/x.png");
        assert_eq!(g, std::path::Path::new("/nowhere/g/x.png"));
    }

    #[test]
    fn stand_files_land_in_the_stand_folders() {
        let d = dirs();
        assert_eq!(
            d.resolve("~/.config/conky/W/conky.conf").as_deref(),
            Some("/p/home/.config/conky/W/conky.conf")
        );
        assert_eq!(
            d.resolve("$XDG_CONFIG_HOME/rexon/ocs_installed.json")
                .as_deref(),
            Some("/p/config/rexon/ocs_installed.json")
        );
        for bad in [
            "/etc/passwd",
            "~/../x",
            "~/",
            "$XDG_DATA_HOME//x",
            "~/a/./b",
            "x",
        ] {
            assert_eq!(d.resolve(bad), None, "{bad}");
        }
        assert_eq!(
            d.expand(r#"{"paths": ["{home}/.config/conky/W"], "c": "{config}/x"}"#),
            r#"{"paths": ["/p/home/.config/conky/W"], "c": "/p/config/x"}"#
        );
    }

    #[test]
    fn expected_blocked_call_goes_on_only_on_the_stand() {
        let s = parse("name = \"x\"\n[stand]\nexpect_blocked = true\n[[step]]\ndo = \"shot\"\n")
            .unwrap();
        assert!(s.stand.expect_blocked);
        assert!(!blocked_call_stops(&s.stand, false));
        // Live: the real pkexec would ask for a password.
        assert!(blocked_call_stops(&s.stand, true));
        let plain = parse("name = \"x\"\n[[step]]\ndo = \"shot\"\n").unwrap();
        assert!(!plain.stand.expect_blocked);
        assert!(blocked_call_stops(&plain.stand, false));
    }

    #[test]
    fn stand_files_and_store_items_parse_and_are_checked() {
        let s = parse(
            "name = \"x\"\n[stand]\noffline = true\n\
             [[stand.file]]\npath = \"~/.config/conky/W/conky.conf\"\ntext = \"conky.text = [[x]]\"\n\
             [[step]]\ndo = \"shot\"\n",
        )
        .unwrap();
        assert!(s.stand.offline);
        assert_eq!(s.stand.files.len(), 1);
        assert!(
            !s.stand.files[0].exec,
            "a stand file is not executable by default"
        );
        let stub = parse(
            "name = \"x\"\n[[stand.file]]\npath = \"~/bin/stub\"\ntext = \"#!/bin/sh\"\nexec = true\n\
             [[step]]\ndo = \"shot\"\n",
        )
        .unwrap();
        assert!(stub.stand.files[0].exec);
        let bad = |stand: &str| {
            parse(&format!(
                "name = \"x\"\n[stand]\n{stand}\n[[step]]\ndo = \"shot\"\n"
            ))
            .unwrap_err()
        };
        assert!(bad("[[stand.file]]\npath = \"/etc/x\"\n").contains("plain path"));
        // An application without a store catalog refuses every section
        // (the sections an application accepts are tested in its own tree).
        assert!(
            bad("[[stand.store_item]]\nsection = \"conky\"\nid = \"1\"\nname = \"n\"\n")
                .contains("section")
        );
        assert!(
            bad("[[stand.store_item]]\nsection = \"conky\"\nid = \"\"\nname = \"n\"\n")
                .contains("needs id")
        );
        // A store item's picture and file are files of the tree.
        assert!(bad(
            "[[stand.store_item]]\nsection = \"wallpapers\"\nid = \"1\"\nname = \"n\"\npreview = \"/etc/a.jpg\"\n"
        )
        .contains("preview = \"/etc/a.jpg\" is not a plain path"));
        assert!(bad(
            "[[stand.store_item]]\nsection = \"wallpapers\"\nid = \"1\"\nname = \"n\"\nfile = \"../a.png\"\n"
        )
        .contains("file = \"../a.png\" is not a plain path"));
    }

    #[test]
    fn a_store_item_s_picture_and_file_become_the_tree_s() {
        let mut stand = StandConfig {
            store_items: vec![StandStoreItem {
                section: "wallpapers".into(),
                id: "9000002".into(),
                name: "W".into(),
                preview: Some("tools/robot-scenarios/media/small.jpg".into()),
                file: Some("tools/robot-scenarios/media/big.png".into()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let tree = std::env::temp_dir().join(format!("brighella-store-{}", std::process::id()));
        std::fs::create_dir_all(tree.join("tools/robot-scenarios")).unwrap();
        resolve_stand_files(&tree.join("tools/robot-scenarios/x.toml"), &mut stand);
        let it = &stand.store_items[0];
        assert_eq!(
            it.preview.as_deref().map(std::path::Path::new),
            Some(tree.join("tools/robot-scenarios/media/small.jpg").as_path())
        );
        assert_eq!(
            it.file.as_deref().map(std::path::Path::new),
            Some(tree.join("tools/robot-scenarios/media/big.png").as_path())
        );
        let _ = std::fs::remove_dir_all(&tree);
        // Without them nothing changes.
        let plain: StandConfig =
            toml::from_str("[[store_item]]\nsection = \"conky\"\nid = \"1\"\nname = \"n\"\n")
                .unwrap();
        assert_eq!(plain.store_items[0].preview, None);
        assert_eq!(plain.store_items[0].file, None);
    }

    #[test]
    fn target_matching() {
        let t = Target {
            name: vec!["Apply".into()],
            role: vec!["push button".into()],
            ..Default::default()
        };
        assert!(t.matches("push button", " apply… ", "", ""));
        assert!(!t.matches("label", "Apply", "", ""));
        assert!(!t.matches("push button", "Apply all", "", ""));
        assert!(Target {
            name: vec!["Appearance".into()],
            ..Default::default()
        }
        .matches("page tab", "🎨 Appearance", "", ""));
        assert!(Target {
            name: vec!["Active".into()],
            ..Default::default()
        }
        .matches("push button", "✅ Active", "", ""));
        assert!(same_name("☰", " ☰ "));
        assert!(!same_name("☰", "✕"));
        let c = Target {
            contains: vec!["movies available: 9".into()],
            ..Default::default()
        };
        assert!(c.matches("label", "Startup movies available: 9", "", ""));
        assert!(c.matches("label", "", "", "Startup Movies available: 9 (2 new)"));
        assert!(!c.matches("label", "Startup movies available: 7", "", ""));
    }

    fn n(depth: usize, role: &str, name: &str) -> NodeView {
        NodeView {
            depth,
            role: role.into(),
            name: name.into(),
            showing: true,
            ..Default::default()
        }
    }

    #[test]
    fn words_are_whole_and_case_sensitive() {
        assert!(has_word("Willst du das?", "du"));
        assert!(has_word("du", "du"));
        assert!(!has_word("Modul laden", "du"));
        assert!(!has_word("Du bist", "du"));
        assert!(!has_word("deinstallieren", "dein"));
        assert!(has_word("Sichere dein Profil.", "dein"));
        assert!(has_word("«ты» — тест", "ты"));
        assert!(!has_word("", "du"));
        let t = Target {
            words: vec!["du".into(), "dein".into()],
            ..Target::default()
        };
        assert!(!t.is_empty());
        assert!(t.matches("label", "Hast du Zeit?", "", ""));
        assert!(t.matches("label", "Profil", "Sichere dein Profil", ""));
        assert!(!t.matches("label", "Möchten Sie Ihr Profil sichern?", "", ""));
        assert!(t.describe().contains("with the word \"du\" | \"dein\""));
        let s = parse(
            "name = \"w\"\nlanguage = \"de\"\n[[step]]\ndo = \"assert\"\nwords = [\"du\"]\ngone = true\n",
        )
        .unwrap();
        match &s.steps[0].action {
            Action::Assert { target, .. } => assert_eq!(target.words, vec!["du".to_string()]),
            a => panic!("{a:?}"),
        }
    }

    fn apply_in(card: &str) -> Target {
        Target {
            name: vec!["Apply".into()],
            role: vec!["push button".into()],
            inside: vec![card.into()],
            ..Default::default()
        }
    }

    #[test]
    fn pick_in_nested_cards() {
        let nodes = vec![
            n(0, "frame", "Rexon"),
            n(1, "panel", ""),
            n(2, "panel", ""),
            n(3, "label", "Yaru-MATE-dark"),
            n(3, "label", "Active"),
            n(3, "push button", "Apply"),
            n(2, "panel", ""),
            n(3, "label", "Blue-Submarine"),
            n(3, "panel", ""),
            n(4, "push button", "Apply"),
        ];
        assert_eq!(pick(&nodes, &apply_in("Blue-Submarine")), vec![9]);
        assert_eq!(
            pick(&nodes, &apply_in("Yaru-MATE-dark")),
            vec![5],
            "the badge does not end the card"
        );
        let active = Target {
            name: vec!["Active".into()],
            inside: vec!["Blue-Submarine".into()],
            ..Default::default()
        };
        assert!(
            pick(&nodes, &active).is_empty(),
            "the badge of another card is not this card's"
        );
    }

    #[test]
    fn pick_in_a_pop_up_question() {
        // A question pop-up inside the main window: its title, the text (a
        // paragraph, not another card's title), then its buttons. The tiles
        // behind it have their own Apply.
        let nodes = vec![
            n(0, "frame", "Rexon"),
            n(1, "label", "Like SteamOS"),
            n(1, "push button", "Apply"),
            n(1, "dialog", ""),
            n(2, "label", "Apply “Like SteamOS”?"),
            n(
                2,
                "label",
                "The look Like SteamOS will be applied to your desktop. What will \
                 change: colours, icons, cursors. Will be built from AUR: x.",
            ),
            n(2, "push button", "Apply"),
            n(2, "push button", "Cancel"),
        ];
        assert_eq!(pick(&nodes, &apply_in("Apply “Like SteamOS”?")), vec![6]);
        assert!(looks_like_title(
            "The Elder Scrolls V: Skyrim Special Edition"
        ));
    }

    #[test]
    fn pick_in_a_flat_list() {
        // Qt Quick skips items without an accessible role: the cards' items
        // become siblings.
        let nodes = vec![
            n(0, "frame", "Rexon"),
            n(1, "label", "Blue-Submarine"),
            n(1, "label", "Active"),
            n(1, "push button", "Apply"),
            n(1, "label", "Yaru-MATE-dark"),
            n(1, "push button", "Apply"),
        ];
        assert_eq!(pick(&nodes, &apply_in("Blue-Submarine")), vec![3]);
        assert_eq!(pick(&nodes, &apply_in("Yaru-MATE-dark")), vec![5]);
        let active = Target {
            name: vec!["Active".into()],
            inside: vec!["Blue-Submarine".into()],
            ..Default::default()
        };
        assert_eq!(pick(&nodes, &active), vec![2]);
        let active_y = Target {
            name: vec!["Active".into()],
            inside: vec!["Yaru-MATE-dark".into()],
            ..Default::default()
        };
        assert!(pick(&nodes, &active_y).is_empty());
    }

    fn seen(depth: usize, role: &str, name: &str, id: &str, rect: (i32, i32, i32, i32)) -> Seen {
        Seen {
            depth,
            role: role.into(),
            name: name.into(),
            id: id.into(),
            rect: Some(rect),
            shown: true,
        }
    }

    fn cards() -> Target {
        Target {
            role: vec!["list item".into()],
            ..Target::default()
        }
    }

    #[test]
    fn a_card_waiting_for_its_picture_is_not_judged_by_pixels() {
        let items = vec![
            seen(
                3,
                "list item",
                "Spinner",
                "local:plymouth:spinner",
                (100, 200, 300, 240),
            ),
            seen(4, "label", "⏳", "", (240, 250, 20, 20)),
            seen(4, "label", "Готовлю превью…", "", (150, 280, 200, 20)),
            seen(
                3,
                "list item",
                "Solar",
                "local:plymouth:solar",
                (420, 200, 300, 240),
            ),
            seen(4, "push button", "Apply", "", (430, 400, 80, 30)),
        ];
        let got = judge_pictures(
            &items,
            &cards(),
            &SizeReq::default(),
            [0.0, 0.0, 1.0, 0.5],
            &["готовлю превью".into()],
        );
        assert_eq!(
            got,
            vec![
                CardPicture::Waiting {
                    name: "Spinner".into()
                },
                // The top half of the card is its picture.
                CardPicture::Area {
                    name: "Solar".into(),
                    rect: (420, 200, 300, 120)
                },
            ]
        );
        // The stand-in of a card does not leak to the next one.
        let got = judge_pictures(
            &items[3..],
            &cards(),
            &SizeReq::default(),
            [0.0, 0.0, 1.0, 1.0],
            &["готовлю".into()],
        );
        assert!(matches!(got[0], CardPicture::Area { .. }));
    }

    #[test]
    fn a_size_keeps_the_side_panel_rows_out() {
        // Side panel rows are list items too; the grid cards are the tall ones.
        let items = vec![
            seen(3, "list item", "Загруженные", "", (0, 150, 200, 40)),
            seen(3, "list item", "Загруженные", "", (0, 150, 200, 40)),
            seen(
                3,
                "list item",
                "Spinner",
                "local:plymouth:spinner",
                (220, 230, 324, 285),
            ),
        ];
        let tall = SizeReq {
            min_height: Some(200),
            ..SizeReq::default()
        };
        let got = judge_pictures(&items, &cards(), &tall, [0.0, 0.0, 1.0, 1.0], &[]);
        assert_eq!(got.len(), 1);
        assert_eq!(check_unique_ids(&items, &cards(), &tall), (1, vec![]));
        // Without a size the panel rows (no ids) spoil the step.
        let (_, bad) = check_unique_ids(&items, &cards(), &SizeReq::default());
        assert!(bad[0].contains("2 of 3"), "{bad:?}");
        let sc = parse(
            "name = \"t\"\n[[step]]\ndo = \"unique\"\nrole = \"list item\"\nmin_height = 200\n",
        )
        .unwrap();
        assert!(
            matches!(&sc.steps[0].action, Action::Unique { size, .. } if size.min_height == Some(200))
        );
    }

    #[test]
    fn two_items_with_one_title_are_fine_one_item_twice_is_not() {
        let tomo = |id: &str| {
            seen(
                3,
                "list item",
                "Tomo Plymouth Boot Splash",
                id,
                (0, 0, 10, 10),
            )
        };
        // KDE Store: two uploads of one author under one title.
        let (n, bad) = check_unique_ids(
            &[tomo("ocs:2383021"), tomo("ocs:2383020")],
            &cards(),
            &SizeReq::default(),
        );
        assert_eq!((n, bad.len()), (2, 0));
        let (_, bad) = check_unique_ids(
            &[tomo("ocs:2383021"), tomo("ocs:2383021")],
            &cards(),
            &SizeReq::default(),
        );
        assert_eq!(bad.len(), 1);
        assert!(bad[0].contains("shown 2 times"), "{bad:?}");
        // Cards without ids cannot be told apart, and the step says so.
        let (_, bad) = check_unique_ids(&[tomo(""), tomo("")], &cards(), &SizeReq::default());
        assert!(bad[0].contains("no accessible id"), "{bad:?}");
    }

    #[test]
    fn pictures_and_unique_steps_parse() {
        let w = "name = \"t\"\n";
        let sc = parse(&format!(
            "{w}[[step]]\ndo = \"pictures\"\nrole = \"list item\"\npart = [0.0, 0.0, 1.0, 0.6]\nwaiting = [\"Preparing\"]\n\n[[step]]\ndo = \"unique\"\nrole = \"list item\"\n"
        ))
        .unwrap();
        assert!(matches!(
            &sc.steps[0].action,
            Action::Pictures { part, flat, .. } if *part == [0.0, 0.0, 1.0, 0.6] && *flat == DEFAULT_FLAT_SHARE
        ));
        assert!(matches!(&sc.steps[1].action, Action::Unique { .. }));
        for (text, err) in [
            (format!("{w}[[step]]\ndo = \"pictures\"\nrole = \"list item\"\npart = [0.5, 0.0, 0.4, 1.0]\n"), "right > left"),
            (format!("{w}[[step]]\ndo = \"pictures\"\n"), "pictures"),
            (format!("{w}[[step]]\ndo = \"shot\"\nwaiting = [\"x\"]\n"), "only for pictures"),
        ] {
            let e = parse(&text).unwrap_err();
            assert!(e.contains(err), "{e}");
        }
    }

    #[test]
    fn own_pictures_step_parses() {
        let w = "name = \"t\"\n";
        let sc = parse(&format!(
            "{w}[[step]]\ndo = \"own_pictures\"\nrole = \"list item\"\nmin_height = 200\npart = [0.0, 0.0, 1.0, 0.6]\ntimeout = 90\n"
        ))
        .unwrap();
        assert!(matches!(
            &sc.steps[0].action,
            Action::OwnPictures { part, alike, size, .. }
                if *part == [0.0, 0.0, 1.0, 0.6]
                    && *alike == DEFAULT_PICTURE_ALIKE
                    && size.min_height == Some(200)
        ));
        assert_eq!(sc.steps[0].timeout, Duration::from_secs(90));
        for (text, err) in [
            (
                format!("{w}[[step]]\ndo = \"own_pictures\"\n"),
                "own_pictures",
            ),
            (
                format!("{w}[[step]]\ndo = \"own_pictures\"\nrole = \"list item\"\nalike = 0\n"),
                "alike is a colour distance",
            ),
            (
                format!("{w}[[step]]\ndo = \"pictures\"\nrole = \"list item\"\nalike = 5\n"),
                "only for own_pictures",
            ),
        ] {
            let e = parse(&text).unwrap_err();
            assert!(e.contains(err), "{e}");
        }
    }

    fn own(name: &str, id: &str, shown: Shown, files: &[(&str, u64)]) -> OwnCard {
        OwnCard {
            name: name.into(),
            id: id.into(),
            shown,
            known: true,
            sources: files
                .iter()
                .map(|(f, d)| OwnSource {
                    file: (*f).into(),
                    digest: *d,
                })
                .collect(),
        }
    }

    /// Distances from a table: what card `i` shows is the picture `shown[i]`;
    /// a source is the picture its file name says ("a.jpg" is picture "a").
    fn judge(cards: &[OwnCard], shown: &[&str]) -> OwnVerdict {
        let pic = |f: &str| f.split('.').next().unwrap_or("").to_string();
        judge_own_pictures(
            cards,
            DEFAULT_PICTURE_ALIKE,
            |i, j, s| {
                if shown[i] == pic(&cards[j].sources[s].file) {
                    1.0
                } else {
                    40.0
                }
            },
            |i, k| if shown[i] == shown[k] { 1.0 } else { 40.0 },
        )
    }

    #[test]
    fn every_card_showing_its_own_file_passes() {
        let cards = [
            own("Beach", "1", Shown::Picture, &[("a.jpg", 1)]),
            own("Beach", "2", Shown::Picture, &[("b.jpg", 2)]),
        ];
        let v = judge(&cards, &["a", "b"]);
        assert!(v.bad.is_empty() && v.notes.is_empty(), "{v:?}");
        assert_eq!(v.own, 2);
    }

    #[test]
    fn a_card_showing_another_cards_file_is_named() {
        // The defect class of the owner's report (11.12.2026): a card keeps the
        // picture of a card of the previous page or search.
        let cards = [
            own("Beach night", "2240620", Shown::Picture, &[("a.jpg", 1)]),
            own("Moon beach", "2194603", Shown::Picture, &[("b.jpg", 2)]),
        ];
        let v = judge(&cards, &["a", "a"]);
        assert_eq!(v.bad.len(), 1, "{v:?}");
        assert!(
            v.bad[0].contains(
                "\"Moon beach\" (id 2194603) shows the picture of \"Beach night\" (id 2240620)"
            ),
            "{v:?}"
        );
    }

    #[test]
    fn a_picture_of_nobody_on_screen_fails() {
        let cards = [own("Beach", "1", Shown::Picture, &[("a.jpg", 1)])];
        let v = judge(&cards, &["z"]);
        assert!(v.bad[0].contains("none of its own files"), "{v:?}");
    }

    #[test]
    fn the_spare_picture_counts_as_its_own() {
        // The first file did not load; the card took its second one.
        let cards = [own(
            "Sirin",
            "2370501",
            Shown::Picture,
            &[("a.gif", 1), ("b.png", 2)],
        )];
        let v = judge(&cards, &["b"]);
        assert!(v.bad.is_empty(), "{v:?}");
    }

    #[test]
    fn one_file_for_two_items_is_the_source_content() {
        // KDE Store: one author's products with one and the same logo file.
        let cards = [
            own(
                "Tomo Fuji Sakura",
                "2383013",
                Shown::Picture,
                &[("a.png", 7)],
            ),
            own("Kokoro", "2383008", Shown::Picture, &[("a2.png", 7)]),
        ];
        let v = judge_own_pictures(
            &cards,
            DEFAULT_PICTURE_ALIKE,
            |i, j, _| if i == j { 1.0 } else { 40.0 },
            |_, _| 1.0,
        );
        assert!(v.bad.is_empty(), "{v:?}");
        assert_eq!(v.notes.len(), 1);
        assert!(v.notes[0].contains("one and the same file"), "{v:?}");
    }

    #[test]
    fn alike_files_of_a_series_are_the_source_content() {
        let cards = [
            own(
                "Beach vector mountain",
                "2211090",
                Shown::Picture,
                &[("a.jpg", 1)],
            ),
            own(
                "Beach vector mountain",
                "2204746",
                Shown::Picture,
                &[("b.jpg", 2)],
            ),
        ];
        let v = judge_own_pictures(
            &cards,
            DEFAULT_PICTURE_ALIKE,
            |i, j, _| if i == j { 2.0 } else { 6.0 },
            |_, _| 3.0,
        );
        assert!(v.bad.is_empty(), "{v:?}");
        assert!(v.notes[0].contains("files themselves are alike"), "{v:?}");
    }

    #[test]
    fn alike_cards_without_facts_fail() {
        let mut a = own("X", "1", Shown::Picture, &[]);
        let mut b = own("Y", "2", Shown::Picture, &[]);
        a.known = false;
        b.known = false;
        let v = judge_own_pictures(&[a, b], DEFAULT_PICTURE_ALIKE, |_, _, _| 40.0, |_, _| 1.0);
        assert_eq!(v.unknown, 2);
        assert!(v.bad[0].contains("cannot be told from a defect"), "{v:?}");
    }

    #[test]
    fn no_picture_yet_fails_and_names_the_card() {
        let cards = [
            own("A", "1", Shown::Empty, &[]),
            own("B", "2", Shown::Waiting, &[]),
            own("C", "3", Shown::Picture, &[]),
        ];
        let v = judge(&cards, &["", "", "c"]);
        assert_eq!(v.bad.len(), 3, "{v:?}");
        assert!(v.bad[0].contains("\"A\" (id 1): an empty picture"));
        assert!(v.bad[1].contains("stand-in"));
        assert!(v.bad[2].contains("no file of its own picture"));
    }

    #[test]
    fn card_boxes_carry_ids_and_the_picture_part() {
        let items = vec![
            seen(0, "list item", "A", "11", (0, 0, 300, 285)),
            seen(1, "label", "Preparing a preview", "", (0, 0, 10, 10)),
            seen(0, "list item", "B", "12", (300, 0, 300, 285)),
        ];
        let b = card_boxes(
            &items,
            &cards(),
            &SizeReq::default(),
            [0.0, 0.0, 1.0, 0.6],
            &["Preparing".into()],
        );
        assert_eq!(b.len(), 2);
        assert!(b[0].waiting && b[0].id == "11");
        assert_eq!((b[1].id.as_str(), b[1].rect), ("12", (300, 0, 300, 171)));
    }

    #[test]
    fn stand_network_parses_and_plans() {
        let sc = parse(
            "name = \"t\"\n[stand.network]\nslow = [\"images.pling.com\"]\ndelay = 2.5\ndrop = 0.25\ncut = 0.25\nseed = 7\n\n[[step]]\ndo = \"sleep\"\nseconds = 1\n",
        )
        .unwrap();
        let net = sc.stand.network.clone().unwrap();
        assert!(net.is_slow("images.pling.com") && net.is_slow("cdn.images.pling.com"));
        assert!(!net.is_slow("api.opendesktop.org") && !net.is_slow("xpling.com"));
        assert_eq!(
            net.plan("api.opendesktop.org", 3),
            (Duration::ZERO, NetworkFate::Pass)
        );
        let fates: Vec<NetworkFate> = (0..400)
            .map(|n| net.plan("images.pling.com", n).1)
            .collect();
        let count = |f| fates.iter().filter(|x| **x == f).count();
        // A quarter each, give or take: the spread is even, not exact.
        for f in [NetworkFate::Drop, NetworkFate::Cut] {
            assert!((70..=130).contains(&count(f)), "{f:?}: {}", count(f));
        }
        assert_eq!(
            net.plan("images.pling.com", 5).0,
            Duration::from_millis(2500)
        );
        // The same seed, the same run.
        assert_eq!(
            fates,
            (0..400)
                .map(|n| net.plan("images.pling.com", n).1)
                .collect::<Vec<_>>()
        );
        for (text, err) in [
            (
                "[stand]\noffline = true\n[stand.network]\ndelay = 1\n",
                "offline together",
            ),
            (
                "[stand.network]\ndrop = 0.7\ncut = 0.5\n",
                "more than every connection",
            ),
            ("[stand.network]\ndrop = 2\n", "a share 0…1"),
            ("[stand.network]\ndelay = 500\n", "from 0 up to 120"),
            (
                "[stand.network]\nslow = [\"https://x\"]\n",
                "not a host name",
            ),
            ("[stand.network]\nspeed = 1\n", "unknown field"),
        ] {
            let e = parse(&format!(
                "name = \"t\"\n{text}\n[[step]]\ndo = \"sleep\"\nseconds = 1\n"
            ))
            .unwrap_err();
            assert!(e.contains(err), "{text}: {e}");
        }
    }

    #[test]
    fn pick_by_title_and_description() {
        let mut a = n(1, "list item", "Bouncing logo");
        a.description = "Rexon".into();
        let mut b = n(1, "list item", "Bouncing Logo");
        b.description = "Steam".into();
        let nodes = vec![
            n(0, "frame", "Rexon"),
            a,
            n(2, "push button", "Open large view"),
            b,
            n(2, "push button", "Open large view"),
        ];
        let zoom = |card: &str| Target {
            name: vec!["Open large view".into()],
            inside: vec![card.into()],
            ..Default::default()
        };
        assert_eq!(pick(&nodes, &zoom("Bouncing Logo (Steam)")), vec![4]);
        assert_eq!(pick(&nodes, &zoom("Bouncing logo (Rexon)")), vec![2]);
        assert_eq!(
            pick(&nodes, &zoom("Bouncing Logo")),
            vec![2, 4],
            "the title alone means both"
        );
    }

    #[test]
    fn pick_hidden_is_not_on_screen() {
        let mut nodes = vec![n(0, "frame", "Rexon"), n(1, "push button", "Apply")];
        nodes[1].showing = false;
        assert!(pick(
            &nodes,
            &Target {
                name: vec!["Apply".into()],
                ..Default::default()
            }
        )
        .is_empty());
    }

    #[test]
    fn order_check() {
        let nodes = vec![
            n(0, "frame", "Rexon"),
            n(1, "label", "Blue-Submarine"),
            n(1, "label", "Yaru-MATE-dark"),
        ];
        let names = vec![
            "Yaru-MATE-dark".to_string(),
            "Blue-Submarine".to_string(),
            "Absent".to_string(),
        ];
        assert!(check_order(&nodes, &names, "Blue-Submarine").is_ok());
        assert!(check_order(&nodes, &names, "Yaru-MATE-dark")
            .unwrap_err()
            .contains("Blue-Submarine"));
        assert!(check_order(&nodes, &names, "Absent").is_err());
    }

    #[test]
    fn order_among_siblings_by_position() {
        let at = |mut v: NodeView, x: i32, y: i32| {
            v.pos = Some((x, y));
            v
        };
        // Created in another order than shown: the position decides.
        let nodes = vec![
            n(0, "frame", "Rexon"),
            n(1, "list item", "Global Themes"),
            n(1, "panel", ""),
            at(n(2, "list item", "Yaru-MATE-dark"), 300, 10),
            n(3, "label", "Yaru-MATE-dark"),
            at(n(2, "list item", "Blue-Submarine"), 10, 10),
            n(3, "label", "Blue-Submarine"),
            at(n(2, "list item", "Menta"), 10, 300),
        ];
        assert!(
            check_order(&nodes, &[], "Blue-Submarine").is_ok(),
            "the sidebar row is not a sibling"
        );
        let e = check_order(&nodes, &[], "Menta").unwrap_err();
        assert!(
            e.contains("Blue-Submarine") && e.contains("Yaru-MATE-dark"),
            "{e}"
        );
    }

    #[test]
    fn the_switch_goes_back_on_every_way_out() {
        use std::cell::RefCell;
        use std::rc::Rc;
        let calls = Rc::new(RefCell::new(Vec::new()));
        let rec = |c: &Rc<RefCell<Vec<bool>>>| {
            let c = c.clone();
            move |on: bool| c.borrow_mut().push(on)
        };
        let on = |c: &Rc<RefCell<Vec<bool>>>| {
            let c = c.clone();
            move || {
                c.borrow_mut().push(true);
                Ok(())
            }
        };
        // Switched on, then the address or the bus connection fails: off again.
        let r = switch_on_for_run(false, on(&calls), rec(&calls), || {
            Err::<(), _>("GetAddress: no reply".to_string())
        });
        assert_eq!(r.err().as_deref(), Some("GetAddress: no reply"));
        assert_eq!(*calls.borrow(), vec![true, false]);
        // Connected: the guard is kept for the run and puts it back at the end.
        calls.borrow_mut().clear();
        let (guard, v) = switch_on_for_run(false, on(&calls), rec(&calls), || Ok(7)).unwrap();
        assert!(guard.switched_on() && v == 7);
        assert_eq!(*calls.borrow(), vec![true]);
        drop(guard);
        assert_eq!(*calls.borrow(), vec![true, false]);
        // It was on before the run: never touched, on success or failure.
        calls.borrow_mut().clear();
        let (guard, _) = switch_on_for_run(true, on(&calls), rec(&calls), || Ok(())).unwrap();
        assert!(!guard.switched_on());
        drop(guard);
        assert!(
            switch_on_for_run(true, on(&calls), rec(&calls), || Err::<(), _>(
                "x".to_string()
            ))
            .is_err()
        );
        assert!(calls.borrow().is_empty());
        // Turning it on failed: nothing changed, nothing to put back.
        let r = switch_on_for_run(
            false,
            || Err("Set: denied".to_string()),
            rec(&calls),
            || Ok(()),
        );
        assert_eq!(r.err().as_deref(), Some("Set: denied"));
        assert!(calls.borrow().is_empty());
    }

    #[test]
    fn activating_keys_are_checked_like_a_press() {
        let scen = Policy {
            scenario: true,
            allow: vec!["Apply theme".into()],
            live_allow: Vec::new(),
        };
        let ret = keysym("Return").unwrap();
        let space = keysym("space").unwrap();
        let t = |role, name, context| KeyTarget {
            role,
            name,
            context,
        };
        // Focus on a dangerous button the scenario does not list: Return and
        // Space would press it — refused; the listed one passes.
        let e = key_allowed(
            "Return",
            ret,
            &[t("push button", "Install", "")],
            &[],
            &scen,
        )
        .unwrap_err();
        assert!(e.contains("Install") && e.contains("allow"), "{e}");
        assert!(key_allowed(
            "space",
            space,
            &[t("push button", "Remove", "")],
            &[],
            &scen
        )
        .is_err());
        assert!(key_allowed(
            "Return",
            ret,
            &[t("push button", "Apply theme", "")],
            &[],
            &scen
        )
        .is_ok());
        // A field in focus, but the window's default button would take Return.
        let field = [t("text", "Name", "")];
        let e = key_allowed(
            "Return",
            ret,
            &field,
            &[t("push button", "Apply", "")],
            &scen,
        )
        .unwrap_err();
        assert!(e.contains("default button") && e.contains("Apply"), "{e}");
        // Space does not press the default button.
        assert!(key_allowed(
            "space",
            space,
            &field,
            &[t("push button", "Apply", "")],
            &scen
        )
        .is_ok());
        assert!(key_allowed("Return", ret, &field, &[t("push button", "OK", "")], &scen).is_ok());
        // Without a scenario only a search field takes Return.
        assert!(key_allowed(
            "Return",
            ret,
            &[t("text", "Search themes", "")],
            &[],
            &Policy::safe()
        )
        .is_ok());
        assert!(key_allowed(
            "Return",
            ret,
            &[t("text", "Name", "")],
            &[],
            &Policy::safe()
        )
        .is_err());
        // In a dialog that changes the system: only its exits.
        assert!(key_allowed(
            "Return",
            ret,
            &[t("push button", "Cancel", "Apply theme?")],
            &[],
            &scen
        )
        .is_ok());
        assert!(key_allowed(
            "Return",
            ret,
            &[t("push button", "Yes", "Remove desktop?")],
            &[],
            &scen
        )
        .is_err());
        // Unknown focus: refused; the keypad Enter is Return too.
        assert!(key_allowed("Return", ret, &[], &[], &scen)
            .unwrap_err()
            .contains("no focused element"));
        assert_eq!(key_effect(0xff8d), Some(KeyEffect::FocusedOrDefault));
        // Keys that only move or close pass whatever is focused.
        for k in ["Escape", "Tab", "BackTab", "Up", "Down", "Left", "Right"] {
            assert!(
                key_allowed(
                    k,
                    keysym(k).unwrap(),
                    &[t("push button", "Install", "")],
                    &[t("push button", "Apply", "")],
                    &scen
                )
                .is_ok(),
                "{k}"
            );
        }
        // Every activating key of the list a scenario may press is gated.
        assert_eq!(
            key_effect(keysym("Enter").unwrap()),
            Some(KeyEffect::FocusedOrDefault)
        );
        assert_eq!(key_effect(space), Some(KeyEffect::Focused));
    }

    #[test]
    fn align_flags_a_button_pushed_to_the_far_edge() {
        let p = |role: &str, name: &str, rect: (i32, i32, i32, i32)| Placed {
            role: role.into(),
            name: name.into(),
            rect,
        };
        let buttons = Target {
            role: vec!["push button".into()],
            ..Target::default()
        };
        // A note at the left edge, the button under it pushed to the right by a spacer.
        let spread = [
            p("label", "Note", (40, 100, 1300, 20)),
            p("push button", "Apply", (1200, 130, 140, 40)),
        ];
        let (n, bad) = check_left_aligned(&spread, &buttons, DEFAULT_ALIGN_GAP, &[]);
        assert_eq!(n, 1);
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert!(bad[0].contains("\"Apply\" is 1160 px"), "{bad:?}");
        // The same button flush with the note: fine.
        let flush = [
            p("label", "Note", (40, 100, 1300, 20)),
            p("push button", "Apply", (40, 130, 140, 40)),
        ];
        assert!(check_left_aligned(&flush, &buttons, DEFAULT_ALIGN_GAP, &[])
            .1
            .is_empty());
        // Right after a field or a combo box on its own line: fine.
        let after_field = [
            p("label", "URL:", (40, 100, 80, 20)),
            p("text", "", (128, 95, 1000, 30)),
            p("push button", "Apply", (1136, 90, 140, 40)),
            p("label", "Quality:", (40, 160, 70, 20)),
            p("combo box", "720p", (118, 155, 150, 30)),
            p("push button", "Apply video", (276, 150, 140, 40)),
        ];
        let (n, bad) = check_left_aligned(&after_field, &buttons, DEFAULT_ALIGN_GAP, &[]);
        assert_eq!((n, bad.len()), (2, 0), "{bad:?}");
        // After a combo box, but with an empty stretch before it: flagged.
        let stretched = [
            p("label", "Quality:", (40, 160, 70, 20)),
            p("combo box", "720p", (118, 155, 150, 30)),
            p("push button", "Apply", (1200, 150, 140, 40)),
        ];
        assert_eq!(
            check_left_aligned(&stretched, &buttons, DEFAULT_ALIGN_GAP, &[])
                .1
                .len(),
            1
        );
        // After a text stretched over the row ("middle of the window"):
        // the text starts at its left edge, so the button is far from it.
        let beside_text = [
            p("label", "Restore the MATE applications", (40, 100, 900, 40)),
            p("push button", "Restore", (948, 100, 200, 40)),
        ];
        assert_eq!(
            check_left_aligned(&beside_text, &buttons, DEFAULT_ALIGN_GAP, &[])
                .1
                .len(),
            1
        );
        // A short label right before it ends where its text ends: fine.
        let beside_label = [
            p("label", "Volume 50 %", (40, 100, 110, 20)),
            p("push button", "Stop all", (158, 90, 120, 40)),
        ];
        assert!(
            check_left_aligned(&beside_label, &buttons, DEFAULT_ALIGN_GAP, &[])
                .1
                .is_empty()
        );
        // A short label aligned to the top of a taller button is its line.
        let top_label = [
            p("label", "Text smoothing", (40, 373, 800, 19)),
            p("label", "Quick choice:", (40, 400, 121, 19)),
            p("push button", "Monochrome", (167, 400, 135, 40)),
        ];
        assert!(
            check_left_aligned(&top_label, &buttons, DEFAULT_ALIGN_GAP, &[])
                .1
                .is_empty()
        );
        // A row action of a list may be excused by name; the card holding a
        // button is no reference; nothing around means nothing judged.
        assert!(check_left_aligned(
            &beside_text,
            &buttons,
            DEFAULT_ALIGN_GAP,
            &["Restore".into()]
        )
        .1
        .is_empty());
        let carded = [
            p("label", "Card", (0, 0, 1600, 900)),
            p("push button", "Alone", (1200, 400, 140, 40)),
        ];
        assert_eq!(
            check_left_aligned(&carded, &buttons, DEFAULT_ALIGN_GAP, &[]),
            (0, vec![])
        );
    }

    #[test]
    fn align_except_by_prefix_spares_the_same_caption_outside_the_list() {
        let p = |role: &str, name: &str, rect| Placed {
            role: role.into(),
            name: name.into(),
            rect,
        };
        let buttons = Target {
            role: vec!["push button".into()],
            ..Target::default()
        };
        // A family card: its "Disable" pushed to the edge, and the style rows
        // with their own "Disable · <style>" at the row end.
        let card = [
            p("label", "DejaVu Sans", (40, 100, 900, 20)),
            p("push button", "Disable", (948, 100, 120, 40)),
            p("label", "Bold", (40, 200, 900, 20)),
            p("push button", "Disable · Bold", (948, 200, 120, 40)),
        ];
        let (n, bad) =
            check_left_aligned(&card, &buttons, DEFAULT_ALIGN_GAP, &["Disable ·*".into()]);
        assert_eq!(n, 1);
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert!(bad[0].starts_with("\"Disable\""), "{bad:?}");
        assert!(excused("Disable ·*", "disable · Italic"));
        assert!(!excused("*", "Disable"));
        assert!(excused("Disable", "Disable"));
    }

    fn laid(depth: usize, role: &str, name: &str, rect: (i32, i32, i32, i32)) -> Laid {
        Laid {
            depth,
            role: role.into(),
            name: name.into(),
            rect: Some(rect),
            visible: true,
            showing: true,
        }
    }

    fn role(r: &str) -> Target {
        Target {
            role: vec![r.into()],
            ..Target::default()
        }
    }

    #[test]
    fn rows_flag_a_short_card_and_a_button_that_jumps() {
        // Two cards in a row; the second has an extra note, so it is taller
        // and its button stands lower. A third card alone in the next row.
        let ragged = [
            laid(0, "panel", "", (0, 0, 900, 900)),
            laid(1, "panel", "Weather", (10, 100, 260, 150)),
            laid(2, "label", "Weather", (20, 110, 200, 20)),
            laid(2, "push button", "Add to panel", (150, 210, 110, 30)),
            laid(1, "panel", "Radio", (282, 100, 260, 180)),
            laid(2, "label", "Will be installed", (292, 200, 200, 20)),
            laid(2, "push button", "Install and add", (400, 240, 130, 30)),
            laid(1, "panel", "Dock", (10, 300, 260, 120)),
            laid(2, "push button", "Add to panel", (150, 380, 110, 30)),
        ];
        let (judged, rows, bad) = check_card_rows(
            &ragged,
            &role("panel"),
            Some(&role("push button")),
            ROW_SLACK,
        );
        assert_eq!((judged, rows), (3, 1));
        assert_eq!(bad.len(), 2, "{bad:?}");
        assert!(bad[0].contains("differ in height") && bad[0].contains("\"Radio\" 180 px"));
        assert!(bad[1].contains("not on one line") && bad[1].contains("at y 240"));

        // The same row made even: one height, the buttons at the bottom.
        let even = [
            laid(1, "panel", "Weather", (10, 100, 260, 180)),
            laid(2, "push button", "Add to panel", (150, 240, 110, 30)),
            laid(1, "panel", "Radio", (282, 101, 260, 181)),
            laid(2, "push button", "Install and add", (400, 241, 130, 30)),
            laid(1, "panel", "Dock", (10, 300, 260, 120)),
        ];
        let (judged, rows, bad) =
            check_card_rows(&even, &role("panel"), Some(&role("push button")), ROW_SLACK);
        assert_eq!((judged, rows), (3, 1));
        assert!(bad.is_empty(), "{bad:?}");

        // Height only (option cards without buttons); a card without a place
        // is not judged, a nested match counts with its outer card.
        let options = [
            laid(1, "radio button", "Menu A", (10, 100, 260, 200)),
            laid(2, "radio button", "inner", (20, 110, 20, 20)),
            laid(1, "radio button", "Menu B", (282, 100, 260, 230)),
            Laid {
                depth: 1,
                role: "radio button".into(),
                name: "Hidden".into(),
                ..Laid::default()
            },
        ];
        let (judged, rows, bad) = check_card_rows(&options, &role("radio button"), None, ROW_SLACK);
        assert_eq!((judged, rows), (2, 1));
        assert_eq!(bad.len(), 1);
        assert!(bad[0].contains("\"Menu B\" 230 px"), "{bad:?}");
    }

    #[test]
    fn rows_flag_a_card_pushed_down_in_its_row() {
        // Three cards of one row of the screen; the middle one 6 px lower —
        // grouped by the top edge it would be a row of its own, never judged.
        let items = [
            laid(1, "list item", "A", (0, 100, 200, 190)),
            laid(1, "list item", "B", (210, 106, 200, 190)),
            laid(1, "list item", "C", (420, 100, 200, 190)),
            laid(1, "list item", "D", (0, 300, 200, 190)),
        ];
        let (judged, rows, bad) = check_card_rows(&items, &role("list item"), None, ROW_SLACK);
        assert_eq!((judged, rows), (4, 1));
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert!(
            bad[0].contains("tops are not on one line") && bad[0].contains("\"B\" at y 106"),
            "{bad:?}"
        );
        // A wider slack takes the 6 px as one line.
        let (_, rows, bad) = check_card_rows(&items, &role("list item"), None, 6);
        assert_eq!(rows, 1);
        assert!(bad.is_empty(), "{bad:?}");
    }

    /// A row of two Steam movie cards as the tree has it: a title, a note
    /// line, the star button and the source badge.
    fn movie_cards(title_h: i32, badge_y: i32) -> Vec<Laid> {
        vec![
            laid(0, "filler", "", (0, 0, 1920, 1000)),
            laid(
                1,
                "list item",
                "Steam Deck (заводской образ)",
                (45, 545, 220, 196),
            ),
            laid(
                2,
                "label",
                "Steam Deck (заводской образ)",
                (53, 670, 184, title_h),
            ),
            laid(2, "push button", "В избранное", (241, 680, 15, 19)),
            laid(3, "label", "☆", (241, 680, 15, 19)),
            laid(2, "label", "Встроенная в Steam", (60, badge_y, 110, 15)),
            laid(1, "list item", "Steam Deck OLED", (275, 545, 220, 196)),
            laid(2, "label", "Steam Deck OLED", (283, 670, 184, 19)),
            laid(2, "label", "Встроенная в Steam", (290, 694, 110, 15)),
        ]
    }

    #[test]
    fn no_overlap_passes_a_two_line_title_with_room() {
        let items = movie_cards(38, 713);
        let (cards, parts, bad) = check_no_overlap(&items, &role("list item"), None, 1);
        // The star's own label lies in the star button: not a part of its own.
        assert_eq!((cards, parts), (2, 5));
        assert!(bad.is_empty(), "{bad:?}");
        let (_, parts, bad) = check_no_overlap(&items, &role("list item"), Some(&role("label")), 1);
        assert_eq!(
            parts, 5,
            "the star's label counts when labels are asked for"
        );
        assert!(bad.is_empty(), "{bad:?}");
    }

    #[test]
    fn no_overlap_names_a_badge_under_the_title_and_out_of_the_card() {
        // The badge left where a one-line title ends: the second line of the
        // title runs over it.
        let items = movie_cards(38, 694);
        let (_, _, bad) = check_no_overlap(&items, &role("list item"), None, 1);
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert!(
            bad[0].contains("in \"Steam Deck (заводской образ)\"")
                && bad[0].contains("\"Встроенная в Steam\" (110x15 at 60,694)")
                && bad[0].contains("overlap by 110×14 px"),
            "{bad:?}"
        );
        // The badge pushed out of the bottom of its card (545 + 196 = 741).
        let items = movie_cards(38, 740);
        let (_, _, bad) = check_no_overlap(&items, &role("list item"), None, 1);
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert!(bad[0].contains("runs out of its card"), "{bad:?}");
        // A card grown into its neighbour.
        let mut items = movie_cards(38, 713);
        items[1].rect = Some((45, 545, 240, 196));
        let (_, _, bad) = check_no_overlap(&items, &role("list item"), None, 1);
        assert!(
            bad.iter()
                .any(|b| b.contains("the cards") && b.contains("overlap by 10×196 px")),
            "{bad:?}"
        );
        // A part hidden (not VISIBLE) is not judged.
        let mut items = movie_cards(38, 694);
        items[5].visible = false;
        let (_, parts, bad) = check_no_overlap(&items, &role("list item"), None, 1);
        assert_eq!(parts, 4);
        assert!(bad.is_empty(), "{bad:?}");
    }

    #[test]
    fn no_overlap_lets_a_stand_in_lie_on_a_button_but_nothing_on_a_text() {
        // The "open large" button is laid over the whole picture; the stand-in
        // icon of a missing picture is in its middle — by design.
        let items = [
            laid(1, "list item", "Gordon & Alyx", (45, 400, 205, 200)),
            laid(2, "push button", "Open large view", (68, 420, 140, 79)),
            laid(2, "label", "🖼️", (126, 449, 23, 22)),
            laid(2, "label", "Gordon & Alyx", (75, 510, 160, 19)),
        ];
        let (_, parts, bad) = check_no_overlap(&items, &role("list item"), None, 1);
        assert_eq!(parts, 3);
        assert!(bad.is_empty(), "{bad:?}");
        // A badge wholly inside a title of two lines is drawn over its text.
        let mut items = items.to_vec();
        items.push(laid(2, "label", "Half-Life 2", (80, 515, 60, 12)));
        items[3].rect = Some((75, 505, 160, 38));
        let (_, _, bad) = check_no_overlap(&items, &role("list item"), None, 1);
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert!(
            bad[0].contains("\"Gordon & Alyx\" (160x38") && bad[0].contains("\"Half-Life 2\""),
            "{bad:?}"
        );
    }

    /// The OLED card with its title squeezed by its layout to 10 px: the
    /// 19 px line of text drawn from its top stands out below.
    fn squeezed_oled() -> Vec<LaidCard> {
        let mut items = movie_cards(38, 713);
        items[7].rect = Some((283, 670, 184, 10));
        laid_cards(&items, &role("list item"), None)
    }

    fn line(text: &str, r: (i32, i32, i32, i32)) -> OcrLine {
        OcrLine {
            text: text.into(),
            x: r.0,
            y: r.1,
            w: r.2,
            h: r.3,
            conf: 90.0,
        }
    }

    /// The «Wallhaven» mark on a wallpaper: the ink of its last letters runs
    /// on into the photo above it (measured 19.12.2026: «en» 14x24 at
    /// 1303,506 over a 64x16 label at 1254,517). On a picture that is no
    /// text drawn past its place; off a picture, or with other words, it is.
    #[test]
    fn a_badge_over_a_picture_may_ink_into_the_photo() {
        let items = [
            laid(1, "list item", "3240 × 2160", (1240, 480, 324, 300)),
            laid(2, "push button", "Open large view", (1240, 490, 324, 170)),
            laid(2, "label", "Wallhaven", (1254, 517, 64, 16)),
            laid(2, "label", "3240 × 2160", (1252, 670, 300, 19)),
        ];
        let cards = laid_cards(&items, &role("list item"), None);
        let (_, bad) = check_ink(&[line("en", (1303, 506, 14, 24))], &cards, INK_SLACK);
        assert!(bad.is_empty(), "{bad:?}");
        // Without the picture around it the same ink is drawn past the label.
        let bare: Vec<_> = items
            .iter()
            .filter(|i| i.name != "Open large view")
            .cloned()
            .collect();
        let cards = laid_cards(&bare, &role("list item"), None);
        let (_, bad) = check_ink(&[line("en", (1303, 506, 14, 24))], &cards, INK_SLACK);
        assert_eq!(bad.len(), 1, "{bad:?}");
    }

    #[test]
    fn ink_finds_text_drawn_past_its_element() {
        let cards = laid_cards(&movie_cards(38, 713), &role("list item"), None);
        // As drawn: two title lines in the title, the badge in the badge, a
        // star joined to the first line, the logo inside the picture.
        let fine = [
            line("Steam Deck (заводской ☆", (53, 673, 200, 14)),
            line("образ)", (53, 692, 50, 14)),
            line("Встроенная в Steam", (62, 714, 100, 12)),
            line("STEAMOS", (100, 600, 60, 10)),
            line("Steam Deck OLED", (283, 673, 120, 14)),
            line("Доступно заставок: 9", (40, 515, 150, 14)),
        ];
        let (judged, bad) = check_ink(&fine, &cards, INK_SLACK);
        assert_eq!(judged, 5, "the line above the grid touches no card");
        assert!(bad.is_empty(), "{bad:?}");
        // The title squeezed by its layout to one line's height (19 px) draws
        // its second line over the badge.
        let squeezed = laid_cards(&movie_cards(19, 694), &role("list item"), None);
        let (_, bad) = check_ink(&fine[..2], &squeezed, INK_SLACK);
        assert_eq!(bad.len(), 1, "{bad:?}");
        assert!(
            bad[0].contains("\"образ)\"")
                && bad[0].contains(
                    "of \"Steam Deck (заводской образ)\" is drawn over \"Встроенная в Steam\""
                ),
            "{bad:?}"
        );
        // Not complaints: letters read off a logo in the picture (two of them
        // are no word of the star's name); the box of a badge's line that
        // takes in the badge's rounded edges.
        let mut with_picture = movie_cards(38, 713);
        with_picture.insert(
            2,
            laid(2, "push button", "Открыть крупно", (67, 553, 176, 110)),
        );
        let cards2 = laid_cards(&with_picture, &role("list item"), None);
        let noise = [
            line("РО)", (111, 591, 62, 34)),
            line("(Встроенная в Steam", (55, 709, 115, 23)),
        ];
        let (_, bad) = check_ink(&noise, &cards2, INK_SLACK);
        assert!(bad.is_empty(), "{bad:?}");
        // An accent over a capital grows the box 10 px above a 19 px line
        // (measured): within the allowance. A line drawn a whole line lower
        // than its element would be (the next line of text), and a text cut
        // to half its height by its layout is.
        let accent = [line("Spécial Delivery", (284, 660, 114, 29))];
        let (_, bad) = check_ink(&accent, &cards, INK_SLACK);
        assert!(bad.is_empty(), "{bad:?}");
        let lower = [line("Steam Deck OLED", (284, 668, 114, 19))];
        let (_, bad) = check_ink(&lower, &squeezed_oled(), INK_SLACK);
        assert_eq!(bad.len(), 1, "{bad:?}");
        // A line out of the bottom of the card; a line between two parts
        // running into one; noise below the confidence is left out.
        let out = [
            line("Встроенная в Steam", (62, 733, 100, 12)),
            line("налезает", (60, 705, 60, 12)),
            OcrLine {
                conf: 20.0,
                ..line("ш", (60, 735, 10, 12))
            },
        ];
        let (judged, bad) = check_ink(&out, &cards, INK_SLACK);
        assert_eq!(judged, 2);
        assert_eq!(bad.len(), 2, "{bad:?}");
        assert!(bad[0].contains("across the edge of the card"), "{bad:?}");
        assert!(bad[1].contains("drawn over"), "{bad:?}");
    }

    /// The background card of the stand (Steam backgrounds, 1920×1200, as
    /// laid out on 11.12.2026): its game's name over its Apply button.
    fn background_card(x: i32, y: i32, game: &str) -> LaidCard {
        let part = |role: &str, name: &str, r| LaidPart {
            role: role.into(),
            name: name.into(),
            rect: r,
        };
        LaidCard {
            index: 0,
            name: "Last Autumn (Фон профиля)".into(),
            rect: (x - 8, y - 118, 195, 191),
            parts: vec![
                part("push button", "Открыть крупно", (x + 20, y - 110, 140, 79)),
                part("label", "🖼️ ", (x, y - 25, 20, 19)),
                part(
                    "label",
                    "Last Autumn (Фон профиля)",
                    (x + 20, y - 25, 159, 19),
                ),
                part("label", game, (x, y, 179, 19)),
                part("push button", "Применить", (x, y + 25, 179, 40)),
            ],
        }
    }

    fn fixture(name: &str) -> crate::visual_compare::Rgba {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        crate::visual_compare::load(&path).unwrap()
    }

    #[test]
    fn ink_is_held_against_its_element_not_the_box_read_round_it() {
        // The stand's screen at 40,520: "ATOM RPG Trudograd" (179x19 at
        // 48,530) over the Apply button (48,555), all of it in its element.
        // The read of the top-hat picture took the button's rounded corner
        // into the line's box: 26 px high, 10 px below the element.
        let pic = fixture("ink-title-over-button.png");
        let card = background_card(48, 530, "ATOM RPG Trudograd");
        let boxed = line("АТОМ ВРС Trudograd", (48, 533, 155, 26));
        let band = ink_band(&pic, (40, 520), &boxed);
        assert_eq!((band.x, band.w), (48, 155));
        assert!(
            band.y >= 530 && band.y + band.h <= 549 && band.h >= 12,
            "the letters only: {band:?}"
        );
        // Read four times (as on the stand): one line, judged as its ink.
        let reads = [
            line("ATOM RPG Trudograd", (48, 533, 155, 15)),
            line("ATOM RPG Trudograd.", (48, 534, 154, 13)),
            band,
        ];
        let (judged, bad) = check_ink(&reads, std::slice::from_ref(&card), INK_SLACK);
        assert_eq!(judged, 3);
        assert!(bad.is_empty(), "{bad:?}");
        // The same line under a picture: the picture's bottom edge 4 px
        // high above a lone "n" of "Gathering" in one box 25 px high.
        let pic = fixture("ink-title-under-picture.png");
        let boxed = line("n", (1140, 696, 7, 25));
        let band = ink_band(&pic, (1085, 685), &boxed);
        assert!(band.y >= 706 && band.y + band.h <= 725, "{band:?}");
        // A wide picture's bottom edge fills 12 of the 38 rows of the box
        // read round a Wallhaven tile's title "1920 × 1200" (300x19 at
        // 238,379; the stand, 11.12.2026): the card's background is under
        // half of the box, but the letters (382–393) are still told apart.
        let pic = fixture("ink-title-under-wide-picture.png");
        let boxed = line("1920 x1200", (237, 365, 92, 38));
        let band = ink_band(&pic, (220, 350), &boxed);
        assert!(band.y >= 379 && band.y + band.h <= 398, "{band:?}");
        let tile = LaidCard {
            index: 0,
            name: "1920 × 1200".into(),
            rect: (226, 207, 324, 285),
            parts: vec![
                LaidPart {
                    role: "label".into(),
                    name: "1920 × 1200".into(),
                    rect: (238, 379, 300, 19),
                },
                LaidPart {
                    role: "label".into(),
                    name: "wallhaven.cc".into(),
                    rect: (238, 402, 300, 16),
                },
            ],
        };
        let (_, bad) = check_ink(&[band], std::slice::from_ref(&tile), INK_SLACK);
        assert!(bad.is_empty(), "{bad:?}");
        let (_, bad) = check_ink(&[boxed], &[tile], INK_SLACK);
        assert_eq!(bad.len(), 1, "the box as read stands out: {bad:?}");
        // A box over no plain background is kept as read.
        let busy = crate::visual_compare::Rgba {
            width: 10,
            height: 10,
            data: (0..400u32).map(|i| (i * 37 % 251) as u8).collect(),
        };
        let l = line("x", (0, 0, 10, 10));
        assert_eq!(ink_band(&busy, (0, 0), &l), l);
    }

    #[test]
    fn cards_are_the_same_while_nothing_but_their_index_changed() {
        let tile = |hourglass: bool| LaidCard {
            index: 0,
            name: "3240 × 2430".into(),
            rect: (1240, 207, 324, 285),
            parts: hourglass
                .then(|| LaidPart {
                    role: "label".into(),
                    name: "⏳".into(),
                    rect: (1376, 255, 51, 48),
                })
                .into_iter()
                .collect(),
        };
        let mut moved = tile(true);
        moved.index = 7;
        assert!(same_cards(&[tile(true)], &[moved]));
        // The preview arrived: its "⏳" is no longer drawn.
        assert!(!same_cards(&[tile(true)], &[tile(false)]));
        assert!(!same_cards(&[tile(true)], &[]));
    }

    #[test]
    fn ink_still_finds_text_drawn_below_its_element() {
        // The card's background, the title's letters drawn from 547 to 561
        // (a stroke in every fourth column; its element ends at 549: the
        // text a whole line lower than its place), the Apply button's top
        // edge from 566.
        let (w, h) = (200u32, 60u32);
        let (x0, y0) = (40, 520);
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                let sy = y + y0;
                let sx = x + x0;
                let px: [u8; 4] =
                    if (547..=561).contains(&sy) && (48..200).contains(&sx) && sx % 4 == 0 {
                        [220, 224, 230, 255]
                    } else if sy >= 566 && (48..227).contains(&sx) {
                        [58, 120, 216, 255]
                    } else {
                        [40, 56, 72, 255]
                    };
                data.extend_from_slice(&px);
            }
        }
        let pic = crate::visual_compare::Rgba {
            width: w,
            height: h,
            data,
        };
        let card = background_card(48, 530, "ATOM RPG Trudograd");
        let boxed = line("ATOM RPG Trudograd", (48, 547, 155, 23));
        let band = ink_band(&pic, (x0, y0), &boxed);
        assert_eq!((band.y, band.h), (547, 15), "{band:?}");
        let (_, bad) = check_ink(&[band], std::slice::from_ref(&card), INK_SLACK);
        assert_eq!(bad.len(), 1, "{bad:?}");
        // Its middle stands below its element, over the gap to the button:
        // a line that runs into the button.
        assert!(bad[0].contains("is drawn over \"Применить\""), "{bad:?}");
        // Read again by the other passes: still one line, still a complaint.
        let reads = [
            line("ATOM RPG Trudograd", (48, 547, 155, 15)),
            line("ATOM RPG Trudogra", (48, 547, 150, 14)),
        ];
        let (_, bad) = check_ink(&reads, &[card], INK_SLACK);
        assert_eq!(bad.len(), 2, "{bad:?}");
    }

    #[test]
    fn ink_allowance_counts_a_line_read_twice_once() {
        let r = (48, 530, 179, 19);
        let one = [
            line("ATOM RPG Trudograd", (48, 533, 155, 15)),
            line("ATOM RPG Trudograd.", (48, 534, 154, 13)),
            line("АТОМ ВРС Trudograd", (48, 533, 155, 18)),
        ];
        assert_eq!(ink_allowance(&one, r, INK_SLACK), 11);
        // A title on two lines: two lines of half its height.
        let two = [
            line("Steam Deck (заводской", (53, 673, 200, 14)),
            line("образ)", (53, 692, 50, 14)),
        ];
        assert_eq!(ink_allowance(&two, (38, 670, 220, 38), INK_SLACK), 11);
    }

    #[test]
    fn ocr_picks_the_model_and_the_scale_by_the_text() {
        assert!(latin_only("SteamOS"));
        assert!(latin_only("Spécial Delivery"));
        assert!(!latin_only("Steam Deck (заводской образ)"));
        assert!(!latin_only("2024"));
        assert_eq!(ocr_scales(18)[0], "600%");
        assert_eq!(ocr_scales(23), ["400%", "500%", "300%"]);
    }

    #[test]
    fn no_overlap_step_parses() {
        let s = parse(
            r#"
name = "x"
[[step]]
do = "no_overlap"
role = "list item"
inner = "label"
slack = 2
ink = true
[[step]]
do = "rows"
role = "list item"
slack = 3
"#,
        )
        .unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::NoOverlap {
                target: Target {
                    window: WindowSel::Main,
                    ..role("list item")
                },
                inner: Some(role("label")),
                slack: 2,
                ink: true,
            }
        );
        assert_eq!(s.steps[0].only, Only::Stand, "ink reads the stand's screen");
        assert!(matches!(s.steps[1].action, Action::Rows { slack: 3, .. }));
        let plain =
            parse("name = \"x\"\n[[step]]\ndo = \"no_overlap\"\nrole = \"list item\"\n").unwrap();
        assert!(matches!(
            plain.steps[0].action,
            Action::NoOverlap {
                slack: DEFAULT_OVERLAP_SLACK,
                ink: false,
                inner: None,
                ..
            }
        ));
        assert_eq!(plain.steps[0].only, Only::Both);
        for (bad, says) in [
            ("do = \"no_overlap\"\n", "no_overlap"),
            (
                "do = \"no_overlap\"\nrole = \"x\"\nslack = -1\n",
                "negative",
            ),
            (
                "do = \"no_overlap\"\nrole = \"x\"\nink = true\nonly = \"live\"\n",
                "stand's screen only",
            ),
            (
                "do = \"assert\"\nname = \"x\"\nslack = 1\n",
                "only for rows and no_overlap",
            ),
            (
                "do = \"rows\"\nrole = \"x\"\nink = true\n",
                "ink is only for no_overlap",
            ),
        ] {
            let e = parse(&format!("name = \"x\"\n[[step]]\n{bad}")).unwrap_err();
            assert!(e.contains(says), "{bad}: {e}");
        }
    }

    #[test]
    fn placeholders_name_the_cards_without_their_picture() {
        let items = [
            laid(1, "panel", "Internet radio", (0, 0, 260, 150)),
            laid(2, "label", "🧩", (10, 10, 40, 40)),
            laid(2, "label", "Internet radio", (60, 10, 150, 20)),
            laid(1, "panel", "Weather", (270, 0, 260, 150)),
            laid(2, "image", "weather-storm", (280, 10, 40, 40)),
            laid(2, "label", "Shows the 🧩 of the day", (280, 60, 200, 20)),
        ];
        let p = vec!["🧩".to_string()];
        let (judged, bad) = check_placeholders(&items, &role("panel"), &p);
        assert_eq!(judged, 2);
        assert_eq!(
            bad,
            ["\"Internet radio\" shows the placeholder \"🧩\" instead of its picture"]
        );
        let (_, bad) = check_placeholders(&items[3..], &role("panel"), &p);
        assert!(
            bad.is_empty(),
            "a word of the text is no placeholder: {bad:?}"
        );
    }

    #[test]
    fn rows_placeholders_and_scroll_bars_steps_parse() {
        let s = parse(
            r#"
name = "x"
[[step]]
do = "rows"
role = "panel"
inner = "push button"
window = "main"
[[step]]
do = "placeholders"
role = "panel"
placeholder = ["🧩"]
"#,
        )
        .unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::Rows {
                target: Target {
                    window: WindowSel::Main,
                    ..role("panel")
                },
                inner: Some(role("push button")),
                slack: ROW_SLACK,
            }
        );
        assert_eq!(
            s.steps[1].action,
            Action::Placeholders {
                target: role("panel"),
                placeholder: vec!["🧩".into()],
            }
        );
        let e = parse("name = \"x\"\n[[step]]\ndo = \"rows\"\n").unwrap_err();
        assert!(e.contains("needs name, contains or role"), "{e}");
        let e =
            parse("name = \"x\"\n[[step]]\ndo = \"placeholders\"\nrole = \"panel\"\n").unwrap_err();
        assert!(e.contains("needs placeholder"), "{e}");
        let e =
            parse("name = \"x\"\n[[step]]\ndo = \"shot\"\ninner = \"push button\"\n").unwrap_err();
        assert!(e.contains("only for rows"), "{e}");
        let e =
            parse("name = \"x\"\n[[step]]\ndo = \"shot\"\nplaceholder = [\"x\"]\n").unwrap_err();
        assert!(e.contains("only for placeholders"), "{e}");
    }

    #[test]
    fn align_step_parses() {
        let s = parse(
            r#"
name = "x"
[[step]]
do = "align"
role = "push button"
max_gap = 30
except = ["Restore"]
"#,
        )
        .unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::Align {
                target: Target {
                    role: vec!["push button".into()],
                    ..Target::default()
                },
                max_gap: 30,
                except: vec!["Restore".into()],
            }
        );
        let e = parse("name = \"x\"\n[[step]]\ndo = \"align\"\n").unwrap_err();
        assert!(e.contains("needs name, contains or role"), "{e}");
        let e = parse("name = \"x\"\n[[step]]\ndo = \"shot\"\nmax_gap = 3\n").unwrap_err();
        assert!(e.contains("only for align"), "{e}");
    }

    #[test]
    fn slugs() {
        assert_eq!(
            file_slug(3, "press \"Apply\" in \"Blue-Submarine\""),
            "03-press-apply-in-blue-submarine"
        );
        assert_eq!(keysym("escape"), Some(0xff1b));
        assert_eq!(keysym("F13"), None);
    }

    /// The labels the owner found English in a Russian Wallpaper Engine tab
    /// (04.12.2026) and the kinds of strings that are English by nature.
    #[test]
    fn untranslated_heuristic() {
        for s in [
            "Enable audio",
            "Playback speed",
            "Mouse parallax",
            "Scene",
            "Presets",
            "Apply",
            "Frame Rate",
            "Hardware decoding",
            "Nothing to show here yet",
            "⚙ Settings",
            "No wallpapers found",
            "Show a new video at every login",
            "Open the folder",
        ] {
            assert!(looks_untranslated(s).is_some(), "{s} must be flagged");
        }
        for s in [
            "Включить звук",
            "О waywallen",
            "Мастерская Steam",
            "Wallpaper Engine",
            "Steam Workshop",
            "Deep Space",
            "Neon Sunset",
            "The beauty of Skyrim",
            "Skyrim with Whiterun Streets soundtrack",
            "Far cry 5 ashes + music we will rise again far cry 5",
            "waywallen",
            "Wallhaven",
            "MSAA",
            "4K",
            "1920 × 1080",
            "100 %",
            "https://github.com/waywallen/waywallen",
            "~/.local/share/Steam",
            "scene.pkg",
            "org.waywallen.open-wallpaper-engine",
            "waywallen.enable_audio",
            "SteamCMD",
            "VAAPI",
            "Retro",
            "",
            "✅",
            "Café Settings",
            // Another Latin-script language with one word English shares.
            "Bei jeder Anmeldung ein neues Video",
            "Mostrar ao fazer login",
        ] {
            assert_eq!(looks_untranslated(s), None, "{s} must pass");
        }
    }

    #[test]
    fn translation_needed_only_off_english() {
        assert!(language_needs_translation("ru"));
        assert!(language_needs_translation("ru_RU.UTF-8"));
        assert!(language_needs_translation("de"));
        assert!(!language_needs_translation("en"));
        assert!(!language_needs_translation("en_US.UTF-8"));
        assert!(!language_needs_translation("C"));
        assert!(!language_needs_translation(""));
    }

    #[test]
    fn english_allow_list() {
        let a =
            EnglishAllow::parse_file("# brands\nPlayback speed\n\nWallpaper Engine*\n*parallax\n");
        assert!(a.allows("playback speed"));
        assert!(a.allows("Wallpaper Engine (beta)"));
        assert!(a.allows("Mouse parallax"));
        assert!(!a.allows("Enable audio"));
        assert!(!EnglishAllow::default().allows("Enable audio"));
    }

    fn node(role: &str, name: &str, showing: bool) -> NodeView {
        NodeView {
            depth: 1,
            role: role.into(),
            name: name.into(),
            showing,
            ..Default::default()
        }
    }

    #[test]
    fn untranslated_findings_on_a_page() {
        let nodes = vec![
            node("label", "Режим заполнения", true),
            node("label", "Enable audio", true),
            node("label", "Mouse parallax", true),
            node("label", "Mouse parallax", true),
            node("label", "Presets", false),
            NodeView {
                description: "Playback speed".into(),
                ..node("slider", "Скорость", true)
            },
        ];
        let f = find_untranslated(&nodes, &EnglishAllow::default());
        let texts: Vec<&str> = f.iter().map(|f| f.text.as_str()).collect();
        assert_eq!(
            texts,
            vec!["Enable audio", "Mouse parallax", "Playback speed"]
        );
        assert_eq!(f[2].field, "description");
        assert_eq!(f[2].node, 5);
        let allow = EnglishAllow::new(["Enable audio".to_string()]);
        assert_eq!(find_untranslated(&nodes, &allow).len(), 2);
    }

    #[test]
    fn technical_names() {
        for s in [
            "btn_apply",
            "iconButton",
            "QQuickMouseArea",
            "ToolButton",
            "MouseArea",
            "undefined",
            "Install %1",
            "{name}",
            "qrc:/qml/Main.qml",
            "preview.png",
            "push button",
            "Button",
        ] {
            assert!(looks_technical(s).is_some(), "{s} must be flagged");
        }
        for s in [
            "Apply",
            "Install",
            "Установить",
            "Steam",
            "FPS",
            "Wallpaper Engine",
            "KDE Plasma",
            "4K",
            "Open link",
        ] {
            assert_eq!(looks_technical(s), None, "{s} must pass");
        }
    }

    fn control(role: &str, name: &str) -> ControlView {
        ControlView {
            role: role.into(),
            name: name.into(),
            showing: true,
            acts: true,
            sensitive: true,
            focusable: true,
            ..Default::default()
        }
    }

    #[test]
    fn inaccessible_controls_on_a_page() {
        let mut hidden = control("push button", "");
        hidden.showing = false;
        let mut described = control("push button", "");
        described.description = "Search".into();
        let mut unfocusable = control("check box", "Loop");
        unfocusable.focusable = false;
        let mut plain_label = control("label", "Title");
        plain_label.acts = false;
        let nodes = vec![
            control("push button", "Apply"),
            control("push button", ""),
            hidden,
            described,
            control("push button", "☰"),
            control("filler", "Open"),
            control("push button", "btn_apply"),
            unfocusable,
            plain_label,
            control("push button", "Skip"),
        ];
        let f = find_inaccessible(&nodes, &["Skip".into()], None);
        let got: Vec<(usize, &str)> = f.iter().map(|x| (x.node, x.problem)).collect();
        assert_eq!(
            got,
            vec![
                (1, "no name"),
                (3, "only a description"),
                (4, "symbols only"),
                (5, "no role"),
                (6, "technical name"),
                (7, "no keyboard focus"),
            ]
        );
        assert!(!f[5].blocking && f[0].blocking);
        // English counts in a window of another language only.
        let en = vec![
            control("push button", "Apply"),
            control("push button", "Steam"),
        ];
        let f = find_inaccessible(&en, &[], Some(&EnglishAllow::default()));
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].problem, "English");
        let allow = EnglishAllow::new(["Apply".to_string()]);
        assert!(find_inaccessible(&en, &[], Some(&allow)).is_empty());
    }

    #[test]
    fn accessible_step_parses() {
        let s = parse(
            "name = \"x\"\n[[step]]\ndo = \"accessible\"\nexcept = [\"☰\"]\nallow_english = [\"Steam\"]\n",
        )
        .unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::Accessible {
                window: WindowSel::Main,
                except: vec!["☰".into()],
                allow: vec!["Steam".into()]
            }
        );
        assert!(
            parse("name = \"x\"\n[[step]]\ndo = \"accessible\"\nrole = \"push button\"\n")
                .unwrap_err()
                .contains("whole window")
        );
        assert!(
            parse("name = \"x\"\n[[step]]\ndo = \"shot\"\nexcept = [\"A\"]\n")
                .unwrap_err()
                .contains("except for align, accessible, no_warnings and desktop_entry")
        );
    }

    #[test]
    fn tab_walk_cycle_and_missed_controls() {
        let st = |r: &str, n: &str| Some((r.to_string(), n.to_string()));
        let c = |r: &str, n: &str| (r.to_string(), n.to_string());
        let stops = vec![
            st("page tab", "Steam"),
            st("push button", "Apply"),
            None,
            st("push button", ""),
            st("page tab", "Steam"),
            st("push button", "Apply"),
        ];
        let controls = vec![
            c("page tab", "Steam"),
            c("push button", "Apply"),
            c("push button", "Apply"),
            c("check box", "Loop"),
        ];
        let w = judge_tab_walk(&stops, &controls);
        assert_eq!(w.cycle, Some(4));
        assert_eq!((w.lost, w.unnamed), (1, 1));
        assert_eq!(
            w.unreached,
            vec![
                ("[push button] \"Apply\"".to_string(), 1),
                ("[check box] \"Loop\"".to_string(), 1)
            ]
        );
        // A walk that never comes back: every stop counts.
        let w = judge_tab_walk(&stops[..3], &controls[..1]);
        assert_eq!(w.cycle, None);
        assert!(w.unreached.is_empty());
    }

    #[test]
    fn untranslated_step_parses() {
        let s = parse(
            "name = \"x\"\n[[step]]\ndo = \"untranslated\"\nallow_english = [\"Wallpaper Engine\"]\n",
        )
        .unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::Untranslated {
                window: WindowSel::Main,
                allow: vec!["Wallpaper Engine".into()]
            }
        );
        assert!(
            parse("name = \"x\"\n[[step]]\ndo = \"shot\"\nallow_english = [\"A\"]\n")
                .unwrap_err()
                .contains("only for untranslated")
        );
        assert!(
            parse("name = \"x\"\n[[step]]\ndo = \"untranslated\"\nname = \"A\"\n")
                .unwrap_err()
                .contains("whole window")
        );
    }

    #[test]
    fn reachable_step_parses() {
        let s = parse(
            "name = \"x\"\n[[step]]\ndo = \"reachable\"\nname = [\"Wallpapers HD\", \"Обои HD\"]\nrole = \"page tab\"\n",
        )
        .unwrap();
        let Action::Reachable { target } = &s.steps[0].action else {
            panic!("{:?}", s.steps[0].action)
        };
        assert_eq!(
            target.name,
            vec!["Wallpapers HD".to_string(), "Обои HD".to_string()]
        );
        assert_eq!(target.role, vec!["page tab".to_string()]);
        assert!(s.steps[0].label.contains("scroll bar reaches it"));
        // A target is needed: the step judges one element.
        assert!(parse("name = \"x\"\n[[step]]\ndo = \"reachable\"\n")
            .unwrap_err()
            .contains("needs name, contains or role"));
        // Not a field of another step, and not read from the screen.
        assert!(parse(
            "name = \"x\"\n[[step]]\ndo = \"reachable\"\nname = \"A\"\naxis = \"both\"\n"
        )
        .is_err());
        assert!(
            parse("name = \"x\"\n[[step]]\ndo = \"reachable\"\nname = \"A\"\nocr = true\n")
                .is_err()
        );
        assert!(
            parse("name = \"x\"\n[[step]]\ndo = \"reachabel\"\nname = \"A\"\n")
                .unwrap_err()
                .contains("reachable")
        );
    }

    #[test]
    fn fits_step_and_window_size_parse() {
        let s =
            parse("name = \"x\"\n[stand]\nwindow_size = [1920, 1000]\n[[step]]\ndo = \"fits\"\n")
                .unwrap();
        assert_eq!(s.stand.window_size, Some([1920, 1000]));
        let r =
            parse("name = \"x\"\n[stand]\nwindow_args = [\"-reverse\"]\n[[step]]\ndo = \"shot\"\n")
                .unwrap();
        assert_eq!(r.stand.window_args, vec!["-reverse".to_string()]);
        assert!(
            parse("name = \"x\"\n[stand]\nwindow_args = [\"\"]\n[[step]]\ndo = \"shot\"\n")
                .unwrap_err()
                .contains("window_args")
        );
        assert_eq!(
            s.steps[0].action,
            Action::Fits {
                vertical: true,
                horizontal: false
            }
        );
        let h = parse("name = \"x\"\n[[step]]\ndo = \"fits\"\naxis = \"both\"\n").unwrap();
        assert_eq!(
            h.steps[0].action,
            Action::Fits {
                vertical: true,
                horizontal: true
            }
        );
        assert!(
            parse("name = \"x\"\n[[step]]\ndo = \"fits\"\naxis = \"up\"\n")
                .unwrap_err()
                .contains("vertical, horizontal or both")
        );
        assert!(
            parse("name = \"x\"\n[[step]]\ndo = \"fits\"\nrole = \"scroll bar\"\n")
                .unwrap_err()
                .contains("whole main window")
        );
        assert!(parse(
            "name = \"x\"\n[stand]\nwindow_size = [4000, 1000]\n[[step]]\ndo = \"shot\"\n"
        )
        .unwrap_err()
        .contains("window_size"));
    }

    #[test]
    fn ocr_tsv_becomes_lines_in_screen_pixels() {
        let lines = parse_ocr_tsv(TSV, 3.0);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "Enable audio");
        assert_eq!(
            (lines[0].x, lines[0].y, lines[0].w, lines[0].h),
            (100, 50, 100, 12)
        );
        assert_eq!(lines[0].conf, 91.0);
        assert_eq!(lines[0].center(), (150, 56));
        assert_eq!(lines[1].text, "Скорость воспроизведения");
    }

    #[test]
    fn ocr_untranslated_skips_unsure_lines() {
        let lines = parse_ocr_tsv(TSV, 3.0);
        let f = find_untranslated_ocr(&lines, &EnglishAllow::default());
        // "Settings" was read with 20 % confidence: noise, not a finding.
        let texts: Vec<&str> = f.iter().map(|(l, _)| l.text.as_str()).collect();
        assert_eq!(texts, vec!["Enable audio"]);
    }

    #[test]
    fn ocr_line_matching() {
        let line = OcrLine {
            text: "© Размер 2,8 МиБ".into(),
            x: 0,
            y: 0,
            w: 10,
            h: 10,
            conf: 90.0,
        };
        let by_name = |n: &str| Target {
            name: vec![n.into()],
            ..Default::default()
        };
        assert!(ocr_line_matches(&line, &by_name("Размер")));
        assert!(!ocr_line_matches(&line, &by_name("Разм")));
        let contains = Target {
            contains: vec!["2,8 миб".into()],
            ..Default::default()
        };
        assert!(ocr_line_matches(&line, &contains));
    }

    #[test]
    fn ocr_line_resembling_forgives_a_misread_letter() {
        let line = |text: &str| OcrLine {
            text: text.into(),
            x: 0,
            y: 0,
            w: 10,
            h: 10,
            conf: 40.0,
        };
        let untitled = Target {
            contains: vec!["Untitled".into(), "Без названия".into()],
            ..Default::default()
        };
        // What tesseract makes of the stand-in title of an empty card.
        for read in [
            "Untitled",
            "Untitied",
            "untitled ~",
            "Aurora Lake Untitled",
            "Untltled",
            "Без названия",
            "Без названия.",
            "Без назвация",
            "БЕЗ НАЗВАНИЯ",
        ] {
            assert!(ocr_line_resembles(&line(read), &untitled), "{read}");
        }
        // Real titles stay apart: two letters off, a short word changed, a
        // word cut in two.
        for read in [
            "Untilted Unknown",
            "Entitles",
            "Бес названия",
            "Без",
            "названия",
            "Unti tled",
            "Aurora Lake",
            "",
        ] {
            assert!(!ocr_line_resembles(&line(read), &untitled), "{read}");
        }
        // A whole name too, among other words of the line.
        let by_name = Target {
            name: vec!["Untitled".into()],
            ..Default::default()
        };
        assert!(ocr_line_resembles(&line("— Untitied"), &by_name));
        // A phrase of punctuation and a short word keeps its punctuation: a
        // rendered link ("https://…", "(https://…)") is no raw Markdown link,
        // one with a space read into it still is.
        let raw_link = Target {
            contains: vec!["](http".into()],
            ..Default::default()
        };
        for read in [
            "« clone the repo (git clone https://qgit.disroot.org/eudaimon/buuf-nestort.git #) in a directory",
            "see (https://example.org) for more",
            "https://www.paypal.com/donate/?hosted_button_id=9LW4UGMXG6CQW",
        ] {
            assert!(!ocr_line_resembles(&line(read), &raw_link), "{read}");
        }
        for read in [
            "the [repo](https://git.example.org) of the theme",
            "the [repo] (https://git.example.org)",
        ] {
            assert!(ocr_line_resembles(&line(read), &raw_link), "{read}");
        }
    }

    #[test]
    fn no_text_parses_and_needs_the_screen() {
        let s = parse(
            "name = \"x\"\n[[step]]\ndo = \"no_text\"\ncontains = [\"Untitled\", \"Без названия\"]\nocr = true\nnotches = 5\n",
        )
        .unwrap();
        assert_eq!(s.steps[0].only, Only::Stand);
        match &s.steps[0].action {
            Action::NoText {
                target,
                notches,
                max_rounds,
            } => {
                assert_eq!(target.contains.len(), 2);
                assert_eq!(*notches, Some(5));
                assert_eq!(*max_rounds, 30);
            }
            a => panic!("{a:?}"),
        }
        let s = parse(
            "name = \"x\"\n[[step]]\ndo = \"no_text\"\nname = \"Untitled\"\nocr = true\nnotches = 3\nmax_rounds = 4\n",
        )
        .unwrap();
        assert!(matches!(
            s.steps[0].action,
            Action::NoText {
                notches: Some(3),
                max_rounds: 4,
                ..
            }
        ));
        let bad = |body: &str| {
            parse(&format!("name = \"x\"\n[[step]]\ndo = \"no_text\"\n{body}")).unwrap_err()
        };
        assert!(bad("contains = \"Untitled\"\n").contains("needs ocr"));
        assert!(bad("ocr = true\n").contains("no_text"));
        assert!(bad("contains = \"U\"\nrole = \"label\"\nocr = true\n").contains("ocr is for"));
        assert!(bad("contains = \"U\"\nocr = true\nnotches = -2\n").contains("notches is 1"));
        assert!(bad("contains = \"U\"\nocr = true\nmax_rounds = 3\n")
            .contains("max_rounds needs notches"));
        assert!(
            bad("contains = \"U\"\nocr = true\nnotches = 2\nmax_rounds = 0\n")
                .contains("max_rounds is")
        );
        // A live run reads the app window: only = "live" is an opt-in (see
        // ocr_steps_opt_in_to_live), no longer refused.
        // notches stays a scroll and no_text key, until a scroll key.
        let e = parse("name = \"x\"\n[[step]]\ndo = \"wait\"\nname = \"A\"\nnotches = 2\n")
            .unwrap_err();
        assert!(e.contains("only for scroll and no_text"), "{e}");
    }

    #[test]
    fn live_click_only_into_the_active_app_window() {
        let waywallen = XWin {
            id: "75497489".into(),
            pid: Some(1191520),
            app: true,
            rect: (0, 25, 1920, 1030),
        };
        // 10.12.2026: Konsole raised itself over waywallen between two looks.
        let konsole = XWin {
            id: "62914566".into(),
            pid: Some(4242),
            app: false,
            rect: (0, 0, 1920, 1055),
        };
        assert!(live_point_allowed(Some(&waywallen), (89, 232)).is_ok());
        let e = live_point_allowed(Some(&konsole), (89, 232)).unwrap_err();
        assert!(
            e.contains("not the application's") && e.contains("4242"),
            "{e}"
        );
        assert!(e.contains("nothing is clicked"), "{e}");
        let e = live_point_allowed(None, (89, 232)).unwrap_err();
        assert!(e.contains("no window is active"), "{e}");
        // The title bar above the window's rectangle and the panel below it
        // are not the window.
        for p in [(89, 10), (89, 1055), (1920, 500), (-1, 500)] {
            let e = live_point_allowed(Some(&waywallen), p).unwrap_err();
            assert!(e.contains("outside the application window"), "{p:?}: {e}");
        }
        let empty = XWin {
            rect: (0, 0, 0, 0),
            ..waywallen.clone()
        };
        assert!(live_point_allowed(Some(&empty), (0, 0)).is_err());
    }

    #[test]
    fn live_ocr_clicks_only_the_navigation_allowed() {
        let line = |text: &str| OcrLine {
            text: text.into(),
            x: 0,
            y: 0,
            w: 10,
            h: 10,
            conf: 90.0,
        };
        let s = parse(
            "name = \"x\"\nlive_allow = [\"Обзор\", \"Мастерская\", \"Популярное за день\"]\n[[step]]\ndo = \"note\"\nmessage = \"m\"\n",
        )
        .unwrap();
        let policy = Policy::for_scenario(&s);
        for ok in ["Обзор", "Мастерская ~", "— Популярное за день"]
        {
            assert!(live_ocr_click_allowed(&policy, &line(ok)).is_ok(), "{ok}");
        }
        for no in [
            "Подписаться",
            "Применить",
            "Популярное за неделю",
            "Обзоры",
            "",
        ] {
            let e = live_ocr_click_allowed(&policy, &line(no)).unwrap_err();
            assert!(
                e.contains("live_allow") && e.contains("nothing is clicked"),
                "{no}: {e}"
            );
        }
        // No live_allow: nothing is clicked by OCR live.
        assert!(live_ocr_click_allowed(&Policy::safe(), &line("Обзор")).is_err());
    }

    #[test]
    fn ocr_steps_opt_in_to_live() {
        let p = |body: &str| parse(&format!("name = \"x\"\n[[step]]\n{body}"));
        let s = p("do = \"press\"\nname = \"Обзор\"\nocr = true\nonly = \"both\"\n").unwrap();
        assert_eq!(s.steps[0].only, Only::Both);
        let s = p("do = \"no_text\"\ncontains = \"U\"\nocr = true\nnotches = 3\nonly = \"live\"\n")
            .unwrap();
        assert_eq!(s.steps[0].only, Only::Live);
        // Still the stand by default: an old scenario does not start reading live.
        let s = p("do = \"wait\"\nname = \"A\"\nocr = true\n").unwrap();
        assert_eq!(s.steps[0].only, Only::Stand);
        assert!(p("do = \"wait\"\nname = \"A\"\nonly = \"both\"\n")
            .unwrap_err()
            .contains("both for an ocr step"));
        let e =
            p("do = \"click_at\"\ncontains = \"A\"\nocr = true\nonly = \"live\"\n").unwrap_err();
        assert!(e.contains("stand only"), "{e}");
    }

    #[test]
    fn ocr_languages_follow_the_window() {
        let have = vec!["eng".to_string(), "rus".to_string(), "osd".to_string()];
        assert_eq!(ocr_languages("ru_RU.UTF-8", &have), "rus+eng");
        assert_eq!(ocr_languages("de", &have), "eng");
        assert_eq!(ocr_languages("en", &have), "eng");
        let more = vec!["eng".to_string(), "pol".to_string(), "por".to_string()];
        assert_eq!(ocr_languages("pl_PL.UTF-8", &more), "pol+eng");
        assert_eq!(ocr_languages("pt_BR", &more), "por+eng");
        let six = ["eng", "deu", "spa", "fra", "ukr", "chi_sim", "ita"].map(String::from);
        assert_eq!(ocr_languages("it_IT.UTF-8", &six), "ita+eng");
        assert_eq!(ocr_languages("zh_CN", &six), "chi_sim+eng");
        assert_eq!(ocr_model_missing("pt_BR", &six), Some("por"));
        assert_eq!(ocr_model_missing("de", &six), None);
        assert_eq!(ocr_model_missing("en", &six), None);
        assert!(latin_script_model("ita") && !latin_script_model("ukr"));
    }

    #[test]
    fn ocr_steps_parse_and_refuse_elements() {
        let s =
            parse("name = \"x\"\n[[step]]\ndo = \"press\"\nname = \"Ghost Master\"\nocr = true\n")
                .unwrap();
        assert!(s.steps[0].ocr);
        assert_eq!(s.steps[0].only, Only::Stand);
        assert!(parse(
            "name = \"x\"\n[[step]]\ndo = \"press\"\nname = \"A\"\nrole = \"label\"\nocr = true\n"
        )
        .unwrap_err()
        .contains("ocr is for"));
        assert!(parse("name = \"x\"\n[[step]]\ndo = \"shot\"\nocr = true\n")
            .unwrap_err()
            .contains("ocr is for"));
    }
    #[test]
    fn scroll_until_a_text_reads_the_screen() {
        let s = parse(
            "name = \"x\"\n[[step]]\ndo = \"scroll\"\ncontains = \"Skin\"\nnotches = 10\nuntil = \"From a file\"\nocr = true\n",
        )
        .unwrap();
        match &s.steps[0].action {
            Action::Scroll {
                notches,
                until: Some(u),
                ..
            } => {
                assert_eq!(*notches, 10);
                assert_eq!(u.contains, vec!["From a file".to_string()]);
            }
            a => panic!("{a:?}"),
        }
        let e = parse(
            "name = \"x\"\n[[step]]\ndo = \"scroll\"\ncontains = \"Skin\"\nnotches = 10\nuntil = \"From a file\"\n",
        )
        .unwrap_err();
        assert!(e.contains("needs ocr"), "{e}");
        let e = parse(
            "name = \"x\"\n[[step]]\ndo = \"wait\"\ncontains = \"Skin\"\nuntil = \"From a file\"\nocr = true\n",
        )
        .unwrap_err();
        assert!(e.contains("only for scroll"), "{e}");
    }
    const DESK: &str = "name = \"d\"\n[stand]\ndesktop = \"mate\"\nwallpaper = \"3999999001\"\n";

    fn desk(steps: &str) -> Result<Scenario, String> {
        parse(&format!("{DESK}{steps}"))
    }

    #[test]
    fn desktop_stand_needs_a_known_kind_and_a_wallpaper() {
        let s = desk("[[step]]\ndo = \"shot\"\n").unwrap();
        assert_eq!(s.stand.desktop.as_deref(), Some("mate"));
        let e = parse("name = \"d\"\n[stand]\ndesktop = \"xfce\"\nwallpaper = \"1\"\n[[step]]\ndo = \"shot\"\n").unwrap_err();
        assert!(e.contains("mate"), "{e}");
        let e = parse("name = \"d\"\n[stand]\ndesktop = \"mate\"\n[[step]]\ndo = \"shot\"\n")
            .unwrap_err();
        assert!(e.contains("wallpaper"), "{e}");
        let e = parse("name = \"d\"\n[stand]\nwallpaper = \"1\"\n[[step]]\ndo = \"shot\"\n")
            .unwrap_err();
        assert!(e.contains("desktop stand"), "{e}");
        // No Rexon window there: no section to open, no window to compare.
        let e = desk("[[step]]\ndo = \"open\"\nsection = \"Steam\"\n").unwrap_err();
        assert!(e.contains(&format!("no {} window", app().name())), "{e}");
        // Live folders for the window: only with the window.
        let e = parse(&format!(
            "{DESK}share = [\"~/.steam\"]\n[[step]]\ndo = \"shot\"\n"
        ))
        .unwrap_err();
        assert!(e.contains("window = true"), "{e}");
        let with_window = "name = \"d\"\n[stand]\ndesktop = \"mate\"\nwindow = true\n\
                           share = [\"~/.steam\"]\n[[step]]\ndo = \"shot\"\n";
        assert_eq!(
            parse(with_window).unwrap().stand.share,
            vec!["~/.steam".to_string()]
        );
    }

    #[test]
    fn click_at_takes_one_kind_of_point() {
        let s = desk(
            "[[step]]\ndo = \"click_at\"\nx = 10\ny = 20\nbutton = \"right\"\n\
             [[step]]\ndo = \"click_at\"\npoint = \"empty\"\nnear = [960, 500]\n\
             [[step]]\ndo = \"click_at\"\nname = \"Trash\"\nrole = \"icon\"\ndouble = true\n",
        )
        .unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::ClickAt {
                point: ClickPoint::At(10, 20),
                button: MouseButton::Right,
                double: false
            }
        );
        assert_eq!(MouseButton::Right.number(), 3);
        assert_eq!(
            s.steps[1].action,
            Action::ClickAt {
                point: ClickPoint::EmptyDesktop {
                    near: Some((960, 500))
                },
                button: MouseButton::Left,
                double: false
            }
        );
        assert!(matches!(
            &s.steps[2].action,
            Action::ClickAt { point: ClickPoint::Element(t), double: true, .. } if t.name == ["Trash"]
        ));
        // Clicks at the screen are the stand's only.
        assert!(s.steps.iter().all(|st| st.only == Only::Stand));
        // Beside a text read on screen: an offset from its middle.
        let t =
            desk("[[step]]\ndo = \"click_at\"\ncontains = \"From a file\"\nocr = true\ndy = -38\n")
                .unwrap();
        assert!(matches!(
            &t.steps[0].action,
            Action::ClickAt { point: ClickPoint::Text { target, dx: 0, dy: -38 }, .. }
                if target.contains == ["From a file"]
        ));
        for (step, word) in [
            ("x = 1\ny = 2\ndy = 3", "dx/dy are for"),
            ("name = \"Trash\"\ndx = 3", "dx/dy are for"),
            (
                "contains = \"a\"\nocr = true\ndouble = true",
                "single left click",
            ),
            (
                "contains = \"a\"\nocr = true\nbutton = \"right\"",
                "single left click",
            ),
        ] {
            let e = desk(&format!("[[step]]\ndo = \"click_at\"\n{step}\n")).unwrap_err();
            assert!(e.contains(word), "{step}: {e}");
        }
        assert!(s.steps[0].label.contains("right click at 10,20"));
        for (step, word) in [
            ("x = 1", "both x and y"),
            ("x = 1\ny = 2\npoint = \"empty\"", "one of them"),
            ("point = \"corner\"", "empty"),
            ("", "needs x and y"),
            ("x = 1\ny = 2\nbutton = \"fourth\"", "left | middle | right"),
            ("x = 1\ny = 2\nnear = [1, 2]", "near is for"),
            ("x = -1\ny = 2", ">= 0"),
            ("x = 1\ny = 2\nonly = \"live\"", "stand only"),
        ] {
            let e = desk(&format!("[[step]]\ndo = \"click_at\"\n{step}\n")).unwrap_err();
            assert!(e.contains(word), "{step}: {e}");
        }
        // The empty spot of the desktop needs a desktop.
        let e =
            parse("name = \"x\"\n[[step]]\ndo = \"click_at\"\npoint = \"empty\"\n").unwrap_err();
        assert!(e.contains("desktop stand"), "{e}");
        // Click fields elsewhere.
        let e = desk("[[step]]\ndo = \"shot\"\nbutton = \"left\"\n").unwrap_err();
        assert!(e.contains("only for click_at"), "{e}");
    }

    #[test]
    fn changed_and_log_refer_to_an_earlier_remember() {
        let s = desk(
            "[[step]]\ndo = \"remember\"\nmark = \"a\"\narea = { x = 600, y = 300, w = 400, h = 200 }\n\
             [[step]]\ndo = \"click_at\"\nx = 800\ny = 400\n\
             [[step]]\ndo = \"changed\"\nmark = \"a\"\ntolerance = 0.05\ntimeout = 10\n\
             [[step]]\ndo = \"unchanged\"\nmark = \"a\"\nseconds = 2\n\
             [[step]]\ndo = \"log\"\nlog = \"daemon\"\ncontains = \"pointer button\"\nmark = \"a\"\n",
        )
        .unwrap();
        assert!(matches!(&s.steps[0].action, Action::Remember { area: Some(r), .. } if r.w == 400));
        assert!(!s.steps[0].shot, "remember takes no screenshot");
        match &s.steps[2].action {
            Action::Changed {
                changed: true,
                params,
                ..
            } => assert_eq!(params.tolerance, 0.05),
            a => panic!("{a:?}"),
        }
        assert!(
            matches!(&s.steps[3].action, Action::Changed { changed: false, hold, .. } if *hold == Duration::from_secs(2))
        );
        assert_eq!(
            s.steps[4].action,
            Action::Log {
                log: "daemon".into(),
                contains: vec!["pointer button".into()],
                gone: false,
                since: Some("a".into())
            }
        );
        for (steps, word) in [
            ("[[step]]\ndo = \"changed\"\nmark = \"z\"\n", "no remember step"),
            ("[[step]]\ndo = \"remember\"\nmark = \"a\"\n[[step]]\ndo = \"changed\"\nmark = \"a\"\n", "kept no area"),
            ("[[step]]\ndo = \"remember\"\nmark = \"a\"\n[[step]]\ndo = \"remember\"\nmark = \"a\"\n", "twice"),
            ("[[step]]\ndo = \"remember\"\nmark = \"a\"\narea = { x = 0, y = 0, w = 0, h = 5 }\n", "positive"),
            ("[[step]]\ndo = \"log\"\nlog = \"syslog\"\ncontains = \"x\"\n", "daemon"),
            ("[[step]]\ndo = \"log\"\nlog = \"daemon\"\n", "needs contains"),
            ("[[step]]\ndo = \"log\"\nlog = \"daemon\"\ncontains = \"x\"\nmark = \"q\"\n", "no remember step"),
            ("[[step]]\ndo = \"shot\"\nmark = \"a\"\n", "mark is only"),
            ("[[step]]\ndo = \"shot\"\ntolerance = 0.1\n", "only for compare"),
        ] {
            let e = desk(steps).unwrap_err();
            assert!(e.contains(word), "{steps}: {e}");
        }
        // The daemon's log is a desktop stand's.
        let e = parse("name = \"x\"\n[[step]]\ndo = \"log\"\nlog = \"daemon\"\ncontains = \"x\"\n")
            .unwrap_err();
        assert!(e.contains("desktop stand"), "{e}");
    }

    #[test]
    fn a_desktop_with_a_web_page_of_the_wallpaper_host() {
        let d = "name = \"d\"\n[stand]\ndesktop = \"mate\"\n";
        let s = parse(&format!(
            "{d}web_page = \"~/page/index.html\"\n\
             [[step]]\ndo = \"remember\"\nmark = \"a\"\narea = {{ x = 0, y = 0, w = 10, h = 10 }}\n\
             [[step]]\ndo = \"log\"\nlog = \"host\"\ncontains = \"CLICKS\"\nmark = \"a\"\n"
        ))
        .unwrap();
        assert_eq!(s.stand.web_page.as_deref(), Some("~/page/index.html"));
        let step = "[[step]]\ndo = \"key\"\nkey = \"Escape\"\n";
        for (extra, word) in [
            ("web_page = \"/abs/index.html\"\n", "~/ path"),
            (
                "web_page = \"~/i.html\"\nwallpaper = \"1\"\n",
                "no wallpaper",
            ),
            ("web_page = \"~/i.html\"\nwindow = true\n", "no wallpaper"),
        ] {
            let e = parse(&format!("{d}{extra}{step}")).unwrap_err();
            assert!(e.contains(word), "{extra}: {e}");
        }
        // Only a desktop stand has a wallpaper host and its log.
        let e = parse(&format!(
            "name = \"x\"\n[stand]\nweb_page = \"~/i.html\"\n{step}"
        ))
        .unwrap_err();
        assert!(e.contains("desktop stand"), "{e}");
        let e = parse("name = \"x\"\n[[step]]\ndo = \"log\"\nlog = \"host\"\ncontains = \"x\"\n")
            .unwrap_err();
        assert!(e.contains("desktop stand"), "{e}");
    }

    #[test]
    fn a_desktop_with_the_rexon_window_picks_its_own_wallpaper() {
        let w = "name = \"d\"\n[stand]\ndesktop = \"mate\"\nwindow = true\ndisplay_client = \"packaged\"\n";
        let s = parse(&format!(
            "{w}[[stand.file]]\npath = \"~/Pictures/Wallpapers/a.png\"\nfrom = \"tools/robot-scenarios/media/a.png\"\n\
             [[step]]\ndo = \"minimize\"\n\
             [[step]]\ndo = \"restore\"\n\
             [[step]]\ndo = \"color\"\narea = {{ x = 10, y = 20, w = 30, h = 40 }}\ncolor = \"#D02090\"\nshare = 0.5\npixel_threshold = 30\n"
        ))
        .unwrap();
        assert!(s.stand.window);
        assert_eq!(s.steps[0].action, Action::Minimize { restore: false });
        assert_eq!(s.steps[1].action, Action::Minimize { restore: true });
        assert_eq!(
            s.steps[2].action,
            Action::Color {
                area: crate::visual_compare::Rect {
                    x: 10,
                    y: 20,
                    w: 30,
                    h: 40
                },
                rgb: [0xd0, 0x20, 0x90],
                threshold: 30,
                share: 0.5,
                absent: false
            }
        );
        assert!(s.steps.iter().all(|st| st.only == Only::Stand));
        assert!(s.steps[2].label.contains("#d02090"), "{}", s.steps[2].label);
        // The from path becomes the tree's.
        let mut stand = s.stand.clone();
        let tree = std::env::temp_dir().join(format!("rexon-from-{}", std::process::id()));
        std::fs::create_dir_all(tree.join("tools/robot-scenarios")).unwrap();
        resolve_stand_files(&tree.join("tools/robot-scenarios/x.toml"), &mut stand);
        assert_eq!(
            stand.files[0].from.as_deref(),
            Some(
                tree.join("tools/robot-scenarios/media/a.png")
                    .to_str()
                    .unwrap()
            )
        );
        let _ = std::fs::remove_dir_all(&tree);
        for (text, word) in [
            // The stand applies nothing when Rexon picks the wallpaper.
            ("name = \"d\"\n[stand]\ndesktop = \"mate\"\nwindow = true\nwallpaper = \"1\"\n[[step]]\ndo = \"shot\"\n", "picked in "),
            ("name = \"d\"\n[stand]\nwindow = true\n[[step]]\ndo = \"shot\"\n", "desktop stand"),
            (&format!("{DESK}[[step]]\ndo = \"minimize\"\n"), "window = true"),
            (&format!("{DESK}[[step]]\ndo = \"restore\"\n"), "window = true"),
            ("name = \"d\"\n[[step]]\ndo = \"color\"\narea = { x = 0, y = 0, w = 1, h = 1 }\ncolor = \"#000000\"\n", "desktop stand"),
            (&format!("{w}[[step]]\ndo = \"color\"\ncolor = \"#000000\"\n"), "needs area"),
            (&format!("{w}[[step]]\ndo = \"color\"\narea = {{ x = 0, y = 0, w = 1, h = 1 }}\ncolor = \"red\"\n"), "#rrggbb"),
            (&format!("{w}[[step]]\ndo = \"color\"\narea = {{ x = 0, y = 0, w = 1, h = 1 }}\ncolor = \"#000000\"\nshare = 0\n"), "share"),
            (&format!("{w}[[step]]\ndo = \"shot\"\ncolor = \"#000000\"\n"), "only for color"),
            (&format!("{w}[[stand.file]]\npath = \"~/a\"\ntext = \"x\"\nfrom = \"a\"\n[[step]]\ndo = \"shot\"\n"), "not both"),
            (&format!("{w}[[stand.file]]\npath = \"~/a\"\nfrom = \"../a\"\n[[step]]\ndo = \"shot\"\n"), "plain path"),
        ] {
            let e = parse(text).unwrap_err();
            assert!(e.contains(word), "{text}: {e}");
        }
        assert_eq!(parse_rgb("#20c040"), Some([0x20, 0xc0, 0x40]));
        assert_eq!(parse_rgb("20c040"), None);
        assert_eq!(parse_rgb("#20c04"), None);
    }

    #[test]
    fn a_skipped_scenario_does_not_fail_all() {
        let r = |name: &str, code: i32| (name.to_string(), code, format!("{name}/report.txt"));
        let (text, code) = all_summary(&[r("a", 0), r("desk", SKIPPED_CODE)]);
        assert_eq!(code, 0);
        assert!(
            text.contains("SKIPPED")
                && text.contains("skipped (this machine lacks their stand): 1"),
            "{text}"
        );
        assert_eq!(all_summary(&[r("a", 3), r("desk", SKIPPED_CODE)]).1, 3);
    }

    #[test]
    fn all_scenarios_skipped_is_not_a_pass() {
        let r = |name: &str, code: i32| (name.to_string(), code, format!("{name}/report.txt"));
        let (text, code) = all_summary(&[r("uwsm", SKIPPED_CODE), r("dex", SKIPPED_CODE)]);
        assert_eq!(code, SKIPPED_CODE, "{text}");
        assert!(text.contains("passed: 0 of 2"), "{text}");
        assert_eq!(all_summary(&[r("uwsm", SKIPPED_CODE)]).1, SKIPPED_CODE);
        // One that ran decides as before.
        assert_eq!(all_summary(&[r("a", 0), r("uwsm", SKIPPED_CODE)]).1, 0);
        assert_eq!(all_summary(&[r("a", 1), r("uwsm", SKIPPED_CODE)]).1, 1);
    }

    #[test]
    fn stand_fakes_are_checked() {
        let base = "name = \"x\"\n[[step]]\ndo = \"shot\"\n";
        let with = |stand: &str| parse(&format!("{base}{stand}"));
        let ok = with(
            "[stand]\nexpect_blocked = true\n[[stand.command]]\nname = \"pacman\"\ntext = \"#!/bin/sh\"\n\
             [[stand.privileged]]\ncontains = \"rexon_install_\"\noutput = \"a\"\n",
        )
        .unwrap();
        assert_eq!(ok.stand.commands[0].name, "pacman");
        assert_eq!(ok.stand.privileged[0].exit, 0);
        for bad in [
            "[[stand.command]]\nname = \"pkexec\"\ntext = \"#!/bin/sh\"\n",
            "[[stand.command]]\nname = \"../x\"\ntext = \"#!/bin/sh\"\n",
            "[[stand.command]]\nname = \"pacman\"\ntext = \"echo\"\n",
            // An answer of a blocked command needs expect_blocked.
            "[[stand.privileged]]\ncontains = \"x\"\n",
            "[stand]\nexpect_blocked = true\n[[stand.privileged]]\ncontains = \"a'b\"\n",
            "[stand]\nexpect_blocked = true\n[[stand.privileged]]\ncontains = \"x\"\nexit = 300\n",
        ] {
            assert!(with(bad).is_err(), "{bad}");
        }
        // The application's own programs are never replaced.
        let own = parse(&format!(
            "{base}[[stand.command]]\nname = \"rexon-de-helper\"\ntext = \"#!/bin/sh\"\n"
        ))
        .unwrap();
        let e = check_stand_fakes_of(&own.stand, Some("rexon"), "Rexon").unwrap_err();
        assert!(e.contains("Rexon's own"), "{e}");
        assert!(check_stand_fakes_of(&own.stand, None, "x").is_ok());
    }

    #[test]
    fn the_blocked_stub_answers_only_what_it_is_told_and_runs_nothing() {
        let dir = std::env::temp_dir().join(format!("rexon-stub-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = |n: &str| dir.join(n).to_string_lossy().into_owned();
        let reply = p("reply.txt");
        std::fs::write(&reply, "warning: a-1 is up to date -- skipping\n").unwrap();
        let stub = p("stub");
        std::fs::write(
            &stub,
            blocked_stub_script(
                &p("blocked.log"),
                &[("rexon_install_".into(), reply.clone(), 0)],
            ),
        )
        .unwrap();
        let log = p("rexon_install_1.log");
        std::fs::write(&log, "").unwrap();
        let marker = p("ran");
        // The legacy wrapper: the log named three times inside a script, and a
        // command that would leave a marker if the stub ran it.
        let script =
            format!("touch {marker}; > {log}\n( pacman -S x ) >> {log} 2>&1\necho >> {log}");
        let run = |args: &[&str]| {
            std::process::Command::new("sh")
                .arg(&stub)
                .args(args)
                .output()
                .unwrap()
        };
        let out = run(&["/bin/bash", "-c", &script, "rexon-install"]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "warning: a-1 is up to date -- skipping\n"
        );
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "warning: a-1 is up to date -- skipping\n"
        );
        assert!(
            !std::path::Path::new(&marker).exists(),
            "the stub ran its arguments"
        );
        // Anything else stays blocked.
        let out = run(&["systemctl", "enable", "sddm"]);
        assert_eq!(out.status.code(), Some(126));
        let calls = std::fs::read_to_string(p("blocked.log")).unwrap();
        assert_eq!(calls.matches(stub.as_str()).count(), 2, "{calls}");
        // Without answers: the old stub.
        assert!(!blocked_stub_script("/l", &[]).contains("reply"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stand_command_refuses_to_call_itself() {
        let dir = std::env::temp_dir().join(format!("rexon-guard-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // The script calls itself by name: the guard stops the second level.
        let real = dir.join("real");
        crate::test_support::write_script(&real, "#!/bin/sh\necho level\nfakecmd \"$@\"\n");
        let guard = dir.join("fakecmd");
        crate::test_support::write_script(
            &guard,
            &stand_command_guard("fakecmd", &real.to_string_lossy()),
        );
        let out = std::process::Command::new(&guard)
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "level\n");
        assert!(String::from_utf8_lossy(&out.stderr).contains("called itself"));
        assert_eq!(out.status.code(), Some(125));
        let _ = std::fs::remove_dir_all(&dir);
    }
    // i18n-exempt-end
}

#[cfg(test)]
mod home_path_tests {
    use super::*;

    #[test]
    fn a_spelled_out_home_path_is_found() {
        let h = "/tmp/brighella-7/home";
        assert_eq!(
            home_path_in("Найден: /tmp/brighella-7/home/.local/share/Steam", h).as_deref(),
            Some("/tmp/brighella-7/home/.local/share/Steam")
        );
        assert_eq!(
            home_path_in("in /tmp/brighella-7/home.", h).as_deref(),
            Some("/tmp/brighella-7/home")
        );
        // Any /home/<name> counts: it is the same mistake on another machine.
        assert_eq!(
            home_path_in("Путь установки: /home/alexander/.local/share/fonts", h).as_deref(),
            Some("/home/alexander/.local/share/fonts")
        );
        assert_eq!(
            home_path_in("“/home/u”", "/home/u").as_deref(),
            Some("/home/u")
        );
    }

    #[test]
    fn tilde_paths_and_neighbours_pass() {
        let h = "/home/u";
        for ok in [
            "Найден: ~/.local/share/Steam",
            "Путь установки: ~/.local/share/fonts",
            "/usr/share/fonts",
            "/srv/home/u/x",
            "file:///home/u/x.png",
            "the folder /home/ of the system",
            "",
        ] {
            assert_eq!(home_path_in(ok, h), None, "{ok}");
        }
        // A neighbour of the stand HOME is not its home.
        assert_eq!(home_path_in("/tmp/b/homeX/a", "/tmp/b/home"), None);
    }

    #[test]
    fn findings_are_listed_once() {
        let texts = vec![
            "~/.fonts".to_string(),
            "/home/u/a".to_string(),
            "/home/u/a".to_string(),
            "x /home/v/b y".to_string(),
        ];
        let f = find_home_paths(&texts, "/home/u");
        assert_eq!(f.len(), 2);
        assert_eq!((f[0].at, f[0].path.as_str()), (1, "/home/u/a"));
        assert_eq!(f[1].path, "/home/v/b");
    }

    #[test]
    fn the_step_reads_the_whole_window() {
        let s = parse("name = \"x\"\n[[step]]\ndo = \"home_paths\"\n").unwrap();
        assert!(matches!(
            s.steps[0].action,
            Action::HomePaths {
                window: WindowSel::Main
            }
        ));
        assert!(parse("name = \"x\"\n[[step]]\ndo = \"home_paths\"\nname = \"Steam\"\n").is_err());
    }
}

#[cfg(test)]
mod beside_tests {
    use super::*;

    #[test]
    fn side_by_side_or_not() {
        // A picture at 1219…1819 right of a text column at 226…1026.
        assert_eq!(Beside::check(true, (1219, 600), (226, 800), "text"), None);
        // The same picture above the text, centred over it: not beside.
        let bad = Beside::check(true, (765, 600), (226, 1658), "text").unwrap();
        assert!(bad.contains("right of \"text\""), "{bad}");
        assert_eq!(Beside::check(false, (226, 800), (1219, 600), "pic"), None);
        assert!(Beside::check(false, (226, 1658), (765, 600), "pic").is_some());
    }

    #[test]
    fn right_of_is_read_for_assert_only() {
        let s =
            parse("name = \"x\"\n[[step]]\ndo = \"assert\"\nname = \"Pic\"\nright_of = \"Text\"\n")
                .unwrap();
        let Action::Assert { beside, .. } = &s.steps[0].action else {
            panic!("an assert")
        };
        assert_eq!(beside.right_of.as_deref(), Some("Text"));
        assert!(parse(
            "name = \"x\"\n[[step]]\ndo = \"wait\"\nname = \"Pic\"\nright_of = \"Text\"\n"
        )
        .is_err());
        assert!(parse("name = \"x\"\n[[step]]\ndo = \"assert\"\nname = \"Pic\"\ngone = true\nleft_of = \"Text\"\n").is_err());
    }
}

#[cfg(test)]
mod stand_system_tests {
    use super::*;

    const STEP: &str = "\n[[step]]\ndo = \"note\"\nmessage = \"x\"\n";

    fn stand(body: &str) -> Result<Scenario, String> {
        parse(&format!("name = \"t\"\n[stand]\n{body}{STEP}"))
    }

    #[test]
    fn window_kind_names_appimage_or_package() {
        assert_eq!(WindowKind::named("appimage"), Some(WindowKind::AppImage));
        assert_eq!(WindowKind::named("package"), Some(WindowKind::Package));
        assert!(stand("window_kind = \"appimage\"\n").is_ok());
        let e = stand("window_kind = \"snap\"\n").unwrap_err();
        assert!(e.contains("window_kind"), "{e}");
    }

    #[test]
    fn a_vm_stand_with_its_delivery() {
        let s = stand(
            "vm = \"lmde\"\ndistro = \"lmde\"\n[stand.deliver]\nappimage = \"~/out/*.AppImage\"\ncollect = [\"~/.cache/rexon\"]\n",
        )
        .unwrap();
        assert_eq!(s.stand.vm.as_deref(), Some("lmde"));
        let d = s.stand.deliver.unwrap();
        assert_eq!(d.appimage.as_deref(), Some("~/out/*.AppImage"));
        let e = stand("[stand.deliver]\nappimage = \"x.AppImage\"\n").unwrap_err();
        assert!(e.contains("without [stand] vm"), "{e}");
        assert!(stand("vm = \"../x\"\n").is_err());
        assert!(stand("vm = \"lmde\"\n[stand.deliver]\nimage = \"x\"\n").is_err());
    }

    #[test]
    fn vm_only_needs_its_machine() {
        let s = stand("vm = \"aeon\"\nvm_only = true\n").unwrap();
        assert!(s.stand.vm_only);
        assert!(!stand("vm = \"aeon\"\n").unwrap().stand.vm_only);
        let e = stand("vm_only = true\n").unwrap_err();
        assert!(e.contains("vm_only without [stand] vm"), "{e}");
    }

    #[test]
    fn a_known_distro_gives_its_os_release() {
        let s = stand("distro = \"lmde\"\n").unwrap();
        let text = s.stand.os_release_text().unwrap();
        assert!(text.contains("ID=linuxmint") && text.contains("ID_LIKE=debian"));
        assert!(s.stand.changes_system());
        let e = stand("distro = \"gentoo\"\n").unwrap_err();
        assert!(e.contains("debian") && e.contains("fedora"), "{e}");
        assert!(!stand("").unwrap().stand.changes_system());
    }

    #[test]
    fn an_own_os_release_needs_an_id_and_excludes_distro() {
        let s = stand("os_release = \"ID=void\\nNAME=Void\\n\"\n").unwrap();
        assert_eq!(s.stand.os_release_text().unwrap(), "ID=void\nNAME=Void\n");
        assert!(stand("os_release = \"NAME=Void\\n\"\n")
            .unwrap_err()
            .contains("ID="));
        assert!(stand("distro = \"debian\"\nos_release = \"ID=x\\n\"\n")
            .unwrap_err()
            .contains("not both"));
    }

    #[test]
    fn system_files_are_plain_system_paths_once_each() {
        let ok = "[[stand.system_file]]\npath = \"/etc/debian_version\"\ntext = \"12.8\"\n";
        assert_eq!(stand(ok).unwrap().stand.system_files.len(), 1);
        for (bad, why) in [
            ("/tmp/x", "under"),
            ("etc/x", "absolute"),
            ("/etc/../x", "plain"),
        ] {
            let e = stand(&format!("[[stand.system_file]]\npath = \"{bad}\"\n")).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
        let twice = format!("{ok}{ok}");
        assert!(stand(&twice).unwrap_err().contains("twice"));
        let clash = "distro = \"debian\"\n[[stand.system_file]]\npath = \"/etc/os-release\"\n";
        assert!(stand(clash).unwrap_err().contains("distro"));
    }

    fn with_steps(stand_body: &str, steps: &str) -> Result<Scenario, String> {
        parse(&format!("name = \"t\"\n[stand]\n{stand_body}{steps}"))
    }

    #[test]
    fn a_session_stand_has_its_own_steps() {
        let stand = "session = \"sway-systemd\"\nsync_args = [\"--autostart-sync\"]\nbeacon = [\"rexon@rexon:tray\"]\nsession_wait = 20\n";
        let steps = "\n[[step]]\ndo = \"starts\"\nprogram = \"rexon\"\nexpect = 1\nhow = \"unit\"\n\
                     \n[[step]]\ndo = \"run\"\nargs = [\"--autostart-check\", \"--notify\"]\nbackground = true\n\
                     \n[[step]]\ndo = \"notification\"\ncontains = \"Autostart of\"\nkey = \"copy\"\n\
                     \n[[step]]\ndo = \"clipboard\"\ncontains = [\"Starts:\"]\n\
                     \n[[step]]\ndo = \"file\"\npath = \"$XDG_CONFIG_HOME/autostart/rexon.desktop\"\nlacks = [\"NotShowIn=sway;\"]\n";
        let s = with_steps(stand, steps).unwrap();
        assert_eq!(s.stand.session.as_deref(), Some("sway-systemd"));
        assert_eq!(
            s.steps[0].action,
            Action::Starts {
                program: "rexon".into(),
                expect: 1,
                how: Some("unit".into())
            }
        );
        assert_eq!(s.steps[0].only, Only::Stand);
        assert!(matches!(
            &s.steps[1].action,
            Action::RunApp {
                background: true,
                expect: None,
                ..
            }
        ));
        assert_eq!(
            s.steps[2].action,
            Action::Notification {
                contains: vec!["Autostart of".into()],
                press: Some("copy".into()),
                button: Vec::new(),
            }
        );
        assert!(
            matches!(&s.steps[4].action, Action::File { lacks, .. } if lacks == &vec!["NotShowIn=sway;".to_string()])
        );

        let e = |st: &str, sp: &str| with_steps(st, sp).unwrap_err();
        assert!(e(
            "",
            "\n[[step]]\ndo = \"starts\"\nprogram = \"rexon\"\nexpect = 1\n"
        )
        .contains("needs a session stand"));
        assert!(e(stand, "\n[[step]]\ndo = \"press\"\nname = \"OK\"\n")
            .contains("needs the application window"));
        assert!(e(
            stand,
            "\n[[step]]\ndo = \"starts\"\nprogram = \"conky\"\nexpect = 1\n"
        )
        .contains("not in [stand] beacon"));
        assert!(e(
            stand,
            "\n[[step]]\ndo = \"starts\"\nprogram = \"rexon\"\nexpect = 1\nhow = \"dbus\"\n"
        )
        .contains("how ="));
        assert!(e(
            "session = \"gnome\"\n",
            "\n[[step]]\ndo = \"sleep\"\nseconds = 1\n"
        )
        .contains("session = \"gnome\""));
        assert!(e(
            "beacon = [\"rexon\"]\n",
            "\n[[step]]\ndo = \"sleep\"\nseconds = 1\n"
        )
        .contains("for a session stand"));
        assert!(e(
            stand,
            "\n[[step]]\ndo = \"run\"\nargs = [\"x\"]\nbackground = true\nexpect = 0\n"
        )
        .contains("background"));
    }

    const LOCK: &str = "expect_blocked = true\n[[stand.hold_lock]]\npath = \"/var/lib/dpkg/lock-frontend\"\nseconds = 20\nafter = \"Install\"\n";
    const PRESS: &str = "\n[[step]]\ndo = \"press\"\nname = \"Install\"\nlabel = \"Install\"\n";

    #[test]
    fn a_held_lock_is_a_system_path_counted_from_a_step_that_exists() {
        let s = with_steps(LOCK, PRESS).unwrap();
        let l = &s.stand.hold_locks[0];
        assert_eq!(l.kind(), crate::stand_system::LockKind::Fcntl);
        assert_eq!((l.seconds, l.after.as_deref()), (20, Some("Install")));
        assert!(s.stand.changes_system());
        let e = with_steps(LOCK, STEP).unwrap_err();
        assert!(e.contains("not the label of a step"), "{e}");
        let bad_kind = LOCK.replace("seconds", "kind = \"posix\"\nseconds");
        assert!(with_steps(&bad_kind, PRESS)
            .unwrap_err()
            .contains("fcntl, flock or file"));
        let zero = LOCK.replace("= 20", "= 0");
        assert!(with_steps(&zero, PRESS).unwrap_err().contains("1…3600"));
        let tmp = LOCK.replace("/var/lib/dpkg/lock-frontend", "/tmp/l");
        assert!(with_steps(&tmp, PRESS).is_err());
        let twice = format!(
            "{LOCK}[[stand.hold_lock]]\npath = \"/var/lib/dpkg/lock-frontend\"\nseconds = 1\n"
        );
        assert!(with_steps(&twice, PRESS).unwrap_err().contains("twice"));
    }

    #[test]
    fn called_reads_the_blocked_calls_after_a_declared_lock() {
        let called = "\n[[step]]\ndo = \"called\"\ncontains = [\"apt-get\", \"conky-all\"]\nafter_lock = \"/var/lib/dpkg/lock-frontend\"\ntimeout = 60\n";
        let s = with_steps(LOCK, &format!("{PRESS}{called}")).unwrap();
        let st = &s.steps[1];
        assert_eq!(st.only, Only::Stand);
        assert!(!st.shot);
        assert!(
            st.label.contains("conky-all") && st.label.contains("released"),
            "{}",
            st.label
        );
        match &st.action {
            Action::Called {
                contains,
                gone,
                after_lock,
            } => {
                assert_eq!(contains.len(), 2);
                assert!(!gone);
                assert_eq!(after_lock.as_deref(), Some("/var/lib/dpkg/lock-frontend"));
            }
            a => panic!("{a:?}"),
        }
        let other = called.replace("/var/lib/dpkg/lock-frontend", "/var/lib/apt/lists/lock");
        assert!(with_steps(LOCK, &format!("{PRESS}{other}"))
            .unwrap_err()
            .contains("not a [[stand.hold_lock]]"));
        let gone = "\n[[step]]\ndo = \"called\"\ncontains = \"yay\"\ngone = true\n";
        assert!(with_steps("", gone).is_ok());
        assert!(with_steps("", "\n[[step]]\ndo = \"called\"\n")
            .unwrap_err()
            .contains("needs contains"));
        let elsewhere = "\n[[step]]\ndo = \"note\"\nmessage = \"x\"\nafter_lock = \"/a/b\"\n";
        assert!(with_steps("", elsewhere)
            .unwrap_err()
            .contains("only for called"));
    }

    #[test]
    fn within_seconds_waits_for_an_element_after_another_step() {
        let w = "\n[[step]]\ndo = \"wait\"\ncontains = \"waiting for\"\nwithin_seconds = 5\n";
        let s = with_steps("", &format!("{PRESS}{w}")).unwrap();
        match &s.steps[1].action {
            Action::Wait { within, .. } => assert_eq!(*within, Some(Duration::from_secs(5))),
            a => panic!("{a:?}"),
        }
        assert!(with_steps("", w).unwrap_err().contains("the first"));
        let gone = w.replace("within_seconds", "gone = true\nwithin_seconds");
        assert!(with_steps("", &format!("{PRESS}{gone}")).is_err());
        let other = "\n[[step]]\ndo = \"note\"\nmessage = \"x\"\nwithin_seconds = 1\n";
        assert!(with_steps("", &format!("{PRESS}{other}"))
            .unwrap_err()
            .contains("only for wait"));
    }

    #[test]
    fn warnings_are_judged_by_a_step_or_at_the_end() {
        let s = with_steps(
            "warnings = \"fail\"\nwarnings_allow = [\"Card.qml:42\"]\n",
            STEP,
        )
        .unwrap();
        assert_eq!(s.stand.warnings.as_deref(), Some("fail"));
        assert!(with_steps("warnings = \"loud\"\n", STEP)
            .unwrap_err()
            .contains("fail or report"));
        assert!(with_steps("warnings_allow = [\"x\"]\n", STEP)
            .unwrap_err()
            .contains("without warnings"));
        let step = "\n[[step]]\ndo = \"remember\"\nmark = \"a\"\n\n[[step]]\ndo = \"no_warnings\"\nmark = \"a\"\nexcept = [\"Binding loop detected for property \\\"implicitWidth\\\"\"]\n";
        let s = with_steps("", step).unwrap();
        let st = &s.steps[1];
        assert_eq!(st.only, Only::Stand);
        assert!(!st.shot);
        match &st.action {
            Action::NoWarnings { allow, since } => {
                assert_eq!(allow.len(), 1);
                assert_eq!(since.as_deref(), Some("a"));
            }
            a => panic!("{a:?}"),
        }
        let no_mark = "\n[[step]]\ndo = \"no_warnings\"\nmark = \"zz\"\n";
        assert!(with_steps("", no_mark).unwrap_err().contains("no remember"));
        let named = "\n[[step]]\ndo = \"no_warnings\"\nname = \"x\"\n";
        assert!(with_steps("", named).is_err());
    }

    #[test]
    fn relaunch_takes_a_language_and_keeps_the_profile_by_default() {
        let step = "\n[[step]]\ndo = \"relaunch\"\nlanguage = \"en\"\n";
        let s = with_steps("", step).unwrap();
        assert_eq!(s.steps[0].only, Only::Stand);
        assert_eq!(
            s.steps[0].label,
            "start the window again in en, same profile"
        );
        assert_eq!(
            s.steps[0].action,
            Action::Relaunch {
                language: Some("en".into()),
                keep_profile: true
            }
        );
        let fresh = "\n[[step]]\ndo = \"relaunch\"\nkeep_profile = false\n";
        assert!(matches!(
            with_steps("", fresh).unwrap().steps[0].action,
            Action::Relaunch {
                language: None,
                keep_profile: false
            }
        ));
        let bad = "\n[[step]]\ndo = \"relaunch\"\nlanguage = \"en; rm\"\n";
        assert!(with_steps("", bad).unwrap_err().contains("language code"));
        let live = "\n[[step]]\ndo = \"relaunch\"\nonly = \"live\"\n";
        assert!(with_steps("", live).is_err());
        let elsewhere = "\n[[step]]\ndo = \"note\"\nmessage = \"x\"\nlanguage = \"en\"\n";
        assert!(with_steps("", elsewhere)
            .unwrap_err()
            .contains("only for relaunch"));
    }

    #[test]
    fn the_tray_step_needs_a_tray_and_one_of_menu_or_names() {
        let step =
            "\n[[step]]\ndo = \"tray\"\nname = \"Rexon\"\nmenu = [\"Sections\", \"Steam\"]\n";
        let s = with_steps("tray = true\n", step).unwrap();
        assert_eq!(s.steps[0].only, Only::Stand);
        assert_eq!(
            s.steps[0].label,
            "the tray icon \"Rexon\": menu → Sections → Steam"
        );
        match &s.steps[0].action {
            Action::Tray { item, menu, names } => {
                assert_eq!(item, &vec!["Rexon".to_string()]);
                assert_eq!(menu.len(), 2);
                assert!(names.is_empty());
            }
            a => panic!("{a:?}"),
        }
        assert!(with_steps("", step)
            .unwrap_err()
            .contains("[stand] tray = true"));
        let both = "\n[[step]]\ndo = \"tray\"\nmenu = \"Quit\"\nnames = [\"Quit\"]\n";
        assert!(with_steps("tray = true\n", both)
            .unwrap_err()
            .contains("one of them"));
        let bare = "\n[[step]]\ndo = \"tray\"\n";
        assert_eq!(
            with_steps("tray = true\n", bare).unwrap().steps[0].label,
            "the tray icon: activate"
        );
        let elsewhere = "\n[[step]]\ndo = \"note\"\nmessage = \"x\"\nmenu = \"Quit\"\n";
        assert!(with_steps("", elsewhere)
            .unwrap_err()
            .contains("only for tray"));
    }

    #[test]
    fn file_and_desktop_entry_take_a_path() {
        let f = "\n[[step]]\ndo = \"file\"\npath = \"~/.local/share/applications/rexon*.desktop\"\ncontains = \"Exec=\"\n";
        let s = with_steps("", f).unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::File {
                path: "~/.local/share/applications/rexon*.desktop".into(),
                contains: vec!["Exec=".into()],
                gone: false,
                min_count: None,
                lacks: vec![]
            }
        );
        assert_eq!(s.steps[0].only, Only::Both);
        let gone = "\n[[step]]\ndo = \"file\"\npath = \"/usr/share/applications/rexon.desktop\"\ngone = true\n";
        assert_eq!(
            with_steps("", gone).unwrap().steps[0].label,
            "no file /usr/share/applications/rexon.desktop"
        );
        for bad in ["~/a/*/b", "rel/x", "/a/../b", "$HOME/x"] {
            let t = format!("\n[[step]]\ndo = \"file\"\npath = \"{bad}\"\n");
            assert!(with_steps("", &t).is_err(), "{bad}");
        }
        let both = "\n[[step]]\ndo = \"file\"\npath = \"~/x\"\ngone = true\ncontains = \"y\"\n";
        assert!(with_steps("", both).is_err());
        let de = "\n[[step]]\ndo = \"desktop_entry\"\npath = \"$XDG_DATA_HOME/applications/rexon.desktop\"\nlanguage = \"ru\"\n";
        match &with_steps("", de).unwrap().steps[0].action {
            Action::DesktopEntry { keys, language, .. } => {
                assert_eq!(keys, &["Name", "Comment", "Exec"]);
                assert_eq!(language.as_deref(), Some("ru"));
            }
            a => panic!("{a:?}"),
        }
        let ex =
            "\n[[step]]\ndo = \"desktop_entry\"\npath = \"~/x.desktop\"\nexcept = [\"NotShowIn\"]\n";
        match &with_steps("", ex).unwrap().steps[0].action {
            Action::DesktopEntry { except, .. } => assert_eq!(except, &["NotShowIn"]),
            a => panic!("{a:?}"),
        }
        let stray = "\n[[step]]\ndo = \"note\"\nmessage = \"x\"\npath = \"~/x\"\n";
        assert!(with_steps("", stray).unwrap_err().contains("only for file"));
    }

    #[test]
    fn a_mixed_script_name_is_whole_word_by_word() {
        assert!(mixed_script("Шпалери HD"));
        assert!(mixed_script("GTK-теми"));
        assert!(!mixed_script("Шпалери"));
        assert!(!mixed_script("HD Wallpapers"));
        let reads = |r: &[&str]| r.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(whole_by_words(
            "Шпалери HD",
            &reads(&["Ш Шпалери НО", "Ш Wnanepu HD"])
        ));
        assert!(whole_by_words(
            "GTK-теми",
            &reads(&["® сткК-теми", "Ф GTK-Temmn"])
        ));
        assert!(whole_by_words(
            "GTK-теми",
            &reads(&["Ф GTK-Ttemmn", "Ф GTK-Ttemmn", "Ф СстТкК-теми"])
        ));
        // The tail is gone in every read: cut.
        assert!(!whole_by_words(
            "Шпалери HD",
            &reads(&["Ш Шпалери", "Ш Wnanepu"])
        ));
        assert!(!whole_by_words(
            "Шпалери HD",
            &reads(&["Шпалери H…", "Wnanepu H…"])
        ));
    }

    #[test]
    fn a_word_other_languages_share_does_not_make_a_phrase_english() {
        assert_eq!(
            looks_untranslated("Video abspielen: Der Reiter „Desktops“ in Bewegung"),
            None
        );
        assert_eq!(
            looks_untranslated("Riproduci il video: la scheda Steam in movimento"),
            None
        );
        assert!(looks_untranslated("Play the video in the Desktops tab").is_some());
        assert!(looks_untranslated("Enable audio for this wallpaper").is_some());
    }

    #[test]
    fn page_texts_read_what_a_reader_reads() {
        let html = r#"<html><head><title>Rexon &mdash; themes</title>
<meta name="description" content="Download Rexon">
<style>.a{content:"Install now"}</style><script>let x = "Click here";</script></head>
<body><a href="/x" title="Open the page">Скачать</a> <img alt="Main window" src="a.png">
<pre><code>sudo pacman -U rexon.pkg</code></pre><!-- Hidden note -->
<p>Star &laquo;Rexon&raquo;&nbsp;on GitHub</p></body></html>"#;
        let t = page_texts(html);
        assert!(t.contains(&"Rexon — themes".to_string()), "{t:?}");
        assert!(t.contains(&"Download Rexon".to_string()));
        assert!(t.contains(&"Open the page".to_string()));
        assert!(t.contains(&"Main window".to_string()));
        assert!(t.contains(&"Star «Rexon» on GitHub".to_string()));
        assert!(t.contains(&"Скачать".to_string()));
        for never in ["Install now", "Click here", "sudo", "Hidden note"] {
            assert!(!t.iter().any(|x| x.contains(never)), "{never}: {t:?}");
        }
    }

    #[test]
    fn fetch_and_stand_run_are_window_free_steps() {
        let f = "\n[[step]]\ndo = \"fetch\"\nurl = \"https://example.org/ru/\"\ncontains = \"v0.1.4\"\nlacks = [\"v0.1.3\"]\nuntranslated = true\nallow_english = [\"Rexon\"]\n";
        let s = with_steps("", f).unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::Fetch {
                url: "https://example.org/ru/".into(),
                contains: vec!["v0.1.4".into()],
                lacks: vec!["v0.1.3".into()],
                untranslated: true,
                allow: vec!["Rexon".into()],
            }
        );
        assert!(with_steps("", "\n[[step]]\ndo = \"fetch\"\nurl = \"ftp://x\"\n").is_err());
        assert!(with_steps(
            "",
            "\n[[step]]\ndo = \"fetch\"\nurl = \"https://x\"\nallow_english = [\"A\"]\n"
        )
        .unwrap_err()
        .contains("untranslated = true"));
        assert!(with_steps(
            "",
            "\n[[step]]\ndo = \"note\"\nmessage = \"m\"\nurl = \"https://x\"\n"
        )
        .unwrap_err()
        .contains("only for fetch"));
        let r = "\n[[step]]\ndo = \"stand_run\"\ncommand = \"xdg-mime query default x\"\ncontains = \"rexon\"\nlacks = [\"none\"]\n";
        let s = with_steps("", r).unwrap();
        assert_eq!(s.steps[0].label, "on the stand: xdg-mime query default x");
        assert!(with_steps("vm = \"lmde\"\n", r)
            .unwrap_err()
            .contains("guest_run"));
        assert!(with_steps(
            "",
            "\n[[step]]\ndo = \"stand_run\"\ncommand = \"x\"\nname = \"A\"\n"
        )
        .is_err());
    }

    #[test]
    fn window_shot_pictures_one_window_by_its_class() {
        let step = "\n[[step]]\ndo = \"window_shot\"\nx_class = \"waywallen\"\nname = \"03-settings\"\ncontains = [\"Settings\"]\nlacks = [\"Error\"]\nocr_lang = \"eng+rus\"\n";
        let s = with_steps("x_class = \"waywallen\"\n", step).unwrap();
        let Action::WindowShot {
            class,
            name,
            contains,
            lacks,
            ocr_lang,
        } = &s.steps[0].action
        else {
            panic!("{:?}", s.steps[0].action);
        };
        assert_eq!(class, "waywallen");
        assert_eq!(name.as_deref(), Some("03-settings"));
        assert_eq!(contains, &["Settings".to_string()]);
        assert_eq!(lacks, &["Error".to_string()]);
        assert_eq!(ocr_lang.as_deref(), Some("eng+rus"));
        assert_eq!(s.steps[0].only, Only::Stand);
        assert_eq!(
            window_shot_stem(3, "x", Some("03-settings")).as_deref(),
            Some("03-settings")
        );
        assert_eq!(
            window_shot_stem(4, "Settings page", None).as_deref(),
            Some("04-settings-page-window")
        );
        assert_eq!(window_shot_stem(1, "x", Some("--")), None);
        // A plain stand with the accessibility tree takes it too; a picture
        // alone needs no text.
        let bare = "\n[[step]]\ndo = \"window_shot\"\nx_class = \"xterm\"\n";
        let s = with_steps("", bare).unwrap();
        assert!(matches!(
            &s.steps[0].action,
            Action::WindowShot { name: None, contains, .. } if contains.is_empty()
        ));
        let bad = |stand: &str, step: &str| with_steps(stand, step).unwrap_err();
        assert!(bad("", "\n[[step]]\ndo = \"window_shot\"\n").contains("needs x_class"));
        assert!(bad(
            "",
            "\n[[step]]\ndo = \"window_shot\"\nx_class = \"w\"\nname = [\"a\", \"b\"]\n"
        )
        .contains("one name"));
        assert!(bad(
            "",
            "\n[[step]]\ndo = \"window_shot\"\nx_class = \"w\"\nocr_lang = \"eng rus\"\n"
        )
        .contains("ocr_lang"));
        assert!(bad(
            "",
            "\n[[step]]\ndo = \"window_shot\"\nx_class = \"w\"\ncontains = [\"\"]\n"
        )
        .contains("empty entry"));
        assert!(bad("vm = \"lmde\"\n", bare).contains("not with vm or session"));
        assert!(bad(
            "",
            "\n[[step]]\ndo = \"window_shot\"\nx_class = \"w\"\nonly = \"live\"\n"
        )
        .contains("stand only"));
        assert!(bad(
            "",
            "\n[[step]]\ndo = \"stand_run\"\ncommand = \"true\"\nocr_lang = \"eng\"\n"
        )
        .contains("ocr_lang is only for window_shot"));
    }

    fn read(text: &str, conf: f32) -> OcrLine {
        OcrLine {
            text: text.into(),
            x: 0,
            y: 0,
            w: 10,
            h: 10,
            conf,
        }
    }

    #[test]
    fn window_text_is_judged_by_that_window_alone() {
        let lines = [
            read("Waywallen", 95.0),
            read("General  settings of", 91.0),
            read("the daemon", 88.0),
            read("Errorr", 20.0),
        ];
        let want = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Case and runs of spaces do not count; a phrase may span lines.
        let ok = judge_window_text(&lines, &want(&["general settings", "of the daemon"]), &[]);
        assert!(ok.as_ref().unwrap().contains("3 line(s) read"), "{ok:?}");
        // A line below the confidence floor is no text of the window.
        assert!(judge_window_text(&lines, &[], &want(&["Errorr"])).is_ok());
        assert_eq!(
            window_text(&lines),
            "Waywallen\nGeneral  settings of\nthe daemon\n"
        );
        let miss = judge_window_text(&lines, &want(&["Settings", "Discover"]), &[]).unwrap_err();
        assert!(miss.contains("not there: [\"Discover\"]"), "{miss}");
        let found = judge_window_text(&lines, &[], &want(&["DAEMON"])).unwrap_err();
        assert!(found.contains("must not be"), "{found}");
        // Nothing read: red, whatever the lists say.
        assert!(judge_window_text(&[], &[], &[])
            .unwrap_err()
            .contains("no text read"));
        assert!(judge_window_text(&[read("~~", 10.0)], &[], &want(&["x"])).is_err());
    }

    #[test]
    fn stand_run_fills_app_and_the_folders_as_shell_words() {
        let d = StandDirs {
            home: "/p/home".into(),
            config: "/p/config/".into(),
            data: "/p/data".into(),
            cache: "/p/cache".into(),
            state: "/p/state".into(),
        };
        assert_eq!(
            d.fill_shell("{app} --page settings", Some("/build/waywallen")),
            "/build/waywallen --page settings"
        );
        assert_eq!(
            d.fill_shell("ls {config}/x && {app}", Some("/my apps/it's")),
            "ls /p/config/x && '/my apps/it'\\''s'"
        );
        // No binary (live): {app} stays for the step to refuse.
        assert_eq!(d.fill_shell("{app} {home}", None), "{app} /p/home");
        // The session stand's argv fill: no quotes.
        assert_eq!(d.fill("{app}:{data}", "/a b"), "/a b:/p/data");
        assert_eq!(d.expand("{app} {cache}"), "{app} /p/cache");
    }

    #[test]
    fn stand_run_quotes_a_placeholder_for_the_quotes_it_stands_in() {
        let d = StandDirs {
            home: "/p/my home".into(),
            config: "/p/it's".into(),
            data: "/p/$x \"q\" `b` \\".into(),
            cache: "/p/cache".into(),
            state: "/p/state".into(),
        };
        let app = Some("/my apps/it's");
        // In the command's double quotes: escaped for them, no quotes of ours.
        assert_eq!(
            d.fill_shell("cat \"{home}/a file\"", app),
            "cat \"/p/my home/a file\""
        );
        assert_eq!(
            d.fill_shell("echo \"{data}\"", app),
            "echo \"/p/\\$x \\\"q\\\" \\`b\\` \\\\\""
        );
        // In its single quotes: a quote in the value closes, escapes, reopens.
        assert_eq!(d.fill_shell("'{app}' -v", app), "'/my apps/it'\\''s' -v");
        // Bare after quoted parts, an escaped quote opening nothing.
        assert_eq!(
            d.fill_shell("echo \\\" 'x' \"y\" {home}", app),
            "echo \\\" 'x' \"y\" '/p/my home'"
        );
        // The shell itself reads each back as the value, whatever the quotes.
        let echo = |cmd: &str| {
            let out = std::process::Command::new("/bin/sh")
                .args(["-c", &d.fill_shell(cmd, app)])
                .output()
                .expect("sh");
            String::from_utf8(out.stdout).unwrap()
        };
        for cmd in [
            "printf '%s|' {home} {config} {data} {app}",
            "printf '%s|' \"{home}\" \"{config}\" \"{data}\" \"{app}\"",
            "printf '%s|' '{home}' '{config}' '{data}' '{app}'",
        ] {
            assert_eq!(
                echo(cmd),
                "/p/my home|/p/it's|/p/$x \"q\" `b` \\|/my apps/it's|",
                "{cmd}"
            );
        }
        assert_eq!(echo("printf '%s' \"{home}/a file\""), "/p/my home/a file");
    }

    #[test]
    fn x_class_stand_takes_only_tree_free_steps() {
        let r = "\n[[step]]\ndo = \"stand_run\"\ncommand = \"xprop -name w _NET_WM_ICON\"\ncontains = \"Icon (16 x 16)\"\n";
        let s = with_steps("x_class = \"org.vui.interaction\"\n", r).unwrap();
        assert_eq!(s.stand.x_class.as_deref(), Some("org.vui.interaction"));
        assert!(with_steps("x_class = \" \"\n", r)
            .unwrap_err()
            .contains("x_class is empty"));
        assert!(with_steps(
            "x_class = \"w\"\n",
            "\n[[step]]\ndo = \"press\"\nname = \"Apply\"\n"
        )
        .unwrap_err()
        .contains("reads the accessibility tree"));
        assert!(with_steps("x_class = \"w\"\nvm = \"lmde\"\n", r)
            .unwrap_err()
            .contains("plain stand"));
    }

    #[test]
    fn guest_run_is_a_command_for_the_vm_guest_only() {
        let vm = "vm = \"lmde\"\n";
        let run = "\n[[step]]\ndo = \"guest_run\"\ncommand = \"grep -q Rexon /tmp/x\"\ncontains = \"ok\"\n";
        let s = with_steps(vm, run).unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::GuestRun {
                command: "grep -q Rexon /tmp/x".into(),
                contains: vec!["ok".into()],
                background: false
            }
        );
        assert_eq!(s.steps[0].label, "in the guest: grep -q Rexon /tmp/x");
        let bg =
            "\n[[step]]\ndo = \"guest_run\"\ncommand = \"orca --replace\"\nbackground = true\n";
        assert_eq!(
            with_steps(vm, bg).unwrap().steps[0].label,
            "in the guest, start: orca --replace"
        );
        // Not on this machine: a scenario without a VM refuses the step.
        assert!(with_steps("", run).unwrap_err().contains("[stand] vm"));
        let empty = "\n[[step]]\ndo = \"guest_run\"\ncommand = \" \"\n";
        assert!(with_steps(vm, empty).unwrap_err().contains("needs command"));
        let waited = "\n[[step]]\ndo = \"guest_run\"\ncommand = \"x\"\nbackground = true\ncontains = \"y\"\n";
        assert!(with_steps(vm, waited)
            .unwrap_err()
            .contains("not waited for"));
        let named = "\n[[step]]\ndo = \"guest_run\"\ncommand = \"x\"\nname = \"Install\"\n";
        assert!(with_steps(vm, named).is_err());
        let stray = "\n[[step]]\ndo = \"note\"\nmessage = \"x\"\ncommand = \"y\"\n";
        assert!(with_steps(vm, stray)
            .unwrap_err()
            .contains("only for guest_run"));
    }

    #[test]
    fn not_black_is_an_absent_black() {
        let d = "name = \"d\"\n[stand]\ndesktop = \"mate\"\nwindow = true\n";
        let area = "area = { x = 1, y = 2, w = 3, h = 4 }\n";
        let s = parse(&format!("{d}[[step]]\ndo = \"not_black\"\n{area}")).unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::Color {
                area: crate::visual_compare::Rect {
                    x: 1,
                    y: 2,
                    w: 3,
                    h: 4
                },
                rgb: [0, 0, 0],
                threshold: DEFAULT_BLACK_THRESHOLD,
                share: DEFAULT_ABSENT_SHARE,
                absent: true
            }
        );
        assert_eq!(s.steps[0].label, "the area 3x4 at 1,2 is not black");
        let other = parse(&format!(
            "{d}[[step]]\ndo = \"color\"\ncolor = \"#102030\"\nabsent = true\nshare = 0.2\n{area}"
        ))
        .unwrap();
        assert_eq!(other.steps[0].label, "the area 3x4 at 1,2 is not #102030");
        assert!(parse(&format!(
            "{d}[[step]]\ndo = \"not_black\"\ncolor = \"#000000\"\n{area}"
        ))
        .is_err());
        assert!(parse(&format!(
            "{d}[[step]]\ndo = \"note\"\nmessage = \"x\"\nabsent = true\n"
        ))
        .is_err());
        assert!(parse(&format!(
            "name = \"d\"\n[[step]]\ndo = \"not_black\"\n{area}"
        ))
        .is_err());
    }
    #[test]
    fn the_applications_daemon_restarts_on_a_plain_stand() {
        let s = parse(
            "name = \"d\"\n[[step]]\ndo = \"stand_process\"\nprocess = \"daemon\"\nstop = \"TERM\"\n\
             [[step]]\ndo = \"stand_process\"\nprocess = \"daemon\"\nstart = true\n",
        )
        .unwrap();
        assert_eq!(
            s.steps[0].action,
            Action::StandProcess {
                process: "daemon".into(),
                stop: Some("TERM".into())
            }
        );
        // The client stays the desktop stand's; nothing of it runs live.
        assert!(parse(
            "name = \"d\"\n[[step]]\ndo = \"stand_process\"\nprocess = \"client\"\nstart = true\n"
        )
        .is_err());
        assert!(parse(
            "name = \"d\"\n[[step]]\ndo = \"stand_process\"\nprocess = \"daemon\"\nstop = \"TERM\"\nonly = \"live\"\n"
        )
        .is_err());
    }

    #[test]
    fn a_stand_client_outlives_its_daemon() {
        let d = "name = \"d\"\n[stand]\ndesktop = \"mate\"\nwallpaper = \"1\"\ndisplay_client = \"/c/waywallen-x11\"\ndisplay_spawn = \"stand\"\nbackground = \"#208080\"\n";
        let s = parse(&format!(
            "{d}[[step]]\ndo = \"stand_process\"\nprocess = \"daemon\"\nstop = \"KILL\"\n\
             [[step]]\ndo = \"log\"\nlog = \"client\"\ncontains = \"unmapping\"\n\
             [[step]]\ndo = \"x_window\"\nx_class = \"waywallen-x11\"\nstate = \"withdrawn\"\n\
             [[step]]\ndo = \"stand_process\"\nprocess = \"daemon\"\nstart = true\n"
        ))
        .unwrap();
        assert_eq!(s.stand.display_spawn.as_deref(), Some("stand"));
        assert_eq!(
            s.steps[0].action,
            Action::StandProcess {
                process: "daemon".into(),
                stop: Some("KILL".into())
            }
        );
        assert_eq!(s.steps[0].label, "SIGKILL to the stand's daemon");
        assert_eq!(
            s.steps[2].action,
            Action::XWindow {
                class: "waywallen-x11".into(),
                state: "withdrawn".into()
            }
        );
        assert_eq!(
            s.steps[3].action,
            Action::StandProcess {
                process: "daemon".into(),
                stop: None
            }
        );
        let bad = |steps: &str| parse(&format!("{d}{steps}")).is_err();
        assert!(bad(
            "[[step]]\ndo = \"stand_process\"\nprocess = \"daemon\"\n"
        ));
        assert!(bad(
            "[[step]]\ndo = \"stand_process\"\nprocess = \"daemon\"\nstop = \"HUP\"\n"
        ));
        assert!(bad("[[step]]\ndo = \"stand_process\"\nprocess = \"daemon\"\nstop = \"TERM\"\nstart = true\n"));
        assert!(bad(
            "[[step]]\ndo = \"stand_process\"\nprocess = \"caja\"\nstart = true\n"
        ));
        assert!(bad(
            "[[step]]\ndo = \"x_window\"\nx_class = \"x\"\nstate = \"gone\"\n"
        ));
        assert!(bad("[[step]]\ndo = \"x_window\"\nstate = \"normal\"\n"));
        assert!(bad(
            "[[step]]\ndo = \"note\"\nmessage = \"x\"\nx_class = \"x\"\n"
        ));
        assert!(bad(
            "[[step]]\ndo = \"note\"\nmessage = \"x\"\nstop = \"TERM\"\n"
        ));
        // The client log and the client process need the stand's own client.
        let daemon_child = "name = \"d\"\n[stand]\ndesktop = \"mate\"\nwallpaper = \"1\"\n";
        assert!(parse(&format!(
            "{daemon_child}[[step]]\ndo = \"log\"\nlog = \"client\"\ncontains = \"x\"\n"
        ))
        .is_err());
        assert!(parse(&format!("{daemon_child}[[step]]\ndo = \"stand_process\"\nprocess = \"client\"\nstop = \"TERM\"\n")).is_err());
        assert!(parse(&format!("{daemon_child}[[step]]\ndo = \"stand_process\"\nprocess = \"daemon\"\nstop = \"TERM\"\n")).is_ok());
        // Stand settings of a desktop only, with known values.
        assert!(parse("name = \"d\"\n[stand]\ndisplay_spawn = \"stand\"\n").is_err());
        assert!(parse("name = \"d\"\n[stand]\nbackground = \"#208080\"\n").is_err());
        assert!(parse(&format!("{daemon_child}display_spawn = \"session\"\n")).is_err());
        assert!(parse(&format!("{daemon_child}background = \"teal\"\n")).is_err());
        assert!(parse(&format!(
            "{daemon_child}display_spawn = \"stand\"\ndisplay_client = \"packaged\"\n"
        ))
        .is_err());
        // Live runs never stop processes.
        assert!(parse(
            "name = \"d\"\n[[step]]\ndo = \"x_window\"\nx_class = \"x\"\nstate = \"normal\"\n"
        )
        .is_err());
    }
}

#[cfg(test)]
mod system_stand_file_tests {
    use super::*;

    #[test]
    fn package_files_only() {
        assert_eq!(
            system_stand_file("/usr/lib/wine/x86_64-windows/aero.msstyles"),
            Some("/usr/lib/")
        );
        assert_eq!(
            system_stand_file("/usr/share/hypr/hyprland.lua"),
            Some("/usr/share/")
        );
        assert_eq!(system_stand_file("/usr/lib/../../etc/shadow"), None);
        assert_eq!(system_stand_file("/home/x/.ssh/id_rsa"), None);
        assert_eq!(system_stand_file("/usr/lib/"), None);
        assert_eq!(system_stand_file("tools/robot-scenarios/data/a.png"), None);
    }
}

#[cfg(test)]
mod live_number_tests {
    use super::*;

    fn with_steps(stand_body: &str, steps: &str) -> Result<Scenario, String> {
        parse(&format!("name = \"t\"\n[stand]\n{stand_body}{steps}"))
    }

    #[test]
    fn count_from_fills_the_expected_number() {
        let wait = "\n[[step]]\ndo = \"wait\"\nlabel = \"movies: {count}\"\ncontains = \"Startup movies available: {count}\"\ncount_from = { file = \"~/.local/share/Steam/userdata/*/config/localconfig.vdf\", lines = \"GetStartupMovies\", pattern = 'movie_webm', plus = 7 }\n";
        let s = with_steps("", wait).unwrap();
        let c = &s.steps[0].count_from[0];
        assert_eq!(c.plus, 7);
        assert_eq!(c.lines.as_deref(), Some("GetStartupMovies"));
        let filled = s.steps[0].with_count(9);
        assert_eq!(filled.label, "movies: 9");
        match &filled.action {
            Action::Wait { target, .. } => {
                assert_eq!(
                    target.contains,
                    vec!["Startup movies available: 9".to_string()]
                )
            }
            other => panic!("{other:?}"),
        }
        assert!(
            filled.count_from.len() == 1,
            "the source stays for the report"
        );
        let assert_step = "\n[[step]]\ndo = \"assert\"\nname = [\"{count} clips\"]\ncount_from = { command = [\"sh\", \"-c\", \"echo 3\"] }\n";
        let s = with_steps("", assert_step).unwrap();
        match &s.steps[0].with_count(3).action {
            Action::Assert { target, .. } => assert_eq!(target.name, vec!["3 clips".to_string()]),
            other => panic!("{other:?}"),
        }
        let log = "\n[[step]]\ndo = \"log\"\nlog = \"window\"\ncontains = \"found {count}\"\ncount_from = { command = [\"true\"] }\n";
        match &with_steps("", log).unwrap().steps[0].with_count(4).action {
            Action::Log { contains, .. } => assert_eq!(contains, &["found 4".to_string()]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn count_from_and_number_source_are_checked() {
        let err = |steps: &str| with_steps("", steps).unwrap_err();
        assert!(err("\n[[step]]\ndo = \"wait\"\ncontains = \"x: 9\"\ncount_from = { command = [\"true\"] }\n")
            .contains("put {count}"));
        assert!(
            err("\n[[step]]\ndo = \"wait\"\ncontains = \"x: {count}\"\n")
                .contains("needs count_from")
        );
        assert!(
            err("\n[[step]]\ndo = \"wait\"\nlabel = \"{count}\"\ncontains = \"x\"\n")
                .contains("needs count_from")
        );
        assert!(err("\n[[step]]\ndo = \"press\"\nname = \"{count}\"\ncount_from = { command = [\"true\"] }\n")
            .contains("only for wait, assert and log"));
        assert!(err("\n[[step]]\ndo = \"wait\"\ncontains = \"{count}\"\ncount_from = { file = \"x\", pattern = \"y\" }\n")
            .contains("under ~/"));
        assert!(err("\n[[step]]\ndo = \"wait\"\ncontains = \"{count}\"\ncount_from = { file = \"~/x\", pattern = \"y\", extra = 1 }\n")
            .contains("unknown field"));
        assert!(
            err("\n[[step]]\ndo = \"wait\"\ncontains = \"x: 9\"\nnumber_source = \"live\"\n")
                .contains("number_source = \"live\"")
        );
        assert!(err("\n[[step]]\ndo = \"wait\"\ncontains = \"{count}\"\nnumber_source = \"fixed\"\ncount_from = { command = [\"true\"] }\n")
            .contains("together"));
        let list = with_steps("", "\n[[step]]\ndo = \"wait\"\ncontains = \"x: {count}\"\ncount_from = [{ files = \"~/m/*.webm\" }, { file = \"~/a.vdf\", pattern = \"y\", plus = 1 }]\n").unwrap();
        assert_eq!(list.steps[0].count_from.len(), 2);
        assert!(
            err("\n[[step]]\ndo = \"wait\"\ncontains = \"{count}\"\ncount_from = []\n")
                .contains("empty list")
        );
        assert!(err("\n[[step]]\ndo = \"wait\"\ncontains = \"{count}\"\ncount_from = [{ files = \"~/m\", lines = \"x\" }]\n").contains("lines is for file"));
        assert!(
            err("\n[[step]]\ndo = \"wait\"\ncontains = \"{count}\"\ncount_from = 3\n")
                .contains("a table")
        );
        let fixed = with_steps(
            "",
            "\n[[step]]\ndo = \"wait\"\ncontains = \"Port: 8080\"\nnumber_source = \"fixed\"\n",
        )
        .unwrap();
        assert!(fixed.steps[0].count_from.is_empty());
        assert!(
            err("\n[[step]]\ndo = \"wait\"\ncontains = \"x\"\nmax = 3.0\n")
                .contains("only for log_limit")
        );
    }

    #[test]
    fn log_limit_is_a_warning_by_default() {
        let steps = "\n[[step]]\ndo = \"remember\"\nmark = \"start\"\n\n[[step]]\ndo = \"log_limit\"\npattern = 'downloaded (?:to .* )?in (\\d+(?:\\.\\d+)?) s'\nmax = 30\nmark = \"start\"\n";
        let s = with_steps("", steps).unwrap();
        assert_eq!(
            s.steps[1].action,
            Action::LogLimit {
                log: "window".into(),
                pattern: r"downloaded (?:to .* )?in (\d+(?:\.\d+)?) s".into(),
                max: 30.0,
                warn: true,
                since: Some("start".into()),
            }
        );
        assert_eq!(s.steps[1].label, "the numbers of the window log at most 30");
        assert!(!s.steps[1].shot);
        let named =
            "\n[[step]]\ndo = \"log_limit\"\nlog = \"window\"\npattern = 'in (\\d+) s'\nmax = 30\n";
        assert!(with_steps("", named).is_ok(), "{:?}", with_steps("", named));
        let fail =
            "\n[[step]]\ndo = \"log_limit\"\npattern = 'in (\\d+) s'\nmax = 30\nlevel = \"fail\"\n";
        assert!(matches!(
            with_steps("", fail).unwrap().steps[0].action,
            Action::LogLimit { warn: false, .. }
        ));
        let err = |steps: &str| with_steps("", steps).unwrap_err();
        assert!(err("\n[[step]]\ndo = \"log_limit\"\nmax = 30\n").contains("needs pattern"));
        assert!(
            err("\n[[step]]\ndo = \"log_limit\"\npattern = 'in \\d+ s'\nmax = 30\n")
                .contains("group")
        );
        assert!(
            err("\n[[step]]\ndo = \"log_limit\"\npattern = 'in (\\d+) s'\n").contains("needs max")
        );
        assert!(err(
            "\n[[step]]\ndo = \"log_limit\"\npattern = 'in (\\d+) s'\nmax = 30\nlevel = \"red\"\n"
        )
        .contains("warn or fail"));
        assert!(err(
            "\n[[step]]\ndo = \"log_limit\"\npattern = 'in (\\d+) s'\nmax = 30\nmark = \"zz\"\n"
        )
        .contains("no remember"));
        assert!(err(
            "\n[[step]]\ndo = \"log_limit\"\nlog = \"nope\"\npattern = 'in (\\d+) s'\nmax = 30\n"
        )
        .contains("log = \"nope\""));
        assert!(err(
            "\n[[step]]\ndo = \"log_limit\"\nlog = \"daemon\"\npattern = 'in (\\d+) s'\nmax = 30\n"
        )
        .contains("desktop stand"));
        assert!(err(
            "\n[[step]]\ndo = \"log_limit\"\nname = \"x\"\npattern = 'in (\\d+) s'\nmax = 30\n"
        )
        .contains("reads a log"));
        assert!(err(
            "\n[[step]]\ndo = \"log_limit\"\npattern = 'in (\\d+) s'\nmax = 30\nonly = \"live\"\n"
        )
        .contains("stand only"));
    }

    #[test]
    fn all_scenarios_summary_with_warnings() {
        let r = |name: &str, code: i32| (name.to_string(), code, format!("{name}/report.txt"));
        let (text, code) = all_summary_warned(&[r("a", 0), r("b", 0), r("c", 3)], &[2, 0, 1]);
        assert_eq!(code, 3, "a warning changes nothing; the failure does");
        assert!(text.contains("PASS (2 warning(s))"), "{text}");
        assert!(
            text.contains("FAIL"),
            "a failure with warnings is a failure: {text}"
        );
        assert!(
            text.contains("1 scenario(s) passed with warnings"),
            "{text}"
        );
        let (text, code) = all_summary_warned(&[r("a", 0)], &[1]);
        assert_eq!(code, 0);
        assert!(text.contains("passed: 1 of 1"), "{text}");
        assert!(!all_summary(&[r("a", 0)]).0.contains("WARNINGS"));
    }
}
