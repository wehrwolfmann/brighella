//! Scenarios and the safety door of the accessibility robot
//! (`src/bin/rexon-a11y-robot.rs`, `docs/testing.md`).
//!
//! The robot drives the Rexon window from outside, through the accessibility
//! tree (AT-SPI2). Without a scenario it only does what cannot change
//! anything: section tabs, search fields, search buttons. A scenario is a
//! TOML file (`tools/robot-scenarios/*.toml`) — a list of steps (open a
//! section, press, choose, type, wait, assert, take a screenshot) and the
//! list of the "dangerous" controls it is allowed to press (`allow`): a
//! button whose name looks like install/remove/apply is pressed only when the
//! scenario names it there.
//!
//! Everything that decides lives here, without D-Bus, so it is tested by
//! `cargo test-core`: the scenario format and its checks, [`action_allowed`],
//! how an element is matched by role and name ([`Target::matches`]), how the
//! element of one card is picked ([`pick`]), when a run is a live one
//! ([`live_gate`]) and what looks like a password window
//! ([`looks_like_password_prompt`]). The binary only talks to the bus.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;

use crate::models::ThemeItem;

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

/// The scenario files of a folder, `*.toml` by name, so every run goes in
/// the same order.
pub fn scenario_files(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = names
        .into_iter()
        .filter(|n| n.ends_with(".toml") && !n.starts_with('.'))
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
        // Killed by a signal or an unexpected exit: not a pass either.
        _ => "ABORTED",
    }
}

/// The `--all` summary: one line per scenario (`PASS`/`FAIL`/…, the name,
/// where its report is) and the exit code of the whole run: 0 only when
/// every scenario passed; otherwise the most telling one of them — a bad
/// scenario (2) before a stand that did not start (1) before a password
/// prompt (4) before a failed step (3). There are no scenarios — 2.
pub fn all_summary(results: &[(String, i32, String)]) -> (String, i32) {
    use std::fmt::Write as _;
    let mut out = String::from("== All scenarios ==\n");
    for (name, code, report) in results {
        let _ = writeln!(out, "  {:<22} {name}  ({report})", outcome_word(*code));
    }
    let passed = results.iter().filter(|(_, c, _)| *c == 0).count();
    let _ = writeln!(out, "  passed: {passed} of {}", results.len());
    let code = if results.is_empty() {
        2
    } else {
        [2, 1, 4]
            .into_iter()
            .find(|w| results.iter().any(|(_, c, _)| c == w))
            .or_else(|| {
                results
                    .iter()
                    .map(|(_, c, _)| *c)
                    .find(|c| *c != 0)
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
    /// Pause after every action, seconds.
    #[serde(default)]
    settle: Option<f64>,
    /// A screenshot after every step (default: yes).
    #[serde(default)]
    shots: Option<bool>,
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
}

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

    /// [`StandFile::text`] with the folder placeholders filled in.
    pub fn expand(&self, text: &str) -> String {
        self.roots()
            .into_iter()
            .fold(text.to_string(), |t, (_, mark, dir)| {
                t.replace(mark, dir.trim_end_matches('/'))
            })
    }
}

/// A path below a folder: no `..`, `.`, empty parts or leading `/`.
fn plain_relative(rel: &str) -> bool {
    !rel.is_empty()
        && !rel
            .split('/')
            .any(|p| p == ".." || p.is_empty() || p == ".")
}

/// The OCS category number of an Appearance section key.
fn store_category(section: &str) -> Option<i64> {
    crate::categories::DE_SECTIONS
        .iter()
        .chain(crate::categories::KDE_INSTALLED_SECTIONS)
        .find(|(_, key)| *key == section)
        .map(|(id, _)| *id)
}

/// The catalog cache pages that show `items` with no network: per section,
/// the first page of every sort order with an empty search (the keys the
/// store page asks for, [`crate::ocs::list_key`]), the items in file order.
pub fn store_seed_pages(items: &[StandStoreItem]) -> Vec<(String, Vec<ThemeItem>)> {
    let mut by_category: Vec<(i64, Vec<ThemeItem>)> = Vec::new();
    for it in items {
        let Some(category) = store_category(&it.section) else {
            continue;
        };
        let item = ThemeItem {
            id: it.id.clone(),
            name: it.name.clone(),
            author: it.author.clone(),
            description: it.description.clone(),
            category_id: category,
            ..ThemeItem::default()
        };
        match by_category.iter_mut().find(|(c, _)| *c == category) {
            Some((_, list)) => list.push(item),
            None => by_category.push((category, vec![item])),
        }
    }
    let mut out = Vec::new();
    for (category, list) in by_category {
        for sort in crate::ocs::SORT_MODES.iter().copied().chain(["updated"]) {
            out.push((
                crate::ocs::list_key(&category.to_string(), 0, sort, ""),
                list.clone(),
            ));
        }
    }
    out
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
    #[serde(default)]
    names: Vec<String>,
    #[serde(default)]
    first: Option<String>,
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
    #[serde(default)]
    mask: Vec<RawMask>,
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
    /// AT-SPI role names ("push button", "radio button", "label"), any of.
    pub role: Vec<String>,
    /// The element belongs to the card/row of an element with this name.
    pub inside: Vec<String>,
    pub window: WindowSel,
}

impl Target {
    pub fn is_empty(&self) -> bool {
        self.name.is_empty() && self.contains.is_empty() && self.role.is_empty()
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
    /// A key press: "Escape", "Return", "Tab", "space".
    Key(String),
    /// Wait until the target appears (or, with `gone`, disappears).
    Wait {
        target: Target,
        gone: bool,
    },
    /// The target is on screen now (or is not, with `gone`) and has the states.
    Assert {
        target: Target,
        gone: bool,
        states: Vec<StateReq>,
        size: SizeReq,
    },
    /// `first` comes before every other of `names` (empty: before every
    /// sibling of its role, e.g. the other cards); names not on screen are
    /// ignored, `first` must be on screen. See [`check_order`].
    Order {
        names: Vec<String>,
        first: String,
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
}

#[derive(Clone, Debug, PartialEq)]
pub struct Scenario {
    pub name: String,
    pub description: String,
    pub language: Option<String>,
    pub branch: Option<String>,
    pub allow: Vec<String>,
    pub settle: Duration,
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

fn target_of(raw: &RawStep, n: usize) -> Result<Target, String> {
    Ok(Target {
        name: raw.name.list(),
        contains: raw.contains.list(),
        role: raw.role.list(),
        inside: raw.inside.list(),
        window: window_of(raw.window.as_deref(), n)?,
    })
}

fn region_of(raw: &RawRegion, n: usize) -> Result<Target, String> {
    Ok(Target {
        name: raw.name.list(),
        contains: raw.contains.list(),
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
    for s in &raw.stand.share {
        let rel = s
            .strip_prefix("~/")
            .ok_or_else(|| format!("scenario: share \"{s}\" must start with ~/"))?;
        if rel.is_empty()
            || rel
                .split('/')
                .any(|p| p == ".." || p.is_empty() || p == ".")
        {
            return Err(format!(
                "scenario: share \"{s}\" is not a plain path under ~/"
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
    for f in &raw.stand.files {
        if probe.resolve(&f.path).is_none() {
            return Err(format!(
                "scenario: [[stand.file]] path \"{}\" is not a plain path under ~/ or $XDG_{{CONFIG,DATA,CACHE,STATE}}_HOME/",
                f.path
            ));
        }
    }
    for it in &raw.stand.store_items {
        if store_category(&it.section).is_none() {
            return Err(format!(
                "scenario: [[stand.store_item]] section \"{}\" is not an Appearance section with a store",
                it.section
            ));
        }
        if it.id.trim().is_empty() || it.name.trim().is_empty() {
            return Err("scenario: [[stand.store_item]] needs id and name".to_string());
        }
    }
    let default_timeout = Duration::from_secs_f64(DEFAULT_TIMEOUT_S);
    let mut steps = Vec::new();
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
                Action::Wait { target, gone: r.gone }
            }
            "assert" => {
                need_target(&target)?;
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
                        return Err(format!("step {n} (assert): {what} is negative"));
                    }
                }
                if r.gone && !size.is_empty() {
                    return Err(format!(
                        "step {n} (assert): a size is checked on screen, not with gone"
                    ));
                }
                Action::Assert { target, gone: r.gone, states: states_of(r, n)?, size }
            }
            "order" => {
                let first = r.first.clone().ok_or_else(|| format!("step {n} (order): needs first"))?;
                Action::Order { names: r.names.clone(), first }
            }
            "shot" => Action::Shot,
            "compare" => compare_of(r, &target, n)?,
            "sleep" => Action::Sleep(secs(r.seconds.ok_or_else(|| format!("step {n} (sleep): needs seconds"))?, "sleep")?),
            "note" => Action::Note(r.message.clone().ok_or_else(|| format!("step {n} (note): needs message"))?),
            other => {
                return Err(format!(
                    "step {n}: unknown do = \"{other}\" (open, press, choose, type, key, wait, assert, order, shot, compare, sleep, note)"
                ))
            }
        };
        if !matches!(action, Action::Assert { .. }) && !r.state.list().is_empty() {
            return Err(format!("step {n} ({}): state is only for assert", r.kind));
        }
        if !matches!(action, Action::Assert { .. })
            && [r.min_width, r.max_width, r.min_height, r.max_height]
                .iter()
                .any(Option::is_some)
        {
            return Err(format!(
                "step {n} ({}): min_/max_width and _height are only for assert",
                r.kind
            ));
        }
        let compare = matches!(action, Action::Compare { .. });
        if !compare
            && (r.golden.is_some()
                || r.region.is_some()
                || r.tolerance.is_some()
                || r.pixel_threshold.is_some()
                || !r.mask.is_empty())
        {
            return Err(format!(
                "step {n} ({}): golden, region, tolerance, pixel_threshold and mask are only for compare",
                r.kind
            ));
        }
        let only = match r.only.as_deref() {
            // Golden pictures are taken on the stand (its screen, fonts and
            // theme); a live desktop draws differently, so compare is stand-only.
            None if compare => Only::Stand,
            Some("live") | Some("both") if compare => {
                return Err(format!(
                    "step {n} (compare): runs on the stand only (golden pictures are the stand's)"
                ))
            }
            None => Only::Both,
            Some("stand") => Only::Stand,
            Some("live") => Only::Live,
            Some(o) => return Err(format!("step {n}: only = \"{o}\" (stand | live)")),
        };
        let label = r.label.clone().unwrap_or_else(|| default_label(&action));
        let timeout = match r.timeout {
            Some(t) => secs(t, &format!("step {n}: timeout"))?,
            None => default_timeout,
        };
        let shot = r.shot.unwrap_or(raw.shots.unwrap_or(true))
            && !matches!(action, Action::Note(_) | Action::Sleep(_));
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
        });
    }
    Ok(Scenario {
        name: raw.name,
        description: raw.description,
        language: raw.language,
        branch: raw.branch,
        allow: raw.allow,
        settle: secs(raw.settle.unwrap_or(1.5), "settle")?,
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
        Action::Wait { target, gone } => format!(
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
    }
}

/// A `compare` step: the region (a `region = { ... }` table or the step's own
/// name/contains/role/in, not both), the golden path and the limits.
fn compare_of(r: &RawStep, own: &Target, n: usize) -> Result<Action, String> {
    use crate::visual_compare::{Params, Rect};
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
    let mut params = Params::default();
    if let Some(t) = r.tolerance {
        if !(0.0..=1.0).contains(&t) {
            return Err(format!(
                "step {n} (compare): tolerance {t} is a share of the pixels, 0.0…1.0"
            ));
        }
        params.tolerance = t;
    }
    if let Some(p) = r.pixel_threshold {
        params.pixel_threshold = u8::try_from(p)
            .map_err(|_| format!("step {n} (compare): pixel_threshold {p} is not 0…255"))?;
    }
    for m in &r.mask {
        if m.w <= 0 || m.h <= 0 {
            return Err(format!(
                "step {n} (compare): a mask needs a positive w and h"
            ));
        }
        params.mask.push(Rect {
            x: m.x,
            y: m.y,
            w: m.w,
            h: m.h,
        });
    }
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

/// Keys a step may press, with their X keysyms.
pub const KEYS: &[(&str, i32)] = &[
    ("Escape", 0xff1b),
    ("Return", 0xff0d),
    ("Enter", 0xff0d),
    ("Tab", 0xff09),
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
    !BADGES.contains(&n.as_str()) && n.chars().any(char::is_alphabetic)
}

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

#[cfg(test)]
mod tests {
    // i18n-exempt-begin: recognition data, Russian interface names the safety door judges
    use super::*;

    fn safe(role: &str, name: &str, intent: Intent, action: &str) -> Result<(), String> {
        action_allowed(role, name, "", intent, action, &Policy::safe())
    }

    fn scen(allow: &[&str]) -> Policy {
        Policy {
            scenario: true,
            allow: allow.iter().map(|s| s.to_string()).collect(),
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
        assert!(
            bad("[stand]\nshare = [\"~/../x\"]\n[[step]]\ndo = \"shot\"\n").contains("plain path")
        );
        assert!(bad("").contains("no [[step]]"));
    }

    #[test]
    fn the_repository_scenarios_parse() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/robot-scenarios");
        let mut n = 0;
        for e in std::fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("toml") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            let s = parse(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            assert_eq!(
                Some(s.name.as_str()),
                p.file_stem().and_then(|x| x.to_str()),
                "the name is the file name"
            );
            n += 1;
        }
        assert!(n >= 3, "scenarios not found in {}", dir.display());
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
            scenario_files(["b.toml", "a.toml", "x.md", ".h.toml"].map(String::from)),
            ["a.toml", "b.toml"]
        );
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(scenario_dir_from(here).is_some_and(|d| d.ends_with("tools/robot-scenarios")));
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
        let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let scen = here.join("../../tools/robot-scenarios/release-0.1.3-mate.toml");
        let g = golden_file(&scen, "tools/robot-scenarios/golden/x.png");
        assert!(g.ends_with("tools/robot-scenarios/golden/x.png"));
        assert!(g.starts_with(here.join("../..")));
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
             [[stand.store_item]]\nsection = \"conky\"\nid = \"9000001\"\nname = \"W\"\n\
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
        assert_eq!(s.stand.store_items[0].id, "9000001");
        let bad = |stand: &str| {
            parse(&format!(
                "name = \"x\"\n[stand]\n{stand}\n[[step]]\ndo = \"shot\"\n"
            ))
            .unwrap_err()
        };
        assert!(bad("[[stand.file]]\npath = \"/etc/x\"\n").contains("plain path"));
        assert!(
            bad("[[stand.store_item]]\nsection = \"nope\"\nid = \"1\"\nname = \"n\"\n")
                .contains("section")
        );
        assert!(
            bad("[[stand.store_item]]\nsection = \"conky\"\nid = \"\"\nname = \"n\"\n")
                .contains("needs id")
        );
    }

    /// The seeded pages are exactly the keys the store page asks for: the
    /// first page of each sort with an empty search, in the section's category.
    #[test]
    fn store_seed_covers_every_sort_of_the_first_page() {
        let item = |section: &str, id: &str| StandStoreItem {
            section: section.into(),
            id: id.into(),
            name: format!("n{id}"),
            ..StandStoreItem::default()
        };
        let pages = store_seed_pages(&[item("conky", "1"), item("conky", "2"), item("icons", "3")]);
        let conky = crate::categories::CONKY_SECTION_ID.to_string();
        for sort in ["new", "down", "high", "alpha", "updated", ""] {
            let key = crate::ocs::list_key(&conky, 0, sort, "");
            let (_, list) = pages
                .iter()
                .find(|(k, _)| *k == key)
                .unwrap_or_else(|| panic!("{key}"));
            let ids: Vec<&str> = list.iter().map(|i| i.id.as_str()).collect();
            assert_eq!(ids, ["1", "2"], "{key}");
            assert!(list
                .iter()
                .all(|i| i.category_id == crate::categories::CONKY_SECTION_ID));
        }
        assert!(pages
            .iter()
            .any(|(k, l)| k.starts_with("cat132:") && l[0].id == "3"));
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
        for k in ["Escape", "Tab", "Up", "Down", "Left", "Right"] {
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
    fn slugs() {
        assert_eq!(
            file_slug(3, "press \"Apply\" in \"Blue-Submarine\""),
            "03-press-apply-in-blue-submarine"
        );
        assert_eq!(keysym("escape"), Some(0xff1b));
        assert_eq!(keysym("F13"), None);
    }
    // i18n-exempt-end
}
