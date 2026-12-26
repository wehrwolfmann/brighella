//! The robot — drives an application window from OUTSIDE, through the
//! accessibility tree (AT-SPI2 over D-Bus), the way a person or a screen
//! reader would.
//!
//! Two jobs:
//!   * the AUDIT (no `--scenario`): walks the section tabs, types into the
//!     search fields, walks the keyboard focus with Tab and writes down what
//!     a screen reader cannot find (controls without a name, without focus);
//!   * a SCENARIO (`--scenario FILE`, `tools/robot-scenarios/*.toml`): the
//!     steps of a live check — open a section, press, choose in a window,
//!     wait, assert, screenshot — with a journal and a screenshot of every
//!     step. The format and every decision live in [`crate::scenario`]
//!     (tests there).
//!
//! Where it runs:
//!   * the STAND (default): its own `Xvfb`, its own session and accessibility
//!     buses, its own HOME / XDG_* in a temporary folder; the window runs
//!     under bubblewrap with the live HOME read-only, `pkexec`/`sudo`/AUR
//!     helpers replaced by stubs that refuse (a step that would ask for a
//!     password stops there) and no system bus. Nothing on the live desktop
//!     is touched;
//!   * LIVE (`--live --i-understand-this-changes-the-desktop`, only with a
//!     scenario): the accessibility bus of the current session; the robot
//!     attaches to the running application window (or starts `--window`) and acts
//!     only on the application's own windows. A password prompt is never touched: the
//!     run stops and says so.
//!
//! Safety: every action goes through `scenario::action_allowed` —
//! without a scenario section tabs, search fields and search buttons only;
//! with one also ordinary buttons, and a "dangerous" control (install /
//! remove / apply / ...) only when the scenario lists it in `allow`. A key
//! that activates something (Return, Space) is checked the same way against
//! the focused element and the default buttons (`scenario::key_allowed`).
//!
//! A DESKTOP stand (`[stand] desktop = "mate"`, [`crate::desktop_stand`]):
//! no application window; the stand raises Marco with compositing, Caja's desktop
//! with its icons and the waywallen daemon showing the scenario's wallpaper
//! through the display client of `[stand] display_client` / `--display-client`
//! (its manifest in the stand's `$XDG_DATA_HOME/waywallen/displays/`). Caja is
//! then the application the steps look into; `click_at` clicks the screen
//! with XTest (`xdotool`), `remember`/`changed`/`unchanged` compare areas of
//! the screen, `log` reads `daemon.log` (the display client's lines are in
//! it), `desktop.log`, `wm.log`. A machine without the desktop's programs
//! skips the scenario (exit code 5).
//!
//! Usage:
//! ```text
//! <robot> [--out DIR] [--window PATH] [--sections a,b] [--query WORD]
//!     [--settle SECONDS] [--tabs N] [--language LANG]
//! <robot> --scenario FILE [--out DIR] [--window PATH] [--language LANG]
//!     [--update-golden] [--display-client PATH]
//!     [--live --i-understand-this-changes-the-desktop]
//!     [--no-vm] [--vm-wait SECONDS]
//! ```
//! A scenario with `[stand] vm` runs inside that virtual machine
//! ([`crate::vm_stand`]); `--no-vm` runs it on this machine's stand, `--all`
//! does so unless `--with-vm` is given.
//! `--update-golden` (or `BRIGHELLA_UPDATE_GOLDEN=1`): `compare` steps write
//! what they see as the golden picture instead of comparing with it.
//! `<robot> playthrough record|replay|compare …`: playthroughs of games, see
//! [`crate::playthrough`]. `<robot> edge-check …`: a port of a Palm OS game
//! against the original's recordings, see [`crate::palm`].
//! Exit codes: 0 — the run finished (audit) / every step passed (scenario);
//! 1 — the stand could not be set up or the window never appeared on the
//! accessibility bus; 2 — bad arguments; 3 — a scenario step failed; 4 — the
//! scenario reached a password prompt and stopped; 5 — the scenario was
//! skipped: this machine lacks what its stand needs (a desktop stand's
//! programs).
//!
//! Requirements (looked up in PATH, nothing is installed): `Xvfb`,
//! `dbus-daemon`, at-spi2-core (`at-spi2-registryd`); `bwrap` for the
//! read-only HOME and `[stand] share`; `import` (ImageMagick) for
//! screenshots, `xdotool` for live ones.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Write as _};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::app::{app, env_var, DaemonRequest, WebPageHost};
use crate::desktop_stand as ds;
use crate::scenario::{
    self as sc, action_allowed, Action, ClickPoint, Intent, NodeView, Only, Policy, Scenario, Step,
    Target, WindowSel,
};
use crate::visual_compare;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

/// An AT-SPI object reference: (bus name, object path) — D-Bus `(so)`.
type ObjRef = (String, OwnedObjectPath);
/// An element with the title of its window (empty for the main one).
type Titled = (Node, String);

/// An element with no scroll bar and no clipping ancestor, yet not wholly
/// inside the window: in a flat tree (Qt 6.8 puts the items of a QML list
/// straight under the window, without the list) the window is the clipped
/// area. Below or above the fold, or only crossing the window's edge (the
/// second line of a card title under the bottom of a small window, its
/// middle still inside). Only an element in the window's own column with a
/// real place: one beside the window or with an empty rectangle is not below
/// the fold of the window. Two pixels of slack, as the visible span has.
fn window_clips_flat_item(rect: (i32, i32, i32, i32), window: (i32, i32, i32, i32)) -> bool {
    let (x, y, w, h) = rect;
    let (wx, wy, ww, wh) = window;
    let cx = x + w / 2;
    let wholly = y >= wy - 2 && y + h <= wy + wh + 2;
    !wholly && cx >= wx && cx < wx + ww && w > 0 && h > 0
}

/// The visible horizontal span `(left, right)` that the ancestors which clip
/// `rect` across leave of it: those whose rectangle does not hold it from
/// left to right (a strip of cards that scrolls sideways, without a bar),
/// every one of them intersected and cut to the window `(x, width)`. An
/// empty span (`left >= right`) is nothing seen. `ancestors`: the rectangles
/// of the element's ancestors on screen. `None`: no ancestor clips it across.
fn clip_across(
    rect: (i32, i32, i32, i32),
    ancestors: &[(i32, i32, i32, i32)],
    window: (i32, i32),
) -> Option<(i32, i32)> {
    let (x, _, w, _) = rect;
    let (wx, ww) = window;
    let mut span: Option<(i32, i32)> = None;
    for &(ax, _, aw, ah) in ancestors {
        if aw <= 0 || ah <= 0 || (x >= ax && x + w <= ax + aw) {
            continue;
        }
        let (l, r) = span.unwrap_or((wx, wx + ww));
        span = Some((l.max(ax), r.min(ax + aw)));
    }
    span
}

/// The part of a scroll bar's vertical span `(top, bottom)` inside the window
/// `(y, height)`: the visible span of the area it scrolls.
fn span_in_window(span: (i32, i32), window: (i32, i32)) -> (i32, i32) {
    let (wy, wh) = window;
    (span.0.max(wy), span.1.min(wy + wh))
}

/// The middle of the part of `rect` that is seen: cut to the window, to the
/// visible span of its scrolled area (`port`) and to the rectangle of the
/// ancestor that clips it (`area`). `None` when nothing of it is seen. The
/// wheel over an element turns there: the middle of a row whose lower part
/// is under the bottom of a small window lies outside the window.
fn visible_middle(
    rect: (i32, i32, i32, i32),
    window: (i32, i32, i32, i32),
    port: Option<(i32, i32)>,
    area: Option<(i32, i32, i32, i32)>,
) -> Option<(i32, i32)> {
    let (x, y, w, h) = rect;
    let (wx, wy, ww, wh) = window;
    let mut left = x.max(wx);
    let mut right = (x + w).min(wx + ww);
    let mut top = y.max(wy);
    let mut bottom = (y + h).min(wy + wh);
    if let Some((pt, pb)) = port {
        top = top.max(pt);
        bottom = bottom.min(pb);
    }
    if let Some((ax, ay, aw, ah)) = area {
        left = left.max(ax);
        right = right.min(ax + aw);
        top = top.max(ay);
        bottom = bottom.min(ay + ah);
    }
    (right > left && bottom > top).then_some(((left + right) / 2, (top + bottom) / 2))
}

/// The most reads of the screen `no_overlap` with `ink` makes while the
/// cards in view keep changing under it (previews still arriving).
const INK_READS: u32 = 4;

/// Why a `reachable` target fails: out of view, and no scroll bar of the
/// window brings it in (`tried` — the bars moved in vain), so only the mouse
/// wheel gets there; `area` — the list that clips it, when the tree has one.
fn wheel_only(who: &str, area: Option<&str>, tried: &[String]) -> String {
    let list = area.map_or("its list".to_string(), |a| format!("its list {a}"));
    let bars = if tried.is_empty() {
        "the window has no vertical scroll bar".to_string()
    } else {
        format!(
            "no scroll bar of the window moves it ({} tried: {})",
            tried.len(),
            tried.join(", ")
        )
    };
    format!(
        "{who} is reached only by the mouse wheel: {list} has no scroll bar ({bars}); a touchpad without scrolling cannot get there"
    )
}

/// The pause between two wheel notches of a `scroll` step (see `wheel_at`).
const WHEEL_NOTCH_PAUSE: Duration = Duration::from_millis(15);

/// The pause before wheel notch `i` of a step: none before the first, so a
/// one-notch step costs nothing; [`WHEEL_NOTCH_PAUSE`] between two notches.
fn notch_pause(i: u32) -> Duration {
    if i == 0 {
        Duration::ZERO
    } else {
        WHEEL_NOTCH_PAUSE
    }
}

const IFACE_ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const IFACE_ACTION: &str = "org.a11y.atspi.Action";
const IFACE_COMPONENT: &str = "org.a11y.atspi.Component";
const IFACE_EDITABLE_TEXT: &str = "org.a11y.atspi.EditableText";
const IFACE_TEXT: &str = "org.a11y.atspi.Text";
const IFACE_VALUE: &str = "org.a11y.atspi.Value";
const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";

// AtspiStateType bit numbers (at-spi2-core `atspi-constants.h`).
const STATE_ACTIVE: u32 = 1;
const STATE_CHECKED: u32 = 4;
const STATE_ENABLED: u32 = 8;
const STATE_EXPANDED: u32 = 10;
const STATE_FOCUSABLE: u32 = 11;
const STATE_FOCUSED: u32 = 12;
const STATE_PRESSED: u32 = 20;
const STATE_SELECTED: u32 = 23;
const STATE_SENSITIVE: u32 = 24;
const STATE_SHOWING: u32 = 25;
const STATE_VISIBLE: u32 = 30;
const STATE_IS_DEFAULT: u32 = 39;

// AtspiKeySynthType::ATSPI_KEY_SYM and the X keysyms we send.
const KEY_SYM: u32 = 3;
const KEYSYM_TAB: i32 = 0xff09;
const KEYSYM_RETURN: i32 = 0xff0d;
const KEYSYM_SPACE: i32 = 0x20;
/// How a key refused by the door starts its error: the step fails then, while
/// a key that was sent but got no reply does not fail a `type` step.
const KEY_REFUSED: &str = "refused: ";

/// The AT-SPI role names by number (`AtspiRole`, as at-spi2-core's
/// `atspi_role_get_name` spells them).
const ROLE_NAMES: [&str; 130] = [
    "invalid",
    "accelerator label",
    "alert",
    "animation",
    "arrow",
    "calendar",
    "canvas",
    "check box",
    "check menu item",
    "color chooser",
    "column header",
    "combo box",
    "date
    editor",
    "desktop icon",
    "desktop frame",
    "dial",
    "dialog",
    "directory pane",
    "drawing area",
    "file chooser",
    "filler",
    "focus traversable",
    "font chooser",
    "frame",
    "glass pane",
    "html container",
    "icon",
    "image",
    "internal frame",
    "label",
    "layered pane",
    "list",
    "list item",
    "menu",
    "menu bar",
    "menu item",
    "option pane",
    "page tab",
    "page tab list",
    "panel",
    "password text",
    "popup menu",
    "progress bar",
    "push button",
    "radio button",
    "radio menu item",
    "root pane",
    "row header",
    "scroll
    bar",
    "scroll pane",
    "separator",
    "slider",
    "spin button",
    "split pane",
    "status
    bar",
    "table",
    "table cell",
    "table column header",
    "table row header",
    "tearoff
    menu item",
    "terminal",
    "text",
    "toggle button",
    "tool bar",
    "tool tip",
    "tree",
    "tree table",
    "unknown",
    "viewport",
    "window",
    "extended",
    "header",
    "footer",
    "paragraph",
    "ruler",
    "application",
    "autocomplete",
    "editbar",
    "embedded",
    "entry",
    "chart",
    "caption",
    "document frame",
    "heading",
    "page",
    "section",
    "redundant
    object",
    "form",
    "link",
    "input method window",
    "table row",
    "tree item",
    "document
    spreadsheet",
    "document presentation",
    "document text",
    "document web",
    "document
    email",
    "comment",
    "list box",
    "grouping",
    "image map",
    "notification",
    "info bar",
    "level bar",
    "title bar",
    "block quote",
    "audio",
    "video",
    "definition",
    "article",
    "landmark",
    "log",
    "marquee",
    "math",
    "rating",
    "timer",
    "static",
    "math fraction",
    "math root",
    "subscript",
    "superscript",
    "description list",
    "description term",
    "description value",
    "footnote",
    "content deletion",
    "content insertion",
    "mark",
    "suggestion",
    "push button menu",
];

/// The name of AT-SPI role `n` (`GetRole`), as `GetRoleName` would give it.
fn role_name(n: u32) -> Option<&'static str> {
    ROLE_NAMES.get(n as usize).copied()
}

/// Limits of one tree walk: a runaway model must not hang the run.
const MAX_NODES: usize = 20000;
const MAX_DEPTH: usize = 80;

/// For checking the scroll ladder on the stand: start from the way given
/// (0 action, 1 value, 2 wheel) instead of the bar's own action.
/// For checking the place-based path on the stand: act as if the toolkit
/// never reported SHOWING — `BRIGHELLA_A11Y_IGNORE_SHOWING=1` for every target,
/// `=in` only for an element of a card (`in = …`), as a live session was seen
/// to do for the button of a scrolled grid card.
fn ignore_showing(t: &Target) -> bool {
    match env_var("A11Y_IGNORE_SHOWING").as_deref() {
        Some("1") => true,
        Some("in") => !t.inside.is_empty(),
        _ => false,
    }
}

fn first_scroll_mode() -> u8 {
    env_var("A11Y_SCROLL_FROM")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0u8)
        .min(2)
}

/// The stand's screen; the window is resized to it (no window manager there).
/// Does this Xvfb take `-crtcs n[@WxH]`? Asked once of `Xvfb -help`.
fn xvfb_knows_crtcs() -> bool {
    static KNOWS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KNOWS.get_or_init(|| {
        Command::new("Xvfb")
            .arg("-help")
            .stdin(Stdio::null())
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout).contains("-crtcs")
                    || String::from_utf8_lossy(&o.stderr).contains("-crtcs")
            })
            .unwrap_or(false)
    })
}

/// The arguments that give Xvfb's one RandR output the whole screen.
///
/// Xvfb 26.1 (measured 19.12.2026) made its screen `-screen`'s size but its
/// output 1280×1024 — despite its help's "default: 1 @ screen's WxH" — and
/// the server keeps the pointer within the outputs: an XTest click at
/// 1885,103 of a 1920×1200 stand landed at 1279,103, on another control.
/// Toolkits also took the output for the monitor. An Xvfb that knows
/// `-crtcs` is told the size; an older one (21.1) already gave the output
/// the screen and refuses the option.
pub(crate) fn xvfb_crtc_args((w, h): (u32, u32)) -> Vec<String> {
    xvfb_crtc_args_for(xvfb_knows_crtcs(), (w, h))
}

fn xvfb_crtc_args_for(knows: bool, (w, h): (u32, u32)) -> Vec<String> {
    if knows {
        vec!["-crtcs".into(), format!("1@{w}x{h}")]
    } else {
        Vec::new()
    }
}

const STAND_W: u32 = sc::STAND_SCREEN.0;

/// The window binary the robot looks for ([`crate::app::App::window_exe`]).
fn window_exe() -> &'static str {
    app().window_exe()
}

/// All environment variables that are valid UTF-8.
fn env_vars_utf8() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// The language of the session: the first of `LANGUAGE`, `LC_ALL`,
/// `LC_MESSAGES`, `LANG` that is not `C`/`POSIX`, else English.
fn env_locale() -> String {
    for name in ["LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(name) {
            let first = value.split(':').next().unwrap_or("").trim();
            if !first.is_empty() && first != "C" && first != "POSIX" {
                return first.to_string();
            }
        }
    }
    String::from("en")
}

/// The stand profile's folders as the scenario format names them.
fn stand_dirs(profile: &Path) -> sc::StandDirs {
    let p = |d: &str| profile.join(d).to_string_lossy().into_owned();
    sc::StandDirs {
        home: p("home"),
        config: p("config"),
        data: p("data"),
        cache: p("cache"),
        state: p("state"),
    }
}

/// Roles a person interacts with. An element of such a role must have a
/// name (a screen reader announces it) and must be focusable.
const INTERACTIVE_ROLES: &[&str] = sc::CONTROL_ROLES;

/// Roles a `choose` step looks in when the scenario names no role.
const CHOICE_ROLES: &[&str] = &[
    "radio button",
    "list item",
    "check box",
    "menu item",
    "radio menu item",
    "push button",
    "toggle button",
    "page tab",
];

/// Roles an `open` step's subsection may have (sidebar rows, sub-tabs).
const SUB_ROLES: &[&str] = &[
    "list item",
    "push button",
    "check box",
    "page tab",
    "radio button",
    "toggle button",
    "menu item",
];

/// Commands the stand window may not run (see [`sc::STAND_BLOCKED_COMMANDS`]).
const BLOCKED_COMMANDS: &[&str] = sc::STAND_BLOCKED_COMMANDS;

// ─────────────────────────────────────────────────────────────────────────────
// AT-SPI access
// ─────────────────────────────────────────────────────────────────────────────

struct Atspi {
    bus: Connection,
}

/// One element of the accessibility tree, as read in one walk.
#[derive(Clone, Debug, Default)]
struct Node {
    obj: Option<ObjRef>,
    depth: usize,
    role: String,
    name: String,
    description: String,
    /// `AccessibleId`: the window's own id of the element, for tools (Qt
    /// Quick: `Accessible.id`); empty — none.
    id: String,
    states: u64,
    actions: Vec<String>,
    editable: bool,
    /// Names of the ancestors (non-empty only), outermost first.
    path: Vec<String>,
    /// The last named element before this one in reading order: where a
    /// person finds the element (containers in QML seldom have names).
    near: String,
    /// On screen as a person sees it: SHOWING, or VISIBLE inside an element
    /// that is on screen. Qt Quick marks the items inside a grid delegate
    /// "offscreen" (VISIBLE without SHOWING) while the delegate itself is
    /// SHOWING; an item of a hidden page is not even VISIBLE.
    shown: bool,
}

impl Node {
    fn has(&self, bit: u32) -> bool {
        self.states & (1u64 << bit) != 0
    }
    fn on_screen(&self) -> bool {
        self.shown || self.has(STATE_SHOWING)
    }
    fn interactive(&self) -> bool {
        INTERACTIVE_ROLES.contains(&self.role.as_str())
    }
    fn where_(&self) -> String {
        let inside = self
            .path
            .last()
            .cloned()
            .unwrap_or_else(|| "(window root)".to_string());
        if self.near.is_empty() {
            inside
        } else {
            format!("{inside}, after \"{}\"", self.near)
        }
    }
    /// Name and description together: what the safety door and the search
    /// look at (Qt puts a field's placeholder into the description).
    fn label(&self) -> String {
        if self.description.is_empty() || self.description == self.name {
            self.name.clone()
        } else {
            format!("{} {}", self.name, self.description)
        }
    }
    fn view(&self) -> NodeView {
        NodeView {
            depth: self.depth,
            role: self.role.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            text: String::new(),
            showing: self.on_screen(),
            pos: None,
        }
    }
    fn short(&self) -> String {
        format!("[{}] \"{}\"", self.role, short(&self.name, 60))
    }
}

fn state_bit(name: &str) -> Option<u32> {
    Some(match name {
        "checked" => STATE_CHECKED,
        "selected" => STATE_SELECTED,
        "sensitive" => STATE_SENSITIVE,
        "enabled" => STATE_ENABLED,
        "focused" => STATE_FOCUSED,
        "focusable" => STATE_FOCUSABLE,
        "showing" => STATE_SHOWING,
        "visible" => STATE_VISIBLE,
        "pressed" => STATE_PRESSED,
        "expanded" => STATE_EXPANDED,
        _ => return None,
    })
}

impl Atspi {
    fn connect(addr: &str) -> Result<Atspi, String> {
        let bus = zbus::blocking::connection::Builder::address(addr)
            .and_then(|b| b.method_timeout(Duration::from_secs(5)).build())
            .map_err(|e| format!("accessibility bus: {e}"))?;
        Ok(Atspi { bus })
    }

    fn call<B, R>(&self, obj: &ObjRef, iface: &str, method: &str, body: &B) -> zbus::Result<R>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
        R: serde::de::DeserializeOwned + zbus::zvariant::Type,
    {
        let msg = self.bus.call_method(
            Some(obj.0.as_str()),
            obj.1.as_str(),
            Some(iface),
            method,
            body,
        )?;
        let body = msg.body();
        // The binding outlives `body`'s borrow of `msg`: returned directly,
        // the temporary would be dropped after `msg`.
        #[allow(clippy::let_and_return)]
        let out = body.deserialize::<R>();
        out
    }

    fn prop(&self, obj: &ObjRef, iface: &str, name: &str) -> Option<OwnedValue> {
        self.call::<_, OwnedValue>(
            obj,
            "org.freedesktop.DBus.Properties",
            "Get",
            &(iface, name),
        )
        .ok()
    }

    fn prop_string(&self, obj: &ObjRef, iface: &str, name: &str) -> String {
        self.prop(obj, iface, name)
            .and_then(|v| String::try_from(v).ok())
            .unwrap_or_default()
    }

    fn children(&self, obj: &ObjRef) -> Vec<ObjRef> {
        self.call::<_, Vec<ObjRef>>(obj, IFACE_ACCESSIBLE, "GetChildren", &())
            .unwrap_or_default()
    }

    fn states(&self, obj: &ObjRef) -> u64 {
        self.call::<_, Vec<u32>>(obj, IFACE_ACCESSIBLE, "GetState", &())
            .map(|v| {
                v.first().copied().unwrap_or(0) as u64
                    | (v.get(1).copied().unwrap_or(0) as u64) << 32
            })
            .unwrap_or(0)
    }

    /// Whether the element's container says it is selected (AT-SPI
    /// `Selection.IsChildSelected`): a GTK icon view (Caja's desktop) keeps
    /// the selection there and never sets SELECTED on the icon itself.
    /// `None` — no parent, or the parent has no Selection interface.
    fn selected_in_parent(&self, node: &Node) -> Option<bool> {
        let obj = node.obj.as_ref()?;
        let parent: ObjRef = self
            .prop(obj, IFACE_ACCESSIBLE, "Parent")
            .and_then(|v| ObjRef::try_from(v).ok())?;
        let ifaces = self
            .call::<_, Vec<String>>(&parent, IFACE_ACCESSIBLE, "GetInterfaces", &())
            .ok()?;
        if !ifaces.iter().any(|i| i == "org.a11y.atspi.Selection") {
            return None;
        }
        let index = self
            .call::<_, i32>(obj, IFACE_ACCESSIBLE, "GetIndexInParent", &())
            .ok()?;
        self.call::<_, bool>(
            &parent,
            "org.a11y.atspi.Selection",
            "IsChildSelected",
            &index,
        )
        .ok()
    }

    fn read(&self, obj: &ObjRef, depth: usize, path: &[String]) -> Node {
        // `GetRoleName`; a toolkit without it (AccessKit: egui, winit)
        // answers `GetRole` with the role's number.
        let role = self
            .call::<_, String>(obj, IFACE_ACCESSIBLE, "GetRoleName", &())
            .ok()
            .filter(|r| !r.is_empty())
            .or_else(|| {
                self.call::<_, u32>(obj, IFACE_ACCESSIBLE, "GetRole", &())
                    .ok()
                    .and_then(role_name)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let states = self.states(obj);
        let ifaces = self
            .call::<_, Vec<String>>(obj, IFACE_ACCESSIBLE, "GetInterfaces", &())
            .unwrap_or_default();
        let actions = if ifaces.iter().any(|i| i == IFACE_ACTION) {
            self.call::<_, Vec<(String, String, String)>>(obj, IFACE_ACTION, "GetActions", &())
                .map(|v| v.into_iter().map(|a| a.0).collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        Node {
            obj: Some(obj.clone()),
            depth,
            role,
            near: String::new(),
            name: self.prop_string(obj, IFACE_ACCESSIBLE, "Name"),
            description: self.prop_string(obj, IFACE_ACCESSIBLE, "Description"),
            id: self.prop_string(obj, IFACE_ACCESSIBLE, "AccessibleId"),
            states,
            actions,
            editable: ifaces.iter().any(|i| i == IFACE_EDITABLE_TEXT),
            path: path.to_vec(),
            shown: false,
        }
    }

    /// Depth-first walk under `root`. With `showing_only`, subtrees that are
    /// not on screen are not entered (pages of other sections stay in the
    /// tree hidden; a scenario looks only at what is on screen).
    fn walk(&self, root: &ObjRef, showing_only: bool) -> Vec<Node> {
        let mut out = Vec::new();
        let mut stack: Vec<(ObjRef, usize, Vec<String>, bool)> =
            vec![(root.clone(), 0, Vec::new(), true)];
        while let Some((obj, depth, path, parent_shown)) = stack.pop() {
            if out.len() >= MAX_NODES {
                break;
            }
            let mut node = self.read(&obj, depth, &path);
            node.shown =
                node.has(STATE_SHOWING) || (parent_shown && depth > 0 && node.has(STATE_VISIBLE));
            node.near = out
                .iter()
                .rev()
                .find(|n: &&Node| !n.name.trim().is_empty())
                .map(|n| short(&n.name, 40))
                .unwrap_or_default();
            let descend = depth < MAX_DEPTH && (!showing_only || depth == 0 || node.shown);
            let shown = node.shown || depth == 0;
            let mut child_path = path;
            if !node.name.trim().is_empty() {
                child_path.push(short(&node.name, 40));
            }
            out.push(node);
            if descend {
                for c in self.children(&obj).into_iter().rev() {
                    stack.push((c, depth + 1, child_path.clone(), shown));
                }
            }
        }
        out
    }

    /// `Ok(true)` — done; `Ok(false)` — sent, but no reply in time: the
    /// action opened a modal window, and Qt answers only when it closes (the
    /// shim's windows run their own event loop inside the click handler).
    fn do_action_raw(&self, node: &Node, action: &str) -> Result<bool, String> {
        let obj = node.obj.as_ref().ok_or("no reference")?;
        let idx = node
            .actions
            .iter()
            .position(|a| a == action)
            .ok_or_else(|| format!("the element has no action \"{action}\""))?;
        match self.call::<_, bool>(obj, IFACE_ACTION, "DoAction", &(idx as i32)) {
            Ok(true) => Ok(true),
            Ok(false) => Err("DoAction returned false".to_string()),
            Err(e) if e.to_string().contains("timed out") => Ok(false),
            Err(e) => Err(format!("DoAction: {e}")),
        }
    }

    fn text_of(&self, obj: &ObjRef) -> String {
        let n = self
            .prop(obj, IFACE_TEXT, "CharacterCount")
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(-1);
        self.call::<_, String>(obj, IFACE_TEXT, "GetText", &(0i32, n))
            .unwrap_or_default()
    }

    /// Screen rectangle of an element (x, y, width, height).
    fn extents(&self, node: &Node) -> Option<(i32, i32, i32, i32)> {
        self.extents_of(node.obj.as_ref()?)
    }

    /// The rectangle as the toolkit gives it, an empty one too (a hidden
    /// item's 0x0): `visible = true` tells "no rectangle" from "zero size".
    fn extents_raw(&self, obj: &ObjRef) -> Option<(i32, i32, i32, i32)> {
        self.call::<_, (i32, i32, i32, i32)>(obj, IFACE_COMPONENT, "GetExtents", &(0u32,))
            .ok()
    }

    fn extents_of(&self, obj: &ObjRef) -> Option<(i32, i32, i32, i32)> {
        self.call::<_, (i32, i32, i32, i32)>(obj, IFACE_COMPONENT, "GetExtents", &(0u32,))
            .ok()
            .filter(|r| r.2 > 0 && r.3 > 0)
    }

    fn dec(&self) -> ObjRef {
        (
            REGISTRY.to_string(),
            OwnedObjectPath::try_from("/org/a11y/atspi/registry/deviceeventcontroller").unwrap(),
        )
    }

    /// A key press through the registry (XTest on the X server of the session).
    fn key(&self, keysym: i32) -> Result<(), String> {
        self.call::<_, ()>(
            &self.dec(),
            "org.a11y.atspi.DeviceEventController",
            "GenerateKeyboardEvent",
            &(keysym, "", KEY_SYM),
        )
        .map_err(|e| format!("GenerateKeyboardEvent: {e}"))
    }

    /// A left click at a screen point through the registry (XTest).
    fn click(&self, x: i32, y: i32) -> Result<(), String> {
        self.call::<_, ()>(
            &self.dec(),
            "org.a11y.atspi.DeviceEventController",
            "GenerateMouseEvent",
            &(x, y, "b1c"),
        )
        .map_err(|e| format!("GenerateMouseEvent: {e}"))
    }

    fn value(&self, obj: &ObjRef) -> Option<f64> {
        self.prop(obj, IFACE_VALUE, "CurrentValue")
            .and_then(|v| f64::try_from(v).ok())
    }

    fn pid_of(&self, bus_name: &str) -> Option<u32> {
        let dbus = (
            "org.freedesktop.DBus".to_string(),
            OwnedObjectPath::try_from("/org/freedesktop/DBus").unwrap(),
        );
        self.call::<_, u32>(
            &dbus,
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            &(bus_name,),
        )
        .ok()
    }

    fn apps(&self) -> Vec<ObjRef> {
        let root: ObjRef = (
            REGISTRY.into(),
            OwnedObjectPath::try_from(ROOT_PATH).unwrap(),
        );
        self.children(&root)
    }
}

fn short(s: &str, max: usize) -> String {
    let s = s.replace('\n', " ");
    if s.chars().count() <= max {
        s
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Processes
// ─────────────────────────────────────────────────────────────────────────────

fn parent_pid(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // "pid (comm) state ppid ..." — comm may hold spaces and parentheses.
    let rest = &stat[stat.rfind(')')? + 1..];
    rest.split_whitespace().nth(1)?.parse().ok()
}

/// Is `pid` the process `ancestor` or one of its descendants?
fn is_descendant(pid: u32, ancestor: u32) -> bool {
    let mut p = pid;
    for _ in 0..64 {
        if p == ancestor {
            return true;
        }
        match parent_pid(p) {
            Some(pp) if pp > 1 => p = pp,
            _ => return false,
        }
    }
    false
}

/// The process of the active X window (`_NET_ACTIVE_WINDOW`), when the
/// session is X11 and `xdotool` is there.
fn x11_active_pid() -> Option<u32> {
    if std::env::var("XDG_SESSION_TYPE").as_deref() != Ok("x11") {
        return None;
    }
    let xdotool = which("xdotool")?;
    let o = Command::new(xdotool)
        .args(["getactivewindow", "getwindowpid"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&o.stdout).trim().parse().ok()
}

fn exe_of(pid: u32) -> Option<PathBuf> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok()
}

fn exe_name(pid: u32) -> String {
    exe_of(pid)
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

/// Whether a Qt GUI library carries the AT-SPI bridge: it names the
/// accessibility bus (`org.a11y.Bus`). A Qt built without it
/// (`-no-feature-accessibility-atspi-bridge`, seen in an AppImage of
/// 08.12.2026) shows no window to a screen reader, nor to the robot.
fn has_atspi_bridge(lib: &[u8]) -> bool {
    lib.windows(12).any(|w| w == b"org.a11y.Bus")
}

/// Why a window that runs is not on the accessibility bus, when its Qt
/// says so: the Qt GUI library mapped by `root` or a process under it.
fn missing_bridge_hint(root: u32) -> String {
    let mut pids = vec![root];
    if let Ok(rd) = std::fs::read_dir("/proc") {
        for e in rd.flatten() {
            if let Ok(p) = e.file_name().to_string_lossy().parse::<u32>() {
                if p != root && is_descendant(p, root) {
                    pids.push(p);
                }
            }
        }
    }
    for pid in pids {
        let maps = std::fs::read_to_string(format!("/proc/{pid}/maps")).unwrap_or_default();
        let Some(lib) = maps
            .lines()
            .filter_map(|l| l.split_whitespace().nth(5))
            .find(|p| p.contains("libQt6Gui.so") || p.contains("libQt5Gui.so"))
        else {
            continue;
        };
        // Read through the process: an AppImage's mount may be private.
        let bytes = std::fs::read(format!("/proc/{pid}/root{lib}"))
            .or_else(|_| std::fs::read(lib))
            .unwrap_or_default();
        if !bytes.is_empty() && !has_atspi_bridge(&bytes) {
            return format!(
                "; its Qt ({lib}, pid {pid}) is built without the AT-SPI bridge: no screen reader sees this window"
            );
        }
        return String::new();
    }
    String::new()
}

fn which(cmd: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(cmd))
        .find(|p| p.is_file())
}

// ─────────────────────────────────────────────────────────────────────────────
// Audit
// ─────────────────────────────────────────────────────────────────────────────

/// Accessibility findings of one screen.
#[derive(Default)]
struct Audit {
    total: usize,
    interactive: usize,
    /// Interactive, no name and no description: a screen reader says only the role.
    unnamed: Vec<String>,
    /// Interactive, no name, but a description (read late, after the role).
    described_only: Vec<String>,
    /// Interactive, the name is only symbols ("🔍", "✕"): a screen reader
    /// reads the emoji name or nothing, not what the button does.
    symbol_only: Vec<String>,
    /// Interactive and enabled, but cannot take keyboard focus.
    not_focusable: Vec<String>,
    /// Has actions but an unknown/filler role: a screen reader cannot tell what it is.
    roleless: Vec<String>,
}

fn audit(nodes: &[Node]) -> Audit {
    // Only what is on screen now: pages of other sections stay in the tree
    // (hidden), and they are audited when the robot opens them. The items
    // of a grid card count too: Qt marks them VISIBLE but not SHOWING.
    let shown: Vec<&Node> = nodes.iter().filter(|n| n.on_screen()).collect();
    let mut a = Audit {
        total: shown.len(),
        ..Default::default()
    };
    for n in shown {
        let label = || format!("[{}] in {}", n.role, n.where_());
        let acts = !n.actions.is_empty()
            && !n
                .actions
                .iter()
                .all(|x| x == "SetFocus" || x == "Set Focus");
        if acts
            && matches!(
                n.role.as_str(),
                "unknown" | "filler" | "invalid" | "redundant object" | ""
            )
        {
            a.roleless.push(format!(
                "{} {{{}}} \"{}\"",
                label(),
                n.actions.join(","),
                short(&n.name, 40)
            ));
        }
        if !n.interactive() {
            continue;
        }
        a.interactive += 1;
        if n.name.trim().is_empty() {
            if n.description.trim().is_empty() {
                a.unnamed.push(label());
            } else {
                a.described_only.push(format!(
                    "{} (description: \"{}\")",
                    label(),
                    short(&n.description, 50)
                ));
            }
        } else if !n.name.chars().any(char::is_alphanumeric) {
            a.symbol_only
                .push(format!("{} \"{}\"", label(), n.name.trim()));
        }
        if n.has(STATE_SENSITIVE) && !n.has(STATE_FOCUSABLE) && n.role != "page tab" {
            a.not_focusable
                .push(format!("{} \"{}\"", label(), short(&n.name, 40)));
        }
    }
    a
}

fn dump_tree(nodes: &[Node]) -> String {
    let mut s = String::new();
    for n in nodes {
        let mut st = String::new();
        for (bit, ch) in [
            (STATE_SHOWING, 'S'),
            (STATE_VISIBLE, 'v'),
            (STATE_SENSITIVE, 's'),
            (STATE_FOCUSABLE, 'F'),
            (STATE_FOCUSED, '*'),
            (STATE_CHECKED, 'c'),
            (STATE_SELECTED, 'x'),
        ] {
            if n.has(bit) {
                st.push(ch);
            }
        }
        let _ = write!(
            s,
            "{}[{}] «{}»",
            "  ".repeat(n.depth),
            n.role,
            short(&n.name, 70)
        );
        if !n.description.is_empty() {
            let _ = write!(s, " ({})", short(&n.description, 60));
        }
        if !n.actions.is_empty() {
            let _ = write!(s, " {{{}}}", n.actions.join(","));
        }
        if n.editable {
            s.push_str(" ✎");
        }
        let _ = writeln!(s, " <{st}>");
    }
    s
}

// ─────────────────────────────────────────────────────────────────────────────
// Stand: Xvfb + private buses + temporary profile + bubblewrap
// ─────────────────────────────────────────────────────────────────────────────

struct Stand {
    display: String,
    xvfb: Child,
    dbus: Child,
    a11y: Option<Child>,
    /// `org.a11y.Bus` and `org.a11y.Status` served on the stand's session
    /// bus ([`serve_a11y_bus`]); dropped with the stand.
    a11y_service: Option<Connection>,
    /// A window manager on the stand (`BRIGHELLA_A11Y_STAND_WM`), as on a desktop.
    wm: Option<Child>,
    window: Option<Child>,
    /// A desktop stand's desktop and wallpaper daemon (stopped before the buses).
    desktop: Vec<Child>,
    /// A desktop stand's daemon and (`[stand] display_spawn = "stand"`) its
    /// display client, shared with the run: `stand_process` stops and starts
    /// them. Stopped first, before `desktop`.
    procs: StandProcsRef,
    profile: PathBuf,
    runtime: PathBuf,
    env: Vec<(String, String)>,
    /// Where the stubs of [`BLOCKED_COMMANDS`] write the refused calls.
    blocked_log: PathBuf,
    /// The bubblewrap command line before the window (empty without bwrap).
    wrap: Vec<String>,
    notes: Vec<String>,
    /// `daemon.log` of the output folder linked to the daemon output file of
    /// the application in the profile (`[stand] window`): a copy replaces the link
    /// before the profile goes.
    linked_logs: Vec<(PathBuf, PathBuf)>,
    /// `[[stand.hold_lock]]` held now, each released by a timer once its
    /// countdown starts ([`Stand::start_lock_clocks`]).
    locks: Vec<HeldLock>,
    /// Presence locks (`kind = "file"`): `(path, flag)` — the shell that starts
    /// the window creates each file and removes it when the flag appears.
    presence: Vec<(String, String)>,
    /// When each lock was released (epoch seconds), by path.
    released: LockReleases,
    /// `[stand] tray`: the watcher served on the stand's session bus and
    /// the items registered with it.
    tray: Option<(Connection, crate::tray::Registered)>,
    /// The stand's screen, `width × height` (`[stand] screen`).
    screen: (u32, u32),
    /// `[stand] window_manager`: started before the window.
    window_manager: Option<String>,
    /// `[stand] window_args`: passed to the window after its path.
    window_args: Vec<String>,
}

/// Release times of the stand's locks (epoch seconds) by path, written by
/// the timer threads.
type LockReleases = std::sync::Arc<std::sync::Mutex<BTreeMap<String, f64>>>;

/// One `[[stand.hold_lock]]` of a running stand.
struct HeldLock {
    path: String,
    kind: crate::stand_system::LockKind,
    seconds: u64,
    after: Option<String>,
    /// What holds it until the countdown starts (taken by the timer).
    hold: Option<LockHold>,
}

enum LockHold {
    /// The open lock file: an fcntl or flock lock of this process.
    Fd(std::fs::File),
    /// The flag file whose creation releases a presence lock.
    Flag(PathBuf),
}

/// Now in epoch seconds.
fn epoch_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Takes an exclusive lock on `file`: a POSIX record lock on the whole file
/// (`fcntl`) or a BSD one (`flock`), without waiting.
fn take_lock(file: &std::fs::File, kind: crate::stand_system::LockKind) -> Result<(), String> {
    use crate::stand_system::LockKind;
    use std::os::fd::AsRawFd;
    let fd = file.as_raw_fd();
    let r = match kind {
        LockKind::Flock => unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) },
        _ => {
            let mut fl: libc::flock = unsafe { std::mem::zeroed() };
            fl.l_type = libc::F_WRLCK as _;
            fl.l_whence = libc::SEEK_SET as _;
            unsafe { libc::fcntl(fd, libc::F_SETLK, &fl) }
        }
    };
    if r != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(())
}

impl Stand {
    fn start(
        out: &Path,
        config: &sc::StandConfig,
        language: Option<&str>,
    ) -> Result<Stand, String> {
        let display = (140..240)
            .find(|n| {
                !Path::new(&format!("/tmp/.X11-unix/X{n}")).exists()
                    && !Path::new(&format!("/tmp/.X{n}-lock")).exists()
            })
            .ok_or("no free display number")?;
        let xvfb = Command::new("Xvfb")
            .args([
                format!(":{display}"),
                "-screen".into(),
                "0".into(),
                format!("{}x{}x24", config.screen_size().0, config.screen_size().1),
                "-nolisten".into(),
                "tcp".into(),
            ])
            .args(xvfb_crtc_args(config.screen_size()))
            .stdout(Stdio::null())
            .stderr(log_file(out, "xvfb.log")?)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("Xvfb did not start: {e}"))?;
        let sock = PathBuf::from(format!("/tmp/.X11-unix/X{display}"));
        let t = Instant::now();
        while !sock.exists() {
            if t.elapsed() > Duration::from_secs(10) {
                return Err("Xvfb did not create its socket in 10 s".into());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut screen_notes = Vec::new();
        if config.screen.is_some() || config.panel.is_some() {
            let (w, h) = config.screen_size();
            screen_notes.push(format!("screen {w}×{h}"));
        }
        if let Some(panel) = config.panel {
            // A panel's strut as the toolkits read it: the root window's
            // _NET_WORKAREA (Qt, GTK: the "available" geometry of the screen).
            let (x, y, w, h) = config.work_area();
            let set = Command::new("xprop")
                .args([
                    "-root",
                    "-f",
                    "_NET_WORKAREA",
                    "32c",
                    "-set",
                    "_NET_WORKAREA",
                ])
                .arg(format!("{x}, {y}, {w}, {h}"))
                .env("DISPLAY", format!(":{display}"))
                .status();
            if !set.is_ok_and(|s| s.success()) {
                return Err("xprop could not set the screen's free area (_NET_WORKAREA)".into());
            }
            screen_notes.push(format!(
                "a panel of {panel} px at the bottom: free area {w}×{h} (_NET_WORKAREA)"
            ));
        }

        // A temporary profile. Short path in the temp dir: XDG_RUNTIME_DIR holds sockets.
        let profile = std::env::temp_dir().join(format!("brighella-{}", std::process::id()));
        for d in [
            "home", "config", "data", "cache", "state", "runtime", "bin", "tmp",
        ] {
            std::fs::create_dir_all(profile.join(d)).map_err(|e| format!("profile: {e}"))?;
        }
        // XDG_RUNTIME_DIR holds sockets (108-byte limit, GTK helpers on the bus
        // fail with "Socket name too long" under a deep TMPDIR): a short path
        // in /tmp when possible, otherwise inside the profile.
        let short_runtime = PathBuf::from(format!("/tmp/bra11y-{}", std::process::id()));
        let runtime = if std::fs::create_dir(&short_runtime).is_ok() {
            short_runtime
        } else {
            profile.join("runtime")
        };
        std::fs::set_permissions(
            &runtime,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .map_err(|e| format!("profile: {e}"))?;
        let mut notes = screen_notes;
        // The application's own preparation first: the scenario's files may
        // then replace any of it.
        app().seed_profile(&stand_dirs(&profile), config, &mut notes)?;
        seed_profile(&profile, config, &mut notes)?;

        // Stubs: a call that would ask for a password (or build from the AUR)
        // is written down and refused.
        let blocked_log = runtime.join("blocked.log");
        let stub = profile.join("bin").join("brighella-blocked");
        let mut replies = Vec::new();
        for (i, r) in config.privileged.iter().enumerate() {
            let file = profile.join("bin").join(format!("brighella-reply-{i}.txt"));
            std::fs::write(&file, &r.output).map_err(|e| format!("stub: {e}"))?;
            replies.push((
                r.contains.clone(),
                file.to_string_lossy().into_owned(),
                r.exit,
            ));
            notes.push(format!(
                "stand: a blocked call with \"{}\" answers with {} lines and exit {} (nothing runs)",
                r.contains,
                r.output.lines().count(),
                r.exit
            ));
        }
        std::fs::write(
            &stub,
            sc::blocked_stub_script(&blocked_log.to_string_lossy(), &replies),
        )
        .map_err(|e| format!("stub: {e}"))?;
        // `[[stand.command]]`: only first in PATH, never over the system copy
        // (a fake that called the real program by name or by /usr/bin then
        // called itself: 12 411 processes, 06.12.2026). The scenario's script
        // sits behind a guard that refuses a nested call of itself, and every
        // fake is tried once before the window starts.
        for c in &config.commands {
            let real = profile
                .join("bin")
                .join(format!("brighella-command-{}", c.name));
            let path = profile.join("bin").join(&c.name);
            let write = |p: &Path, text: &str| -> Result<(), String> {
                std::fs::write(p, text).map_err(|e| format!("stand command {}: {e}", c.name))?;
                std::fs::set_permissions(p, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                    .map_err(|e| format!("stand command {}: {e}", c.name))
            };
            write(&real, &c.text)?;
            write(
                &path,
                &sc::stand_command_guard(&c.name, &real.to_string_lossy()),
            )?;
            check_not_recursive(&path, &profile.join("bin"))?;
            notes.push(format!(
                "stand command {} (first in PATH; tried once: no nested calls)",
                c.name
            ));
        }
        std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .map_err(|e| format!("stub: {e}"))?;
        for c in BLOCKED_COMMANDS {
            let _ = std::os::unix::fs::symlink(&stub, profile.join("bin").join(c));
        }

        let p = |d: &str| profile.join(d).to_string_lossy().into_owned();
        let host_path = hide_programs(
            &std::env::var("PATH").unwrap_or_default(),
            &config.hide,
            &profile.join("hidden-path"),
        )?;
        for h in &config.hide {
            notes.push(format!("hidden from the window: {h} (PATH without it)"));
        }
        let path = format!("{}:{}", p("bin"), host_path);
        let mut env: Vec<(String, String)> = env_vars_utf8()
            .into_iter()
            .filter(|(k, _)| inherit_var(k))
            .collect();
        if let Some(lang) = language {
            set_language(&mut env, lang);
        }
        // Grey antialiasing of Qt Quick text: with the default, the stand drew
        // some labels with subpixel (coloured) edges and others grey, a
        // different mix on every run (up to 1.35 % of the window differing
        // with nothing changed), which no `compare` tolerance can tell from a
        // regression. A scenario's `[stand] env` may still set it.
        env.retain(|(k, _)| k != "QSG_DISTANCEFIELD_ANTIALIASING");
        env.push(("QSG_DISTANCEFIELD_ANTIALIASING".into(), "gray".into()));
        // Qt's own messages into the window's output (`window.log`), not the
        // system journal it picks when stderr is not a terminal: `no_warnings`
        // and `[stand] warnings` read them there.
        env.retain(|(k, _)| k != "QT_FORCE_STDERR_LOGGING");
        env.push(("QT_FORCE_STDERR_LOGGING".into(), "1".into()));
        // AppImages the window starts (the bundled waywallen daemon of the deb
        // and rpm packages, /usr/lib/rexon/engine/waywallen.AppImage) cannot
        // mount themselves on the stand: under bubblewrap (no_new_privs) the
        // setuid fusermount does not work, and a container has no FUSE at all.
        // The release check of packaging/ci caught it: "Cannot mount AppImage"
        // and a Wallpaper Engine tab without its engine. Extracting instead of
        // mounting runs the same program.
        env.retain(|(k, _)| k != "APPIMAGE_EXTRACT_AND_RUN");
        env.push(("APPIMAGE_EXTRACT_AND_RUN".into(), "1".into()));
        // ...into the profile, not /tmp: the AppImage runtime removes its
        // /tmp/appimage_extracted_<md5> only when its child exits on its own,
        // and the stand stops the window with a signal to the whole group, so
        // every run left 1.2–1.5 GB in /tmp (RAM on many machines). The profile
        // goes with the stand, and two stands no longer share one extracted tree.
        env.retain(|(k, _)| k != "TMPDIR");
        env.push((
            "TMPDIR".into(),
            profile.join("tmp").to_string_lossy().into_owned(),
        ));
        for (k, v) in &config.env {
            env.retain(|(ek, _)| ek != k);
            env.push((k.clone(), v.clone()));
        }
        if let Some(kind) = config.desktop.as_deref() {
            for (k, v) in [
                ("XDG_CURRENT_DESKTOP", ds::current_desktop(kind)),
                ("XDG_SESSION_TYPE", "x11"),
                // Under Xvfb GTK takes the clicks of the XTest pointer only
                // from the core device.
                ("GDK_CORE_DEVICE_EVENTS", "1"),
                // The display client writes every click it forwards at trace.
                ("RUST_LOG", "info,waywallen_x11=trace"),
            ] {
                if !config.env.contains_key(k) {
                    env.retain(|(ek, _)| ek != k);
                    env.push((k.to_string(), v.to_string()));
                }
            }
        }
        env.retain(|(k, _)| k != "PATH");
        env.extend([
            ("PATH".to_string(), path),
            ("DISPLAY".into(), format!(":{display}")),
            ("HOME".into(), p("home")),
            ("XDG_CONFIG_HOME".into(), p("config")),
            ("XDG_DATA_HOME".into(), p("data")),
            ("XDG_CACHE_HOME".into(), p("cache")),
            ("XDG_STATE_HOME".into(), p("state")),
            (
                "XDG_RUNTIME_DIR".into(),
                runtime.to_string_lossy().into_owned(),
            ),
            // No system bus: nothing reaches polkit or system services.
            (
                "DBUS_SYSTEM_BUS_ADDRESS".into(),
                format!("unix:path={}/no-system-bus", runtime.display()),
            ),
            ("QT_QPA_PLATFORM".into(), "xcb".into()),
            ("QT_LINUX_ACCESSIBILITY_ALWAYS_ON".into(), "1".into()),
            ("QT_ACCESSIBILITY".into(), "1".into()),
            ("LIBGL_ALWAYS_SOFTWARE".into(), "1".into()),
        ]);
        // The application's stand defaults, unless the scenario's `[stand]
        // env` sets the same variable: a scenario that wants Rexon's
        // first-run wizard (`REXON_FIRST_RUN = "force"`) must get it.
        for (k, v) in app().stand_env() {
            if !config.env.contains_key(&k) {
                env.retain(|(ek, _)| *ek != k);
                env.push((k, v));
            }
        }
        if !env.iter().any(|(k, _)| k == "XDG_SESSION_TYPE") {
            env.push(("XDG_SESSION_TYPE".into(), "x11".into()));
        }
        // `[stand.network]`: every connection of the window through the
        // stand's proxy, which holds back and cuts those to the slow hosts.
        if let Some(net) = &config.network {
            let log = out.join("network.log");
            let port = crate::stand_network::start(net.clone(), log.clone())?;
            let url = format!("http://127.0.0.1:{port}");
            for k in [
                "HTTPS_PROXY",
                "https_proxy",
                "HTTP_PROXY",
                "http_proxy",
                "ALL_PROXY",
                "all_proxy",
            ] {
                env.retain(|(ek, _)| ek != k);
                env.push((k.into(), url.clone()));
            }
            for k in ["NO_PROXY", "no_proxy"] {
                env.retain(|(ek, _)| ek != k);
                env.push((k.into(), "localhost,127.0.0.1".into()));
            }
            notes.push(format!(
                "network: through the stand's proxy {url}; {} wait {:.1} s, {:.0} % dropped, {:.0} % cut half-way (log {})",
                if net.slow.is_empty() {
                    "every host".to_string()
                } else {
                    net.slow.join(", ")
                },
                net.delay,
                net.drop * 100.0,
                net.cut * 100.0,
                log.display()
            ));
        }

        // `[[stand.hold_lock]]`: taken now, before the window exists; a
        // timer releases each once its countdown starts.
        let mut locks = Vec::new();
        let mut presence = Vec::new();
        let mut lock_views = Vec::new();
        for (i, l) in config.hold_locks.iter().enumerate() {
            use crate::stand_system::{LockKind, SystemView};
            let dir = profile.join("locks");
            std::fs::create_dir_all(&dir).map_err(|e| format!("stand lock: {e}"))?;
            let kind = l.kind();
            let hold = match kind {
                LockKind::File => {
                    let flag = dir.join(format!("release-{i}"));
                    presence.push((l.path.clone(), flag.to_string_lossy().into_owned()));
                    lock_views.push((l.path.clone(), SystemView::Creatable));
                    LockHold::Flag(flag)
                }
                LockKind::Fcntl | LockKind::Flock => {
                    let file_path = dir.join(format!("lock-{i}"));
                    let file = std::fs::OpenOptions::new()
                        .read(true)
                        .write(true)
                        .create(true)
                        .truncate(false)
                        .open(&file_path)
                        .map_err(|e| format!("stand lock {}: {e}", l.path))?;
                    take_lock(&file, kind).map_err(|e| format!("stand lock {}: {e}", l.path))?;
                    lock_views.push((
                        l.path.clone(),
                        SystemView::Bind {
                            src: file_path.to_string_lossy().into_owned(),
                            rw: true,
                        },
                    ));
                    LockHold::Fd(file)
                }
            };
            notes.push(format!(
                "lock {} ({}) held by the stand, released {} s after {}",
                l.path,
                kind.word(),
                l.seconds,
                l.after
                    .as_deref()
                    .map(|a| format!("the step \"{a}\""))
                    .unwrap_or_else(|| "the window starts".into())
            ));
            locks.push(HeldLock {
                path: l.path.clone(),
                kind,
                seconds: l.seconds,
                after: l.after.clone(),
                hold: Some(hold),
            });
        }

        let wrap = match which("bwrap") {
            Some(bwrap) => bwrap_args(
                &bwrap, &profile, &runtime, &stub, config, lock_views, &mut notes,
            )?,
            None => {
                if !config.share.is_empty() {
                    return Err(
                        "[stand] share needs bubblewrap (bwrap), it is not installed".into(),
                    );
                }
                if !config.privileged.is_empty() {
                    return Err(
                        "[[stand.privileged]] needs bubblewrap (bwrap), it is not installed".into(),
                    );
                }
                if config.changes_system() {
                    return Err(
                        "[stand] distro, os_release, system_file and hold_lock need bubblewrap (bwrap), it is not installed"
                            .into(),
                    );
                }
                // The seeded store cache is read before the network anyway:
                // the run goes on, only no longer proves it needs no network.
                if config.offline {
                    notes.push(
                        "offline: NOT applied, bwrap not found (the window may reach the network)"
                            .into(),
                    );
                }
                notes.push("bwrap not found: the live HOME is NOT read-only for the stand window; pkexec/sudo are blocked only through PATH".into());
                Vec::new()
            }
        };

        let mut cmd = Command::new("dbus-daemon");
        cmd.args(["--session", "--nofork", "--print-address=1"])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdout(Stdio::piped())
            .stderr(log_file(out, "dbus.log")?)
            .process_group(0);
        let mut dbus = cmd
            .spawn()
            .map_err(|e| format!("dbus-daemon did not start: {e}"))?;
        let mut line = String::new();
        BufReader::new(dbus.stdout.take().ok_or("no output from dbus-daemon")?)
            .read_line(&mut line)
            .map_err(|e| format!("bus address: {e}"))?;
        let addr = line.trim().to_string();
        if addr.is_empty() {
            return Err("dbus-daemon printed no address".into());
        }
        env.push(("DBUS_SESSION_BUS_ADDRESS".into(), addr.clone()));
        let tray = if config.tray {
            let t = crate::tray::serve_watcher(&addr)?;
            notes.push(
                "tray: a StatusNotifierWatcher on the stand's session bus (the robot is its host)"
                    .into(),
            );
            Some(t)
        } else {
            None
        };
        Ok(Stand {
            display: format!(":{display}"),
            xvfb,
            dbus,
            a11y: None,
            a11y_service: None,
            wm: None,
            window: None,
            desktop: Vec::new(),
            // The window's sandbox: a daemon the application started runs in
            // it, and `stand_process` starts it again the same way.
            procs: std::sync::Arc::new(std::sync::Mutex::new(StandProcs {
                wrap: wrap.clone(),
                env: env.clone(),
                ..Default::default()
            })),
            profile,
            runtime,
            env,
            blocked_log,
            wrap,
            notes,
            linked_logs: Vec::new(),
            locks,
            presence,
            released: Default::default(),
            tray,
            screen: config.screen_size(),
            window_manager: config.window_manager.clone(),
            window_args: config.window_args.clone(),
        })
    }

    /// Starts the countdown of every lock whose `after` is `after` (`None`:
    /// the locks counted from the window's start); returns a line for the
    /// journal per lock.
    fn start_lock_clocks(&mut self, after: Option<&str>) -> Vec<String> {
        let mut lines = Vec::new();
        for l in self.locks.iter_mut() {
            if l.after.as_deref() != after {
                continue;
            }
            let Some(hold) = l.hold.take() else { continue };
            let (path, secs, released) = (l.path.clone(), l.seconds, self.released.clone());
            let kind = l.kind;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(secs));
                match hold {
                    LockHold::Fd(file) => {
                        if kind == crate::stand_system::LockKind::Flock {
                            use std::os::fd::AsRawFd;
                            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
                        }
                        // Closing the file drops an fcntl lock of this process.
                        drop(file);
                    }
                    LockHold::Flag(flag) => {
                        let _ = std::fs::write(&flag, "");
                    }
                }
                if let Ok(mut m) = released.lock() {
                    m.insert(path, epoch_now());
                }
            });
            lines.push(format!(
                "stand: lock {} ({}) is released in {secs} s",
                l.path,
                l.kind.word()
            ));
        }
        lines
    }

    /// Starts the stand's own accessibility bus and returns a connection to it.
    fn atspi(&mut self, out: &Path) -> Result<Atspi, String> {
        // The accessibility bus is the stand's own `dbus-daemon` with the
        // at-spi2 configuration: the registry is exec-activated from its
        // service directory. The bus launcher (`org.a11y.Bus`) is not used —
        // built with dbus-broker it activates the registry through the
        // systemd user manager, which the private session bus does not have
        // ("unit failed"). A fixed address, known before the bus starts: the
        // registry inherits the bus's environment and must find the same bus
        // (otherwise it asks `org.a11y.Bus` and lands on another one).
        let conf = [
            "/usr/share/defaults/at-spi2/accessibility.conf",
            "/etc/at-spi2/accessibility.conf",
        ]
        .into_iter()
        .find(|p| Path::new(p).exists())
        .ok_or("no accessibility.conf (is at-spi2-core installed?)")?;
        let fixed = format!("unix:path={}", self.runtime.join("a11y-bus").display());
        let mut a11y = Command::new("dbus-daemon")
            .args([
                format!("--config-file={conf}").as_str(),
                format!("--address={fixed}").as_str(),
                "--nofork",
                "--print-address=1",
            ])
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env("AT_SPI_BUS_ADDRESS", &fixed)
            .stdout(Stdio::piped())
            .stderr(log_file(out, "dbus.log")?)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("the accessibility bus did not start: {e}"))?;
        let mut line = String::new();
        BufReader::new(
            a11y.stdout
                .take()
                .ok_or("no output from the accessibility bus")?,
        )
        .read_line(&mut line)
        .map_err(|e| format!("accessibility bus address: {e}"))?;
        self.a11y = Some(a11y);
        let addr = line.trim().to_string();
        if addr.is_empty() {
            return Err("the accessibility bus printed no address".into());
        }
        // Exported to the window: Qt connects to it directly.
        self.env.push(("AT_SPI_BUS_ADDRESS".into(), addr.clone()));
        // Toolkits that do not read AT_SPI_BUS_ADDRESS ask the session bus:
        // AccessKit (egui, winit) looks up `org.a11y.Bus` there and stays
        // silent until its `org.a11y.Status.IsEnabled` says an assistive
        // technology is listening. The stand answers both itself.
        match serve_a11y_bus(&self.env, &addr) {
            Ok(c) => self.a11y_service = Some(c),
            Err(e) => self.notes.push(format!(
                "org.a11y.Bus not served on the stand's session bus ({e}): only toolkits that read AT_SPI_BUS_ADDRESS (Qt, GTK) appear"
            )),
        }
        Atspi::connect(&addr)
    }

    /// There is no window manager on the stand: the window keeps its minimum
    /// size and a grid shows two rows. Spread the windows of the process
    /// over the stand's screen (only the stand's own X server).
    fn maximize(&self, pid: u32) -> String {
        self.resize(pid, None)
    }

    /// Spreads the window over the stand screen, or sets it to `size` (a
    /// maximized window of a smaller screen: `[stand] window_size`).
    fn resize(&self, pid: u32, size: Option<[u32; 2]>) -> String {
        let [w, h] = size.unwrap_or([self.screen.0, self.screen.1]);
        let Some(xdotool) = which("xdotool") else {
            return "no xdotool: the window keeps its own size".into();
        };
        let ids = Command::new(&xdotool)
            .args(["search", "--onlyvisible", "--pid", &pid.to_string()])
            .env("DISPLAY", &self.display)
            .output()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for id in &ids {
            let _ = Command::new(&xdotool)
                .args(["windowmove", id, "0", "0"])
                .env("DISPLAY", &self.display)
                .status();
            let _ = Command::new(&xdotool)
                .args(["windowsize", id, &w.to_string(), &h.to_string()])
                .env("DISPLAY", &self.display)
                .status();
        }
        format!("window resized to {w}×{h} ({} X window(s))", ids.len())
    }

    fn launch(&mut self, window: &Path, out: &Path) -> Result<u32, String> {
        // `BRIGHELLA_A11Y_STAND_WM=marco` (or another window manager) on the
        // stand's own display: frames, reparenting and focus as on a desktop.
        if let Some(wm) = env_var("A11Y_STAND_WM").or_else(|| self.window_manager.clone()) {
            if !wm.is_empty() && self.wm.is_none() {
                let child = Command::new(&wm)
                    .env_clear()
                    .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                    .stdout(log_file(out, "wm.log")?)
                    .stderr(log_file(out, "wm.log")?)
                    .process_group(0)
                    .spawn()
                    .map_err(|e| format!("{wm}: {e}"))?;
                self.wm = Some(child);
                self.notes
                    .push(format!("window manager on the stand: {wm}"));
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        let mut cmd = if self.wrap.is_empty() {
            Command::new(window)
        } else if !self.presence.is_empty() {
            // Presence locks live in the sandbox's own overlay: a shell inside
            // creates and removes them, then becomes the window.
            let mut c = Command::new(&self.wrap[0]);
            c.args(&self.wrap[1..])
                .args(["--", "/bin/sh", "-c"])
                .arg(crate::stand_system::presence_lock_script(&self.presence))
                .arg("brighella-locks")
                .arg(window);
            c
        } else {
            let mut c = Command::new(&self.wrap[0]);
            c.args(&self.wrap[1..]).arg("--").arg(window);
            c
        };
        cmd.args(&self.window_args);
        cap_tasks(&mut cmd);
        let child = cmd
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdout(log_file(out, "window.log")?)
            .stderr(log_file(out, "window.log")?)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("{}: {e}", window.display()))?;
        let pid = child.id();
        self.window = Some(child);
        Ok(pid)
    }

    /// A command of the stand: its environment, through bubblewrap when the
    /// stand has it (the live HOME read-only), in a process group of its own.
    fn command(&self, argv: &[&str]) -> Command {
        let mut c = if self.wrap.is_empty() {
            Command::new(argv[0])
        } else {
            let mut c = Command::new(&self.wrap[0]);
            c.args(&self.wrap[1..]).arg("--").arg(argv[0]);
            c
        };
        c.args(&argv[1..])
            .env_clear()
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::null())
            .process_group(0);
        c
    }

    /// Raises the desktop of a desktop stand: the settings into the stand's
    /// own dconf, the display manifest naming `client` (`None`: the packaged
    /// mode, no manifest from the stand), the window manager, the file
    /// manager's desktop, the wallpaper daemon `daemon`; then tells the daemon
    /// to find the stand's library and show the wallpaper. With `[stand]
    /// window` the daemon is left to the application (it starts it, as for a person) and
    /// its output file is linked as `daemon.log`. Every step goes into
    /// `notes`. With `[stand] web_page` the application's wallpaper host
    /// shows the page instead of the daemon (`host.log`). Returns the
    /// process id of the desktop.
    fn start_desktop(
        &mut self,
        out: &Path,
        config: &sc::StandConfig,
        shows: Shows,
    ) -> Result<u32, String> {
        let kind = config.desktop.as_deref().ok_or("not a desktop stand")?;
        for (schema, key, value) in ds::settings(kind) {
            let st = self
                .command(&["gsettings", "set", schema, key, value])
                .stdout(Stdio::null())
                .stderr(log_file(out, "desktop.log")?)
                .status()
                .map_err(|e| format!("gsettings: {e}"))?;
            if !st.success() {
                return Err(format!(
                    "gsettings set {schema} {key} {value} failed (see desktop.log)"
                ));
            }
        }
        self.notes.push(format!(
            "desktop {kind}: settings in the stand's own dconf: {}",
            ds::settings(kind)
                .iter()
                .map(|(s, k, v)| format!("{s} {k}={v}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
        match shows {
            Shows::Host(_) => {}
            Shows::Daemon {
                client: Some(client),
                ..
            } => {
                let displays = self.profile.join("data").join("waywallen").join("displays");
                std::fs::create_dir_all(&displays).map_err(|e| format!("displays: {e}"))?;
                std::fs::write(
                    displays.join("x11.toml"),
                    ds::display_manifest(
                        &client.to_string_lossy(),
                        kind,
                        config.display_spawn.as_deref() == Some("stand"),
                    ),
                )
                .map_err(|e| format!("display manifest: {e}"))?;
                self.notes.push(format!(
                    "display client (manifest $XDG_DATA_HOME/waywallen/displays/x11.toml): {}",
                    client.display()
                ));
            }
            Shows::Daemon { client: None, .. } => self.notes.push(
                format!("display client: packaged — no manifest from the stand, the daemon picks what the packages (and {}) give it", app().name()),
            ),
        }

        let wm = ds::window_manager(kind);
        let child = self
            .command(&wm)
            .stdout(log_file(out, "wm.log")?)
            .stderr(log_file(out, "wm.log")?)
            .spawn()
            .map_err(|e| format!("{}: {e}", wm[0]))?;
        self.wm = Some(child);
        let display = self.display.clone();
        wait_until(Duration::from_secs(15), || {
            x_output(&display, &["xprop", "-root", "_NET_SUPPORTING_WM_CHECK"])
                .contains("window id")
        })
        .map_err(|_| format!("{} did not start in 15 s (see wm.log)", wm[0]))?;
        self.notes.push(format!("window manager: {}", wm.join(" ")));
        if let Some(rgb) = config.background.as_deref().and_then(sc::parse_rgb) {
            set_root_background(&display, rgb)?;
            self.notes.push(format!(
                "desktop background: #{:02x}{:02x}{:02x} (root pixmap, _XROOTPMAP_ID)",
                rgb[0], rgb[1], rgb[2]
            ));
        }

        let desk = ds::desktop_command(kind);
        let mut cmd = self.command(&desk);
        // SAFETY: only setrlimit between fork and exec (async-signal-safe).
        unsafe {
            cmd.pre_exec(|| {
                let lim = libc::rlimit {
                    rlim_cur: ds::DESKTOP_DATA_LIMIT as libc::rlim_t,
                    rlim_max: ds::DESKTOP_DATA_LIMIT as libc::rlim_t,
                };
                if libc::setrlimit(libc::RLIMIT_DATA, &lim) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd
            .stdout(log_file(out, "desktop.log")?)
            .stderr(log_file(out, "desktop.log")?)
            .spawn()
            .map_err(|e| format!("{}: {e}", desk[0]))?;
        let owner = child.id();
        self.desktop.push(child);
        wait_until(Duration::from_secs(30), || icon_window(&display).is_ok()).map_err(|_| {
            format!(
                "{} showed no desktop window in 30 s (see desktop.log)",
                desk[0]
            )
        })?;
        self.notes.push(format!(
            "desktop: {} (data limit {} MiB)",
            desk.join(" "),
            ds::DESKTOP_DATA_LIMIT >> 20
        ));

        if let (Shows::Host(host), Some(page)) = (shows, config.web_page.as_deref()) {
            let page = stand_dirs(&self.profile)
                .resolve(page)
                .ok_or_else(|| format!("web_page {page}: not a stand path"))?;
            let argv = host.argv(&page);
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            let child = self
                .command(&refs)
                .stdout(log_file(out, "host.log")?)
                .stderr(log_file(out, "host.log")?)
                .spawn()
                .map_err(|e| format!("{}: {e}", host.binary.display()))?;
            self.desktop.push(child);
            self.notes
                .push(format!("wallpaper host: {}", argv.join(" ")));
            return Ok(owner);
        }
        let Shows::Daemon { daemon, .. } = shows else {
            return Err("the wallpaper host needs [stand] web_page".into());
        };
        if config.window {
            // The application starts the daemon itself; it names its output.
            let target = app()
                .window_daemon_log(&stand_dirs(&self.profile))
                .ok_or_else(|| {
                    format!(
                        "[stand] window: {} does not say where its wallpaper daemon writes",
                        app().name()
                    )
                })?;
            let link = out.join("daemon.log");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&target, &link)
                .map_err(|e| format!("daemon.log link: {e}"))?;
            self.linked_logs.push((link, target.clone()));
            self.notes.push(format!(
                "wallpaper daemon: left to {} (its output: {}, linked as daemon.log)",
                app().name(),
                target.display()
            ));
            return Ok(owner);
        }
        let wallpaper = config.wallpaper.as_deref().ok_or("no wallpaper")?;
        let port = free_port()?;
        let mut argv: Vec<String> = vec![
            daemon.to_string_lossy().into_owned(),
            "--no-ui".into(),
            "--no-tray".into(),
            "--ws-port".into(),
            port.to_string(),
        ];
        let engine = app().wallpaper_engine();
        // A fallback daemon (a Flatpak app) runs in a sandbox that does not
        // see the engine folder: it gets no --plugin.
        if let Some(engine) = engine
            .engine_dir
            .filter(|e| e.join("plugins").is_dir())
            .filter(|_| !engine.fallback_daemons.iter().any(|f| f == daemon))
        {
            argv.extend(["--plugin".into(), engine.to_string_lossy().into_owned()]);
        }
        {
            let mut procs = self.procs.lock().unwrap_or_else(|e| e.into_inner());
            procs.env = self.env.clone();
            procs.wrap = self.wrap.clone();
            procs.out = out.to_path_buf();
            procs.daemon_argv = argv.clone();
            procs.daemon_port = port;
            procs.start("daemon")?;
        }
        self.notes
            .push(format!("wallpaper daemon: {}", argv.join(" ")));
        wait_until(Duration::from_secs(30), || {
            std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
        })
        .map_err(|_| "the wallpaper daemon did not listen in 30 s (see daemon.log)".to_string())?;
        if config.display_spawn.as_deref() == Some("stand") {
            let Shows::Daemon {
                client: Some(client),
                ..
            } = shows
            else {
                return Err("[stand] display_spawn = \"stand\" needs a display client path".into());
            };
            let argv =
                ds::stand_client_argv(&client.to_string_lossy(), &self.runtime.to_string_lossy());
            let mut procs = self.procs.lock().unwrap_or_else(|e| e.into_inner());
            procs.client_argv = argv.clone();
            procs.start("client")?;
            self.notes.push(format!(
                "display client started by the stand (outlives the daemon; client.log): {}",
                argv.join(" ")
            ));
        }
        let shown = show_wallpaper(port, wallpaper).map_err(|e| {
            let log = std::fs::read_to_string(out.join("daemon.log")).unwrap_or_default();
            match ds::last_daemon_error(&log) {
                Some(l) => format!("{e}; the daemon's last error: {l}"),
                None => e,
            }
        })?;
        self.notes.push(format!("wallpaper {wallpaper}: {shown}"));
        Ok(owner)
    }
}

/// [`StandProcs`] shared by the stand and the run.
type StandProcsRef = std::sync::Arc<std::sync::Mutex<StandProcs>>;

/// The wallpaper daemon of a desktop stand and the display client the stand
/// starts itself: their command lines and environment, so a `stand_process`
/// step stops one and starts it again the same way, its output going on in
/// the same log.
#[derive(Default)]
struct StandProcs {
    env: Vec<(String, String)>,
    wrap: Vec<String>,
    out: PathBuf,
    daemon_argv: Vec<String>,
    /// The daemon's control plane port (`--ws-port`): it listens again there.
    daemon_port: u16,
    daemon: Option<Child>,
    /// The working folder the daemon starts in (`None`: the robot's own) —
    /// the one a daemon the application started ran in.
    daemon_cwd: Option<PathBuf>,
    client_argv: Vec<String>,
    client: Option<Child>,
}

impl StandProcs {
    fn slot(&mut self, which: &str) -> (&mut Option<Child>, &[String]) {
        if which == "client" {
            (&mut self.client, &self.client_argv)
        } else {
            (&mut self.daemon, &self.daemon_argv)
        }
    }

    /// Starts `which` ("daemon" | "client"), its output appended to
    /// `<which>.log`, in a process group of its own. Returns its pid.
    fn start(&mut self, which: &str) -> Result<u32, String> {
        let (env, wrap, out) = (self.env.clone(), self.wrap.clone(), self.out.clone());
        let cwd = (which == "daemon")
            .then(|| self.daemon_cwd.clone())
            .flatten();
        let (slot, argv) = self.slot(which);
        if argv.is_empty() {
            return Err(format!("the stand has no {which} to start"));
        }
        if let Some(c) = slot.as_mut() {
            if matches!(c.try_wait(), Ok(None)) {
                return Err(format!("the {which} runs already (pid {})", c.id()));
            }
        }
        let mut cmd = if wrap.is_empty() {
            Command::new(&argv[0])
        } else {
            let mut c = Command::new(&wrap[0]);
            c.args(&wrap[1..]).arg("--").arg(&argv[0]);
            c
        };
        if let Some(dir) = cwd.filter(|d| d.is_dir()) {
            cmd.current_dir(dir);
        }
        let log = format!("{which}.log");
        let child = cmd
            .args(&argv[1..])
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::null())
            .stdout(log_file(&out, &log)?)
            .stderr(log_file(&out, &log)?)
            .process_group(0)
            .spawn()
            .map_err(|e| format!("{}: {e}", argv[0]))?;
        let pid = child.id();
        *slot = Some(child);
        Ok(pid)
    }

    /// Stops the wallpaper daemon the application started itself (`pid`, not
    /// our child) with `signal`, as a service manager restarting it would,
    /// and keeps how it ran — command line, environment, working folder — so
    /// that `start` brings the same daemon up again, then as the stand's own
    /// (its output in `daemon.log`, stopped with the stand).
    fn stop_app_daemon(&mut self, pid: u32, signal: &str) -> Result<String, String> {
        let (mut argv, env, cwd) = process_launch(pid)
            .ok_or_else(|| format!("the daemon (pid {pid}) cannot be read in /proc"))?;
        // argv[0] that names no file (an AppImage's, a renamed one) cannot be
        // run again: the file the process ran is taken instead.
        let runnable = |a: &str| {
            if a.contains('/') {
                Path::new(a).is_file()
            } else {
                which(a).is_some()
            }
        };
        if !runnable(&argv[0]) {
            if let Some(exe) = exe_of(pid).filter(|e| e.is_file()) {
                argv[0] = exe.to_string_lossy().into_owned();
            }
        }
        let sig = if signal == "KILL" {
            libc::SIGKILL
        } else {
            libc::SIGTERM
        };
        // SAFETY: a signal to a process found under the robot, by its pid.
        unsafe {
            libc::kill(pid as i32, sig);
        }
        wait_until(Duration::from_secs(10), || process_gone(pid)).map_err(|_| {
            format!("the application's daemon (pid {pid}) did not exit within 10 s of SIG{signal}")
        })?;
        std::thread::sleep(Duration::from_secs(2));
        let left = group_members(pid as i32);
        if !left.is_empty() {
            // SAFETY: the group still has members, so it is still the one the
            // daemon led (the application starts it in a session of its own).
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
        self.daemon_port = ws_port(&argv).unwrap_or(0);
        self.daemon_argv = argv;
        self.env = env;
        self.daemon_cwd = Some(cwd);
        Ok(format!(
            "SIG{signal} to the application's daemon (pid {pid}): exited{}",
            if left.is_empty() {
                String::new()
            } else {
                format!("; left in its group and stopped: {}", left.join(", "))
            }
        ))
    }

    /// Sends `signal` ("TERM" | "KILL") to `which` itself — not to its
    /// group: what it started goes the way it would on a person's machine
    /// (the daemon's children by its own cleanup or their parent-death
    /// signal) — and waits up to 10 s for it to exit. Members of its group
    /// still there 2 s later are stopped (the group cannot belong to anyone
    /// else while it has members) and named in the answer.
    fn stop(&mut self, which: &str, signal: &str) -> Result<String, String> {
        let (slot, _) = self.slot(which);
        let Some(mut child) = slot.take() else {
            return Err(format!("the stand's {which} is not running"));
        };
        let pid = child.id() as i32;
        if let Ok(Some(st)) = child.try_wait() {
            return Err(format!(
                "the stand's {which} (pid {pid}) had exited already: {st}"
            ));
        }
        let sig = if signal == "KILL" {
            libc::SIGKILL
        } else {
            libc::SIGTERM
        };
        // SAFETY: a signal to our own child, by its pid.
        unsafe {
            libc::kill(pid, sig);
        }
        let t = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st.to_string(),
                _ if t.elapsed() > Duration::from_secs(10) => {
                    stop_group(&mut child);
                    return Err(format!(
                        "the {which} (pid {pid}) did not exit within 10 s of SIG{signal}; its group was stopped"
                    ));
                }
                _ => std::thread::sleep(Duration::from_millis(100)),
            }
        };
        std::thread::sleep(Duration::from_secs(2));
        let left = group_members(pid);
        if !left.is_empty() {
            // SAFETY: the group still has members, so it is still the one
            // our child led.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        Ok(format!(
            "SIG{signal} to the {which} (pid {pid}): {status}{}",
            if left.is_empty() {
                String::new()
            } else {
                format!("; left in its group and stopped: {}", left.join(", "))
            }
        ))
    }
}

/// The file names a wallpaper daemon of the application runs under: its
/// system package's daemon, `waywallen` in PATH and the fallbacks, in this
/// order, without repeats.
fn daemon_names(engine: &crate::app::WallpaperEngine) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let in_path = PathBuf::from("waywallen");
    let paths = engine
        .system_daemon
        .iter()
        .chain(std::iter::once(&in_path))
        .chain(engine.fallback_daemons.iter());
    for p in paths {
        if let Some(n) = p.file_name().map(|n| n.to_string_lossy().into_owned()) {
            if !n.is_empty() && !names.contains(&n) {
                names.push(n);
            }
        }
    }
    names
}

/// A process is a daemon of `names` when the file it runs, or the first
/// word of its command line, has one of those names (an AppImage daemon
/// runs its runtime, but keeps its own name in argv[0]).
fn is_daemon_process(exe: &str, argv0: &str, names: &[String]) -> bool {
    let base = |p: &str| {
        Path::new(p)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let (exe, argv0) = (base(exe), base(argv0));
    names.iter().any(|n| *n == exe || *n == argv0)
}

/// The `--ws-port N` (or `--ws-port=N`) of a daemon command line.
fn ws_port(argv: &[String]) -> Option<u16> {
    argv.iter()
        .enumerate()
        .find_map(|(i, a)| match a.strip_prefix("--ws-port") {
            Some("") => argv.get(i + 1)?.parse().ok(),
            Some(v) => v.strip_prefix('=')?.parse().ok(),
            None => None,
        })
}

/// How a process was started: its command line, environment and working
/// folder.
type Launch = (Vec<String>, Vec<(String, String)>, PathBuf);

/// How process `pid` was started, from /proc.
fn process_launch(pid: u32) -> Option<Launch> {
    let split = |b: Vec<u8>| -> Vec<String> {
        b.split(|&c| c == 0)
            .filter(|w| !w.is_empty())
            .map(|w| String::from_utf8_lossy(w).into_owned())
            .collect()
    };
    let argv = split(std::fs::read(format!("/proc/{pid}/cmdline")).ok()?);
    let env = split(std::fs::read(format!("/proc/{pid}/environ")).ok()?)
        .into_iter()
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            Some((k.to_string(), v.to_string()))
        })
        .collect();
    let cwd = std::fs::read_link(format!("/proc/{pid}/cwd")).ok()?;
    (!argv.is_empty()).then_some((argv, env, cwd))
}

/// Has process `pid` exited (gone, or a zombie its parent has not reaped)?
fn process_gone(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rfind(')')
            .and_then(|c| stat[c + 1..].split_whitespace().next())
            .is_none_or(|state| state == "Z" || state == "X"),
    }
}

/// The wallpaper daemon (`names`) the stand's application started: a
/// process under the robot — never one of the person's session — other than
/// the stand's own daemon. Exactly one, or why not.
fn app_daemon(names: &[String]) -> Result<u32, String> {
    let me = std::process::id();
    let dir = std::fs::read_dir("/proc").map_err(|e| format!("/proc: {e}"))?;
    let found: Vec<u32> = dir
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != me && is_descendant(pid, me) && !process_gone(pid))
        .filter(|&pid| {
            let exe = exe_of(pid)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let argv0 = std::fs::read(format!("/proc/{pid}/cmdline"))
                .ok()
                .and_then(|b| {
                    b.split(|&c| c == 0)
                        .next()
                        .map(|w| String::from_utf8_lossy(w).into_owned())
                })
                .unwrap_or_default();
            is_daemon_process(&exe, &argv0, names)
        })
        .collect();
    match found.as_slice() {
        [pid] => Ok(*pid),
        [] => Err(format!(
            "no wallpaper daemon ({}) runs under the stand: the application has not started one",
            names.join(", ")
        )),
        many => Err(format!(
            "{} wallpaper daemons run under the stand (pids {:?}): which one to stop is unclear",
            many.len(),
            many
        )),
    }
}

/// The processes of process group `pgid` (`pid comm`), from /proc.
fn group_members(pgid: i32) -> Vec<String> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|e| {
            let pid: i32 = e.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            // pid (comm) state ppid pgrp …; comm may hold spaces and ')'.
            let close = stat.rfind(')')?;
            let comm = stat.get(stat.find('(')? + 1..close)?.to_string();
            let mut rest = stat[close + 1..].split_whitespace();
            let pgrp: i32 = rest.nth(2)?.parse().ok()?;
            (pgrp == pgid).then(|| format!("{pid} {comm}"))
        })
        .collect()
}

/// Sets the desktop background of the stand's display the way a desktop
/// does: a root pixmap of colour `rgb`, named in `_XROOTPMAP_ID` and
/// `ESETROOT_PMAP_ID` (a compositing window manager paints it; without it the
/// root is black) and set as the root's background; the pixmap outlives this
/// connection (`RetainPermanent`).
fn set_root_background(display: &str, rgb: [u8; 3]) -> Result<(), String> {
    use x11_dl::xlib;
    let lib = xlib::Xlib::open().map_err(|e| format!("libX11: {e}"))?;
    let name = std::ffi::CString::new(display).map_err(|e| e.to_string())?;
    // SAFETY: the display is opened and closed here; every resource made is
    // the stand's root background.
    unsafe {
        let dpy = (lib.XOpenDisplay)(name.as_ptr());
        if dpy.is_null() {
            return Err(format!("cannot open the display {display}"));
        }
        let screen = (lib.XDefaultScreen)(dpy);
        let root = (lib.XRootWindow)(dpy, screen);
        let (w, h) = (
            (lib.XDisplayWidth)(dpy, screen) as u32,
            (lib.XDisplayHeight)(dpy, screen) as u32,
        );
        let depth = (lib.XDefaultDepth)(dpy, screen) as u32;
        let mut color: xlib::XColor = std::mem::zeroed();
        color.red = u16::from(rgb[0]) * 257;
        color.green = u16::from(rgb[1]) * 257;
        color.blue = u16::from(rgb[2]) * 257;
        color.flags = (xlib::DoRed | xlib::DoGreen | xlib::DoBlue) as std::os::raw::c_char;
        (lib.XAllocColor)(dpy, (lib.XDefaultColormap)(dpy, screen), &mut color);
        let pixmap = (lib.XCreatePixmap)(dpy, root, w, h, depth);
        let gc = (lib.XCreateGC)(dpy, pixmap, 0, std::ptr::null_mut());
        (lib.XSetForeground)(dpy, gc, color.pixel);
        (lib.XFillRectangle)(dpy, pixmap, gc, 0, 0, w, h);
        (lib.XFreeGC)(dpy, gc);
        let id = pixmap as std::os::raw::c_ulong;
        for atom in [c"_XROOTPMAP_ID", c"ESETROOT_PMAP_ID"] {
            let a = (lib.XInternAtom)(dpy, atom.as_ptr(), xlib::False);
            (lib.XChangeProperty)(
                dpy,
                root,
                a,
                xlib::XA_PIXMAP,
                32,
                xlib::PropModeReplace,
                (&id as *const std::os::raw::c_ulong).cast(),
                1,
            );
        }
        (lib.XSetWindowBackgroundPixmap)(dpy, root, pixmap);
        (lib.XClearWindow)(dpy, root);
        (lib.XSetCloseDownMode)(dpy, xlib::RetainPermanent);
        (lib.XSync)(dpy, xlib::False);
        (lib.XCloseDisplay)(dpy);
    }
    Ok(())
}

/// One X window of the stand as `x_window` sees it.
#[derive(Debug)]
struct XWin {
    id: u64,
    /// `WM_STATE`: "normal", "iconic", "withdrawn" (none or 0).
    state: String,
    viewable: bool,
    /// The window's place on the screen and its size `(x, y, width,
    /// height)`, borders left out.
    rect: (i32, i32, i32, i32),
}

/// Waits until `display` shows a viewable X window of `class` and returns its
/// id: the sign a window without an accessibility bridge is up.
fn wait_x_window(display: &str, class: &str, timeout: Duration) -> Result<u64, String> {
    let t = Instant::now();
    loop {
        if let Some(w) = x_windows(display, class)?.into_iter().find(|w| w.viewable) {
            return Ok(w.id);
        }
        if t.elapsed() >= timeout {
            return Err(format!(
                "no viewable X window of WM_CLASS «{class}» in {} s (see window.log)",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The X windows of `display` whose `WM_CLASS` instance or class is
/// `class`, anywhere in the tree (a reparenting window manager puts them
/// into its frames).
fn x_windows(display: &str, class: &str) -> Result<Vec<XWin>, String> {
    use x11_dl::xlib;
    let lib = xlib::Xlib::open().map_err(|e| format!("libX11: {e}"))?;
    let name = std::ffi::CString::new(display).map_err(|e| e.to_string())?;
    unsafe extern "C" fn quiet(_: *mut xlib::Display, _: *mut xlib::XErrorEvent) -> i32 {
        0
    }
    // SAFETY: the display is opened and closed here; every reply is freed
    // with XFree; errors about a vanished window are silenced.
    unsafe {
        let dpy = (lib.XOpenDisplay)(name.as_ptr());
        if dpy.is_null() {
            return Err(format!("cannot open the display {display}"));
        }
        let prev = (lib.XSetErrorHandler)(Some(quiet));
        let wm_state = (lib.XInternAtom)(dpy, c"WM_STATE".as_ptr(), xlib::False);
        let mut found = Vec::new();
        let mut todo = vec![(lib.XDefaultRootWindow)(dpy)];
        while let Some(w) = todo.pop() {
            let (mut root, mut parent) = (0, 0);
            let mut kids: *mut xlib::Window = std::ptr::null_mut();
            let mut n = 0u32;
            if (lib.XQueryTree)(dpy, w, &mut root, &mut parent, &mut kids, &mut n) != 0
                && !kids.is_null()
            {
                todo.extend_from_slice(std::slice::from_raw_parts(kids, n as usize));
                (lib.XFree)(kids.cast());
            }
            let mut hint: xlib::XClassHint = std::mem::zeroed();
            if (lib.XGetClassHint)(dpy, w, &mut hint) == 0 {
                continue;
            }
            let text = |p: *mut std::os::raw::c_char| {
                if p.is_null() {
                    String::new()
                } else {
                    let s = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
                    (lib.XFree)(p.cast());
                    s
                }
            };
            let (inst, cls) = (text(hint.res_name), text(hint.res_class));
            if inst != class && cls != class {
                continue;
            }
            let mut attrs: xlib::XWindowAttributes = std::mem::zeroed();
            let got = (lib.XGetWindowAttributes)(dpy, w, &mut attrs) != 0;
            let viewable = got && attrs.map_state == xlib::IsViewable;
            let (mut x, mut y, mut child) = (0, 0, 0);
            if got {
                (lib.XTranslateCoordinates)(dpy, w, attrs.root, 0, 0, &mut x, &mut y, &mut child);
            }
            let rect = (x, y, attrs.width, attrs.height);
            let (mut kind, mut format, mut items, mut after) = (0, 0, 0, 0);
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut state = "withdrawn";
            if (lib.XGetWindowProperty)(
                dpy,
                w,
                wm_state,
                0,
                2,
                xlib::False,
                wm_state,
                &mut kind,
                &mut format,
                &mut items,
                &mut after,
                &mut data,
            ) == 0
                && !data.is_null()
            {
                if format == 32 && items >= 1 {
                    state = match *(data as *const std::os::raw::c_ulong) {
                        1 => "normal",
                        3 => "iconic",
                        _ => "withdrawn",
                    };
                }
                (lib.XFree)(data.cast());
            }
            found.push(XWin {
                id: w,
                state: state.into(),
                viewable,
                rect,
            });
        }
        (lib.XSync)(dpy, xlib::False);
        (lib.XSetErrorHandler)(prev);
        (lib.XCloseDisplay)(dpy);
        found.sort_by_key(|w| w.id);
        Ok(found)
    }
}

/// What shows the wallpaper of a desktop stand.
#[derive(Clone, Copy)]
enum Shows<'a> {
    /// The waywallen daemon through the display client (`None`: packaged).
    Daemon {
        client: Option<&'a Path>,
        daemon: &'a Path,
    },
    /// The application's wallpaper host showing `[stand] web_page`.
    Host(&'a WebPageHost),
}

/// The accessibility bus launcher's interface, as the stand serves it: the
/// address of the stand's own accessibility bus.
struct A11yBus {
    address: String,
}

#[zbus::interface(name = "org.a11y.Bus")]
impl A11yBus {
    fn get_address(&self) -> String {
        self.address.clone()
    }
}

/// `org.a11y.Status`: an assistive technology is listening (the robot), so
/// a toolkit that waits for it publishes its tree.
struct A11yStatus;

#[zbus::interface(name = "org.a11y.Status")]
impl A11yStatus {
    #[zbus(property)]
    fn is_enabled(&self) -> bool {
        true
    }
    #[zbus(property)]
    fn screen_reader_enabled(&self) -> bool {
        true
    }
}

/// Serves `org.a11y.Bus` (`/org/a11y/bus`: `GetAddress` → `a11y_addr`, and
/// `org.a11y.Status` with `IsEnabled`) on the stand's session bus, the one
/// in `env`'s `DBUS_SESSION_BUS_ADDRESS`. The connection serves while kept.
fn serve_a11y_bus(env: &[(String, String)], a11y_addr: &str) -> Result<Connection, String> {
    let session = env
        .iter()
        .rev()
        .find(|(k, _)| k == "DBUS_SESSION_BUS_ADDRESS")
        .map(|(_, v)| v.as_str())
        .ok_or("no session bus")?;
    zbus::blocking::connection::Builder::address(session)
        .and_then(|b| {
            b.name("org.a11y.Bus")?
                .serve_at(
                    "/org/a11y/bus",
                    A11yBus {
                        address: a11y_addr.to_string(),
                    },
                )?
                .serve_at("/org/a11y/bus", A11yStatus)?
                .build()
        })
        .map_err(|e| e.to_string())
}

/// Polls `ok` every 250 ms until it holds or `timeout` passes.
fn wait_until(timeout: Duration, mut ok: impl FnMut() -> bool) -> Result<(), ()> {
    let t = Instant::now();
    loop {
        if ok() {
            return Ok(());
        }
        if t.elapsed() >= timeout {
            return Err(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// The output of an X client run on `display` (empty on any failure).
fn x_output(display: &str, argv: &[&str]) -> String {
    Command::new(argv[0])
        .args(&argv[1..])
        .env("DISPLAY", display)
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// A TCP port nobody listens on now (the daemon's control plane).
fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind(("127.0.0.1", 0))
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("no free port: {e}"))
}

/// The daemon finds the libraries of the stand HOME, rescans them, and shows
/// `wallpaper` (a source id) on every display — the apply is repeated until
/// the scan has found it and the display client has registered (60 s).
/// The daemon and the display client a VM guest's robot started: stopped
/// (their process groups, by pid) when the run ends.
struct GuestProcs(StandProcsRef);

impl Drop for GuestProcs {
    fn drop(&mut self) {
        let mut procs = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = procs.client.as_mut() {
            stop_group(c);
        }
        if let Some(c) = procs.daemon.as_mut() {
            stop_group(c);
        }
    }
}

/// The desktop of a VM guest's live session (`[stand] vm` with `desktop =
/// "cinnamon"`): the session's own window manager and desktop window are
/// the stand. The robot writes `[[stand.file]]` into the guest's home, gives
/// the desktop its plain `background` (the session's own setting), starts the
/// delivered waywallen (`--window`, an AppImage is unpacked beside it first)
/// with the display manifest of the scenario's client, the client itself with
/// `display_spawn = "stand"`, shows the wallpaper and attaches to the
/// desktop's icon window.
fn start_guest_desktop(
    a: &Args,
    config: &sc::StandConfig,
    scenario: &Path,
    kind: &str,
    at: Atspi,
    journal: &mut Journal,
) -> Result<(Session, GuestProcs), String> {
    let home = std::env::var("HOME").unwrap_or_default();
    let dirs = sc::StandDirs::live(&home, |k| std::env::var(k).ok());
    let mut notes = Vec::new();
    write_stand_files(&dirs, config, &mut notes)?;
    if let Some(rgb) = config.background.as_deref().and_then(sc::parse_rgb) {
        for (schema, key, value) in ds::session_background(kind, rgb) {
            let st = Command::new("gsettings")
                .args(["set", schema, key, &value])
                .status()
                .map_err(|e| format!("gsettings: {e}"))?;
            if !st.success() {
                return Err(format!("gsettings set {schema} {key} {value} failed"));
            }
        }
        notes.push(format!(
            "desktop background: #{:02x}{:02x}{:02x} (the session's own setting)",
            rgb[0], rgb[1], rgb[2]
        ));
    }
    // The daemon: the delivered waywallen; an AppImage runs unpacked, so the
    // daemon is the process the robot signals (no FUSE runtime in between).
    let beside = scenario.parent().unwrap_or(Path::new("."));
    let daemon = if a.window.extension().is_some_and(|e| e == "AppImage") {
        let dir = a.window.parent().unwrap_or(Path::new("."));
        let root = dir.join("squashfs-root");
        if !root.join("AppRun").is_file() {
            let st = Command::new(&a.window)
                .arg("--appimage-extract")
                .current_dir(dir)
                .stdout(Stdio::null())
                .stderr(log_file(&a.out, "daemon.log")?)
                .status()
                .map_err(|e| format!("{}: {e}", a.window.display()))?;
            if !st.success() {
                return Err(format!("{} --appimage-extract failed", a.window.display()));
            }
        }
        notes.push(format!("waywallen: {} unpacked", a.window.display()));
        root.join("AppRun")
    } else {
        a.window.clone()
    };
    let client = a
        .display_client
        .clone()
        .or_else(|| config.display_client.as_deref().map(user_path))
        .map(|c| if c.is_relative() { beside.join(c) } else { c })
        .ok_or("[stand] display_client: the display client to run")?;
    // Absolute: the manifest's `bin` and the command line (not a PATH lookup).
    let client = std::fs::canonicalize(&client).unwrap_or(client);
    if !client.is_file() {
        return Err(format!("{}: no display client there", client.display()));
    }
    let external = config.display_spawn.as_deref() == Some("stand");
    let displays = PathBuf::from(&dirs.data).join("waywallen").join("displays");
    std::fs::create_dir_all(&displays).map_err(|e| format!("displays: {e}"))?;
    std::fs::write(
        displays.join("x11.toml"),
        ds::display_manifest(&client.to_string_lossy(), kind, external),
    )
    .map_err(|e| format!("display manifest: {e}"))?;
    notes.push(format!(
        "display client (manifest {}/x11.toml, spawn {}): {}",
        displays.display(),
        if external { "external" } else { "daemon" },
        client.display()
    ));
    let wallpaper = config.wallpaper.as_deref().ok_or("no wallpaper")?;
    let port = free_port()?;
    let argv: Vec<String> = vec![
        daemon.to_string_lossy().into_owned(),
        "--no-ui".into(),
        "--no-tray".into(),
        "--ws-port".into(),
        port.to_string(),
    ];
    let procs: StandProcsRef = Default::default();
    let guard = GuestProcs(procs.clone());
    {
        let mut p = procs.lock().unwrap_or_else(|e| e.into_inner());
        p.env = std::env::vars().collect();
        p.out = a.out.clone();
        p.daemon_argv = argv.clone();
        p.daemon_port = port;
        p.start("daemon")?;
    }
    notes.push(format!("wallpaper daemon: {}", argv.join(" ")));
    wait_until(Duration::from_secs(30), || {
        std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
    })
    .map_err(|_| "the wallpaper daemon did not listen in 30 s (see daemon.log)".to_string())?;
    if external {
        let runtime = std::env::var("XDG_RUNTIME_DIR").map_err(|_| "no XDG_RUNTIME_DIR")?;
        let argv = ds::stand_client_argv(&client.to_string_lossy(), &runtime);
        procs.lock().unwrap_or_else(|e| e.into_inner()).client_argv = argv.clone();
        procs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .start("client")?;
        notes.push(format!(
            "display client started by the robot (outlives the daemon; client.log): {}",
            argv.join(" ")
        ));
    }
    let shown = show_wallpaper(port, wallpaper).map_err(|e| {
        let log = std::fs::read_to_string(a.out.join("daemon.log")).unwrap_or_default();
        match ds::last_daemon_error(&log) {
            Some(l) => format!("{e}; the daemon's last error: {l}"),
            None => e,
        }
    })?;
    notes.push(format!("wallpaper {wallpaper}: {shown}"));
    for n in &notes {
        journal.line(&format!("guest desktop: {n}"));
    }
    // The session's desktop window: its process is the owner.
    let exe = ds::desktop_exe(kind);
    let owner = std::fs::read_dir("/proc")
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .find(|p| exe_name(*p) == exe)
        .ok_or_else(|| format!("no {exe} runs in the session"))?;
    let (bus, pid, win) =
        find_desktop(&at, owner, exe, Duration::from_secs(60)).ok_or_else(|| {
            format!("{exe} (pid {owner}) did not appear on the accessibility bus in 60 s")
        })?;
    journal.line(&format!(
        "guest desktop: {kind}, icons of {exe} (pid {pid})"
    ));
    Ok((Session::new(at, bus, pid, win), guard))
}

fn show_wallpaper(port: u16, wallpaper: &str) -> Result<String, String> {
    let request = |r: DaemonRequest, id: u64| {
        app().daemon_request(&r, id).ok_or_else(|| {
            format!(
                "{} gives no wallpaper daemon protocol (App::daemon_request)",
                app().name()
            )
        })
    };
    let mut ws = DaemonControl::connect(port)?;
    ws.call(1, &request(DaemonRequest::LibraryAutoDetect, 1)?)?;
    ws.call(2, &request(DaemonRequest::WallpaperScan, 2)?)?;
    let t = Instant::now();
    let mut id = 3;
    loop {
        let apply = request(DaemonRequest::WallpaperApply(wallpaper.to_string()), id)?;
        match ws.call(id, &apply) {
            Ok(m) => return Ok(m),
            Err(e) if t.elapsed() > Duration::from_secs(60) => {
                return Err(format!(
                    "the daemon did not show wallpaper {wallpaper} in 60 s: {e} (see daemon.log)"
                ))
            }
            Err(_) => {
                std::thread::sleep(Duration::from_secs(1));
                // A library found before its plugin was registered is
                // skipped by the daemon: look for libraries again.
                if id % 5 == 0 {
                    id += 1;
                    let _ = ws.call(id, &request(DaemonRequest::LibraryAutoDetect, id)?);
                    id += 1;
                    let _ = ws.call(id, &request(DaemonRequest::WallpaperScan, id)?);
                }
            }
        }
        id += 1;
    }
}

/// The waywallen daemon's control plane over WebSocket (protobuf frames,
/// the codec is `desktop_stand`'s).
struct DaemonControl {
    stream: std::net::TcpStream,
    buf: Vec<u8>,
}

impl DaemonControl {
    fn connect(port: u16) -> Result<DaemonControl, String> {
        use std::io::Read as _;
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", port))
            .map_err(|e| format!("daemon control: {e}"))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .map_err(|e| e.to_string())?;
        // The key only has to be 16 bytes in base64 ("rexon-a11y-robot").
        stream
            .write_all(ds::handshake_request(port, "cmV4b24tYTExeS1yb2JvdA==").as_bytes())
            .map_err(|e| format!("daemon control: {e}"))?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let head_end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            let n = stream
                .read(&mut chunk)
                .map_err(|e| format!("daemon control handshake: {e}"))?;
            if n == 0 {
                return Err("the daemon closed the control connection".into());
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        ds::handshake_ok(&String::from_utf8_lossy(&buf[..head_end]))?;
        Ok(DaemonControl {
            stream,
            buf: buf[head_end..].to_vec(),
        })
    }

    /// Sends a request and waits for its answer (events between are skipped).
    fn call(&mut self, id: u64, request: &[u8]) -> Result<String, String> {
        use std::io::Read as _;
        let mask = (id as u32 ^ 0x5a17_c3e9).to_be_bytes();
        self.stream
            .write_all(&ds::client_frame(request, mask))
            .map_err(|e| format!("daemon control: {e}"))?;
        let mut chunk = [0u8; 65536];
        loop {
            while let Some((frame, used)) = ds::parse_frame(&self.buf, 64 << 20)? {
                self.buf.drain(..used);
                match frame.opcode {
                    8 => return Err("the daemon closed the control connection".into()),
                    2 => {
                        if let Some(r) = app().daemon_response(&frame.payload, id) {
                            return r;
                        }
                    }
                    _ => {}
                }
            }
            let n = self
                .stream
                .read(&mut chunk)
                .map_err(|e| format!("daemon control: {e}"))?;
            if n == 0 {
                return Err("the daemon closed the control connection".into());
            }
            self.buf.extend_from_slice(&chunk[..n]);
        }
    }
}

/// The desktop's icon window on `display`: the one Caja names in
/// The desktop's icon window and its depth: Caja's (named on the root
/// window, `CAJA_DESKTOP_WINDOW_ID`), else Nemo's (a viewable window of
/// class `nemo-desktop`; Nemo names none on the root).
fn icon_window(display: &str) -> Result<(u64, u8), String> {
    match caja_icon_window(display) {
        Ok(w) => Ok(w),
        Err(e) => {
            let nemo = x_windows(display, "nemo-desktop").unwrap_or_default();
            nemo.iter()
                .filter(|w| w.viewable)
                .find_map(|w| window_depth(display, w.id).map(|d| (w.id, d)))
                .ok_or(e)
        }
    }
}

/// The depth of X window `id`, `None` when it is gone.
fn window_depth(display: &str, id: u64) -> Option<u8> {
    use x11_dl::xlib;
    let lib = xlib::Xlib::open().ok()?;
    let name = std::ffi::CString::new(display).ok()?;
    unsafe extern "C" fn quiet(_: *mut xlib::Display, _: *mut xlib::XErrorEvent) -> i32 {
        0
    }
    // SAFETY: the display is opened and closed here; errors are silenced.
    unsafe {
        let dpy = (lib.XOpenDisplay)(name.as_ptr());
        if dpy.is_null() {
            return None;
        }
        let prev = (lib.XSetErrorHandler)(Some(quiet));
        let mut attrs: xlib::XWindowAttributes = std::mem::zeroed();
        let ok = (lib.XGetWindowAttributes)(dpy, id as xlib::Window, &mut attrs) != 0;
        (lib.XSync)(dpy, xlib::False);
        (lib.XSetErrorHandler)(prev);
        (lib.XCloseDisplay)(dpy);
        ok.then(|| attrs.depth.clamp(0, 255) as u8)
    }
}

/// `CAJA_DESKTOP_WINDOW_ID` on the root window, and its depth.
fn caja_icon_window(display: &str) -> Result<(u64, u8), String> {
    use x11_dl::xlib;
    let lib = xlib::Xlib::open().map_err(|e| format!("libX11: {e}"))?;
    let name = std::ffi::CString::new(display).map_err(|e| e.to_string())?;
    unsafe extern "C" fn quiet(_: *mut xlib::Display, _: *mut xlib::XErrorEvent) -> i32 {
        0
    }
    // SAFETY: the display is opened and closed here; property data is freed
    // with XFree; errors about a vanished window are silenced.
    unsafe {
        let dpy = (lib.XOpenDisplay)(name.as_ptr());
        if dpy.is_null() {
            return Err(format!("cannot open the display {display}"));
        }
        let prev = (lib.XSetErrorHandler)(Some(quiet));
        let root = (lib.XDefaultRootWindow)(dpy);
        let prop = (lib.XInternAtom)(dpy, c"CAJA_DESKTOP_WINDOW_ID".as_ptr(), xlib::True);
        let mut window: u64 = 0;
        if prop != 0 {
            let (mut kind, mut format, mut items, mut after) = (0, 0, 0, 0);
            let mut data: *mut u8 = std::ptr::null_mut();
            let got = (lib.XGetWindowProperty)(
                dpy,
                root,
                prop,
                0,
                1,
                xlib::False,
                xlib::XA_WINDOW,
                &mut kind,
                &mut format,
                &mut items,
                &mut after,
                &mut data,
            );
            if got == 0 && !data.is_null() {
                if kind == xlib::XA_WINDOW && format == 32 && items == 1 {
                    window = *(data as *const std::os::raw::c_ulong) as u64;
                }
                (lib.XFree)(data.cast());
            }
        }
        let mut depth = 0u8;
        let mut viewable = false;
        if window != 0 {
            let mut attrs: xlib::XWindowAttributes = std::mem::zeroed();
            if (lib.XGetWindowAttributes)(dpy, window as xlib::Window, &mut attrs) != 0 {
                depth = attrs.depth.clamp(0, 255) as u8;
                viewable = attrs.map_state == xlib::IsViewable;
            }
        }
        (lib.XSync)(dpy, xlib::False);
        (lib.XSetErrorHandler)(prev);
        (lib.XCloseDisplay)(dpy);
        if window == 0 || !viewable {
            return Err("no desktop window (CAJA_DESKTOP_WINDOW_ID) on screen".into());
        }
        Ok((window, depth))
    }
}

/// The alpha channel of the icon window, its size and its place on the
/// screen: `(alpha, width, height, x, y)`. Only a 32-bit window (a
/// compositing desktop) has transparent places.
fn icon_window_alpha(display: &str) -> Result<(Vec<u8>, u32, u32, i32, i32), String> {
    use x11_dl::xlib;
    let (window, depth) = icon_window(display)?;
    if depth != 32 {
        return Err(format!(
            "the desktop window 0x{window:x} is {depth}-bit: no transparent places (is the window manager compositing?)"
        ));
    }
    let lib = xlib::Xlib::open().map_err(|e| format!("libX11: {e}"))?;
    let name = std::ffi::CString::new(display).map_err(|e| e.to_string())?;
    // SAFETY: as in `icon_window`; the image is destroyed after its data is copied.
    unsafe {
        let dpy = (lib.XOpenDisplay)(name.as_ptr());
        if dpy.is_null() {
            return Err(format!("cannot open the display {display}"));
        }
        let mut attrs: xlib::XWindowAttributes = std::mem::zeroed();
        if (lib.XGetWindowAttributes)(dpy, window as xlib::Window, &mut attrs) == 0
            || attrs.width <= 0
            || attrs.height <= 0
        {
            (lib.XCloseDisplay)(dpy);
            return Err("the desktop window has no size".into());
        }
        let (w, h) = (attrs.width as u32, attrs.height as u32);
        let root = (lib.XDefaultRootWindow)(dpy);
        let (mut x, mut y, mut child) = (0, 0, 0);
        (lib.XTranslateCoordinates)(
            dpy,
            window as xlib::Window,
            root,
            0,
            0,
            &mut x,
            &mut y,
            &mut child,
        );
        let img = (lib.XGetImage)(dpy, window as xlib::Window, 0, 0, w, h, !0, xlib::ZPixmap);
        if img.is_null() {
            (lib.XCloseDisplay)(dpy);
            return Err("the desktop window could not be read".into());
        }
        let im = &*img;
        let out =
            if im.bits_per_pixel == 32 && im.byte_order == xlib::LSBFirst && !im.data.is_null() {
                let stride = im.bytes_per_line as usize;
                let data = std::slice::from_raw_parts(im.data as *const u8, stride * h as usize);
                let mut alpha = Vec::with_capacity((w * h) as usize);
                for row in 0..h as usize {
                    // BGRA in memory: alpha is the fourth byte.
                    alpha.extend(
                        data[row * stride..row * stride + w as usize * 4]
                            .chunks_exact(4)
                            .map(|px| px[3]),
                    );
                }
                Ok((alpha, w, h, x, y))
            } else {
                Err(format!(
                    "the desktop window's pixels are {} bits, not 32",
                    im.bits_per_pixel
                ))
            };
        (lib.XDestroyImage)(img);
        (lib.XCloseDisplay)(dpy);
        out
    }
}

/// The desktop's application on the accessibility bus: a process `exe`
/// started by `owner` (bubblewrap's child); its window named "Desktop" (or
/// its first shown window) is the one the steps start from.
fn find_desktop(
    at: &Atspi,
    owner: u32,
    exe: &str,
    timeout: Duration,
) -> Option<(String, u32, ObjRef)> {
    let t = Instant::now();
    loop {
        for app in at.apps() {
            let Some(pid) = at.pid_of(&app.0) else {
                continue;
            };
            if !(is_descendant(pid, owner) && exe_name(pid) == exe) {
                continue;
            }
            let shown: Vec<(ObjRef, String)> = at
                .children(&app)
                .into_iter()
                .map(|w| {
                    let n = at.read(&w, 0, &[]);
                    (w, n.name, n.states)
                })
                .filter(|(_, _, st)| st & (1u64 << STATE_VISIBLE | 1u64 << STATE_SHOWING) != 0)
                .map(|(w, name, _)| (w, name))
                .collect();
            if let Some((w, _)) = shown.iter().find(|(_, n)| n == "Desktop").or(shown.first()) {
                return Some((app.0.clone(), pid, w.clone()));
            }
        }
        if t.elapsed() >= timeout {
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The waywallen daemon a desktop stand runs: the system package's, else
/// the first in PATH.
fn wallpaper_daemon() -> Option<PathBuf> {
    if let Some(sys) = app().wallpaper_engine().system_daemon {
        if sys.is_file() {
            return Some(sys);
        }
    }
    which("waywallen").or_else(|| {
        app()
            .wallpaper_engine()
            .fallback_daemons
            .into_iter()
            .find(|p| p.is_file())
    })
}

/// A path of the scenario on the person's machine: `~/` is the real home
/// (not the stand's), so a scenario can name a program built there
/// (`display_client = "~/.local/share/rexon-robot/waywallen-x11"`).
fn user_path(p: &str) -> PathBuf {
    match (p.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rel), Some(home)) => PathBuf::from(home).join(rel),
        _ => PathBuf::from(p),
    }
}

/// The display client a desktop stand runs by default: `waywallen-x11` of
/// the daemon's own installation (next to its real file, or in its
/// `usr/bin`), else the first in PATH.
fn default_display_client(daemon: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(daemon).ok()?;
    let dir = real.parent()?;
    [
        dir.join("waywallen-x11"),
        dir.join("usr").join("bin").join("waywallen-x11"),
    ]
    .into_iter()
    .find(|p| p.is_file())
    .or_else(|| which("waywallen-x11"))
}

/// There is no window manager on the stand, so nothing keeps a desktop
/// window (`_NET_WM_WINDOW_TYPE_DESKTOP`: the wallpaper engine's
/// "waywallen screen", mapped over the whole screen after the app window)
/// under the other windows: it covers the application, and every screenshot is black.
/// Lowers such windows on the stand's own display, as any window manager
/// keeps them. Returns the windows lowered now that were not lowered before
/// (id and name, for the journal).
fn keep_desktop_below(display: &str, seen: &mut Vec<String>) -> Vec<String> {
    let (Some(xwininfo), Some(xprop), Some(xdotool)) =
        (which("xwininfo"), which("xprop"), which("xdotool"))
    else {
        return Vec::new();
    };
    let Ok(tree) = Command::new(&xwininfo)
        .args(["-root", "-children"])
        .env("DISPLAY", display)
        .stderr(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    let mut lowered = Vec::new();
    for line in String::from_utf8_lossy(&tree.stdout).lines() {
        let Some((id, name)) = xwininfo_child(line) else {
            continue;
        };
        let is_desktop = Command::new(&xprop)
            .args(["-id", id, "_NET_WM_WINDOW_TYPE"])
            .env("DISPLAY", display)
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|o| {
                String::from_utf8_lossy(&o.stdout).contains("_NET_WM_WINDOW_TYPE_DESKTOP")
            });
        if !is_desktop {
            continue;
        }
        let ok = Command::new(&xdotool)
            .args(["windowlower", id])
            .env("DISPLAY", display)
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok && !seen.iter().any(|w| w == id) {
            seen.push(id.to_string());
            lowered.push(format!("{id} \"{name}\""));
        }
    }
    lowered
}

/// A child line of `xwininfo -root -children`: the window id and its name,
/// `0xc00000 "waywallen screen": ("waywallen-x11" …)  1920x1200+0+0`
/// (a window without a name says `(has no name)`).
fn xwininfo_child(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    let id = line
        .split_whitespace()
        .next()
        .filter(|w| w.starts_with("0x"))?;
    let name = line
        .split_once('"')
        .and_then(|(_, rest)| rest.split_once("\":"))
        .map_or("", |(n, _)| n);
    Some((id, name))
}

/// `[[stand.file]]` and `[[stand.store_item]]` into the fresh stand profile,
/// before anything starts: the files (with the folder placeholders filled
/// in) and the store catalog cache pages (`a11y_scenario::store_seed_pages`),
/// each item also as fresh full details, so the details panel needs no
/// network either.
fn seed_profile(
    profile: &Path,
    config: &sc::StandConfig,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    write_stand_files(&stand_dirs(profile), config, notes)
}

/// `[[stand.file]]` into the folders `dirs` names: the stand profile's, or
/// a VM guest's own (its live session is thrown away with the machine).
fn write_stand_files(
    dirs: &sc::StandDirs,
    config: &sc::StandConfig,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    for f in &config.files {
        let target = dirs
            .resolve(&f.path)
            .ok_or_else(|| format!("[[stand.file]] {}: not a stand path", f.path))?;
        let target = PathBuf::from(target);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("stand file {}: {e}", f.path))?;
        }
        match &f.from {
            // Absolute by now (`a11y_scenario::resolve_stand_files`).
            Some(from) => {
                std::fs::copy(from, &target)
                    .map_err(|e| format!("stand file {} from {from}: {e}", f.path))?;
            }
            None => std::fs::write(&target, dirs.expand(&f.text))
                .map_err(|e| format!("stand file {}: {e}", f.path))?,
        }
        if f.exec {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| format!("stand file {}: {e}", f.path))?;
        }
        notes.push(format!(
            "stand file {}{}{}",
            f.path,
            f.from
                .as_deref()
                .map(|p| format!(" (a copy of {p})"))
                .unwrap_or_default(),
            if f.exec { " (executable)" } else { "" }
        ));
    }
    Ok(())
}

/// How many more tasks (processes and threads) the stand window and all it
/// starts may add to the person's: a runaway (a fake program calling itself)
/// stops at fork failures instead of filling the machine.
const STAND_TASKS_MARGIN: u64 = 2048;

/// The person's tasks now: the `Threads:` of every process of our user.
fn user_tasks() -> u64 {
    let uid = format!("{}", unsafe { libc::getuid() });
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return 0;
    };
    let mut n = 0u64;
    for e in dir.flatten() {
        let Ok(st) = std::fs::read_to_string(e.path().join("status")) else {
            continue;
        };
        let mine = st
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .and_then(|l| l.split_whitespace().next())
            .is_some_and(|u| u == uid);
        if mine {
            n += st
                .lines()
                .find_map(|l| l.strip_prefix("Threads:"))
                .and_then(|t| t.trim().parse::<u64>().ok())
                .unwrap_or(1);
        }
    }
    n
}

/// `RLIMIT_NPROC` of the stand window: the person's tasks now plus
/// [`STAND_TASKS_MARGIN`]. The limit is the child's alone (the person's own
/// programs keep theirs); measured on 06.12.2026: under it a fork loop inside
/// bubblewrap gets "Resource temporarily unavailable".
fn cap_tasks(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    let cap = user_tasks() + STAND_TASKS_MARGIN;
    // SAFETY: only setrlimit between fork and exec, no allocation.
    unsafe {
        cmd.pre_exec(move || {
            let lim = libc::rlimit {
                rlim_cur: cap as libc::rlim_t,
                rlim_max: cap as libc::rlim_t,
            };
            if libc::setrlimit(libc::RLIMIT_NPROC, &lim) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// A `[[stand.command]]` is tried once (`-V`, PATH as the window has it, at
/// most 5 s, in a process group of its own): more than 16 processes in its
/// group at any look — a program that calls itself — fails the stand before
/// the window starts.
fn check_not_recursive(path: &Path, bin: &Path) -> Result<(), String> {
    let path_var = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let mut child = Command::new(path)
        .arg("-V")
        .env("PATH", path_var)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("stand command {}: {e}", path.display()))?;
    let pgid = child.id() as i32;
    let t0 = Instant::now();
    let mut most = 0usize;
    loop {
        let in_group = std::fs::read_dir("/proc")
            .map(|d| {
                d.flatten()
                    .filter_map(|e| std::fs::read_to_string(e.path().join("stat")).ok())
                    .filter(|st| {
                        // pid (comm) state ppid pgrp …: the fields after the last ')'.
                        st.rsplit_once(')')
                            .and_then(|(_, rest)| rest.split_whitespace().nth(2))
                            .and_then(|g| g.parse::<i32>().ok())
                            == Some(pgid)
                    })
                    .count()
            })
            .unwrap_or(0);
        most = most.max(in_group);
        let done = matches!(child.try_wait(), Ok(Some(_)));
        if most > 16 || (!done && t0.elapsed() > Duration::from_secs(5)) {
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
            let _ = child.wait();
            return Err(format!(
                "stand command {}: {} — refused before the window starts",
                path.display(),
                if most > 16 {
                    format!("{most} processes at once (it calls itself)")
                } else {
                    "still running after 5 s".to_string()
                }
            ));
        }
        if done {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// `[stand] share` as read-only binds `(entry, live path, stand path)`:
/// a `*` in the last part binds every matching file or folder of the live
/// side, each on its own (the account number in a cache name). The second
/// list names what the live side lacks — such a scenario cannot run on this
/// machine and is skipped.
fn share_expanded<'a>(
    share: &'a [String],
    home: &Path,
    profile: &Path,
) -> (Vec<(&'a str, String, String)>, Vec<String>) {
    let live = sc::StandDirs::live(&home.to_string_lossy(), |k| std::env::var(k).ok());
    let binds = sc::share_binds(share, &live, &stand_dirs(profile));
    let mut expanded = Vec::new();
    let mut missing = Vec::new();
    for (sh, src, dst) in binds {
        let Some((dir, pat)) = src.rsplit_once('/').filter(|(_, p)| p.contains('*')) else {
            if Path::new(&src).exists() {
                expanded.push((sh, src, dst));
            } else {
                missing.push(format!("share {sh}: {src} does not exist"));
            }
            continue;
        };
        let dst_dir = dst
            .rsplit_once('/')
            .map(|(d, _)| d.to_string())
            .unwrap_or_default();
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .filter(|n| sc::name_matches(pat, n))
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        if names.is_empty() {
            missing.push(format!("share {sh}: nothing matches in {dir}"));
        }
        for n in names {
            expanded.push((sh, format!("{dir}/{n}"), format!("{dst_dir}/{n}")));
        }
    }
    (expanded, missing)
}

/// The bubblewrap command line: the whole file system as it is, the live
/// HOME read-only (the stand profile and its runtime folder stay writable),
/// `[stand] share` bound read-only into the stand profile, and the
/// [`BLOCKED_COMMANDS`] that exist replaced by the stub — even when called
/// by absolute path.
fn bwrap_args(
    bwrap: &Path,
    profile: &Path,
    runtime: &Path,
    stub: &Path,
    config: &sc::StandConfig,
    lock_views: Vec<(String, crate::stand_system::SystemView)>,
    notes: &mut Vec<String>,
) -> Result<Vec<String>, String> {
    let share = &config.share;
    let s = |p: &Path| p.to_string_lossy().into_owned();
    let mut a = vec![s(bwrap), "--dev-bind".into(), "/".into(), "/".into()];
    // The system the window believes it runs on: before every other bind,
    // so an overlay of a folder never hides a bind made earlier.
    a.extend(system_views(profile, config, lock_views, notes)?);
    if config.offline {
        // X and both buses are reached through socket FILES, which a new
        // network namespace keeps; only the network goes away.
        a.push("--unshare-net".into());
        notes.push("offline: the window has no network (bwrap --unshare-net)".into());
    }
    let home = PathBuf::from(std::env::var("HOME").map_err(|_| "HOME is not set".to_string())?);
    if home.is_dir() {
        a.extend(["--ro-bind".into(), s(&home), s(&home)]);
    }
    for dir in [profile, runtime] {
        a.extend(["--bind".into(), s(dir), s(dir)]);
    }
    let (expanded, missing) = share_expanded(share, &home, profile);
    notes.extend(missing.into_iter().map(|m| format!("{m}, skipped")));
    for (sh, src, dst) in expanded {
        a.extend(["--ro-bind".into(), src, dst]);
        notes.push(format!("share {sh}: read-only in the stand profile"));
    }
    for c in BLOCKED_COMMANDS {
        for dir in ["/usr/bin", "/usr/local/bin"] {
            let p = Path::new(dir).join(c);
            // A symlink (run0 → systemd-run) cannot be a mount point, and its
            // target serves other names: the PATH stub covers it.
            if p.is_file() && !p.is_symlink() {
                a.extend(["--ro-bind".into(), s(stub), s(&p)]);
            }
        }
    }
    // A canned answer of a blocked command cannot speak the privilege
    // session's protocol: the session helper is shown owned by the person
    // (not root), so the window takes its old path — one `pkexec` with the
    // log file in its arguments (`privilege::run`, rule Z5).
    if !config.privileged.is_empty() {
        let fake = profile.join("bin").join("brighella-not-a-helper");
        std::fs::write(&fake, "#!/bin/sh\nexit 126\n").map_err(|e| format!("stand: {e}"))?;
        for p in app().privilege_helpers() {
            if p.is_file() {
                a.extend(["--ro-bind".into(), s(&fake), s(&p)]);
                notes.push(format!(
                    "stand: privilege session helper {} hidden (owned by the person), the old pkexec path",
                    p.display()
                ));
            }
        }
    }
    a.push("--die-with-parent".into());
    notes.push("bubblewrap: the live HOME is read-only for the window, pkexec/sudo/AUR helpers are stubs, no system bus".into());
    Ok(a)
}

/// `relaunch`: stops the stand window (its whole process group), wipes and
/// seeds the profile again unless `keep_profile`, sets `language`, starts
/// the window and points the session at the new one.
fn relaunch(
    st: &mut Stand,
    session: &Session,
    config: &sc::StandConfig,
    language: Option<&str>,
    keep_profile: bool,
    a: &Args,
) -> Result<String, String> {
    let mut old = st.window.take().ok_or("no window to start again")?;
    let old_pid = session.app_pid();
    stop_group(&mut old);
    if !keep_profile {
        for d in ["home", "config", "data", "cache", "state"] {
            let dir = st.profile.join(d);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).map_err(|e| format!("fresh profile: {e}"))?;
        }
        let mut notes = Vec::new();
        app().seed_profile(&stand_dirs(&st.profile), config, &mut notes)?;
        seed_profile(&st.profile, config, &mut notes)?;
    }
    if let Some(l) = language {
        set_language(&mut st.env, l);
    }
    let owner = st.launch(&a.window, &a.out)?;
    let (bus, pid, win) = find_app(&session.at, Some(owner), None, Duration::from_secs(60)).ok_or(
        "the window started again did not appear on the accessibility bus in 60 s (see window.log)",
    )?;
    let size = if a.keep_size {
        String::new()
    } else {
        format!(", {}", st.resize(pid, config.window_size))
    };
    session.replace(bus, pid, win);
    Ok(format!(
        "window pid {old_pid} stopped, pid {pid} started{}, {}{size}",
        language.map(|l| format!(" in {l}")).unwrap_or_default(),
        if keep_profile {
            "with the profile it left"
        } else {
            "with a fresh profile"
        }
    ))
}

/// The toolkit's warnings in the stand window's output (`window.log` of
/// `out`) from byte `from` on, but those `allow` excuses.
fn window_warnings(
    out: &Path,
    from: u64,
    allow: &[String],
) -> Vec<crate::window_log::WarningFinding> {
    let bytes = std::fs::read(stand_log(out, "window")).unwrap_or_default();
    let tail = bytes.get(from as usize..).unwrap_or_default();
    crate::window_log::find_warnings(&String::from_utf8_lossy(tail), allow)
}

/// `[stand] distro`/`os_release` and `[[stand.system_file]]` as bubblewrap
/// arguments: each file written into the profile's `system/` folder and
/// bound read-only over its system path (`stand_system::system_bind_args`).
fn system_views(
    profile: &Path,
    config: &sc::StandConfig,
    lock_views: Vec<(String, crate::stand_system::SystemView)>,
    notes: &mut Vec<String>,
) -> Result<Vec<String>, String> {
    use crate::stand_system as ss;
    let dir = profile.join("system");
    let mut views: Vec<(String, ss::SystemView)> = lock_views;
    let write = |name: String, text: &str| -> Result<String, String> {
        std::fs::create_dir_all(&dir).map_err(|e| format!("stand system files: {e}"))?;
        let p = dir.join(name);
        std::fs::write(&p, text).map_err(|e| format!("stand system file: {e}"))?;
        Ok(p.to_string_lossy().into_owned())
    };
    if let Some(text) = config.os_release_text() {
        let src = write("os-release".into(), &text)?;
        for p in ss::OS_RELEASE_PATHS {
            if Path::new(p).exists() {
                views.push((
                    p.to_string(),
                    ss::SystemView::Bind {
                        src: src.clone(),
                        rw: false,
                    },
                ));
            }
        }
        let id = text
            .lines()
            .find_map(|l| l.strip_prefix("ID="))
            .unwrap_or("?")
            .trim_matches('"')
            .to_string();
        notes.push(format!(
            "distro: the window reads the os-release of {} (ID={id}) at {}",
            config.distro.as_deref().unwrap_or("the scenario"),
            ss::OS_RELEASE_PATHS.join(" and ")
        ));
    }
    for (i, f) in config.system_files.iter().enumerate() {
        let src = write(format!("file-{i}"), &f.text)?;
        views.push((f.path.clone(), ss::SystemView::Bind { src, rw: false }));
        notes.push(format!(
            "system file {} (read-only, the stand's own)",
            f.path
        ));
    }
    let args = ss::system_bind_args(&views, &|p| Path::new(p).exists())?;
    for w in args.windows(2) {
        if w[0] == "--overlay-src" {
            notes.push(format!(
                "{}: a throw-away overlay inside the sandbox (a path below it does not exist here)",
                w[1]
            ));
        }
    }
    Ok(args)
}

impl Drop for Stand {
    fn drop(&mut self) {
        // Process groups by pid of our own children only — never by name.
        let mut kids: Vec<&mut Child> = Vec::new();
        if let Some(w) = self.window.as_mut() {
            kids.push(w);
        }
        // The stand's display client and the daemon (with the client and
        // renderers it started, in its process group) first, then the desktop.
        let mut procs = self.procs.lock().unwrap_or_else(|e| e.into_inner());
        let procs = &mut *procs;
        if let Some(c) = procs.client.as_mut() {
            kids.push(c);
        }
        if let Some(c) = procs.daemon.as_mut() {
            kids.push(c);
        }
        for c in self.desktop.iter_mut().rev() {
            kids.push(c);
        }
        if let Some(a) = self.a11y.as_mut() {
            kids.push(a);
        }
        if let Some(w) = self.wm.as_mut() {
            kids.push(w);
        }
        kids.push(&mut self.dbus);
        kids.push(&mut self.xvfb);
        for c in kids {
            stop_group(c);
        }
        for (link, target) in &self.linked_logs {
            let _ = std::fs::remove_file(link);
            let _ = std::fs::copy(target, link);
        }
        let _ = std::fs::remove_dir_all(&self.profile);
        let _ = std::fs::remove_dir_all(&self.runtime);
    }
}

fn stop_group(c: &mut Child) {
    let pid = c.id() as i32;
    unsafe {
        libc::kill(-pid, libc::SIGTERM);
    }
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) {
        if matches!(c.try_wait(), Ok(Some(_))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !matches!(c.try_wait(), Ok(Some(_))) {
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
        let _ = c.wait();
    }
}

/// Live environment variables the stand passes on (see [`Stand::start`]).
/// Everything else stays out: SESSION_MANAGER (Qt would register with the
/// live session manager), the live buses, WAYLAND_DISPLAY, the SSH/GPG
/// agents. Kept: locale, PATH, the system XDG dirs and the desktop NAME
/// (detection only, it connects nowhere).
fn inherit_var(name: &str) -> bool {
    const KEEP: &[&str] = &[
        "PATH",
        "LANG",
        "LANGUAGE",
        "USER",
        "LOGNAME",
        "SHELL",
        "TERM",
        "TMPDIR",
        "XDG_DATA_DIRS",
        "XDG_CONFIG_DIRS",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
        "KDE_FULL_SESSION",
        "KDE_SESSION_VERSION",
        "QT_QPA_PLATFORMTHEME",
    ];
    KEEP.contains(&name) || name.starts_with("LC_")
}

/// The interface language of the window: `LANGUAGE` first, `LANG` to a
/// UTF-8 locale of it, no `LC_ALL`/`LC_MESSAGES` that would override.
fn set_language(env: &mut Vec<(String, String)>, lang: &str) {
    env.retain(|(k, _)| !matches!(k.as_str(), "LANGUAGE" | "LANG" | "LC_ALL" | "LC_MESSAGES"));
    let locale = match lang {
        "en" => "en_US.UTF-8".to_string(),
        l if l.contains('_') => format!("{l}.UTF-8"),
        l => format!("{l}_{}.UTF-8", l.to_uppercase()),
    };
    env.push(("LANGUAGE".into(), lang.to_string()));
    env.push(("LANG".into(), locale));
}

fn log_file(out: &Path, name: &str) -> Result<std::fs::File, String> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out.join(name))
        .map_err(|e| format!("{name}: {e}"))
}

// ─────────────────────────────────────────────────────────────────────────────
// Live session
// ─────────────────────────────────────────────────────────────────────────────

/// While it lives, accessibility of the live session is on; the previous
/// value of `org.a11y.Status.IsEnabled` is put back on drop. The guard that
/// puts it back exists from the moment the switch is turned on
/// (`sc::switch_on_for_run`), so a failed `GetAddress` or bus connection
/// after that turns it off again too.
struct LiveA11y {
    restore: sc::SwitchGuard<Box<dyn FnMut(bool)>>,
}

impl LiveA11y {
    fn set_enabled(session: &Connection, on: bool) -> zbus::Result<()> {
        session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.freedesktop.DBus.Properties"),
                "Set",
                &("org.a11y.Status", "IsEnabled", Value::from(on)),
            )
            .map(|_| ())
    }

    /// Accessibility was off before the run and the run turned it on.
    fn switched_on(&self) -> bool {
        self.restore.switched_on()
    }

    fn connect() -> Result<(LiveA11y, Atspi), String> {
        let session = Connection::session().map_err(|e| format!("session bus: {e}"))?;
        let was_enabled = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &("org.a11y.Status", "IsEnabled"),
            )
            .ok()
            .and_then(|r| r.body().deserialize::<OwnedValue>().ok())
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false);
        let back = session.clone();
        let set: Box<dyn FnMut(bool)> = Box::new(move |on| {
            let _ = LiveA11y::set_enabled(&back, on);
        });
        let (restore, at) = sc::switch_on_for_run(
            was_enabled,
            || {
                LiveA11y::set_enabled(&session, true)
                    .map_err(|e| format!("org.a11y.Status.IsEnabled: {e}"))
            },
            set,
            || {
                let reply = session
                    .call_method(
                        Some("org.a11y.Bus"),
                        "/org/a11y/bus",
                        Some("org.a11y.Bus"),
                        "GetAddress",
                        &(),
                    )
                    .map_err(|e| {
                        format!("org.a11y.Bus.GetAddress (is at-spi2-core installed?): {e}")
                    })?;
                let addr: String = reply
                    .body()
                    .deserialize()
                    .map_err(|e| format!("accessibility address: {e}"))?;
                Atspi::connect(&addr)
            },
        )?;
        Ok((LiveA11y { restore }, at))
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// The application on the bus
// ─────────────────────────────────────────────────────────────────────────────

/// A top-level window of the application or of a process it started.
#[derive(Clone, Debug)]
struct Win {
    obj: ObjRef,
    title: String,
    main: bool,
    /// Of a process the application started (the full-screen show).
    child: bool,
    active: bool,
}

/// An element's place on screen (see [`Session::placed`]).
#[derive(Clone)]
struct Placement {
    rect: (i32, i32, i32, i32),
    window: (i32, i32, i32, i32),
    /// The visible vertical span of the scrolled area, when there is a bar.
    port: Option<(i32, i32)>,
    /// The visible horizontal span of that area (the bar's container, or
    /// the clipping ancestor without a bar), cut to the window.
    port_x: Option<(i32, i32)>,
    visible: bool,
    /// The scroll bar of the area that holds the element.
    bar: Option<String>,
    bar_node: Option<Node>,
    /// Without a scroll bar: the nearest ancestor that clips the element (a
    /// list or a flickable without a bar — the Appearance side panel), its
    /// rectangle cut to the window. The wheel over it scrolls it.
    area: Option<(Node, (i32, i32, i32, i32))>,
}

impl Placement {
    /// For the report: the rectangle, the window, the visible span of the area.
    fn brief(&self) -> String {
        format!(
            "rect {:?}, window {:?}, area {:?}, bar {}{}, {}",
            self.rect,
            self.window,
            self.port,
            self.bar.as_deref().unwrap_or("none"),
            self.area.as_ref().map_or(String::new(), |(n, r)| format!(
                ", clipped by {} {r:?}",
                n.short()
            )),
            if self.visible {
                "in view"
            } else {
                "out of view"
            }
        )
    }
}

/// Where the robot acts: the accessibility bus and the app process on it.
struct Session {
    at: Atspi,
    /// The bus name of the application's accessibility application.
    /// The application's bus name, pid and main window change only when a
    /// `relaunch` step starts the window again.
    app_bus: std::cell::RefCell<String>,
    app_pid: std::cell::Cell<u32>,
    main: std::cell::RefCell<ObjRef>,
}

/// Finds the app window: the application that runs the window binary and
/// whose process is `owner` or its descendant (the stand: bubblewrap is the
/// child of the robot); live — the process of `exe`, or any window binary.
fn find_app(
    at: &Atspi,
    owner: Option<u32>,
    exe: Option<&Path>,
    timeout: Duration,
) -> Option<(String, u32, ObjRef)> {
    let t = Instant::now();
    let want = exe.and_then(|p| std::fs::canonicalize(p).ok());
    loop {
        for app in at.apps() {
            let Some(pid) = at.pid_of(&app.0) else {
                continue;
            };
            let ok = match (owner, &want) {
                (Some(o), _) => is_descendant(pid, o) && exe_name(pid) == window_exe(),
                (None, Some(w)) => exe_of(pid).as_ref() == Some(w),
                (None, None) => exe_name(pid) == window_exe(),
            };
            if !ok {
                continue;
            }
            // The process may publish several top-level windows (hidden helper
            // windows too); the main one carries the product name.
            let shown: Vec<(ObjRef, String)> = at
                .children(&app)
                .into_iter()
                .map(|w| {
                    let n = at.read(&w, 0, &[]);
                    (w, n.name, n.states)
                })
                .filter(|(_, _, st)| st & (1u64 << STATE_VISIBLE | 1u64 << STATE_SHOWING) != 0)
                .map(|(w, name, _)| (w, name))
                .collect();
            if let Some((w, _)) = shown
                .iter()
                .find(|(_, n)| n.contains(crate::app::app().name()))
                .or(shown.first())
            {
                return Some((app.0.clone(), pid, w.clone()));
            }
        }
        if t.elapsed() >= timeout {
            return None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

impl Session {
    fn new(at: Atspi, app_bus: String, app_pid: u32, main: ObjRef) -> Session {
        Session {
            at,
            app_bus: std::cell::RefCell::new(app_bus),
            app_pid: std::cell::Cell::new(app_pid),
            main: std::cell::RefCell::new(main),
        }
    }

    fn app_bus(&self) -> String {
        self.app_bus.borrow().clone()
    }

    fn app_pid(&self) -> u32 {
        self.app_pid.get()
    }

    fn main(&self) -> ObjRef {
        self.main.borrow().clone()
    }

    /// The window started again (`relaunch`): its new application, pid and
    /// main window.
    fn replace(&self, app_bus: String, app_pid: u32, main: ObjRef) {
        *self.app_bus.borrow_mut() = app_bus;
        self.app_pid.set(app_pid);
        *self.main.borrow_mut() = main;
    }
    /// The showing top-level windows of the application and of the processes it started.
    fn windows(&self) -> Vec<Win> {
        let mut out = Vec::new();
        for app in self.at.apps() {
            let own = app.0 == self.app_bus();
            let child = !own
                && self
                    .at
                    .pid_of(&app.0)
                    .is_some_and(|p| p != self.app_pid() && is_descendant(p, self.app_pid()));
            if !own && !child {
                continue;
            }
            for w in self.at.children(&app) {
                let st = self.at.states(&w);
                if st & (1u64 << STATE_SHOWING | 1u64 << STATE_VISIBLE) == 0 {
                    continue;
                }
                let title = self.at.prop_string(&w, IFACE_ACCESSIBLE, "Name");
                out.push(Win {
                    main: own && w == self.main(),
                    child,
                    active: st & (1u64 << STATE_ACTIVE) != 0,
                    title,
                    obj: w,
                });
            }
        }
        // Dialogs first: a modal window is where a person looks.
        out.sort_by_key(|w| (w.main, w.child));
        out
    }

    /// Is a window of the application — the main one, a dialog or a window of a process
    /// the application started (the full-screen show) — the active one? On X11 the
    /// window manager's answer (`_NET_ACTIVE_WINDOW` and its process) is
    /// taken first: a toolkit does not always report "active" over AT-SPI.
    fn app_active(&self) -> bool {
        if let Some(pid) = x11_active_pid() {
            return is_descendant(pid, self.app_pid());
        }
        self.windows().iter().any(|w| w.active)
    }

    /// Live, X11: the active top-level window — its id, its pid, whether it
    /// is one of the application's processes, its rectangle on the screen.
    fn live_active_xwin(&self) -> Option<sc::XWin> {
        let xdotool = which("xdotool")?;
        let out = |args: &[&str]| {
            Command::new(&xdotool)
                .args(args)
                .stderr(Stdio::null())
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        };
        let id = out(&["getactivewindow"])?;
        let pid = out(&["getwindowpid", &id]).and_then(|p| p.parse::<u32>().ok());
        let mut rect = (0, 0, 0, 0);
        for line in out(&["getwindowgeometry", "--shell", &id])?.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v: i32 = v.trim().parse().unwrap_or(0);
            match k.trim() {
                "X" => rect.0 = v,
                "Y" => rect.1 = v,
                "WIDTH" => rect.2 = v,
                "HEIGHT" => rect.3 = v,
                _ => {}
            }
        }
        let app = pid.is_some_and(|p| self.family().contains(&p));
        Some(sc::XWin { id, pid, app, rect })
    }

    /// The pids of the application and of the processes it started.
    fn family(&self) -> Vec<u32> {
        let mut pids = vec![self.app_pid()];
        if let Ok(rd) = std::fs::read_dir("/proc") {
            for e in rd.flatten() {
                if let Ok(p) = e.file_name().to_string_lossy().parse::<u32>() {
                    if p != self.app_pid() && is_descendant(p, self.app_pid()) {
                        pids.push(p);
                    }
                }
            }
        }
        pids
    }

    /// Live, X11: make an application window the active one before a click or a key
    /// — the window of a child process first (the show the last action
    /// opened), then a dialog, then the main window. Only windows of the application's
    /// own processes are touched.
    fn activate(&self) -> Result<String, String> {
        let xdotool = which("xdotool").ok_or("no xdotool: the app window cannot be activated")?;
        let wins = self.windows();
        let want = wins
            .iter()
            .find(|w| w.child)
            .or_else(|| wins.iter().find(|w| !w.main))
            .or_else(|| wins.iter().find(|w| w.main));
        let title = want.map(|w| w.title.clone()).unwrap_or_default();
        let mut fallback = None;
        for pid in self.family() {
            let ids = Command::new(&xdotool)
                .args(["search", "--onlyvisible", "--pid", &pid.to_string()])
                .output()
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            for id in ids {
                let name = Command::new(&xdotool)
                    .args(["getwindowname", &id])
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_default();
                if fallback.is_none() && pid == self.app_pid() {
                    fallback = Some((id.clone(), name.clone()));
                }
                if !title.is_empty() && name == title {
                    let st = Command::new(&xdotool)
                        .args(["windowactivate", "--sync", &id])
                        .status()
                        .map_err(|e| e.to_string())?;
                    std::thread::sleep(Duration::from_millis(300));
                    return if st.success() {
                        Ok(format!("activated \"{name}\""))
                    } else {
                        Err(format!("windowactivate \"{name}\" failed"))
                    };
                }
            }
        }
        let (id, name) = fallback.ok_or("no X window of the app found")?;
        let st = Command::new(&xdotool)
            .args(["windowactivate", "--sync", &id])
            .status()
            .map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_millis(300));
        if st.success() {
            Ok(format!("activated \"{name}\""))
        } else {
            Err(format!("windowactivate \"{name}\" failed"))
        }
    }

    /// Live: a click or a key may go only to an application window — activate one
    /// when another program is in front.
    fn ensure_active(&self) -> Result<Option<String>, String> {
        if self.app_active() {
            return Ok(None);
        }
        if std::env::var("XDG_SESSION_TYPE").as_deref() != Ok("x11") {
            return Err(
                "the app window is not active, and outside X11 the robot cannot activate it".into(),
            );
        }
        let how = self.activate()?;
        if self.app_active() {
            Ok(Some(how))
        } else {
            Err(format!("{how}, but the app window is still not active"))
        }
    }

    /// What a key would land on: the deepest focused element and the default
    /// buttons of the active application window (of every app window when none
    /// says it is active), each with the title of its window (empty for the
    /// main one).
    fn key_targets(&self) -> (Vec<Titled>, Vec<Titled>) {
        let wins = self.windows();
        let active: Vec<&Win> = wins.iter().filter(|w| w.active).collect();
        let wins: Vec<&Win> = if active.is_empty() {
            wins.iter().collect()
        } else {
            active
        };
        let (mut focused, mut defaults) = (Vec::new(), Vec::new());
        for w in wins {
            let context = if w.main {
                String::new()
            } else {
                w.title.clone()
            };
            let nodes = self.at.walk(&w.obj, true);
            // Containers report "focused" too when the focus is inside them.
            if let Some(n) = nodes
                .iter()
                .filter(|n| n.has(STATE_FOCUSED) && n.depth > 0)
                .max_by_key(|n| n.depth)
            {
                focused.push((n.clone(), context.clone()));
            }
            defaults.extend(
                nodes
                    .into_iter()
                    .filter(|n| n.has(STATE_IS_DEFAULT) && n.on_screen())
                    .map(|n| (n, context.clone())),
            );
        }
        (focused, defaults)
    }

    /// Elements matching `t` on screen, with the title of their window
    /// (empty for the main window), dialogs first.
    fn find(&self, t: &Target) -> Vec<(Node, String)> {
        if ignore_showing(t) {
            return Vec::new();
        }
        let mut any = t.clone();
        any.window = WindowSel::Any;
        let mut out = Vec::new();
        for w in self.windows() {
            let wanted = match t.window {
                WindowSel::Any => !w.child,
                WindowSel::Main => w.main,
                WindowSel::Dialog => !w.main && !w.child,
                WindowSel::Child => w.child,
            };
            if !wanted {
                continue;
            }
            let nodes = self.at.walk(&w.obj, true);
            let mut views: Vec<NodeView> = nodes.iter().map(Node::view).collect();
            // The window frame itself is not "showing" in every toolkit.
            if let Some(v) = views.first_mut() {
                v.showing = true;
            }
            let mut here: Vec<(Node, String)> = sc::pick(&views, &any)
                .into_iter()
                .map(|i| {
                    (
                        nodes[i].clone(),
                        if w.main {
                            String::new()
                        } else {
                            w.title.clone()
                        },
                    )
                })
                .collect();
            // In each window SHOWING and VISIBLE first: an element marked so
            // by the toolkit itself before one only inside a shown container.
            here.sort_by_key(|(n, _)| !(n.has(STATE_SHOWING) && n.has(STATE_VISIBLE)));
            out.extend(here);
        }
        out
    }

    /// The target exists but lies outside the visible part of a scrolled
    /// area: inside a container that is on screen, not SHOWING itself, but
    /// with a real place (an item hidden with `visible: false` has no place
    /// at all — Qt reports an empty rectangle, and it is never taken).
    /// Returns the element and the window it is in.
    /// Where an element is, by its rectangle: inside the window and inside
    /// the visible part of the scrolled area (the vertical span of the
    /// nearest scroll bar to its right). A second opinion next to the
    /// toolkit's SHOWING, which a live session was seen not to update for the
    /// items of a grid card while it scrolled. `None` — no rectangle.
    fn placed(&self, n: &Node, win: &Win) -> Option<Placement> {
        let (x, y, w, h) = self.at.extents(n)?;
        let (wx, wy, ww, wh) = self.at.extents(&Node {
            obj: Some(win.obj.clone()),
            ..Default::default()
        })?;
        let (cx, cy) = (x + w / 2, y + h / 2);
        let in_window = cx >= wx && cy >= wy && cx < wx + ww && cy < wy + wh;
        // The scrolled area that holds the element: a vertical scroll bar
        // whose container (its parent in the tree) has the element inside;
        // the deepest such container wins. A bar of another area — the page
        // scroll for a tab above it — says nothing about this element.
        let nodes = self.at.walk(&win.obj, true);
        let me = n
            .obj
            .as_ref()
            .and_then(|o| nodes.iter().position(|m| m.obj.as_ref() == Some(o)));
        let end = |i: usize| {
            (i + 1..nodes.len())
                .find(|&j| nodes[j].depth <= nodes[i].depth)
                .unwrap_or(nodes.len())
        };
        let mut port: Option<(usize, (i32, i32), usize)> = None;
        let mut bar_area: Option<usize> = None;
        if let Some(me) = me {
            for (bi, b) in nodes.iter().enumerate() {
                if b.role != "scroll bar" || !b.on_screen() {
                    continue;
                }
                let Some((_, by, bw, bh)) = self.at.extents(b) else {
                    continue;
                };
                if bh <= bw {
                    continue;
                }
                let Some(pi) = (0..bi).rev().find(|&j| nodes[j].depth < b.depth) else {
                    continue;
                };
                if me > pi && me < end(pi) && port.is_none_or(|(d, _, _)| nodes[pi].depth > d) {
                    port = Some((nodes[pi].depth, (by, by + bh), bi));
                    bar_area = Some(pi);
                }
            }
        }
        let bar_node = port.map(|(_, _, bi)| nodes[bi].clone());
        // Its width: the bar's container, cut to the window.
        let mut port_x = bar_area
            .and_then(|pi| self.at.extents(&nodes[pi]))
            .filter(|&(_, _, aw, _)| aw > 0)
            .map(|(ax, _, aw, _)| span_in_window((ax, ax + aw), (wx, ww)));
        // A bar may report more than the window shows (a page's bar reaching
        // under the bottom of a small window): what is beyond is not seen.
        let mut port = port.map(|(_, span, _)| span_in_window(span, (wy, wh)));
        // No bar: the nearest ancestor whose rectangle does not hold the
        // element clips it (a list or a flickable without a scroll bar). Its
        // span, cut to the window, is the visible part, and it is what the
        // wheel scrolls.
        let mut area = None;
        let had_bar = port.is_some();
        {
            if let Some(me) = me {
                let mut depth = nodes[me].depth;
                for j in (0..me).rev() {
                    if nodes[j].depth >= depth {
                        continue;
                    }
                    depth = nodes[j].depth;
                    if depth == 0 {
                        break;
                    }
                    let Some((ax, ay, aw, ah)) = self.at.extents(&nodes[j]) else {
                        continue;
                    };
                    if aw <= 0 || ah <= 0 || !nodes[j].on_screen() {
                        continue;
                    }
                    if y >= ay && y + h <= ay + ah {
                        continue;
                    }
                    let top = ay.max(wy);
                    let bottom = (ay + ah).min(wy + wh);
                    let left = ax.max(wx);
                    let right = (ax + aw).min(wx + ww);
                    if bottom - top > 0 && right - left > 0 {
                        if !had_bar {
                            port = Some((top, bottom));
                            port_x = Some((left, right));
                        }
                        area = Some((nodes[j].clone(), (left, top, right - left, bottom - top)));
                    }
                    break;
                }
            }
        }
        // The loop above decides by the height only: a strip of cards that
        // scrolls sideways without a bar holds its cards' height and clips
        // them across. Every ancestor that does narrows the width.
        if let Some(me) = me {
            let mut ancestors = Vec::new();
            let mut depth = nodes[me].depth;
            for j in (0..me).rev() {
                if nodes[j].depth >= depth {
                    continue;
                }
                depth = nodes[j].depth;
                if depth == 0 {
                    break;
                }
                if nodes[j].on_screen() {
                    if let Some(r) = self.at.extents(&nodes[j]) {
                        ancestors.push(r);
                    }
                }
            }
            if let Some((l, r)) = clip_across((x, y, w, h), &ancestors, (wx, ww)) {
                port_x = Some(match port_x {
                    Some((pl, pr)) => (pl.max(l), pr.min(r)),
                    None => (l, r),
                });
            }
        }
        // No bar and no clipping ancestor, yet outside the window: a flat tree
        // (Qt 6.8 puts the items of a list straight under the window, without
        // the list itself). The window clips it, and the wheel goes in the
        // element's own column.
        if area.is_none() && !had_bar && window_clips_flat_item((x, y, w, h), (wx, wy, ww, wh)) {
            port = Some((wy, wy + wh));
            port_x = Some((wx, wx + ww));
            area = Some((
                Node {
                    obj: Some(win.obj.clone()),
                    role: "frame".into(),
                    ..Default::default()
                },
                (wx, wy, ww, wh),
            ));
        }
        // Wholly inside the visible span when it fits there, else its middle.
        let in_port = port.is_none_or(|(top, bottom)| {
            if h <= bottom - top {
                y >= top - 2 && y + h <= bottom + 2
            } else {
                cy >= top && cy < bottom
            }
        });
        Some(Placement {
            rect: (x, y, w, h),
            window: (wx, wy, ww, wh),
            port,
            port_x,
            visible: in_window && in_port,
            bar: bar_node
                .as_ref()
                .map(|b| format!("{:?}", self.at.extents(b))),
            bar_node,
            area,
        })
    }

    /// Elements matching `t` that a person sees now (see
    /// [`crate::in_sight::out_of_sight`]), with the title of their window,
    /// dialogs first; and, when none is, why the first match of the tree is
    /// not in sight. Nothing is scrolled.
    fn find_in_sight(&self, t: &Target) -> (Vec<(Node, String)>, Option<String>) {
        let mut any = t.clone();
        any.window = WindowSel::Any;
        let (mut seen, mut why) = (Vec::new(), None);
        for w in self.windows() {
            let wanted = match t.window {
                WindowSel::Any => !w.child,
                WindowSel::Main => w.main,
                WindowSel::Dialog => !w.main && !w.child,
                WindowSel::Child => w.child,
            };
            if !wanted {
                continue;
            }
            let nodes = self.at.walk(&w.obj, true);
            let mut views: Vec<NodeView> = nodes.iter().map(Node::view).collect();
            if let Some(v) = views.first_mut() {
                v.showing = true;
            }
            // A match the toolkit hides is taken here too: it is judged, and
            // its judgement is the message when nothing is in sight.
            for (i, n) in nodes.iter().enumerate() {
                if !views[i].showing && t.matches(&n.role, &n.name, &n.description, "") {
                    views[i].showing = true;
                }
            }
            let window = self.at.extents_of(&w.obj);
            let title = if w.main {
                String::new()
            } else {
                w.title.clone()
            };
            let mut here = Vec::new();
            for i in sc::pick(&views, &any) {
                let n = &nodes[i];
                let rect = n.obj.as_ref().and_then(|o| self.at.extents_raw(o));
                let real = rect.is_some_and(|r| r.2 > 0 && r.3 > 0);
                let placed = if real { self.placed(n, &w) } else { None };
                let facts = crate::in_sight::SightFacts {
                    showing: n.has(STATE_SHOWING),
                    showing_inherited: n.shown,
                    visible: n.has(STATE_VISIBLE),
                    rect,
                    window,
                    port: placed.as_ref().and_then(|p| p.port),
                    port_x: placed.as_ref().and_then(|p| p.port_x),
                };
                match crate::in_sight::out_of_sight(&facts) {
                    None => here.push((n.clone(), title.clone())),
                    Some(reason) if why.is_none() => {
                        why = Some(format!("{} {}: {reason}", n.short(), ctx(&title)));
                    }
                    Some(_) => {}
                }
            }
            seen.extend(here);
        }
        (seen, why)
    }

    fn find_offscreen(&self, t: &Target) -> Option<(Node, Win, Placement)> {
        let mut any = t.clone();
        any.window = WindowSel::Any;
        for w in self.windows() {
            let wanted = match t.window {
                WindowSel::Any => !w.child,
                WindowSel::Main => w.main,
                WindowSel::Dialog => !w.main && !w.child,
                WindowSel::Child => w.child,
            };
            if !wanted {
                continue;
            }
            let nodes = self.at.walk(&w.obj, true);
            let mut views: Vec<NodeView> = nodes.iter().map(Node::view).collect();
            if let Some(v) = views.first_mut() {
                v.showing = true;
            }
            // Children of a shown container that match the target count as
            // candidates here; their place decides below.
            for (i, n) in nodes.iter().enumerate() {
                if !views[i].showing && t.matches(&n.role, &n.name, &n.description, "") {
                    views[i].showing = true;
                }
            }
            for i in sc::pick(&views, &any) {
                let n = &nodes[i];
                if n.has(STATE_SHOWING) && !ignore_showing(t) {
                    continue;
                }
                if let Some(p) = self.placed(n, &w) {
                    return Some((n.clone(), w.clone(), p));
                }
            }
        }
        None
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Acting: every action goes through the door
// ─────────────────────────────────────────────────────────────────────────────

struct Driver<'a> {
    s: &'a Session,
    policy: Policy,
    live: bool,
    actions: Vec<String>,
}

impl Driver<'_> {
    /// Live, the robot acts only on the application's own elements; on the stand also
    /// on the windows of processes the application started (everything there is ours).
    fn own(&self, node: &Node) -> Result<(), String> {
        match &node.obj {
            Some(o) if o.0 == self.s.app_bus() => Ok(()),
            Some(_) if !self.live => Ok(()),
            _ => Err("not an element of the app window".into()),
        }
    }

    fn door(&self, node: &Node, context: &str, intent: Intent, action: &str) -> Result<(), String> {
        action_allowed(
            &node.role,
            &node.label(),
            context,
            intent,
            action,
            &self.policy,
        )
    }

    fn log(&mut self, what: String) {
        self.actions.push(what);
    }

    /// Press an element: its own action when it has one, otherwise a mouse
    /// click on its middle (checked as "Press" by the door).
    fn press(&mut self, node: &Node, context: &str) -> Result<String, String> {
        let res = self.press_inner(node, context);
        self.log(format!(
            "press {} {}: {}",
            node.short(),
            ctx(context),
            res.as_ref()
                .map_or_else(|e| format!("REFUSED/FAILED: {e}"), |h| h.clone())
        ));
        res
    }

    fn press_inner(&self, node: &Node, context: &str) -> Result<String, String> {
        self.own(node)?;
        // Read the states again: an element hidden since the walk (a
        // sidebar row of the previous desktop) is never pressed.
        if let Some(obj) = &node.obj {
            let st = self.s.at.states(obj);
            if st & (1u64 << STATE_VISIBLE | 1u64 << STATE_SHOWING) == 0 && !node.shown {
                return Err("the element is not visible".into());
            }
            if st & (1u64 << STATE_VISIBLE | 1u64 << STATE_SHOWING) == 0 && node.role == "list item"
            {
                return Err("the list item is not visible (a hidden delegate)".into());
            }
        }
        for a in ["Press", "Click", "Activate", "Toggle", "Select"] {
            if node.actions.iter().any(|x| x == a) {
                self.door(node, context, Intent::Action, a)?;
                let replied = self.s.at.do_action_raw(node, a)?;
                return Ok(if replied {
                    format!("action {a}")
                } else {
                    format!("action {a} (no reply in 5 s: a modal window is probably open)")
                });
            }
        }
        self.door(node, context, Intent::Action, "Press")?;
        let (x, y, w, h) = self
            .s
            .at
            .extents(node)
            .ok_or("the element has no action and no screen position")?;
        let (cx, cy) = (x + w / 2, y + h / 2);
        // The point must lie inside an application window: a stale or hidden
        // element may report a place another program now shows.
        let inside = self.s.windows().iter().any(|win| {
            self.s
                .at
                .extents(&Node {
                    obj: Some(win.obj.clone()),
                    ..Default::default()
                })
                .is_some_and(|(wx, wy, ww, wh)| {
                    cx >= wx && cy >= wy && cx < wx + ww && cy < wy + wh
                })
        });
        if !inside {
            return Err(format!(
                "the click point {cx},{cy} is outside every app window"
            ));
        }
        let mut how = String::new();
        if self.live {
            if let Some(a) = self.s.ensure_active()? {
                how = format!(" ({a} first)");
            }
        }
        self.s.at.click(cx, cy)?;
        Ok(format!(
            "mouse click at {cx},{cy} (the element has no action){how}"
        ))
    }

    fn focus(&mut self, node: &Node, context: &str) -> Result<(), String> {
        self.own(node)?;
        let a = if node.actions.iter().any(|a| a == "SetFocus") {
            "SetFocus"
        } else {
            "Set Focus"
        };
        self.door(node, context, Intent::Action, a)?;
        self.s.at.do_action_raw(node, a).map(|_| ())
    }

    fn set_text(&mut self, node: &Node, context: &str, text: &str) -> Result<String, String> {
        let res = (|| {
            self.own(node)?;
            self.door(node, context, Intent::SetText, "")?;
            let obj = node.obj.as_ref().ok_or("no reference")?;
            self.s
                .at
                .call::<_, bool>(obj, IFACE_EDITABLE_TEXT, "SetTextContents", &(text,))
                .map_err(|e| format!("SetTextContents: {e}"))?;
            // Read back: what a screen reader would hear in the field now.
            Ok(self.s.at.text_of(obj))
        })();
        self.log(format!(
            "type \"{text}\" into {} {}: {res:?}",
            node.short(),
            ctx(context)
        ));
        res
    }

    /// Send a key to the active application window. A key that activates something
    /// (Return, Space…) goes through the door like a press of what it lands
    /// on: the focused element and, for Return, the default buttons
    /// (`sc::key_allowed`). `expected` — the element the robot has just
    /// focused itself (already through the door): it stands for the focus
    /// when the toolkit reports none.
    fn key(
        &mut self,
        name: &str,
        keysym: i32,
        expected: Option<(&Node, &str)>,
    ) -> Result<(), String> {
        let res = (|| {
            self.key_door(name, keysym, expected)?;
            let mut how = String::new();
            if self.live {
                if let Some(a) = self.s.ensure_active()? {
                    how = format!(" ({a} first)");
                }
            }
            self.s.at.key(keysym).map(|_| how)
        })();
        self.log(format!("key {name}: {res:?}"));
        res.map(|_| ())
    }

    fn key_door(
        &self,
        name: &str,
        keysym: i32,
        expected: Option<(&Node, &str)>,
    ) -> Result<(), String> {
        if sc::key_effect(keysym).is_none() {
            return Ok(());
        }
        let (mut focused, defaults) = self.s.key_targets();
        if focused.is_empty() {
            focused.extend(expected.map(|(n, c)| (n.clone(), c.to_string())));
        }
        // The door reads the name and the description together, as for a press.
        let owned = |v: &[(Node, String)]| -> Vec<(String, String, String)> {
            v.iter()
                .map(|(n, c)| (n.role.clone(), n.label(), c.clone()))
                .collect()
        };
        let (f, d) = (owned(&focused), owned(&defaults));
        fn refs(v: &[(String, String, String)]) -> Vec<sc::KeyTarget<'_>> {
            v.iter()
                .map(|(role, name, context)| sc::KeyTarget {
                    role,
                    name,
                    context,
                })
                .collect()
        }
        sc::key_allowed(name, keysym, &refs(&f), &refs(&d), &self.policy)
            .map_err(|e| format!("{KEY_REFUSED}{e}"))
    }

    /// Switches to a section tab: the AT-SPI "Press" action when the tab offers
    /// one, otherwise as a keyboard user does it — focus, then Space.
    fn activate_tab(&mut self, tab: &Node) -> Result<String, String> {
        self.focus(tab, "")?;
        if tab.actions.iter().any(|a| a == "Press") {
            self.door(tab, "", Intent::Action, "Press")?;
            let _ = self.s.at.do_action_raw(tab, "Press")?;
            self.log(format!("tab {}: action Press", tab.short()));
            return Ok("action Press".into());
        }
        std::thread::sleep(Duration::from_millis(200));
        self.key("space", KEYSYM_SPACE, Some((tab, "")))?;
        Ok("the Space key (the tab has no Press action)".into())
    }
}

fn ctx(context: &str) -> String {
    if context.is_empty() {
        "(main window)".to_string()
    } else {
        format!("(window \"{context}\")")
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Arguments
// ─────────────────────────────────────────────────────────────────────────────

struct Args {
    out: PathBuf,
    window: PathBuf,
    window_given: bool,
    sections: Vec<String>,
    query: String,
    settle: Duration,
    tabs: usize,
    language: Option<String>,
    scenario: Option<PathBuf>,
    /// `--all`: every scenario of this folder, one stand each.
    all: Option<PathBuf>,
    live: bool,
    /// The stand keeps the window at its own size (like a person who never
    /// maximized it): checks scrolling to what is below the fold.
    keep_size: bool,
    /// `compare` steps write the actual picture as the golden one
    /// (`--update-golden` or `BRIGHELLA_UPDATE_GOLDEN=1`).
    update_golden: bool,
    /// A desktop stand's display client (`--display-client`), over the
    /// scenario's `[stand] display_client`.
    display_client: Option<PathBuf>,
    /// `--vm-guest`: the robot runs INSIDE a VM stand's live session (the
    /// host's robot starts it there): attached to the session like a live
    /// run, the whole session screen counts as the stand's screen.
    vm_guest: bool,
    /// `--no-vm`: a `[stand] vm` scenario runs on this machine's stand.
    no_vm: bool,
    /// `--with-vm`: `--all` runs the `[stand] vm` scenarios in their machines
    /// too (without it they run on this machine's stand).
    with_vm: bool,
    /// `--vm-wait SECONDS`: how long a busy machine is waited for.
    vm_wait: Duration,
    /// `--vm NAME`: the scenario runs in this machine whatever its own
    /// `[stand] vm` says (a session scenario of this machine's stand, too).
    vm: Option<String>,
    /// `--vm-console NAME`: the machine boots and runs the scripts that
    /// appear in `<out>/cmd/` (`crate::vm_stand::console`).
    vm_console: Option<String>,
    /// `--skip-health`: no machine health check before `--all` or a scenario
    /// on a stand (`crate::machine_health::precheck`).
    skip_health: bool,
}

fn parse_args(args: &[String]) -> Result<Args, String> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let mut a = Args {
        out: PathBuf::from(home).join(format!(".cache/{}/a11y", app().id())),
        window: exe_dir.join(window_exe()),
        window_given: false,
        sections: Vec::new(),
        query: "girl".into(),
        settle: Duration::from_millis(2500),
        tabs: 30,
        language: None,
        scenario: None,
        all: None,
        live: false,
        keep_size: false,
        update_golden: visual_compare::update_from_env(env_var("UPDATE_GOLDEN").as_deref()),
        display_client: None,
        vm_guest: false,
        no_vm: false,
        with_vm: false,
        vm_wait: Duration::ZERO,
        vm: None,
        vm_console: None,
        skip_health: false,
    };
    let mut confirmed = false;
    let mut it = args.iter();
    while let Some(k) = it.next() {
        let (key, inline) = match k.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (k.as_str(), None),
        };
        let mut val = || {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or(format!("{key}: needs a value"))
        };
        match key {
            "--out" => a.out = PathBuf::from(val()?),
            "--window" => {
                a.window = PathBuf::from(val()?);
                a.window_given = true;
            }
            "--sections" => {
                a.sections = val()?
                    .split(',')
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            }
            "--query" => a.query = val()?,
            "--settle" => {
                a.settle = Duration::from_secs_f64(val()?.parse().map_err(|_| "--settle: seconds")?)
            }
            "--tabs" => a.tabs = val()?.parse().map_err(|_| "--tabs: a number")?,
            "--language" => a.language = Some(val()?),
            "--scenario" => a.scenario = Some(PathBuf::from(val()?)),
            "--all" => {
                // `--all` or `--all=DIR`: without a folder, tools/robot-scenarios
                // of the tree the robot is run from (or the robot's own tree).
                let dir = match inline.clone() {
                    Some(d) => PathBuf::from(d),
                    None => std::env::current_dir()
                        .ok()
                        .and_then(|d| sc::scenario_dir_from(&d))
                        .or_else(|| sc::scenario_dir_from(&exe_dir))
                        .ok_or("--all: tools/robot-scenarios not found, give --all=DIR")?,
                };
                a.all = Some(dir);
            }
            "--live" => a.live = true,
            "--vm-guest" => {
                a.live = true;
                a.vm_guest = true;
            }
            "--no-vm" => a.no_vm = true,
            "--with-vm" => a.with_vm = true,
            "--vm-wait" => {
                a.vm_wait = Duration::from_secs(val()?.parse().map_err(|_| "--vm-wait: seconds")?)
            }
            "--vm" => {
                let v = val()?;
                crate::vm_stand::check_vm_name(&v)?;
                a.vm = Some(v);
            }
            "--vm-console" => a.vm_console = Some(val()?),
            "--skip-health" => a.skip_health = true,
            "--keep-size" => a.keep_size = true,
            "--update-golden" => a.update_golden = true,
            "--display-client" => a.display_client = Some(PathBuf::from(val()?)),
            sc::LIVE_CONFIRM_FLAG => confirmed = true,
            "-h" | "--help" => return Err(String::new()),
            other => return Err(format!("unknown option {other}")),
        }
    }
    if a.all.is_some() && (a.live || confirmed || a.scenario.is_some()) {
        return Err(
            "--all runs every scenario on a stand of its own: not with --live or --scenario".into(),
        );
    }
    sc::live_gate(a.live, confirmed, a.scenario.is_some())?;
    Ok(a)
}

fn clean_out(out: &Path) -> Result<(), String> {
    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    for f in std::fs::read_dir(out).map_err(|e| e.to_string())?.flatten() {
        let name = f.file_name().to_string_lossy().into_owned();
        if name.ends_with(".log")
            || name.ends_with(".png")
            || name.starts_with("tree-")
            || name == "report.txt"
            || name == "journal.txt"
        {
            let _ = std::fs::remove_file(f.path());
        }
    }
    Ok(())
}

// ─────────────────────────────────────────────────────────────────────────────
// Audit run (no scenario)
// ─────────────────────────────────────────────────────────────────────────────

fn push_audit(r: &mut String, a: &Audit) {
    let _ = writeln!(
        r,
        "  elements: {}, controls: {}, unnamed: {}, description only: {}, name of symbols only: {}, no keyboard focus: {}, action without a role: {}",
        a.total,
        a.interactive,
        a.unnamed.len(),
        a.described_only.len(),
        a.symbol_only.len(),
        a.not_focusable.len(),
        a.roleless.len()
    );
    for (title, list) in [
        ("unnamed", &a.unnamed),
        ("description only", &a.described_only),
        ("name of symbols", &a.symbol_only),
        ("no focus", &a.not_focusable),
        ("action without a role", &a.roleless),
    ] {
        // Collapse repeats (a grid of identical cards) into one line with a count.
        let mut counted: BTreeMap<&str, usize> = BTreeMap::new();
        for x in list {
            *counted.entry(x.as_str()).or_default() += 1;
        }
        for (x, n) in counted {
            let times = if n > 1 {
                format!(" ×{n}")
            } else {
                String::new()
            };
            let _ = writeln!(r, "    {title}: {x}{times}");
        }
    }
}

/// The deepest element holding the focus (containers report "focused" too
/// when the focus is inside them).
fn focused_stop(at: &Atspi, win: &ObjRef) -> Option<Node> {
    at.walk(win, true)
        .into_iter()
        .filter(|n| n.has(STATE_FOCUSED) && n.depth > 0)
        .max_by_key(|n| n.depth)
}

/// The keyboard walk of one section: Tab up to `presses` times until the
/// focus comes back to where it started, then one Shift+Tab, which must go
/// back to the stop before. Lists stops without a name or without a visible
/// focus, the focusable controls on screen Tab never reached, and what is
/// clickable on screen but takes no focus at all (reached by the mouse only).
fn section_tab_walk(r: &mut String, at: &Atspi, win: &ObjRef, presses: usize, nodes: &[Node]) {
    let shown: Vec<&Node> = nodes.iter().filter(|n| n.on_screen()).collect();
    let controls: Vec<(String, String)> = shown
        .iter()
        .filter(|n| n.interactive() && n.has(STATE_SENSITIVE) && n.has(STATE_FOCUSABLE))
        .map(|n| (n.role.clone(), n.name.clone()))
        .collect();
    let start = focused_stop(at, win).map(|n| (n.role, n.name));
    let mut stops: Vec<Option<(String, String)>> = vec![start];
    for _ in 0..presses {
        if let Err(e) = at.key(KEYSYM_TAB) {
            let _ = writeln!(r, "  keyboard: the key press failed: {e}");
            return;
        }
        std::thread::sleep(Duration::from_millis(250));
        stops.push(focused_stop(at, win).map(|n| (n.role, n.name)));
        if stops.len() > 2 && stops.last() == stops.first() && stops[0].is_some() {
            break;
        }
    }
    let w = sc::judge_tab_walk(&stops, &controls);
    let back = if stops.len() >= 3 {
        let _ = at.key(sc::keysym("BackTab").unwrap_or(0xfe20));
        std::thread::sleep(Duration::from_millis(250));
        let now = focused_stop(at, win).map(|n| (n.role, n.name));
        if now == stops[stops.len() - 2] {
            "goes back one stop".to_string()
        } else {
            format!(
                "went to {} instead of {}",
                now.map_or("(nothing focused)".into(), |(ro, na)| format!(
                    "[{ro}] \"{}\"",
                    short(&na, 40)
                )),
                stops[stops.len() - 2].clone().map_or(
                    "(nothing focused)".into(),
                    |(ro, na)| format!("[{ro}] \"{}\"", short(&na, 40))
                )
            )
        }
    } else {
        "not tried (fewer than two stops)".to_string()
    };
    let _ = writeln!(
        r,
        "  keyboard: {} stop(s){}, without a name: {}, without visible focus: {}; Shift+Tab {back}",
        w.cycle.unwrap_or(stops.len() - 1),
        match w.cycle {
            Some(_) => " until the focus came back".to_string(),
            None => format!(" — the focus did NOT come back to the start in {presses} presses"),
        },
        w.unnamed,
        w.lost
    );
    for (what, n) in &w.unreached {
        let times = if *n > 1 {
            format!(" ×{n}")
        } else {
            String::new()
        };
        let _ = writeln!(r, "    not reached by Tab: {what}{times}");
    }
    let mut mouse_only: BTreeMap<String, usize> = BTreeMap::new();
    for n in &shown {
        let acts = n
            .actions
            .iter()
            .any(|x| x != "SetFocus" && x != "Set Focus");
        if acts && n.has(STATE_SENSITIVE) && !n.has(STATE_FOCUSABLE) && n.role != "page tab" {
            *mouse_only
                .entry(format!(
                    "[{}] \"{}\" in {}",
                    n.role,
                    short(&n.name, 40),
                    n.where_()
                ))
                .or_default() += 1;
        }
    }
    for (what, n) in mouse_only {
        let times = if n > 1 {
            format!(" ×{n}")
        } else {
            String::new()
        };
        let _ = writeln!(r, "    clickable, takes no focus: {what}{times}");
    }
}

fn run_audit(a: &Args) -> Result<String, String> {
    clean_out(&a.out)?;
    if !a.window.exists() {
        return Err(format!(
            "window not found: {} (build it first)",
            a.window.display()
        ));
    }
    let mut stand = Stand::start(&a.out, &sc::StandConfig::default(), a.language.as_deref())?;
    let at = stand.atspi(&a.out)?;
    let owner = stand.launch(&a.window, &a.out)?;
    let (app_bus, app_pid, win) = find_app(&at, Some(owner), None, Duration::from_secs(60))
        .ok_or("the app window did not appear on the accessibility bus in 60 s (see window.log)")?;
    if !a.keep_size {
        let resized = stand.maximize(app_pid);
        stand.notes.push(resized);
    }
    let session = Session::new(at, app_bus, app_pid, win.clone());
    let mut drv = Driver {
        s: &session,
        policy: Policy::safe(),
        live: false,
        actions: Vec::new(),
    };
    std::thread::sleep(a.settle);
    let at = &session.at;

    let mut r = String::new();
    let mut totals = Audit::default();
    // A window in another language is also checked for English nobody
    // translated (the `untranslated` step of the scenarios, every section).
    let language = a.language.clone().unwrap_or_else(env_locale);
    let translate = sc::language_needs_translation(&language);
    let mut allow = sc::EnglishAllow::default();
    if let Some(p) = std::env::current_dir()
        .ok()
        .and_then(|d| sc::scenario_dir_from(&d))
        .or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|e| sc::scenario_dir_from(&e))
        })
        .map(|d| d.join(sc::ENGLISH_ALLOW_FILE))
    {
        if let Ok(t) = std::fs::read_to_string(p) {
            allow = sc::EnglishAllow::parse_file(&t);
        }
    }
    let mut untranslated_total = 0usize;
    let _ = writeln!(
        r,
        "{} accessibility robot (AT-SPI2, Brighella, {})",
        app().name(),
        app().tool_name()
    );
    let _ = writeln!(
        r,
        "window: {} (pid {app_pid}), search query: \"{}\"",
        a.window.display(),
        a.query
    );
    for n in &stand.notes {
        let _ = writeln!(r, "stand: {n}");
    }
    r.push('\n');

    let first = at.walk(&win, false);
    std::fs::write(a.out.join("tree-00-start.txt"), dump_tree(&first))
        .map_err(|e| e.to_string())?;
    let tabs: Vec<Node> = first
        .iter()
        .filter(|n| n.role == "page tab")
        .cloned()
        .collect();
    let _ = writeln!(r, "== Section tabs (role page tab) ==");
    if tabs.is_empty() {
        let _ = writeln!(r, "  NONE FOUND: the robot cannot switch sections");
    }
    for t in &tabs {
        let _ = writeln!(r, "  \"{}\" {{{}}}", t.name, t.actions.join(","));
    }

    let mut not_found: Vec<String> = a
        .sections
        .iter()
        .filter(|s| {
            !tabs
                .iter()
                .any(|t| t.name.to_lowercase().contains(s.as_str()))
        })
        .cloned()
        .collect();
    for (i, tab) in tabs.iter().enumerate() {
        if !a.sections.is_empty()
            && !a
                .sections
                .iter()
                .any(|s| tab.name.to_lowercase().contains(s.as_str()))
        {
            continue;
        }
        let _ = writeln!(r, "\n== Section {}: \"{}\" ==", i + 1, tab.name);
        match drv.activate_tab(tab) {
            Err(e) => {
                let _ = writeln!(r, "  could not switch: {e}");
                continue;
            }
            Ok(how) => {
                let _ = writeln!(r, "  switched: {how}");
            }
        }
        std::thread::sleep(a.settle);
        let nodes = at.walk(&win, false);
        let selected = nodes.iter().any(|n| {
            n.role == "page tab"
                && n.name == tab.name
                && (n.has(STATE_SELECTED) || n.has(STATE_CHECKED))
        });
        let verdict = if selected {
            "yes"
        } else {
            "NOT confirmed (the tab has no selected/checked state)"
        };
        let _ = writeln!(r, "  tab selected: {verdict}");
        let au = audit(&nodes);
        push_audit(&mut r, &au);
        if translate {
            let (found, checked) = untranslated_on_screen(&session, WindowSel::Main, &allow);
            if found.is_empty() {
                let _ = writeln!(r, "  untranslated English: none ({checked} strings)");
            } else {
                let _ = writeln!(r, "  untranslated English ({}):", found.len());
                r.push_str(&untranslated_list(&found));
                untranslated_total += found.len();
            }
        }
        totals.total += au.total;
        totals.interactive += au.interactive;
        totals.unnamed.extend(au.unnamed.iter().cloned());
        totals
            .described_only
            .extend(au.described_only.iter().cloned());
        totals.symbol_only.extend(au.symbol_only.iter().cloned());
        totals
            .not_focusable
            .extend(au.not_focusable.iter().cloned());
        totals.roleless.extend(au.roleless.iter().cloned());

        // Keyboard: from the section tab, Tab until the focus comes back.
        if a.tabs > 0 {
            let _ = drv.focus(tab, "");
            std::thread::sleep(Duration::from_millis(300));
            section_tab_walk(&mut r, at, &win, a.tabs, &nodes);
        }

        // Search: the first editable field whose name says "search".
        let fields: Vec<&Node> = nodes
            .iter()
            .filter(|n| n.editable && n.has(STATE_SHOWING))
            .collect();
        let search = fields.iter().find(|n| {
            action_allowed(
                &n.role,
                &n.label(),
                "",
                Intent::SetText,
                "",
                &Policy::safe(),
            )
            .is_ok()
        });
        let _ = writeln!(r, "  input fields on screen: {}", fields.len());
        match search {
            None => {
                let _ = writeln!(r, "  no search field found by name");
                for f in &fields {
                    let _ = writeln!(
                        r,
                        "    field [{}] \"{}\" ({}) in {}",
                        f.role,
                        f.name,
                        short(&f.description, 50),
                        f.where_()
                    );
                }
            }
            Some(f) => {
                match drv.set_text(f, "", &a.query) {
                    Ok(back) => {
                        let _ = writeln!(
                            r,
                            "  search: \"{}\" ← \"{}\", the field now holds \"{back}\"",
                            f.label().trim(),
                            a.query
                        );
                        // Confirm with Enter, like a person: focus the field first.
                        let enter = drv.focus(f, "").and_then(|_| {
                            std::thread::sleep(Duration::from_millis(300));
                            drv.key("Return", KEYSYM_RETURN, Some((f, "")))
                        });
                        drv.log(format!("Enter in \"{}\": {:?}", f.name, enter));
                    }
                    Err(e) => {
                        let _ = writeln!(r, "  search: typing failed: {e}");
                    }
                }
                std::thread::sleep(a.settle);
                let after = at.walk(&win, false);
                if let Some(b) = after.iter().find(|n| {
                    n.has(STATE_SHOWING)
                        && n.actions.iter().any(|x| x == "Press")
                        && matches!(n.role.as_str(), "push button" | "button")
                        && action_allowed(
                            &n.role,
                            &n.label(),
                            "",
                            Intent::Action,
                            "Press",
                            &Policy::safe(),
                        )
                        .is_ok()
                }) {
                    let res = drv.press(b, "");
                    let _ = writeln!(
                        r,
                        "  search button \"{}\": {}",
                        b.name,
                        res.map_or_else(|e| e, |_| "pressed".into())
                    );
                    std::thread::sleep(a.settle);
                }
                let after = at.walk(&win, false);
                let _ = writeln!(
                    r,
                    "  elements after the search: {} (before: {})",
                    after.len(),
                    nodes.len()
                );
                std::fs::write(
                    a.out.join(format!("tree-{:02}-search.txt", i + 1)),
                    dump_tree(&after),
                )
                .map_err(|e| e.to_string())?;
            }
        }
        std::fs::write(
            a.out.join(format!("tree-{:02}.txt", i + 1)),
            dump_tree(&nodes),
        )
        .map_err(|e| e.to_string())?;
    }

    // Keyboard: where does Tab take the focus, starting from the first tab?
    if a.tabs > 0 {
        let _ = writeln!(r, "\n== Keyboard: {} Tab presses ==", a.tabs);
        if let Some(t) = tabs.first() {
            let _ = drv.activate_tab(t);
            std::thread::sleep(a.settle);
        }
        let mut stops: Vec<String> = Vec::new();
        for _ in 0..a.tabs {
            if let Err(e) = at.key(KEYSYM_TAB) {
                let _ = writeln!(r, "  the key press failed: {e}");
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            // Containers report "focused" too when the focus is inside them:
            // the stop is the deepest focused element.
            let focused = at
                .walk(&win, true)
                .into_iter()
                .filter(|n| n.has(STATE_FOCUSED) && n.depth > 0)
                .max_by_key(|n| n.depth);
            let stop = focused.map_or(
                "(focus lost or not visible through AT-SPI)".to_string(),
                |n| {
                    format!(
                        "[{}] \"{}\"{}",
                        n.role,
                        short(&n.name, 50),
                        if n.name.trim().is_empty() {
                            " ← NO NAME"
                        } else {
                            ""
                        }
                    )
                },
            );
            stops.push(stop);
        }
        for (i, s) in stops.iter().enumerate() {
            let _ = writeln!(r, "  {:2}. {s}", i + 1);
        }
        let unnamed = stops.iter().filter(|s| s.contains("NO NAME")).count();
        let lost = stops.iter().filter(|s| s.starts_with('(')).count();
        let _ = writeln!(
            r,
            "  stops without a name: {unnamed}, without visible focus: {lost}"
        );
    }

    let mut head = String::new();
    let _ = writeln!(head, "== Summary ==");
    let _ = writeln!(
        head,
        "  sections found: {}, visited: {}",
        tabs.len(),
        r.matches("\n== Section ").count()
    );
    if !not_found.is_empty() {
        not_found.sort();
        let _ = writeln!(
            head,
            "  sections of --sections NOT found: {}",
            not_found.join(", ")
        );
    }
    // Shared chrome (the tab strip, the window menu) is seen in every
    // section: the summary counts each distinct element once.
    for list in [
        &mut totals.unnamed,
        &mut totals.described_only,
        &mut totals.symbol_only,
        &mut totals.not_focusable,
        &mut totals.roleless,
    ] {
        list.sort();
        list.dedup();
    }
    let _ = writeln!(
        head,
        "  (elements/controls — summed over sections; lists — without repeats between sections)"
    );
    push_audit(&mut head, &totals);
    if translate {
        let _ = writeln!(
            head,
            "  untranslated English (language {language}): {untranslated_total} (summed over sections)"
        );
    }
    let _ = writeln!(head, "\n== Robot actions ==\n{}", drv.actions.join("\n"));
    Ok(format!("{r}\n{head}"))
}

// ─────────────────────────────────────────────────────────────────────────────
// Scenario run
// ─────────────────────────────────────────────────────────────────────────────

/// How a step ended.
#[derive(Debug, PartialEq)]
enum Outcome {
    Pass(String),
    Fail(String),
    Skipped(String),
    /// Passed with a warning (`log_limit` with `level = "warn"`): shown
    /// yellow, counted in the summary, the run still passes.
    Warn(String),
    /// A password prompt appeared: the run stops, nothing is typed.
    Password(String),
}

/// The scenario run's journal: every line is printed and written at once,
/// so a run that hangs or is killed still leaves what it did.
struct Journal {
    file: std::fs::File,
    start: Instant,
}

impl Journal {
    fn line(&mut self, s: &str) {
        let t = self.start.elapsed().as_secs_f64();
        let l = format!("[{t:7.1}s] {s}");
        println!("{l}");
        let _ = writeln!(self.file, "{l}");
    }
}

struct Run<'a> {
    s: &'a Session,
    drv: Driver<'a>,
    out: PathBuf,
    live: bool,
    display: Option<String>,
    blocked_log: Option<PathBuf>,
    blocked_seen: usize,
    /// A blocked call stops the run (`sc::blocked_call_stops`); otherwise it is
    /// only written into the actions list.
    blocked_stops: bool,
    settle: Duration,
    shots: Vec<String>,
    /// Desktop windows already kept under the others (see [`keep_desktop_below`]).
    desktop_below: Vec<String>,
    /// When the stand's windows were last looked over for that.
    desktop_checked: Option<Instant>,
    /// The scenario file (golden paths are found from its tree).
    scenario: PathBuf,
    update_golden: bool,
    /// The kind of the window (`--window`): its own golden pictures.
    window_kind: sc::WindowKind,
    /// The number of the step being run (file names of a compare).
    step_no: usize,
    /// The interface language of the window (`untranslated` steps).
    language: String,
    /// The window's HOME: the stand profile's, or the session's live
    /// (`home_paths` steps).
    home: String,
    /// A desktop stand: its window manager keeps the desktop windows in
    /// order, and the robot must not lower them.
    desktop_stand: bool,
    /// The run is inside a VM stand (`--vm-guest`): the session's own
    /// window manager keeps desktop windows below.
    vm_guest: bool,
    /// The application window's pid on a desktop stand with `[stand] window`.
    app_window: Option<u32>,
    /// Its X windows a `minimize` step hid (for `restore`).
    minimized: Vec<String>,
    /// What `remember` steps kept: the area, its picture, and where each log
    /// of the stand ended.
    marks: BTreeMap<String, Mark>,
    /// When the step being run and the one before it began (`within_seconds`).
    step_started: Option<Instant>,
    prev_step_started: Option<Instant>,
    /// When the stand's locks were released, and when the window started
    /// (epoch seconds): `called … after_lock`.
    lock_releases: Option<LockReleases>,
    started_epoch: f64,
    /// The stand's tray: the registered items and the session bus address.
    tray: Option<(crate::tray::Registered, String)>,
    /// The window's HOME and XDG folders (`file`, `desktop_entry` paths).
    dirs: sc::StandDirs,
    /// The application's binary on a local stand (`{app}` in `stand_run`);
    /// `None` live.
    app: Option<PathBuf>,
    /// A desktop stand's daemon and display client (`stand_process`).
    procs: Option<StandProcsRef>,
    /// Commands `guest_run … background` started: their process groups end
    /// with the run.
    guest_background: Vec<std::process::Child>,
    /// The stand screen's free area `(x, y, width, height)` (`on_screen`);
    /// `None` live: the robot does not know a desktop's panels.
    work_area: Option<(i32, i32, i32, i32)>,
    /// The step being run finds its element only in sight and never scrolls
    /// to it (`Sight::InSight`, see `crate::in_sight`).
    in_sight: bool,
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        for child in &mut self.guest_background {
            if let Ok(None) = child.try_wait() {
                // Our own child's group (`process_group(0)`), by its pid.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGTERM);
                }
                let _ = child.wait();
            }
        }
    }
}

/// What a `remember` step kept.
struct Mark {
    area: Option<visual_compare::Rect>,
    picture: Option<visual_compare::Rgba>,
    logs: BTreeMap<String, u64>,
}

/// The file of a stand log (`a11y_scenario::STAND_LOGS`).
fn stand_log(out: &Path, name: &str) -> PathBuf {
    out.join(format!("{name}.log"))
}

/// Unwraps the element a wait found (a wait for presence returns `Some`).
macro_rules! found {
    ($e:expr) => {
        match $e {
            Ok(Some(f)) => f,
            Ok(None) => return Outcome::Fail("internal: the element was not returned".into()),
            Err(o) => return o,
        }
    };
}

/// [`found!`] for a function returning `Result<_, Outcome>`.
macro_rules! found_or {
    ($e:expr) => {
        match $e {
            Ok(Some(f)) => f,
            Ok(None) => {
                return Err(Outcome::Fail(
                    "internal: the element was not returned".into(),
                ))
            }
            Err(o) => return Err(o),
        }
    };
}

impl Run<'_> {
    /// The stand only: keeps desktop windows under the app windows (no
    /// window manager does it there); a window lowered for the first time
    /// goes into the actions list.
    fn keep_desktop_below(&mut self) {
        // A VM's session has its own window manager.
        if self.desktop_stand || self.vm_guest {
            return;
        }
        let Some(d) = self.display.clone() else {
            return;
        };
        if self
            .desktop_checked
            .is_some_and(|t| t.elapsed() < Duration::from_millis(1500))
        {
            return;
        }
        self.desktop_checked = Some(Instant::now());
        for w in keep_desktop_below(&d, &mut self.desktop_below) {
            self.drv.log(format!(
                "stand: desktop window {w} kept under the windows (no window manager on the stand)"
            ));
        }
    }

    /// A password prompt anywhere: a stub call on the stand, a window of a
    /// polkit agent (or titled like one) in the session, a password field in
    /// an application window.
    fn password_prompt(&mut self) -> Option<String> {
        if let Some(p) = &self.blocked_log {
            let text = std::fs::read_to_string(p).unwrap_or_default();
            let lines: Vec<&str> = text.lines().collect();
            if lines.len() > self.blocked_seen {
                let new = lines[self.blocked_seen..].join("; ");
                self.blocked_seen = lines.len();
                if !self.blocked_stops {
                    self.drv.log(format!(
                        "stand: the window called a blocked command, as the scenario expects (the stub failed it): {new}"
                    ));
                } else {
                    return Some(format!(
                        "the window called a blocked command (a password prompt / an AUR build): {new}"
                    ));
                }
            }
        }
        for app in self.s.at.apps() {
            if app.0 == self.s.app_bus() {
                continue;
            }
            let app_name = self.s.at.prop_string(&app, IFACE_ACCESSIBLE, "Name");
            for w in self.s.at.children(&app) {
                if self.s.at.states(&w) & (1u64 << STATE_SHOWING) == 0 {
                    continue;
                }
                let title = self.s.at.prop_string(&w, IFACE_ACCESSIBLE, "Name");
                if sc::looks_like_password_prompt(&app_name)
                    || sc::looks_like_password_prompt(&title)
                {
                    return Some(format!(
                        "a password window is on screen: \"{title}\" ({app_name})"
                    ));
                }
            }
        }
        if self.live
            && std::env::var("XDG_SESSION_TYPE").as_deref() == Ok("x11")
            && which("xdotool").is_some()
        {
            let out = Command::new("xdotool")
                .args(["search", "--onlyvisible", "--classname", "polkit"])
                .output();
            if out.is_ok_and(|o| !String::from_utf8_lossy(&o.stdout).trim().is_empty()) {
                return Some("a polkit agent window is on screen".to_string());
            }
        }
        for w in self.s.windows() {
            if !w.child
                && !w.main
                && self
                    .s
                    .at
                    .walk(&w.obj, true)
                    .iter()
                    .any(|n| n.role == "password text" && n.on_screen())
            {
                return Some(format!(
                    "a password field in the app window \"{}\"",
                    w.title
                ));
            }
        }
        None
    }

    /// One step of a scroll bar towards `dir` ("Increase"/"Decrease"), made
    /// sure it moved: its own action first; when the bar's value did not
    /// change — the value set over AT-SPI; when that did not move it either
    /// — the mouse wheel over the scrolled area (left of the bar, inside a
    /// application window; live: the window activated first). `mode` remembers the
    /// way that worked (0 action, 1 value, 2 wheel). Returns the journal line.
    fn scroll_step(&mut self, bar: &Node, dir: &str, mode: &mut u8) -> String {
        self.scroll_step_upto(bar, dir, mode, 2)
    }

    /// [`Self::scroll_step`] trying the ways up to `last` only: 1 — the bar
    /// itself (its action, then its value), never the wheel.
    fn scroll_step_upto(&mut self, bar: &Node, dir: &str, mode: &mut u8, last: u8) -> String {
        let Some(obj) = bar.obj.clone() else {
            return "no bar".into();
        };
        let up = dir == "Decrease";
        let v0 = self.s.at.value(&obj);
        let mut tried = Vec::new();
        while *mode <= last {
            match *mode {
                0 => {
                    if self.drv.door(bar, "", Intent::Action, dir).is_ok() {
                        let _ = self.s.at.do_action_raw(bar, dir);
                    }
                    tried.push(format!("action {dir}"));
                }
                1 => {
                    let get = |n: &str| {
                        self.s
                            .at
                            .prop(&obj, IFACE_VALUE, n)
                            .and_then(|v| f64::try_from(v).ok())
                    };
                    match (v0, get("MinimumValue"), get("MaximumValue")) {
                        (Some(v), Some(lo), Some(hi)) if hi > lo => {
                            let step = get("MinimumIncrement")
                                .filter(|s| *s > 0.0)
                                .unwrap_or(0.0)
                                .max((hi - lo) / 10.0);
                            let want = if up {
                                (v - step).max(lo)
                            } else {
                                (v + step).min(hi)
                            };
                            let res = self.s.at.call::<_, ()>(
                                &obj,
                                "org.freedesktop.DBus.Properties",
                                "Set",
                                &(IFACE_VALUE, "CurrentValue", Value::from(want)),
                            );
                            tried.push(format!(
                                "set value {want:.3}: {}",
                                if res.is_ok() { "ok" } else { "refused" }
                            ));
                        }
                        _ => tried.push("set value: the bar has no value range".into()),
                    }
                }
                _ => {
                    let point = self
                        .s
                        .at
                        .extents(bar)
                        .map(|(bx, by, _, bh)| (bx - 60, by + bh / 2));
                    let inside = point.is_some_and(|(px, py)| {
                        self.s.windows().iter().any(|w| {
                            self.s
                                .at
                                .extents(&Node {
                                    obj: Some(w.obj.clone()),
                                    ..Default::default()
                                })
                                .is_some_and(|(wx, wy, ww, wh)| {
                                    px >= wx && py >= wy && px < wx + ww && py < wy + wh
                                })
                        })
                    });
                    let active = !self.live || self.s.ensure_active().is_ok();
                    match point {
                        Some((px, py)) if inside && active => {
                            let button = if up { "b4c" } else { "b5c" };
                            for _ in 0..6 {
                                let _ = self.s.at.call::<_, ()>(
                                    &self.s.at.dec(),
                                    "org.a11y.atspi.DeviceEventController",
                                    "GenerateMouseEvent",
                                    &(px, py, button),
                                );
                            }
                            tried.push(format!(
                                "wheel {} ×6 at {px},{py}",
                                if up { "up" } else { "down" }
                            ));
                        }
                        _ => tried.push("wheel: no point inside an active app window".into()),
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(180));
            let v1 = self.s.at.value(&obj);
            // Without a value the bar cannot tell: the caller watches the target.
            if v0.is_none() || v1.is_none() || v1 != v0 {
                return format!("{} (value {:?} → {:?})", tried.join(", "), v0, v1);
            }
            *mode += 1;
        }
        format!("{} (value {:?} did not change)", tried.join(", "), v0)
    }

    /// The vertical scroll bars of a window that have Increase/Decrease,
    /// the one closest to the right of `x` first.
    fn bars(&self, win: &Win, x: Option<i32>) -> Vec<(Node, (i32, i32, i32, i32))> {
        let mut bars: Vec<(Node, (i32, i32, i32, i32))> = self
            .s
            .at
            .walk(&win.obj, true)
            .into_iter()
            .filter(|n| {
                n.role == "scroll bar" && n.on_screen() && n.actions.iter().any(|a| a == "Increase")
            })
            .filter_map(|n| self.s.at.extents(&n).filter(|e| e.3 > e.2).map(|e| (n, e)))
            .collect();
        if let Some(cx) = x {
            bars.sort_by_key(|(_, (bx, _, _, _))| {
                if *bx >= cx {
                    bx - cx
                } else {
                    i32::MAX / 2 + (cx - bx)
                }
            });
        }
        bars
    }

    /// Scrolls the area that holds the target (found, but outside the
    /// visible part) until it is on screen. The target is looked up again
    /// after every step: a grid recreates its delegates while scrolling, and
    /// the element read before goes stale ("Could not find accessible").
    /// Every step is written into the actions list with the bar's value.
    /// The mouse wheel over the scrolled area of `bar` (left of the bar,
    /// inside an application window; live — the window activated first).
    fn wheel(&self, bar: &Node, up: bool, notches: u32) -> Result<String, String> {
        let (bx, by, _, bh) = self.s.at.extents(bar).ok_or("the bar has no place")?;
        self.wheel_at((bx - 60, by + bh / 2), up, notches)
    }

    /// The mouse wheel at a point of an application window (live — the window
    /// activated first).
    fn wheel_at(&self, (px, py): (i32, i32), up: bool, notches: u32) -> Result<String, String> {
        let inside = self.s.windows().iter().any(|w| {
            self.s
                .at
                .extents(&Node {
                    obj: Some(w.obj.clone()),
                    ..Default::default()
                })
                .is_some_and(|(wx, wy, ww, wh)| {
                    px >= wx && py >= wy && px < wx + ww && py < wy + wh
                })
        });
        if !inside {
            return Err(format!(
                "the wheel point {px},{py} is outside every app window"
            ));
        }
        if self.live {
            self.s.ensure_active()?;
        }
        let button = if up { "b4c" } else { "b5c" };
        for i in 0..notches {
            // Live, every notch: the app window still in front and the point
            // in it (another window raised meanwhile gets nothing).
            if self.live {
                sc::live_point_allowed(self.s.live_active_xwin().as_ref(), (px, py))?;
            }
            // Back-to-back clicks reach the toolkit as one burst and most are
            // lost (40 notches scrolled the Settings page by ~200 px, not
            // ~2400): a short pause lets each one be a wheel step of its own.
            let pause = notch_pause(i);
            if !pause.is_zero() {
                std::thread::sleep(pause);
            }
            self.s
                .at
                .call::<_, ()>(
                    &self.s.at.dec(),
                    "org.a11y.atspi.DeviceEventController",
                    "GenerateMouseEvent",
                    &(px, py, button),
                )
                .map_err(|e| format!("GenerateMouseEvent: {e}"))?;
        }
        Ok(format!(
            "wheel {} ×{notches} at {px},{py}",
            if up { "up" } else { "down" }
        ))
    }

    /// Sets the bar's value over AT-SPI (clamped to its range); `false` when
    /// the bar has no range or the value did not take.
    fn set_value(&self, bar: &Node, want: f64) -> (bool, String) {
        let Some(obj) = bar.obj.clone() else {
            return (false, "no bar".into());
        };
        let get = |n: &str| {
            self.s
                .at
                .prop(&obj, IFACE_VALUE, n)
                .and_then(|v| f64::try_from(v).ok())
        };
        let (Some(lo), Some(hi)) = (get("MinimumValue"), get("MaximumValue")) else {
            return (false, "the bar has no value range".into());
        };
        let want = want.clamp(lo, hi);
        let before = self.s.at.value(&obj);
        let _ = self.s.at.call::<_, ()>(
            &obj,
            "org.freedesktop.DBus.Properties",
            "Set",
            &(IFACE_VALUE, "CurrentValue", Value::from(want)),
        );
        std::thread::sleep(Duration::from_millis(200));
        let after = self.s.at.value(&obj);
        let took = after.is_some_and(|a| (a - want).abs() < 0.5 || Some(a) != before);
        (
            took,
            format!("set value {want:.2} ({before:?} → {after:?})"),
        )
    }

    /// Scrolls the area that holds the target (found, but outside the visible
    /// part) until it is in view, by its place (the toolkit's SHOWING is not
    /// trusted: a live session never marked a card's button SHOWING, and it
    /// marks cards clipped above the area SHOWING). Each step: where the
    /// target is now decides the direction; the first step is a small one
    /// (the wheel, or the bar's action), it measures how far the content moves
    /// per unit of the bar's value; then the value is set so that the target
    /// stands in the middle of the visible span. A target that left the tree
    /// (its card scrolled away) brings a step back. Every step goes into the
    /// actions list with the value and the target's place.
    fn scroll_to(
        &mut self,
        target: &Target,
        node: &Node,
        win: &Win,
        place: &Placement,
    ) -> Option<(Node, String)> {
        let ctx = if win.main {
            String::new()
        } else {
            win.title.clone()
        };
        if place.bar_node.is_none() {
            if let Some((area, rect)) = place.area.clone() {
                return self.scroll_area_to(target, node, &area.short(), rect, place, ctx);
            }
        }
        let Some(bar) = place.bar_node.clone().or_else(|| {
            self.bars(win, Some(place.rect.0 + place.rect.2 / 2))
                .into_iter()
                .next()
                .map(|b| b.0)
        }) else {
            self.drv.log(format!(
                "scroll to {}: no vertical scroll bar in the window",
                node.short()
            ));
            return None;
        };
        let obj = bar.obj.clone()?;
        let mut cur = place.clone();
        let mut per_unit: Option<f64> = None; // pixels the target moves per unit of value
        let mut last_dir_up: bool;
        let mut wheel_ok = env_var("A11Y_SCROLL_FROM").as_deref() != Some("1");
        let mut value_ok = true;
        // Steps after which the target stood where it was: the bar may scroll
        // another area (Qt Quick flattens the tree, so the bar of the page
        // content passes for the bar of a side panel next to it).
        let mut unmoved = 0;
        for step in 1..=40 {
            let (top, bottom) = cur.port.unwrap_or_else(|| {
                self.s
                    .at
                    .extents(&bar)
                    .map(|(_, by, _, bh)| (by, by + bh))
                    .unwrap_or((0, 0))
            });
            let (_, y, _, h) = cur.rect;
            let mid = y + h / 2;
            let up = mid < (top + bottom) / 2;
            last_dir_up = up;
            let v0 = self.s.at.value(&obj);
            let how = match (per_unit, v0) {
                (Some(r), Some(v)) if value_ok && r.abs() > 0.01 => {
                    // Content moves by r pixels per unit: bring the middle of the
                    // target to the middle of the visible span.
                    let want = v + ((top + bottom) / 2 - mid) as f64 / r;
                    let (took, line) = self.set_value(&bar, want);
                    if !took {
                        value_ok = false;
                    }
                    line
                }
                _ if wheel_ok => match self.wheel(&bar, up, 3) {
                    Ok(l) => l,
                    Err(e) => {
                        wheel_ok = false;
                        format!("wheel: {e}")
                    }
                },
                _ => {
                    let dir = if up { "Decrease" } else { "Increase" };
                    let _ = self
                        .drv
                        .door(&bar, "", Intent::Action, dir)
                        .and_then(|_| self.s.at.do_action_raw(&bar, dir).map(|_| ()));
                    format!("action {dir}")
                }
            };
            std::thread::sleep(Duration::from_millis(250));
            let v1 = self.s.at.value(&obj);
            let found = self.s.find_offscreen(target);
            let states = found
                .as_ref()
                .and_then(|(n, _, _)| n.obj.as_ref())
                .map(|o| {
                    let st = self.s.at.states(o);
                    format!(
                        "{}{}",
                        if st & (1u64 << STATE_SHOWING) != 0 {
                            "S"
                        } else {
                            "-"
                        },
                        if st & (1u64 << STATE_VISIBLE) != 0 {
                            "v"
                        } else {
                            "-"
                        }
                    )
                });
            self.drv.log(format!(
                "scroll to {} step {step}: {how}, value {v0:?} → {v1:?}; target {} at {}",
                node.short(),
                states.as_deref().unwrap_or("gone"),
                found
                    .as_ref()
                    .map_or("—".to_string(), |(_, _, p)| p.brief())
            ));
            if let Some(f) = self.s.find(target).into_iter().next() {
                return Some(f);
            }
            match found {
                Some((n, _, p)) => {
                    if p.visible {
                        self.drv.log(format!(
                            "{} taken by its place (not marked SHOWING)",
                            n.short()
                        ));
                        std::thread::sleep(Duration::from_millis(200));
                        return Some((n, ctx));
                    }
                    if p.rect == cur.rect {
                        unmoved += 1;
                        if unmoved >= 2 {
                            self.drv.log(format!(
                                "scroll to {}: the bar {} does not move it, the wheel in its own column",
                                node.short(),
                                bar.short()
                            ));
                            let (label, rect) = match &p.area {
                                Some((a, r)) => (a.short(), *r),
                                None => ("the window".to_string(), p.window),
                            };
                            return self.scroll_area_to(target, node, &label, rect, &p, ctx);
                        }
                    } else {
                        unmoved = 0;
                    }
                    if let (Some(a), Some(b)) = (v0, v1) {
                        let dv = b - a;
                        let dy = (p.rect.1 - cur.rect.1) as f64;
                        if dv.abs() > 1e-6 && dy.abs() >= 1.0 {
                            per_unit = Some(dy / dv);
                        }
                    }
                    if v0.is_some() && v0 == v1 && per_unit.is_none() && !wheel_ok {
                        self.drv
                            .log(format!("scroll to {}: the bar did not move", node.short()));
                        return None;
                    }
                    cur = p;
                }
                None => {
                    // The card left the tree: one small step back.
                    let back = if wheel_ok {
                        self.wheel(&bar, !last_dir_up, 2).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    self.drv.log(format!(
                        "scroll to {}: the target left the view, back: {back}",
                        node.short()
                    ));
                    std::thread::sleep(Duration::from_millis(250));
                    match self.s.find_offscreen(target) {
                        Some((_, _, p)) => {
                            per_unit = None;
                            cur = p;
                        }
                        None => return None,
                    }
                }
            }
        }
        self.drv.log(format!(
            "scroll to {}: not in view after 40 steps",
            node.short()
        ));
        None
    }

    /// Scrolls an area without a scroll bar (a list or a flickable: the
    /// Appearance side panel) until the target is in view: the mouse wheel
    /// over the area, in the target's own column, towards the target. The
    /// first step measures how far one notch moves the target; the next ones
    /// bring its middle to the middle of the visible span. Stops when the
    /// target no longer moves (the end of the content).
    fn scroll_area_to(
        &mut self,
        target: &Target,
        node: &Node,
        area: &str,
        rect: (i32, i32, i32, i32),
        place: &Placement,
        ctx: String,
    ) -> Option<(Node, String)> {
        let (ax, ay, aw, ah) = rect;
        let (tx, _, tw, _) = place.rect;
        let px = (tx + tw / 2).clamp(ax + 2, ax + aw - 3);
        let point = (px, ay + ah / 2);
        let mut cur = place.clone();
        let mut per_notch: Option<f64> = None; // pixels the target moves per notch
        let mut still = 0;
        for step in 1..=40 {
            let (top, bottom) = cur.port.unwrap_or((ay, ay + ah));
            let (_, y, _, h) = cur.rect;
            let mid = y + h / 2;
            let up = mid < (top + bottom) / 2;
            let notches = match per_notch {
                Some(r) if r.abs() >= 1.0 => {
                    let n = (((top + bottom) / 2 - mid) as f64 / r).round().abs() as u32;
                    n.clamp(1, 20)
                }
                _ => 3,
            };
            let how = match self.wheel_at(point, up, notches) {
                Ok(l) => l,
                Err(e) => {
                    self.drv
                        .log(format!("scroll to {} in {area}: wheel: {e}", node.short()));
                    return None;
                }
            };
            std::thread::sleep(Duration::from_millis(300));
            let found = self.s.find_offscreen(target);
            self.drv.log(format!(
                "scroll to {} in {area} step {step}: {how}; target at {}",
                node.short(),
                found
                    .as_ref()
                    .map_or("—".to_string(), |(_, _, p)| p.brief())
            ));
            match found {
                Some((n, _, p)) => {
                    if p.visible {
                        std::thread::sleep(Duration::from_millis(200));
                        return Some((n, ctx));
                    }
                    let dy = (p.rect.1 - cur.rect.1) as f64;
                    if dy.abs() < 1.0 {
                        still += 1;
                        if still >= 2 {
                            self.drv.log(format!(
                                "scroll to {}: {area} does not move any further",
                                node.short()
                            ));
                            return None;
                        }
                    } else {
                        still = 0;
                        // Signed: the wheel down moves the content up.
                        let signed = if up {
                            notches as f64
                        } else {
                            -(notches as f64)
                        };
                        per_notch = Some(dy / signed);
                    }
                    cur = p;
                }
                // In view by the toolkit's word, or gone: the caller looks again.
                None => {
                    return self.s.find(target).into_iter().next();
                }
            }
        }
        self.drv.log(format!(
            "scroll to {}: not in view after 40 steps",
            node.short()
        ));
        None
    }

    /// Like a person looking for something below the fold (a card the grid
    /// has not created yet): every vertical scroll bar is moved to the top,
    /// then down step by step, until the target shows. The view is left where
    /// the search ended.
    /// `wheel`: the mouse wheel too ([`Self::wheel_search`]) when the bars
    /// do not find it. A wait passes `false` on its first search: the wheel
    /// takes long, and a second turn of the bars often finds a list's row
    /// the first turn only made (a long list in a page that scrolls itself).
    /// A search where no bar moved goes on to the wheel anyway.
    fn scroll_search(&mut self, target: &Target, wheel: bool) -> Option<(Node, String)> {
        let mut moved = false;
        for w in self.s.windows() {
            let wanted = match target.window {
                WindowSel::Any => !w.child,
                WindowSel::Main => w.main,
                WindowSel::Dialog => !w.main && !w.child,
                WindowSel::Child => w.child,
            };
            if !wanted {
                continue;
            }
            for (bar, _) in self.bars(&w, None) {
                let Some(obj) = bar.obj.clone() else { continue };
                for dir in ["Decrease", "Increase"] {
                    let mut mode = first_scroll_mode();
                    let mut same = 0;
                    let mut steps = 0;
                    let first = self.s.at.value(&obj);
                    for _ in 0..60 {
                        let before = self.s.at.value(&obj);
                        let line = self.scroll_step(&bar, dir, &mut mode);
                        steps += 1;
                        if dir == "Increase" {
                            // Created now, but not in view: the precise scroll
                            // takes over (big steps would jump past it).
                            if self.s.find(target).is_empty() {
                                if let Some((n, w, p)) = self.s.find_offscreen(target) {
                                    if p.visible {
                                        self.drv.log(format!(
                                            "{} taken by its place: {} (not marked SHOWING)",
                                            n.short(),
                                            p.brief()
                                        ));
                                        return Some((
                                            n,
                                            if w.main {
                                                String::new()
                                            } else {
                                                w.title.clone()
                                            },
                                        ));
                                    }
                                    self.drv.log(format!(
                                        "scroll search: {} appeared at {}",
                                        n.short(),
                                        p.brief()
                                    ));
                                    if let Some(f) = self.scroll_to(target, &n, &w, &p) {
                                        return Some(f);
                                    }
                                }
                            }
                            if let Some(f) = self.s.find(target).into_iter().next() {
                                self.drv.log(format!(
                                    "scrolled {} {dir} ×{steps} to find {}: {line}",
                                    bar.short(),
                                    target.describe()
                                ));
                                std::thread::sleep(Duration::from_millis(300));
                                return Some(f);
                            }
                        }
                        let now = self.s.at.value(&obj);
                        if now.is_some() && now == before {
                            same += 1;
                            if same >= 2 {
                                break; // the end of the range
                            }
                        } else {
                            same = 0;
                        }
                    }
                    let last = self.s.at.value(&obj);
                    moved |= last != first;
                    self.drv.log(format!(
                        "scroll search: {} {dir} ×{steps}, value {first:?} → {last:?}",
                        bar.short(),
                    ));
                }
            }
        }
        self.drv.log(format!(
            "scrolled every vertical scroll bar: {} not found",
            target.describe()
        ));
        if !wheel && moved {
            return None;
        }
        self.wheel_search(target)
    }

    /// The last resort of [`Self::scroll_search`]: the mouse wheel over the
    /// middle of each wanted window, to the top and then down a few notches
    /// at a time, as a person scrolls a page. Qt may publish the scroll bars
    /// of a page without a rectangle (seen on a 1280×720 stand: the bars of
    /// the Steam page had none), and a bar without a place is not taken by
    /// [`Self::bars`]; the cards below the fold then stay nameless fillers
    /// the tree does not open.
    fn wheel_search(&mut self, target: &Target) -> Option<(Node, String)> {
        for w in self.s.windows() {
            let wanted = match target.window {
                WindowSel::Any => !w.child,
                WindowSel::Main => w.main,
                WindowSel::Dialog => !w.main && !w.child,
                WindowSel::Child => w.child,
            };
            if !wanted {
                continue;
            }
            let Some((wx, wy, ww, wh)) = self.s.at.extents(&Node {
                obj: Some(w.obj.clone()),
                ..Default::default()
            }) else {
                continue;
            };
            let at = (wx + ww / 2, wy + wh * 2 / 3);
            if self.wheel_at(at, true, 40).is_err() {
                continue;
            }
            std::thread::sleep(Duration::from_millis(300));
            for step in 1..=40 {
                if let Some(f) = self.found_while_searching(target) {
                    self.drv.log(format!(
                        "wheel search: {} found after {} notches down at {},{}",
                        target.describe(),
                        (step - 1) * 2,
                        at.0,
                        at.1
                    ));
                    return Some(f);
                }
                if self.wheel_at(at, false, 2).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
            self.drv.log(format!(
                "wheel search: {} not found in 80 notches at {},{}",
                target.describe(),
                at.0,
                at.1
            ));
        }
        None
    }

    /// During a search: the target on screen, or created but out of view —
    /// then scrolled to precisely.
    fn found_while_searching(&mut self, target: &Target) -> Option<(Node, String)> {
        if let Some(f) = self.s.find(target).into_iter().next() {
            return Some(f);
        }
        let (n, w, p) = self.s.find_offscreen(target)?;
        let ctx = if w.main {
            String::new()
        } else {
            w.title.clone()
        };
        if p.visible {
            return Some((n, ctx));
        }
        self.scroll_to(target, &n, &w, &p)
    }

    /// `wait_for` of a step in sight: the target as a person sees it now,
    /// never scrolled to. Failing, the message says why the tree's match
    /// is not in sight (the last look).
    fn wait_in_sight(
        &mut self,
        target: &Target,
        timeout: Duration,
    ) -> Result<Option<(Node, String)>, Outcome> {
        let t = Instant::now();
        loop {
            if let Some(p) = self.password_prompt() {
                return Err(Outcome::Password(p));
            }
            self.keep_desktop_below();
            let (seen, why) = self.s.find_in_sight(target);
            if let Some(f) = seen.into_iter().next() {
                return Ok(Some(f));
            }
            if t.elapsed() >= timeout {
                let secs = timeout.as_secs_f64();
                return Err(Outcome::Fail(match why {
                    Some(why) => format!(
                        "in the tree, but not on screen for {secs:.0} s (visible = true): {why}"
                    ),
                    None => format!("not found in {secs:.0} s: {}", target.describe()),
                }));
            }
            std::thread::sleep(Duration::from_millis(400));
        }
    }

    fn wait_for(
        &mut self,
        target: &Target,
        gone: bool,
        timeout: Duration,
    ) -> Result<Option<(Node, String)>, Outcome> {
        if self.in_sight && !gone {
            return self.wait_in_sight(target, timeout);
        }
        let t = Instant::now();
        let mut scrolled_at: Option<Instant> = None;
        // The target's place at the previous poll: scrolling starts only for a
        // place that holds still (a grid being filled shows delegates at
        // places they leave a moment later).
        let mut last_place: Option<(i32, i32, i32, i32)> = None;
        loop {
            if let Some(p) = self.password_prompt() {
                return Err(Outcome::Password(p));
            }
            self.keep_desktop_below();
            let found = self.s.find(target);
            if gone && found.is_empty() {
                return Ok(None);
            }
            if !gone {
                if let Some(f) = found.into_iter().next() {
                    return Ok(Some(f));
                }
                // Found, but below (or above) the visible part: scroll to it.
                if let Some((node, win, place)) = self.s.find_offscreen(target) {
                    let settled = last_place == Some(place.rect);
                    last_place = Some(place.rect);
                    // On screen by its place, though not marked SHOWING.
                    if settled && place.visible {
                        self.drv.log(format!(
                            "{} taken by its place: {} (not marked SHOWING)",
                            node.short(),
                            place.brief()
                        ));
                        return Ok(Some((
                            node,
                            if win.main {
                                String::new()
                            } else {
                                win.title.clone()
                            },
                        )));
                    }
                    if settled {
                        if let Some(f) = self.scroll_to(target, &node, &win, &place) {
                            return Ok(Some(f));
                        }
                        last_place = None;
                    }
                } else {
                    last_place = None;
                }
                // Not created at all after a while: maybe below the fold (a
                // grid makes only the delegates near the view). A target that
                // exists is scrolled to above instead.
                let due = last_place.is_none()
                    && match scrolled_at {
                        None => t.elapsed() >= Duration::from_secs(3).min(timeout / 2),
                        Some(at) => at.elapsed() >= Duration::from_secs(15),
                    };
                if due {
                    let again = scrolled_at.is_some();
                    scrolled_at = Some(Instant::now());
                    if let Some(f) = self.scroll_search(target, again) {
                        return Ok(Some(f));
                    }
                }
            }
            if t.elapsed() >= timeout {
                return Err(Outcome::Fail(format!(
                    "{} in {:.0} s: {}",
                    if gone { "still on screen" } else { "not found" },
                    timeout.as_secs_f64(),
                    target.describe()
                )));
            }
            std::thread::sleep(Duration::from_millis(400));
        }
    }

    fn shot(&mut self, slug: &str) -> String {
        self.desktop_checked = None;
        self.keep_desktop_below();
        let mut files = Vec::new();
        let res = self.shot_into(slug, &mut files);
        self.shots.extend(files.iter().cloned());
        match res {
            Ok(()) if files.is_empty() => "screenshot: nothing captured".to_string(),
            Ok(()) => format!("screenshot: {}", files.join(", ")),
            Err(e) => format!("screenshot: {e}"),
        }
    }

    fn shot_into(&self, slug: &str, files: &mut Vec<String>) -> Result<(), String> {
        let import = which("import").ok_or("no `import` (ImageMagick): no screenshots")?;
        if let Some(d) = &self.display {
            // The stand's own X server: the whole screen is ours.
            let f = format!("{slug}.png");
            let st = Command::new(&import)
                .args(["-display", d, "-window", "root"])
                .arg(self.out.join(&f))
                .stderr(Stdio::null())
                .status()
                .map_err(|e| e.to_string())?;
            if st.success() {
                files.push(f);
            }
            return Ok(());
        }
        // Live: only the windows of the application and of its children, never the screen.
        if std::env::var("XDG_SESSION_TYPE").as_deref() != Ok("x11") {
            return Err(
                "no screenshots outside X11 (the robot does not capture a Wayland screen)".into(),
            );
        }
        let xdotool = which("xdotool")
            .ok_or("no `xdotool`: the app windows cannot be found for a screenshot")?;
        let mut pids = vec![self.s.app_pid()];
        if let Ok(rd) = std::fs::read_dir("/proc") {
            for e in rd.flatten() {
                if let Ok(p) = e.file_name().to_string_lossy().parse::<u32>() {
                    if p != self.s.app_pid() && is_descendant(p, self.s.app_pid()) {
                        pids.push(p);
                    }
                }
            }
        }
        let mut ids = Vec::new();
        for pid in pids {
            let o = Command::new(&xdotool)
                .args(["search", "--onlyvisible", "--pid", &pid.to_string()])
                .output()
                .map_err(|e| e.to_string())?;
            ids.extend(
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .map(str::to_string),
            );
        }
        for (i, id) in ids.iter().enumerate() {
            let f = if i == 0 {
                format!("{slug}.png")
            } else {
                format!("{slug}-{i}.png")
            };
            let st = Command::new(&import)
                .args(["-window", id])
                .arg(self.out.join(&f))
                .stderr(Stdio::null())
                .status();
            if st.is_ok_and(|s| s.success()) {
                files.push(f);
            }
        }
        Ok(())
    }

    /// The stand's whole screen, read back as RGBA (through a file in the
    /// output folder, removed after).
    fn capture_screen(&self, tmp: &Path) -> Result<visual_compare::Rgba, String> {
        let d = self
            .display
            .as_ref()
            .ok_or("compare runs on the stand only")?;
        let import = which("import").ok_or("no `import` (ImageMagick): nothing to compare")?;
        let st = Command::new(&import)
            .args(["-display", d, "-window", "root"])
            .arg(tmp)
            .stderr(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        if !st.success() {
            return Err(format!("`import` failed ({st})"));
        }
        let img = visual_compare::load(tmp);
        let _ = std::fs::remove_file(tmp);
        img
    }

    /// The picture a compare step checks: the element's rectangle (or the
    /// main window's) cut from the stand's screen, taken when two looks in a
    /// row agree (a card still drawing its preview, a fading highlight).
    /// A compared element must be wholly in view: the toolkit marks a card
    /// clipped by its scrolled area SHOWING, and a wait that scrolled to find
    /// it (a catalog still loading) may leave it half under the area's edge —
    /// its rectangle would then cut out the page above it. Such an element is
    /// scrolled into the middle of the area first (as a press does).
    fn wholly_in_view(&mut self, target: &Target, node: Node, ctx: &str) -> Node {
        let Some(win) = self.s.windows().into_iter().find(|w| {
            if ctx.is_empty() {
                w.main
            } else {
                w.title == ctx
            }
        }) else {
            return node;
        };
        // `scroll_to` stops as soon as the toolkit marks the target SHOWING,
        // which a clipped card already is: look at its place again after
        // each scroll, a few times.
        let mut node = node;
        for _ in 0..6 {
            let Some(place) = self.s.placed(&node, &win) else {
                break;
            };
            if place.visible {
                break;
            }
            self.drv.log(format!(
                "compare: {} is not wholly in view ({}), scrolled to",
                node.short(),
                place.brief()
            ));
            match self.scroll_to(target, &node, &win, &place) {
                Some((n, _)) => node = n,
                None => break,
            }
        }
        node
    }

    fn steady_picture(
        &mut self,
        s: &Step,
        region: Option<&Target>,
        tmp: &Path,
    ) -> Result<(visual_compare::Rgba, String), Outcome> {
        let node = match region {
            Some(t) => match self.wait_for(t, false, s.timeout) {
                Ok(Some((n, ctx))) => Some(self.wholly_in_view(t, n, &ctx)),
                Ok(None) => {
                    return Err(Outcome::Fail(
                        "internal: the element was not returned".into(),
                    ))
                }
                Err(o) => return Err(o),
            },
            None => None,
        };
        let deadline = Instant::now() + s.timeout.min(Duration::from_secs(10));
        let mut last: Option<visual_compare::Rgba> = None;
        let mut looks = 0;
        loop {
            let rect = match &node {
                Some(n) => self.s.at.extents(n),
                None => self.s.at.extents_of(&self.s.main()),
            }
            .ok_or_else(|| Outcome::Fail("the toolkit gave no rectangle to compare".into()))?;
            self.keep_desktop_below();
            let screen = self.capture_screen(tmp).map_err(Outcome::Fail)?;
            let r = visual_compare::Rect {
                x: rect.0 as i64,
                y: rect.1 as i64,
                w: rect.2 as i64,
                h: rect.3 as i64,
            };
            let pic = visual_compare::crop(&screen, r).map_err(Outcome::Fail)?;
            looks += 1;
            let what = format!(
                "{} {}x{} at {},{}",
                node.as_ref()
                    .map(Node::short)
                    .unwrap_or_else(|| "the window".into()),
                pic.width,
                pic.height,
                rect.0,
                rect.1
            );
            if last.as_ref() == Some(&pic) {
                return Ok((pic, format!("{what}, steady after {looks} looks")));
            }
            if Instant::now() >= deadline {
                return Ok((pic, format!("{what}, NOT steady in {looks} looks")));
            }
            last = Some(pic);
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    fn compare(
        &mut self,
        s: &Step,
        region: Option<&Target>,
        golden: &str,
        params: &visual_compare::Params,
    ) -> Outcome {
        let slug = sc::file_slug(self.step_no, &s.label);
        let tmp = self.out.join(format!("{slug}-screen.png"));
        let (pic, what) = match self.steady_picture(s, region, &tmp) {
            Ok(p) => p,
            Err(o) => return o,
        };
        let path = sc::golden_for_kind(
            &sc::golden_file(&self.scenario, golden),
            self.window_kind,
            self.update_golden,
            |p| p.exists(),
        );
        let keep = |name: &str, img: &visual_compare::Rgba| -> String {
            let f = format!("{slug}-{name}.png");
            match visual_compare::save(img, &self.out.join(&f)) {
                Ok(()) => f,
                Err(e) => format!("({name} not written: {e})"),
            }
        };
        match visual_compare::golden_plan(path.exists(), self.update_golden) {
            visual_compare::GoldenPlan::Write { existed } => {
                match visual_compare::save(&pic, &path) {
                    Ok(()) => Outcome::Pass(format!(
                        "{what}; golden {}: {}",
                        if existed { "updated" } else { "created" },
                        path.display()
                    )),
                    Err(e) => Outcome::Fail(format!("{what}; the golden is not written: {e}")),
                }
            }
            visual_compare::GoldenPlan::Missing => {
                let f = keep("actual", &pic);
                Outcome::Fail(format!(
                    "{what}; no golden {} — look at {f}, and if it is right, run again with --update-golden (or BRIGHELLA_UPDATE_GOLDEN=1)",
                    path.display()
                ))
            }
            visual_compare::GoldenPlan::Compare => {
                let gold = match visual_compare::load(&path) {
                    Ok(g) => g,
                    Err(e) => return Outcome::Fail(format!("{what}; golden: {e}")),
                };
                let v = visual_compare::compare(&pic, &gold, params);
                let sum = v.summary(params);
                if v.passed {
                    Outcome::Pass(format!("{what}; {sum}"))
                } else {
                    let a = keep("actual", &pic);
                    let d = keep("diff", &v.diff);
                    Outcome::Fail(format!(
                        "{what}; {sum}; golden {}; see {a} and {d}",
                        path.display()
                    ))
                }
            }
        }
    }

    /// The main window in reading order for the card checks (`pictures`,
    /// `unique`); `showing_only` — what is on screen.
    fn seen(&self, showing_only: bool) -> Vec<sc::Seen> {
        self.s
            .at
            .walk(&self.s.main(), showing_only)
            .iter()
            .map(|n| sc::Seen {
                depth: n.depth,
                role: n.role.clone(),
                name: n.name.clone(),
                id: n.id.clone(),
                rect: self.s.at.extents(n),
                shown: n.shown,
            })
            .collect()
    }

    /// `pictures`: every card on screen shows a stand-in or a picture that is
    /// not one colour (`sc::judge_pictures`, `visual_compare::flat_share`).
    fn pictures(
        &mut self,
        s: &Step,
        target: &Target,
        size: &sc::SizeReq,
        part: [f64; 4],
        waiting: &[String],
        flat: f64,
    ) -> Outcome {
        let (seen, clipped) = self.seen_cards_in_view(target, size);
        let cards = sc::judge_pictures(&seen, target, size, part, waiting);
        if cards.is_empty() {
            return Outcome::Fail(format!("no {} on screen to judge", target.describe()));
        }
        let slug = sc::file_slug(self.step_no, &s.label);
        let tmp = self.out.join(format!("{slug}-screen.png"));
        let screen = match self.capture_screen(&tmp) {
            Ok(p) => p,
            Err(e) => return Outcome::Fail(format!("no screenshot: {e}")),
        };
        let (mut waits, mut drawn, mut bad) = (0, 0, Vec::new());
        for (k, card) in cards.iter().enumerate() {
            match card {
                sc::CardPicture::Waiting { .. } => waits += 1,
                sc::CardPicture::Area { name, rect } => {
                    let r = visual_compare::Rect {
                        x: rect.0 as i64,
                        y: rect.1 as i64,
                        w: rect.2 as i64,
                        h: rect.3 as i64,
                    };
                    let pic = match visual_compare::crop(&screen, r) {
                        Ok(p) => p,
                        Err(e) => {
                            bad.push(format!("\"{name}\": {e}"));
                            continue;
                        }
                    };
                    let share = visual_compare::flat_share(&pic);
                    if share >= flat {
                        let color = visual_compare::dominant_color(&pic)
                            .map(|c| format!(" #{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
                            .unwrap_or_default();
                        let f = self.keep(&slug, &format!("empty-{k}"), &pic);
                        bad.push(format!(
                            "\"{name}\": an empty picture, {:.1} % one colour{color} (see {f})",
                            share * 100.0
                        ));
                    } else {
                        drawn += 1;
                    }
                }
            }
        }
        if bad.is_empty() {
            let cut = if clipped > 0 {
                format!(" ({clipped} cut by the view's edge not judged)")
            } else {
                String::new()
            };
            Outcome::Pass(format!(
                "{} × {}: {drawn} with a picture, {waits} with the stand-in{cut}",
                cards.len(),
                target.describe()
            ))
        } else {
            Outcome::Fail(bad.join("; "))
        }
    }

    /// The tree of the main window for judging the pictures of cards
    /// (`target` of `size`): only cards wholly in view are shown — one cut by
    /// the edge of its scrolled area (the last row above the page buttons)
    /// is SHOWING too, and its rectangle would cut out whatever covers its
    /// hidden part. The second number is how many were left out so.
    fn seen_cards_in_view(&self, target: &Target, size: &sc::SizeReq) -> (Vec<sc::Seen>, usize) {
        let win = self.s.windows().into_iter().find(|w| w.main);
        let nodes = self.s.at.walk(&self.s.main(), true);
        let mut clipped = 0;
        // The visible span of the grid, found once a look: `placed` walks
        // the whole window, and doing that for every card made one look of
        // a store page last tens of seconds. All cards of the size asked
        // for sit in one scrolled grid; the side panel's rows are smaller.
        let mut view: Option<Option<(i32, i32)>> = None;
        let seen: Vec<sc::Seen> = nodes
            .iter()
            .map(|n| {
                let mut shown = n.shown;
                // Only a card's own rectangle is used: every other node is
                // left without asking the bus for it.
                let card = target.matches(&n.role, &n.name, "", "");
                let rect = if card { self.s.at.extents(n) } else { None };
                let sized = rect.is_some_and(|(_, _, w, h)| size.check(w, h).is_empty());
                if shown && sized {
                    if let (Some(win), Some((_, y, _, h))) = (&win, rect) {
                        let find = || {
                            self.s.placed(n, win).and_then(|p| {
                                p.port.or(Some((p.window.1, p.window.1 + p.window.3)))
                            })
                        };
                        // Without a size every matching row counts, and
                        // rows of other areas have spans of their own.
                        let span = if size.is_empty() {
                            find()
                        } else {
                            *view.get_or_insert_with(find)
                        };
                        if span.is_some_and(|(top, bottom)| y < top - 2 || y + h > bottom + 2) {
                            shown = false;
                            clipped += 1;
                        }
                    }
                }
                sc::Seen {
                    depth: n.depth,
                    role: n.role.clone(),
                    name: n.name.clone(),
                    id: n.id.clone(),
                    rect,
                    shown,
                }
            })
            .collect();
        (seen, clipped)
    }

    /// `own_pictures`: within the step's timeout every card on screen shows
    /// its own picture, and no two items one picture
    /// (`sc::judge_own_pictures`). Looked at again every second and a half:
    /// pictures arrive one by one, and one may stand in the wrong card for a
    /// moment while the grid is refilled.
    fn own_pictures(&mut self, s: &Step) -> Outcome {
        let Action::OwnPictures {
            target,
            size,
            part,
            waiting,
            flat,
            alike: near,
        } = &s.action
        else {
            return Outcome::Fail("not an own_pictures step".into());
        };
        let (part, flat, near) = (*part, *flat, *near);
        // The outer share of a picture box left out of the fingerprints: its
        // frame, rounded corners and badges on the edge.
        const INSET: f64 = 0.06;
        let slug = sc::file_slug(self.step_no, &s.label);
        let tmp = self.out.join(format!("{slug}-screen.png"));
        // Decoded files by path, kept while their size and time stay.
        type Decoded = (u64, std::time::SystemTime, Rc<visual_compare::Rgba>, u64);
        let mut files: HashMap<PathBuf, Decoded> = HashMap::new();
        let t0 = Instant::now();
        let mut looks = 0;
        loop {
            looks += 1;
            // Only cards wholly in view (`seen_cards_in_view`).
            let (seen, clipped) = self.seen_cards_in_view(target, size);
            let t_tree = t0.elapsed();
            let boxes = sc::card_boxes(&seen, target, size, part, waiting);
            if boxes.is_empty() {
                if t0.elapsed() >= s.timeout {
                    return Outcome::Fail(format!("no {} on screen to judge", target.describe()));
                }
                std::thread::sleep(Duration::from_millis(1500));
                continue;
            }
            let screen = match self.capture_screen(&tmp) {
                Ok(p) => p,
                Err(e) => return Outcome::Fail(format!("no screenshot: {e}")),
            };
            let mut crops: Vec<Option<visual_compare::Rgba>> = Vec::new();
            let mut cards: Vec<sc::OwnCard> = Vec::new();
            let mut pics: Vec<Vec<Rc<visual_compare::Rgba>>> = Vec::new();
            for b in &boxes {
                let crop = (!b.waiting)
                    .then(|| {
                        visual_compare::crop(
                            &screen,
                            visual_compare::Rect {
                                x: b.rect.0 as i64,
                                y: b.rect.1 as i64,
                                w: b.rect.2 as i64,
                                h: b.rect.3 as i64,
                            },
                        )
                        .ok()
                    })
                    .flatten();
                let shown = match &crop {
                    None if b.waiting => sc::Shown::Waiting,
                    None => sc::Shown::Empty,
                    Some(c) if visual_compare::flat_share(c) >= flat => sc::Shown::Empty,
                    Some(_) => sc::Shown::Picture,
                };
                let named = if b.id.trim().is_empty() {
                    Vec::new()
                } else {
                    app().card_picture_sources(&self.dirs, &b.id)
                };
                let mut sources = Vec::new();
                let mut own_pics = Vec::new();
                for f in &named {
                    let Ok(meta) = std::fs::metadata(f) else {
                        continue;
                    };
                    let stamp = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                    let fresh = files
                        .get(f)
                        .is_some_and(|(len, t, _, _)| *len == meta.len() && *t == stamp);
                    if !fresh {
                        let Ok(pic) = visual_compare::decode(f) else {
                            continue;
                        };
                        let digest = std::fs::read(f)
                            .map(|b| visual_compare::digest(&b))
                            .unwrap_or(0);
                        files.insert(f.clone(), (meta.len(), stamp, Rc::new(pic), digest));
                    }
                    let (_, _, pic, digest) = &files[f];
                    sources.push(sc::OwnSource {
                        file: f.to_string_lossy().into_owned(),
                        digest: *digest,
                    });
                    own_pics.push(pic.clone());
                }
                cards.push(sc::OwnCard {
                    name: b.name.clone(),
                    id: b.id.clone(),
                    shown,
                    known: !named.is_empty(),
                    sources,
                });
                crops.push(crop);
                pics.push(own_pics);
            }
            let t_files = t0.elapsed();
            let prints: Vec<Option<visual_compare::Print>> = crops
                .iter()
                .map(|c| {
                    c.as_ref().map(|c| {
                        let r = visual_compare::inset_rect(
                            (0.0, 0.0, c.width as f64, c.height as f64),
                            INSET,
                        );
                        visual_compare::print_area(c, r.0, r.1, r.2, r.3)
                    })
                })
                .collect();
            let verdict = sc::judge_own_pictures(
                &cards,
                near,
                |i, j, k| match &crops[i] {
                    Some(c) => visual_compare::shown_distance(c, &pics[j][k], INSET),
                    None => f64::INFINITY,
                },
                |i, k| match (&prints[i], &prints[k]) {
                    (Some(a), Some(b)) => visual_compare::print_distance(a, b),
                    _ => f64::INFINITY,
                },
            );
            self.drv.log(format!(
                "own_pictures: look {looks}: tree {:.1} s, files {:.1} s, judged {:.1} s",
                t_tree.as_secs_f64(),
                t_files.as_secs_f64(),
                t0.elapsed().as_secs_f64()
            ));
            let summary = format!(
                "{} × {} wholly in view after {:.0} s ({looks} looks, {clipped} cut by the view's edge not judged): {} show their own picture, {} without files named by {}",
                cards.len(),
                target.describe(),
                t0.elapsed().as_secs_f64(),
                verdict.own,
                verdict.unknown,
                app().name()
            );
            let notes = if verdict.notes.is_empty() {
                String::new()
            } else {
                format!("; NOTE (not a defect): {}", verdict.notes.join("; "))
            };
            if verdict.bad.is_empty() {
                return Outcome::Pass(format!("{summary}{notes}"));
            }
            if t0.elapsed() >= s.timeout {
                // The pictures of the failed cards, as they were on screen.
                let mut kept = Vec::new();
                for (k, c) in crops.iter().enumerate() {
                    let me = if cards[k].id.trim().is_empty() {
                        format!("\"{}\"", cards[k].name)
                    } else {
                        format!("\"{}\" (id {})", cards[k].name, cards[k].id)
                    };
                    let failed = verdict.bad.iter().any(|l| l.starts_with(&me));
                    if let (Some(c), true) = (c, failed) {
                        kept.push(self.keep(&slug, &format!("card-{k}"), c));
                    }
                }
                let kept = if kept.is_empty() {
                    String::new()
                } else {
                    format!(" (see {})", kept.join(", "))
                };
                return Outcome::Fail(format!(
                    "{summary}; {}{kept}{notes}",
                    verdict.bad.join("; ")
                ));
            }
            std::thread::sleep(Duration::from_millis(1500));
        }
    }

    /// An area of the stand's screen, now.
    fn area_picture(
        &self,
        area: visual_compare::Rect,
        slug: &str,
    ) -> Result<visual_compare::Rgba, String> {
        let tmp = self.out.join(format!("{slug}-screen.png"));
        let screen = self.capture_screen(&tmp)?;
        visual_compare::crop(&screen, area)
    }

    /// Keeps a picture in the output folder; returns its file name.
    fn keep(&self, slug: &str, name: &str, img: &visual_compare::Rgba) -> String {
        let f = format!("{slug}-{name}.png");
        match visual_compare::save(img, &self.out.join(&f)) {
            Ok(()) => f,
            Err(e) => format!("({name} not written: {e})"),
        }
    }

    /// Where a `click_at` clicks, in screen pixels.
    fn click_point(&mut self, point: &ClickPoint, s: &Step) -> Result<(i32, i32, String), Outcome> {
        match point {
            ClickPoint::At(x, y) => Ok((*x, *y, String::new())),
            ClickPoint::EmptyDesktop { near } => {
                let d = self
                    .display
                    .clone()
                    .ok_or_else(|| Outcome::Fail("no stand display".into()))?;
                let (alpha, w, h, wx, wy) = icon_window_alpha(&d).map_err(Outcome::Fail)?;
                let want = near
                    .map(|(x, y)| (x - wx, y - wy))
                    .unwrap_or((w as i32 / 2, h as i32 / 2));
                // 12 pixels of nothing each way: away from icon labels and
                // their shadows, as a person aims at "empty".
                let (x, y) = ds::empty_point(&alpha, w, h, want, 12).ok_or_else(|| {
                    Outcome::Fail(
                        "the desktop has no empty spot (the icon window is opaque everywhere)"
                            .into(),
                    )
                })?;
                Ok((x + wx, y + wy, " (transparent in the icon window)".into()))
            }
            ClickPoint::Element(t) => {
                let (node, _) = found_or!(self.wait_for(t, false, s.timeout));
                let (x, y, w, h) = self.s.at.extents(&node).ok_or_else(|| {
                    Outcome::Fail(format!("{} has no place on screen", node.short()))
                })?;
                Ok((
                    x + w / 2,
                    y + h / 2,
                    format!(" (the middle of {})", node.short()),
                ))
            }
            // Read on screen: the step goes through `ocr_step`.
            ClickPoint::Text { .. } => Err(Outcome::Fail(
                "internal: a click by a read text needs ocr = true".into(),
            )),
        }
    }

    /// The stand-only steps of a desktop: click, remember, compare, log.
    fn desk_step(&mut self, s: &Step) -> Outcome {
        let settle = s.settle.unwrap_or(self.settle);
        let slug = sc::file_slug(self.step_no, &s.label);
        match &s.action {
            Action::ClickAt {
                point,
                button,
                double,
            } => {
                let Some(d) = self.display.clone() else {
                    return Outcome::Fail("click_at runs on the stand only".into());
                };
                let Some(xdotool) = which("xdotool") else {
                    return Outcome::Fail("no xdotool: the robot cannot click".into());
                };
                let (x, y, how) = match self.click_point(point, s) {
                    Ok(p) => p,
                    Err(o) => return o,
                };
                let mut argv = vec![
                    "mousemove".to_string(),
                    x.to_string(),
                    y.to_string(),
                    "click".into(),
                ];
                if *double {
                    argv.extend([
                        "--repeat".into(),
                        "2".into(),
                        "--delay".into(),
                        "120".into(),
                    ]);
                }
                argv.push(button.number().to_string());
                let st = Command::new(xdotool)
                    .args(&argv)
                    .env("DISPLAY", &d)
                    .stderr(Stdio::null())
                    .status();
                if !st.is_ok_and(|s| s.success()) {
                    return Outcome::Fail(format!("xdotool {} failed", argv.join(" ")));
                }
                self.drv.log(format!(
                    "stand: {} button {} at {x},{y}{how} (XTest)",
                    if *double {
                        "double click of"
                    } else {
                        "click of"
                    },
                    button.number()
                ));
                std::thread::sleep(settle);
                Outcome::Pass(format!("at {x},{y}{how}"))
            }
            Action::Remember { mark, area } => {
                let picture = match area {
                    Some(a) => match self.area_picture(*a, &slug) {
                        Ok(p) => Some(p),
                        Err(e) => return Outcome::Fail(e),
                    },
                    None => None,
                };
                let logs = sc::STAND_LOGS
                    .iter()
                    .map(|l| {
                        let len = std::fs::metadata(stand_log(&self.out, l)).map_or(0, |m| m.len());
                        (l.to_string(), len)
                    })
                    .collect();
                let what = match (&picture, area) {
                    (Some(p), Some(a)) => {
                        let f = self.keep(&slug, "area", p);
                        format!(
                            "area {}x{} at {},{} ({f}) and the log ends",
                            a.w, a.h, a.x, a.y
                        )
                    }
                    _ => "the log ends".to_string(),
                };
                self.marks.insert(
                    mark.clone(),
                    Mark {
                        area: *area,
                        picture,
                        logs,
                    },
                );
                Outcome::Pass(what)
            }
            Action::Changed {
                mark,
                changed,
                hold,
                params,
            } => {
                let Some((area, before)) = self
                    .marks
                    .get(mark)
                    .and_then(|m| Some((m.area?, m.picture.clone()?)))
                else {
                    return Outcome::Fail(format!("nothing remembered as \"{mark}\""));
                };
                let watch = if *changed { s.timeout } else { *hold };
                let t = Instant::now();
                let mut looks = 0;
                loop {
                    let now = match self.area_picture(area, &slug) {
                        Ok(p) => p,
                        Err(e) => return Outcome::Fail(e),
                    };
                    looks += 1;
                    let v = visual_compare::compare(&now, &before, params);
                    let differs = !v.passed;
                    let sum = v.summary(params);
                    if differs || t.elapsed() >= watch {
                        let after = self.keep(&slug, "after", &now);
                        let diff = self.keep(&slug, "diff", &v.diff);
                        let seen = format!(
                            "{sum}; after {:.1} s, {looks} look(s); see {after} and {diff}",
                            t.elapsed().as_secs_f64()
                        );
                        return match (differs, *changed) {
                            (true, true) => Outcome::Pass(format!("changed: {seen}")),
                            (false, false) => Outcome::Pass(format!("did not change: {seen}")),
                            (true, false) => Outcome::Fail(format!("the area CHANGED: {seen}")),
                            (false, true) => {
                                Outcome::Fail(format!("the area did NOT change: {seen}"))
                            }
                        };
                    }
                    std::thread::sleep(Duration::from_millis(400));
                }
            }
            Action::Log {
                log,
                contains,
                gone,
                since,
            } => {
                let path = stand_log(&self.out, log);
                let from = since
                    .as_ref()
                    .and_then(|m| self.marks.get(m))
                    .and_then(|m| m.logs.get(log).copied())
                    .unwrap_or(0);
                let wanted = |text: &str| -> Option<String> {
                    text.lines()
                        .find(|l| contains.iter().any(|c| l.contains(c.as_str())))
                        .map(|l| short(l.trim(), 200))
                };
                let read = || -> String {
                    let bytes = std::fs::read(&path).unwrap_or_default();
                    let from = (from as usize).min(bytes.len());
                    String::from_utf8_lossy(&bytes[from..]).into_owned()
                };
                let scope = match since {
                    Some(m) => format!("{log}.log after \"{m}\""),
                    None => format!("{log}.log"),
                };
                if *gone {
                    // Give a late line its chance to appear.
                    std::thread::sleep(settle.min(Duration::from_secs(3)));
                    return match wanted(&read()) {
                        None => Outcome::Pass(format!("no such line in {scope}")),
                        Some(l) => Outcome::Fail(format!("{scope} has: {l}")),
                    };
                }
                let t = Instant::now();
                loop {
                    if let Some(l) = wanted(&read()) {
                        return Outcome::Pass(format!("{scope}: {l}"));
                    }
                    if t.elapsed() >= s.timeout {
                        return Outcome::Fail(format!(
                            "{scope} has no line with \"{}\" in {:.0} s",
                            contains.join("\" | \""),
                            s.timeout.as_secs_f64()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
            Action::Color {
                area,
                rgb,
                threshold,
                share,
                absent,
            } => {
                let want = format!("#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]);
                let t = Instant::now();
                let mut looks = 0;
                loop {
                    let now = match self.area_picture(*area, &slug) {
                        Ok(p) => p,
                        Err(e) => return Outcome::Fail(e),
                    };
                    looks += 1;
                    let got = visual_compare::color_share(&now, *rgb, *threshold);
                    // Present: poll until it is there. Absent: look until the
                    // timeout, fail at the first look where it covers too much.
                    let good = if *absent { got < *share } else { got >= *share };
                    let done = if *absent {
                        !good || t.elapsed() >= s.timeout
                    } else {
                        good || t.elapsed() >= s.timeout
                    };
                    if done {
                        let pic = self.keep(&slug, "area", &now);
                        let seen = format!(
                            "{:.1} % of the area is {want} (±{threshold}; wanted {} {:.1} %), mostly {}; after {:.1} s, {looks} look(s); see {pic}",
                            got * 100.0,
                            if *absent { "below" } else { "at least" },
                            share * 100.0,
                            visual_compare::dominant_color(&now)
                                .map(|c| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]))
                                .unwrap_or_else(|| "nothing".into()),
                            t.elapsed().as_secs_f64()
                        );
                        return if good {
                            Outcome::Pass(seen)
                        } else {
                            Outcome::Fail(seen)
                        };
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
            }
            Action::StandProcess { process, stop } => {
                let Some(procs) = self.procs.clone() else {
                    return Outcome::Fail("stand_process runs on a desktop stand only".into());
                };
                let mut procs = procs.lock().unwrap_or_else(|e| e.into_inner());
                if procs.out.as_os_str().is_empty() {
                    procs.out = self.out.clone();
                }
                // A daemon the stand did not start is the application's own
                // (a plain stand, or a desktop stand with `window = true`).
                let own = process == "daemon" && procs.daemon.is_none();
                let done = match stop {
                    Some(sig) if own => {
                        app_daemon(&daemon_names(&app().wallpaper_engine()))
                            .and_then(|pid| procs.stop_app_daemon(pid, sig))
                    }
                    Some(sig) => procs.stop(process, sig),
                    None => procs.start(process).and_then(|pid| {
                        if process != "daemon" {
                            return Ok(format!("the {process} started again: pid {pid}"));
                        }
                        let port = procs.daemon_port;
                        if port == 0 {
                            // No fixed port to listen on: it must at least stay up.
                            std::thread::sleep(Duration::from_secs(2));
                            return match procs.daemon.as_mut().map(|c| c.try_wait()) {
                                Some(Ok(None)) => Ok(format!("the daemon started again: pid {pid}")),
                                _ => Err(format!(
                                    "the daemon (pid {pid}) exited right after its start (see daemon.log)"
                                )),
                            };
                        }
                        wait_until(Duration::from_secs(30), || {
                            std::net::TcpStream::connect(("127.0.0.1", port)).is_ok()
                        })
                        .map(|_| {
                            format!("the daemon started again: pid {pid}, listening on {port}")
                        })
                        .map_err(|_| {
                            format!(
                                "the daemon (pid {pid}) did not listen in 30 s (see daemon.log)"
                            )
                        })
                    }),
                };
                drop(procs);
                match done {
                    Ok(m) => {
                        std::thread::sleep(settle);
                        Outcome::Pass(m)
                    }
                    Err(e) => Outcome::Fail(e),
                }
            }
            Action::XWindow { class, state } => {
                let Some(d) = self.display.clone() else {
                    return Outcome::Fail("x_window runs on the stand only".into());
                };
                let t = Instant::now();
                loop {
                    let wins = match x_windows(&d, class) {
                        Ok(w) => w,
                        Err(e) => return Outcome::Fail(e),
                    };
                    let good = !wins.is_empty()
                        && wins
                            .iter()
                            .all(|w| w.state == *state && (state != "withdrawn" || !w.viewable));
                    let seen = if wins.is_empty() {
                        format!("no X window of class {class}")
                    } else {
                        wins.iter()
                            .map(|w| {
                                format!(
                                    "0x{:x} {} ({})",
                                    w.id,
                                    w.state,
                                    if w.viewable {
                                        "viewable"
                                    } else {
                                        "not viewable"
                                    }
                                )
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    };
                    if good {
                        return Outcome::Pass(format!(
                            "{seen} after {:.1} s",
                            t.elapsed().as_secs_f64()
                        ));
                    }
                    if t.elapsed() >= s.timeout {
                        return Outcome::Fail(format!(
                            "wanted {state}; {seen} after {:.0} s",
                            s.timeout.as_secs_f64()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
            Action::Minimize { restore } => {
                let (Some(d), Some(pid)) = (self.display.clone(), self.app_window) else {
                    return Outcome::Fail("no app window on this desktop stand".into());
                };
                let Some(xdotool) = which("xdotool") else {
                    return Outcome::Fail("no xdotool: the robot cannot minimize".into());
                };
                let xdo = |args: &[&str]| -> String {
                    Command::new(&xdotool)
                        .args(args)
                        .env("DISPLAY", &d)
                        .stderr(Stdio::null())
                        .output()
                        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                        .unwrap_or_default()
                };
                if *restore {
                    // The windows this run minimized (a minimized window is
                    // not "visible" for a search).
                    let ids = std::mem::take(&mut self.minimized);
                    if ids.is_empty() {
                        return Outcome::Fail("no app window was minimized before".into());
                    }
                    for id in &ids {
                        xdo(&["windowmap", id]);
                        xdo(&["windowactivate", id]);
                    }
                    self.drv.log(format!(
                        "stand: restored the app window(s) {}",
                        ids.join(", ")
                    ));
                    std::thread::sleep(settle);
                    return Outcome::Pass(format!("{} window(s) restored", ids.len()));
                }
                let ids: Vec<String> = xdo(&["search", "--onlyvisible", "--pid", &pid.to_string()])
                    .lines()
                    .map(str::to_string)
                    .collect();
                if ids.is_empty() {
                    return Outcome::Fail(format!("no shown window of the app process {pid}"));
                }
                for id in &ids {
                    xdo(&["windowminimize", id]);
                }
                self.drv.log(format!(
                    "stand: minimized the app window(s) {}",
                    ids.join(", ")
                ));
                self.minimized = ids.clone();
                std::thread::sleep(settle);
                Outcome::Pass(format!("{} window(s) minimized", ids.len()))
            }
            _ => Outcome::Fail("internal: not a desktop step".into()),
        }
    }

    fn step(&mut self, s: &Step) -> Outcome {
        let settle = s.settle.unwrap_or(self.settle);
        self.in_sight = s.sight == sc::Sight::InSight;
        if s.ocr {
            return self.ocr_step(s, settle);
        }
        match &s.action {
            Action::Open { section, sub } => {
                let tab_t = Target {
                    name: section.clone(),
                    role: vec!["page tab".into()],
                    window: WindowSel::Main,
                    ..Default::default()
                };
                let (tab, _) = found!(self.wait_for(&tab_t, false, s.timeout));
                if let Err(e) = self.drv.activate_tab(&tab) {
                    return Outcome::Fail(format!("tab {}: {e}", tab.short()));
                }
                std::thread::sleep(settle);
                let mut what = format!("tab \"{}\"", tab.name);
                if !sub.is_empty() {
                    let sub_t = Target {
                        name: sub.clone(),
                        role: SUB_ROLES.iter().map(|r| r.to_string()).collect(),
                        window: WindowSel::Main,
                        ..Default::default()
                    };
                    let (node, c) = found!(self.wait_for(&sub_t, false, s.timeout));
                    if let Err(e) = self.drv.press(&node, &c) {
                        return Outcome::Fail(format!("subsection {}: {e}", node.short()));
                    }
                    std::thread::sleep(settle);
                    what.push_str(&format!(", subsection {}", node.short()));
                }
                Outcome::Pass(what)
            }
            Action::Press(t) | Action::Choose(t) => {
                let mut t = t.clone();
                let choose = matches!(s.action, Action::Choose(_));
                if choose && t.role.is_empty() {
                    t.role = CHOICE_ROLES.iter().map(|r| r.to_string()).collect();
                }
                let (mut node, mut c) = found!(self.wait_for(&t, false, s.timeout));
                if !node.has(STATE_SENSITIVE)
                    && !node.has(STATE_ENABLED)
                    && node.role != "list item"
                {
                    return Outcome::Fail(format!("{} is disabled", node.short()));
                }
                // A list that rebuilds its delegates between the walk and the
                // press (a grid filled again as a widget starts) hands out a
                // hidden one: look again, within the step's time, for the
                // delegate in view (rows-left-fixtures-narrow, 19.12.2026).
                let deadline = Instant::now() + s.timeout;
                let mut pressed = self.drv.press(&node, &c);
                while matches!(&pressed, Err(e) if e.contains("a hidden delegate"))
                    && Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(500));
                    let left = deadline.saturating_duration_since(Instant::now());
                    match self.wait_for(&t, false, left) {
                        Ok(Some(again)) => {
                            (node, c) = again;
                            pressed = self.drv.press(&node, &c);
                        }
                        _ => break,
                    }
                }
                match pressed {
                    Ok(how) => {
                        std::thread::sleep(settle);
                        let mut msg = format!("{} {}: {how}", node.short(), ctx(&c));
                        if choose
                            && matches!(
                                node.role.as_str(),
                                "radio button" | "check box" | "list item"
                            )
                        {
                            if let Some(obj) = &node.obj {
                                let st = self.s.at.states(obj);
                                let on = st & (1u64 << STATE_CHECKED | 1u64 << STATE_SELECTED) != 0;
                                msg.push_str(if on {
                                    ", now selected"
                                } else {
                                    ", NOT shown as selected"
                                });
                            }
                        }
                        Outcome::Pass(msg)
                    }
                    Err(e) => Outcome::Fail(e),
                }
            }
            Action::Type { target, text } => {
                let (node, c) = found!(self.wait_for(target, false, s.timeout));
                match self.drv.set_text(&node, &c, text) {
                    Ok(back) => {
                        let enter = self.drv.focus(&node, &c).and_then(|_| {
                            std::thread::sleep(Duration::from_millis(300));
                            self.drv.key("Return", KEYSYM_RETURN, Some((&node, &c)))
                        });
                        if let Err(e) = enter.as_ref() {
                            if e.starts_with(KEY_REFUSED) {
                                return Outcome::Fail(format!(
                                    "{} now holds \"{back}\", but Enter is {e}",
                                    node.short()
                                ));
                            }
                        }
                        std::thread::sleep(settle);
                        Outcome::Pass(format!(
                            "{} now holds \"{back}\"; Enter: {enter:?}",
                            node.short()
                        ))
                    }
                    Err(e) => Outcome::Fail(e),
                }
            }
            Action::Key(k) => {
                let sym = sc::keysym(k).unwrap_or(KEYSYM_RETURN);
                match self.drv.key(k, sym, None) {
                    Ok(()) => {
                        std::thread::sleep(settle);
                        Outcome::Pass(format!("key {k} → {}", self.focus_now()))
                    }
                    Err(e) => Outcome::Fail(e),
                }
            }
            Action::Wait {
                target,
                gone: true,
                hold,
                ..
            } if !hold.is_zero() => {
                // Gone, and staying gone for `hold`; a comeback starts the
                // watch again, all within the step's timeout.
                let t0 = Instant::now();
                let mut comebacks = 0;
                loop {
                    let left = s.timeout.saturating_sub(t0.elapsed());
                    if let Err(o) = self.wait_for(target, true, left) {
                        return o;
                    }
                    let away = Instant::now();
                    let mut back = false;
                    while away.elapsed() < *hold {
                        std::thread::sleep(Duration::from_millis(250));
                        if !self.s.find(target).is_empty() {
                            back = true;
                            break;
                        }
                    }
                    if !back {
                        break Outcome::Pass(format!(
                            "gone and stayed away {:.1} s ({comebacks} comeback(s))",
                            hold.as_secs_f64()
                        ));
                    }
                    comebacks += 1;
                    if t0.elapsed() >= s.timeout {
                        break Outcome::Fail(format!(
                            "kept coming back for {:.0} s ({comebacks} time(s)): {}",
                            s.timeout.as_secs_f64(),
                            target.describe()
                        ));
                    }
                }
            }
            Action::Wait {
                target,
                gone: false,
                within: Some(within),
                ..
            } => {
                // Counted from the start of the step before (the press that
                // should bring the element at once), its settle included.
                let since = self.prev_step_started.unwrap_or_else(Instant::now);
                let left = within
                    .saturating_sub(since.elapsed())
                    .max(Duration::from_millis(300));
                match self.wait_for(target, false, left) {
                    Ok(Some((n, c))) => {
                        let at = since.elapsed();
                        if at > *within + Duration::from_millis(300) {
                            Outcome::Fail(format!(
                                "{} came {:.1} s after the previous step began, later than {:.1} s",
                                n.short(),
                                at.as_secs_f64(),
                                within.as_secs_f64()
                            ))
                        } else {
                            Outcome::Pass(format!(
                                "{} {} — {:.1} s after the previous step began (at most {:.1} s)",
                                n.short(),
                                ctx(&c),
                                at.as_secs_f64(),
                                within.as_secs_f64()
                            ))
                        }
                    }
                    Ok(None) => Outcome::Fail("internal: the element was not returned".into()),
                    Err(Outcome::Fail(m)) => Outcome::Fail(format!(
                        "not within {:.1} s after the previous step began: {m}",
                        within.as_secs_f64()
                    )),
                    Err(o) => o,
                }
            }
            Action::Wait { target, gone, .. } => match self.wait_for(target, *gone, s.timeout) {
                Ok(Some((n, c))) => Outcome::Pass(format!("{} {}", n.short(), ctx(&c))),
                Ok(None) => Outcome::Pass("gone".into()),
                Err(o) => o,
            },
            Action::Assert {
                target,
                gone,
                states,
                size,
                min_count,
                beside,
                on_screen,
            } => {
                // A short grace: the window may still be redrawing after the last action.
                let grace = s.timeout.min(Duration::from_secs(5));
                if let Some(want) = *min_count {
                    // Counted on screen, every window the target allows; the
                    // first match is then judged by the states and size below.
                    // A step in sight counts only what a person sees.
                    let count = |me: &Self| {
                        crate::in_sight::counted(
                            me.in_sight,
                            || me.s.find(target).len(),
                            || me.s.find_in_sight(target).0.len(),
                        )
                    };
                    let place = if self.in_sight {
                        "in sight"
                    } else {
                        "on screen"
                    };
                    let t0 = Instant::now();
                    let mut have = count(self);
                    while have < want && t0.elapsed() < grace {
                        std::thread::sleep(Duration::from_millis(250));
                        have = count(self);
                    }
                    if have < want {
                        return Outcome::Fail(format!(
                            "{have} {place}, at least {want} wanted: {}",
                            target.describe()
                        ));
                    }
                    self.drv.log(format!(
                        "{have} {place} (at least {want}): {}",
                        target.describe()
                    ));
                }
                match self.wait_for(target, *gone, grace) {
                    Ok(None) => Outcome::Pass("not on screen, as expected".into()),
                    Ok(Some((n, c))) => {
                        let has = |st: &str| {
                            state_bit(st).is_some_and(|b| n.has(b))
                                || (st == "selected"
                                    && self.s.at.selected_in_parent(&n) == Some(true))
                        };
                        let mut bad: Vec<String> = states
                            .iter()
                            .filter(|r| has(&r.state) != r.present)
                            .map(|r| format!("{}{}", if r.present { "" } else { "!" }, r.state))
                            .collect();
                        let mut measured = String::new();
                        if !size.is_empty() {
                            match self.s.at.extents(&n) {
                                Some((_, _, w, h)) => {
                                    measured = format!(" {w}x{h}");
                                    bad.extend(size.check(w, h));
                                }
                                None => bad.push("a size (the toolkit gave no rectangle)".into()),
                            }
                        }
                        for (right, other) in [(true, &beside.right_of), (false, &beside.left_of)] {
                            let Some(other) = other else { continue };
                            let t = sc::Target {
                                name: vec![other.clone()],
                                window: target.window,
                                ..Default::default()
                            };
                            let me = self.s.at.extents(&n);
                            let them = match self.wait_for(&t, false, grace) {
                                Ok(Some((o, _))) => self.s.at.extents(&o),
                                _ => None,
                            };
                            match (me, them) {
                                (Some((x, _, w, _)), Some((ox, _, ow, _))) => {
                                    measured.push_str(&format!(" x {x}…{}", x + w));
                                    bad.extend(sc::Beside::check(right, (x, w), (ox, ow), other));
                                }
                                (_, None) => {
                                    bad.push(format!("\"{other}\" on screen to stand beside"))
                                }
                                (None, _) => {
                                    bad.push("a place (the toolkit gave no rectangle)".into())
                                }
                            }
                        }
                        if *on_screen {
                            match (self.work_area, self.s.at.extents(&n)) {
                                (Some(area), Some(rect)) => {
                                    let (x, y, w, h) = rect;
                                    measured.push_str(&format!(" at {x},{y} {w}x{h}"));
                                    bad.extend(sc::outside_area(rect, area));
                                }
                                (None, _) => bad.push(
                                    "on screen: the screen's free area is known on the stand only"
                                        .into(),
                                ),
                                (_, None) => {
                                    bad.push("a place (the toolkit gave no rectangle)".into())
                                }
                            }
                        }
                        if bad.is_empty() {
                            Outcome::Pass(format!("{}{measured} {}", n.short(), ctx(&c)))
                        } else {
                            Outcome::Fail(format!(
                                "{} does not have: {}",
                                n.short(),
                                bad.join(", ")
                            ))
                        }
                    }
                    Err(o) => o,
                }
            }
            Action::Order { names, first } => {
                let nodes = self.s.at.walk(&self.s.main(), true);
                // Positions of the cards (list items): the grid publishes its
                // delegates in creation order, not in the order shown.
                let views: Vec<NodeView> = nodes
                    .iter()
                    .map(|n| {
                        let mut v = n.view();
                        if n.role == "list item" {
                            v.pos = self.s.at.extents(n).map(|(x, y, _, _)| (x, y));
                        }
                        v
                    })
                    .collect();
                match sc::check_order(&views, names, first) {
                    Ok(()) => Outcome::Pass(format!("\"{first}\" comes first")),
                    Err(e) => Outcome::Fail(e),
                }
            }
            Action::Align {
                target,
                max_gap,
                except,
            } => {
                // The whole page, scrolled out parts too: alignment is geometry,
                // it does not need the element in view.
                let placed: Vec<sc::Placed> = self
                    .s
                    .at
                    .walk(&self.s.main(), true)
                    .iter()
                    .filter_map(|n| {
                        let rect = self.s.at.extents(n)?;
                        Some(sc::Placed {
                            role: n.role.clone(),
                            name: n.name.clone(),
                            rect,
                        })
                    })
                    .collect();
                let (judged, bad) = sc::check_left_aligned(&placed, target, *max_gap, except);
                if judged == 0 {
                    Outcome::Fail(format!("no {} on screen to judge", target.describe()))
                } else if bad.is_empty() {
                    Outcome::Pass(format!(
                        "{judged} × {} at the start of their lines",
                        target.describe()
                    ))
                } else {
                    Outcome::Fail(bad.join("; "))
                }
            }
            Action::Pictures {
                target,
                size,
                part,
                waiting,
                flat,
            } => self.pictures(s, target, size, *part, waiting, *flat),
            Action::OwnPictures { .. } => self.own_pictures(s),
            Action::Unique { target, size } => {
                // The whole page: one item twice is a defect wherever it sits.
                let seen = self.seen(false);
                let (judged, bad) = sc::check_unique_ids(&seen, target, size);
                if judged == 0 {
                    Outcome::Fail(format!("no {} on screen to judge", target.describe()))
                } else if bad.is_empty() {
                    Outcome::Pass(format!(
                        "{judged} × {}: every one a different item",
                        target.describe()
                    ))
                } else {
                    Outcome::Fail(bad.join("; "))
                }
            }
            Action::Rows {
                target,
                inner,
                slack,
            } => {
                // The whole page, scrolled out parts too: the rows are geometry.
                // Looked at again within the timeout: a grid just filled or
                // rebuilt is empty or still moving for a moment.
                let t0 = Instant::now();
                let (judged, rows, bad) = loop {
                    let laid = self.laid();
                    let r = sc::check_card_rows(&laid, target, inner.as_ref(), *slack);
                    if (r.0 > 0 && r.2.is_empty()) || t0.elapsed() >= s.timeout {
                        break r;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                };
                if judged == 0 {
                    Outcome::Fail(format!("no {} on screen to judge", target.describe()))
                } else if bad.is_empty() {
                    Outcome::Pass(format!(
                        "{judged} × {}: {rows} rows of more than one card, all even",
                        target.describe()
                    ))
                } else {
                    Outcome::Fail(bad.join("; "))
                }
            }
            Action::NoOverlap {
                target,
                inner,
                slack,
                ink,
            } => self.no_overlap(s, target, inner.as_ref(), *slack, *ink),
            Action::Placeholders {
                target,
                placeholder,
            } => {
                let laid = self.laid();
                let (judged, bad) = sc::check_placeholders(&laid, target, placeholder);
                if judged == 0 {
                    Outcome::Fail(format!("no {} on screen to judge", target.describe()))
                } else if bad.is_empty() {
                    Outcome::Pass(format!(
                        "{judged} × {}: none shows a placeholder",
                        target.describe()
                    ))
                } else {
                    Outcome::Fail(bad.join("; "))
                }
            }
            Action::ScrollBars { min_length } => {
                let laid = self.laid();
                let (judged, bad) = sc::check_scroll_bars(&laid, *min_length);
                if judged == 0 {
                    Outcome::Fail("no scroll bar in view to judge".to_string())
                } else if bad.is_empty() {
                    Outcome::Pass(format!("{judged} scroll bar(s), each along its view"))
                } else {
                    Outcome::Fail(bad.join("; "))
                }
            }
            Action::Focus {
                target,
                key,
                presses,
                max_width,
            } => self.focus_step(s, target, key, *presses, *max_width),
            Action::Position {
                target,
                relation,
                min_gap,
                max_gap,
                within_window,
            } => self.position(
                s,
                target,
                relation.as_ref(),
                *min_gap,
                *max_gap,
                *within_window,
            ),
            Action::Script {
                target,
                script,
                min,
                max,
            } => self.script(s, target, *script, *min, *max),
            Action::NotBlank {
                target,
                min_colors,
                max_share,
            } => self.not_blank(s, target, *min_colors, *max_share),
            Action::FullText {
                target,
                min,
                tooltip,
            } => self.full_text(s, target, *min, *tooltip),
            Action::Shot => Outcome::Pass(String::new()),
            Action::Compare {
                region,
                golden,
                params,
            } => self.compare(s, region.as_ref(), golden, params),
            Action::Sleep(d) => {
                std::thread::sleep(*d);
                Outcome::Pass(String::new())
            }
            Action::Note(m) => Outcome::Pass(format!("NOTE: {m}")),
            Action::Journal { window } => self.journal(s, *window),
            Action::Called {
                contains,
                gone,
                after_lock,
            } => self.called(s, contains, *gone, after_lock.as_deref()),
            Action::Relaunch { .. } => {
                Outcome::Fail("internal: relaunch is run by the scenario loop".into())
            }
            Action::Tray { item, menu, names } => self.tray(s, item, menu, names, settle),
            Action::GuestRun {
                command,
                contains,
                background,
            } => self.guest_run(s, command, contains, *background),
            Action::StandRun {
                command,
                contains,
                lacks,
            } => self.stand_run(s, command, contains, lacks),
            Action::Fetch {
                url,
                contains,
                lacks,
                untranslated,
                allow,
            } => self.fetch(s, url, contains, lacks, *untranslated, allow),
            Action::File {
                path,
                contains,
                gone,
                min_count,
                lacks,
            } => self.file_step(s, path, contains, *gone, *min_count, lacks),
            Action::DesktopEntry {
                path,
                keys,
                language,
                except,
            } => self.desktop_entry(s, path, keys, language.as_deref(), except),
            Action::NoWarnings { allow, since } => {
                let from = since
                    .as_ref()
                    .and_then(|m| self.marks.get(m))
                    .and_then(|m| m.logs.get("window").copied())
                    .unwrap_or(0);
                let found = window_warnings(&self.out, from, allow);
                if found.is_empty() {
                    return Outcome::Pass("none".into());
                }
                let file = format!("{}-warnings.txt", sc::file_slug(self.step_no, &s.label));
                let _ = std::fs::write(
                    self.out.join(&file),
                    crate::window_log::describe(&found) + "\n",
                );
                Outcome::Fail(format!(
                    "{} warning(s), see {file}: {}",
                    found.len(),
                    short(&found[0].line, 200)
                ))
            }
            Action::LogLimit {
                log,
                pattern,
                max,
                warn,
                since,
            } => {
                let from = since
                    .as_ref()
                    .and_then(|m| self.marks.get(m))
                    .and_then(|m| m.logs.get(log).copied())
                    .unwrap_or(0);
                let re = match crate::live_numbers::limit_pattern(pattern) {
                    Ok(r) => r,
                    Err(e) => return Outcome::Fail(e),
                };
                let bytes = std::fs::read(stand_log(&self.out, log)).unwrap_or_default();
                let tail = bytes.get(from as usize..).unwrap_or_default();
                let over =
                    crate::live_numbers::over_limit(&String::from_utf8_lossy(tail), &re, *max);
                let scope = match since {
                    Some(m) => format!("{log}.log after \"{m}\""),
                    None => format!("{log}.log"),
                };
                let Some(first) = over.first() else {
                    return Outcome::Pass(format!("{scope}: no number above {max}"));
                };
                let file = format!("{}-over-limit.txt", sc::file_slug(self.step_no, &s.label));
                let list: String = over
                    .iter()
                    .map(|o| format!("{} > {max}: {}\n", o.value, o.line))
                    .collect();
                let listed = match std::fs::write(self.out.join(&file), list) {
                    Ok(()) => format!("see {file}"),
                    Err(e) => format!("{file} not written: {e}"),
                };
                let what = format!(
                    "{} line(s) of {scope} above {max}, {listed}: {} — {}",
                    over.len(),
                    first.value,
                    short(&first.line, 200)
                );
                if *warn {
                    Outcome::Warn(what)
                } else {
                    Outcome::Fail(what)
                }
            }
            Action::HomePaths { window } => self.home_paths(s, *window),
            Action::NoText { .. } => {
                Outcome::Fail("internal: no_text reads the screen (ocr)".into())
            }
            Action::Untranslated { window, allow } => self.untranslated(s, *window, allow),
            Action::Reachable { target } => self.reachable(s, target),
            Action::Fits {
                vertical: want_v,
                horizontal: want_h,
            } => {
                // Every scroll bar of the main window, judged by what it can
                // do, not by its picture: one whose value range is not empty
                // scrolls something (Qt Quick keeps the bars of a fitting
                // area in the tree, SHOWING, with an empty range; and a bar
                // may report no rectangle at all).
                let mut seen = Vec::new();
                let mut moving = Vec::new();
                for n in self.s.at.walk(&self.s.main(), true) {
                    if n.role != "scroll bar" || !n.actions.iter().any(|a| a == "Increase") {
                        continue;
                    }
                    let Some(obj) = n.obj.clone() else { continue };
                    let get = |k: &str| {
                        self.s
                            .at
                            .prop(&obj, IFACE_VALUE, k)
                            .and_then(|v| f64::try_from(v).ok())
                    };
                    let (lo, hi, cur) = (
                        get("MinimumValue"),
                        get("MaximumValue"),
                        get("CurrentValue"),
                    );
                    let rect = self.s.at.extents(&n);
                    let place = rect
                        .map(|(x, y, w, h)| format!("{x},{y} {w}×{h}"))
                        .unwrap_or_else(|| "no place".into());
                    let range = match (lo, hi) {
                        (Some(l), Some(h)) => format!("{l:.2}…{h:.2}"),
                        _ => "no range".into(),
                    };
                    let line = format!(
                        "bar {place}, range {range}, value {}{}",
                        cur.map(|v| format!("{v:.2}")).unwrap_or_else(|| "?".into()),
                        if n.on_screen() { "" } else { ", not showing" }
                    );
                    // Which bars count is the step's `axis`.
                    let vertical = rect.is_none_or(|(_, _, w, h)| h >= w);
                    let judged = if vertical { *want_v } else { *want_h };
                    let movable = match (lo, hi) {
                        (Some(l), Some(h)) => h - l > 1e-6,
                        // No range: a shown bar with a place counts.
                        _ => n.on_screen() && rect.is_some_and(|(_, _, w, h)| w > 0 && h > 0),
                    };
                    if judged && movable && n.on_screen() {
                        moving.push(line);
                    } else {
                        seen.push(line);
                    }
                }
                let size = self
                    .s
                    .at
                    .extents(&Node {
                        obj: Some(self.s.main()),
                        ..Default::default()
                    })
                    .map(|(_, _, w, h)| format!(" ({w}×{h})"))
                    .unwrap_or_default();
                if moving.is_empty() {
                    let way = match (*want_v, *want_h) {
                        (true, true) => "either way",
                        (false, true) => "sideways",
                        _ => "vertically",
                    };
                    Outcome::Pass(format!(
                        "nothing scrolls {way} in the window{size}; {}",
                        if seen.is_empty() {
                            "no scroll bars".to_string()
                        } else {
                            seen.join("; ")
                        }
                    ))
                } else {
                    Outcome::Fail(format!(
                        "the page needs scrolling in the window{size}: {}",
                        moving.join("; ")
                    ))
                }
            }
            Action::Accessible {
                window,
                except,
                allow,
            } => self.accessible(s, *window, except, allow),
            Action::Scroll {
                target, notches, ..
            } => {
                let (node, ctx) = found!(self.wait_for(target, false, s.timeout));
                let Some((x, y, w, h)) = self.s.at.extents(&node) else {
                    return Outcome::Fail(format!("{} has no place on screen", node.short()));
                };
                // The middle of the part in view: the element may stand
                // partly under the edge of its area or of the window.
                let win = self.s.windows().into_iter().find(|win| {
                    if ctx.is_empty() {
                        win.main
                    } else {
                        win.title == ctx
                    }
                });
                let at = match win.and_then(|win| self.s.placed(&node, &win)) {
                    Some(p) => match visible_middle(
                        p.rect,
                        p.window,
                        p.port,
                        p.area.as_ref().map(|(_, r)| *r),
                    ) {
                        Some(at) => at,
                        None => {
                            return Outcome::Fail(format!(
                                "nothing of {} is in view to turn the wheel over ({})",
                                node.short(),
                                p.brief()
                            ))
                        }
                    },
                    None => (x + w / 2, y + h / 2),
                };
                self.scroll_at(node.short(), at, *notches, settle)
            }
            Action::WindowShot {
                class,
                name,
                contains,
                lacks,
                ocr_lang,
            } => self.window_shot(
                s,
                class,
                name.as_deref(),
                contains,
                lacks,
                ocr_lang.as_deref(),
            ),
            Action::ClickAt { .. }
            | Action::Remember { .. }
            | Action::Changed { .. }
            | Action::Log { .. }
            | Action::Color { .. }
            | Action::StandProcess { .. }
            | Action::XWindow { .. }
            | Action::Minimize { .. } => self.desk_step(s),
            Action::Starts { .. }
            | Action::RunApp { .. }
            | Action::Notification { .. }
            | Action::Clipboard { .. } => {
                Outcome::Fail("a session step runs on a session stand only".into())
            }
        }
    }

    /// The real path of a step's `path` (the window's folders) and the files
    /// that match it now (a `*` in the last part: every match, sorted).
    fn step_files(&self, path: &str) -> (String, Vec<PathBuf>) {
        let real = if path.starts_with('/') {
            path.to_string()
        } else {
            // Checked by the parse; a `*` resolves like any character.
            self.dirs.resolve(path).unwrap_or_else(|| path.to_string())
        };
        let found = match real.rsplit_once('/') {
            Some((dir, pat)) if pat.contains('*') => {
                let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
                    .map(|rd| {
                        rd.flatten()
                            .filter(|e| sc::name_matches(pat, &e.file_name().to_string_lossy()))
                            .map(|e| e.path())
                            .collect()
                    })
                    .unwrap_or_default();
                v.sort();
                v
            }
            _ => {
                let p = PathBuf::from(&real);
                if p.symlink_metadata().is_ok() {
                    vec![p]
                } else {
                    Vec::new()
                }
            }
        };
        (real, found)
    }

    /// `file`: see [`Action::File`].
    fn file_step(
        &mut self,
        s: &Step,
        path: &str,
        contains: &[String],
        gone: bool,
        min_count: Option<usize>,
        lacks: &[String],
    ) -> Outcome {
        let want = min_count.unwrap_or(1);
        let t0 = Instant::now();
        loop {
            let (real, found) = self.step_files(path);
            let names = || {
                found
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            if gone {
                if found.is_empty() {
                    return Outcome::Pass(format!("{real}: not there"));
                }
            } else {
                let good: Vec<&PathBuf> = found
                    .iter()
                    .filter(|p| {
                        (contains.is_empty() && lacks.is_empty()) || {
                            let text = std::fs::read(p)
                                .map(|b| String::from_utf8_lossy(&b).into_owned())
                                .unwrap_or_default();
                            contains.iter().all(|c| text.contains(c.as_str()))
                                && !lacks.iter().any(|l| text.contains(l.as_str()))
                        }
                    })
                    .collect();
                if good.len() >= want {
                    return Outcome::Pass(format!(
                        "{} file(s): {}",
                        good.len(),
                        good.iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
            if t0.elapsed() >= s.timeout {
                return Outcome::Fail(if gone {
                    format!(
                        "still there after {:.0} s: {}",
                        s.timeout.as_secs_f64(),
                        names()
                    )
                } else if found.is_empty() {
                    format!("{real}: no such file in {:.0} s", s.timeout.as_secs_f64())
                } else if !contains.is_empty() || !lacks.is_empty() {
                    format!(
                        "{} file(s) but fewer than {want} with \"{}\"{}: {}",
                        found.len(),
                        contains.join("\" + \""),
                        if lacks.is_empty() {
                            String::new()
                        } else {
                            format!(" and without \"{}\"", lacks.join("\", \""))
                        },
                        names()
                    )
                } else {
                    format!("{} file(s), {want} wanted: {}", found.len(), names())
                });
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Where the keyboard focus is as the accessibility bus says it: the
    /// deepest focused element of the application's windows. A key step
    /// reports it, so a walk with Tab shows every stop — and a stop that
    /// never reaches the bus (no focus event for a screen reader).
    fn focus_now(&self) -> String {
        for w in self.s.windows() {
            if let Some(n) = focused_stop(&self.s.at, &w.obj) {
                return format!("focus: {}", n.short());
            }
        }
        "no element has the focus on the accessibility bus".to_string()
    }

    /// `fetch`: see [`Action::Fetch`]. The page goes to `<step>-page.html`
    /// in the output folder.
    fn fetch(
        &mut self,
        s: &Step,
        url: &str,
        contains: &[String],
        lacks: &[String],
        untranslated: bool,
        allow: &[String],
    ) -> Outcome {
        let Some(curl) = which("curl") else {
            return Outcome::Fail("no `curl`: fetch steps cannot run".into());
        };
        let page = self.out.join(format!(
            "{}-page.html",
            sc::file_slug(self.step_no, &s.label)
        ));
        let secs = s.timeout.as_secs().max(5).to_string();
        let out = Command::new(curl)
            .args(["-sSL", "--max-time", &secs, "-o"])
            .arg(&page)
            .args(["-w", "%{http_code}", "--", url])
            .stdin(Stdio::null())
            .output();
        let out = match out {
            Ok(o) => o,
            Err(e) => return Outcome::Fail(format!("curl: {e}")),
        };
        let code = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !out.status.success() {
            return Outcome::Fail(format!(
                "not served: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        // file:// has no status (curl prints 000).
        if url.starts_with("http") && code != "200" {
            return Outcome::Fail(format!("HTTP {code}"));
        }
        let html = std::fs::read(&page)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let missing: Vec<&str> = contains
            .iter()
            .filter(|c| !html.contains(c.as_str()))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            return Outcome::Fail(format!(
                "the page has no \"{}\" ({})",
                missing.join("\", \""),
                page.display()
            ));
        }
        let found: Vec<&str> = lacks
            .iter()
            .filter(|l| html.contains(l.as_str()))
            .map(String::as_str)
            .collect();
        if !found.is_empty() {
            return Outcome::Fail(format!(
                "the page has \"{}\" ({})",
                found.join("\", \""),
                page.display()
            ));
        }
        let mut said = format!("{} bytes", html.len());
        if untranslated {
            let allow = match self.english_allow(allow) {
                Ok(a) => a,
                Err(e) => return Outcome::Fail(e),
            };
            let texts = sc::page_texts(&html);
            let bad: Vec<String> = texts
                .iter()
                .filter_map(|t| {
                    let why = sc::looks_untranslated(t)?;
                    (!allow.allows(t)).then(|| format!("\"{t}\" ({why})"))
                })
                .collect();
            if !bad.is_empty() {
                return Outcome::Fail(format!(
                    "{} English text(s) nobody translated: {}",
                    bad.len(),
                    bad.join("; ")
                ));
            }
            said.push_str(&format!(", {} texts read, none English", texts.len()));
        }
        Outcome::Pass(said)
    }

    /// `stand_run`: see [`Action::StandRun`]. The output goes to
    /// `<step>-stand-run.txt` in the output folder.
    fn stand_run(
        &mut self,
        s: &Step,
        command: &str,
        contains: &[String],
        lacks: &[String],
    ) -> Outcome {
        let Some(procs) = self.procs.clone() else {
            return Outcome::Skipped("a command for the stand: this run has none (live)".into());
        };
        let (env, wrap) = {
            let p = procs.lock().unwrap_or_else(|e| e.into_inner());
            (p.env.clone(), p.wrap.clone())
        };
        if env.is_empty() {
            return Outcome::Skipped("a command for a local stand: this run has none".into());
        }
        // `{app}` and the folders, as a session stand fills them: the
        // scenario starts the same binary again without naming its path.
        let app = self.app.as_ref().map(|p| p.display().to_string());
        if app.is_none() && command.contains("{app}") {
            return Outcome::Fail("{app}: this stand has no application binary".into());
        }
        let command = self.dirs.fill_shell(command, app.as_deref());
        let log = self.out.join(format!(
            "{}-stand-run.txt",
            sc::file_slug(self.step_no, &s.label)
        ));
        let mut cmd = if wrap.is_empty() {
            Command::new("sh")
        } else {
            let mut c = Command::new(&wrap[0]);
            c.args(&wrap[1..]).arg("--").arg("sh");
            c
        };
        cmd.arg("-c")
            .arg(command)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        if let Some(home) = env.iter().find(|(k, _)| k == "HOME") {
            cmd.current_dir(&home.1);
        }
        self.run_judged(s, cmd, &log, contains, lacks)
    }

    /// `window_shot`: see [`Action::WindowShot`]. The window is found as
    /// `[stand] x_class` finds it ([`x_windows`]: the largest viewable one of
    /// the class), its rectangle is cut from the stand's screen (what the
    /// screen shows there, a GPU-drawn window included) and, when the step
    /// judges text, read with tesseract — each further look at another scale,
    /// as [`Run::ocr_read`] does — until it passes or the timeout ends.
    fn window_shot(
        &mut self,
        s: &Step,
        class: &str,
        name: Option<&str>,
        contains: &[String],
        lacks: &[String],
        ocr_lang: Option<&str>,
    ) -> Outcome {
        let Some(d) = self.display.clone() else {
            return Outcome::Skipped("a picture of a stand window: this run has no stand".into());
        };
        let Some(import) = which("import") else {
            return Outcome::Fail("no `import` (ImageMagick): no picture".into());
        };
        let read = !contains.is_empty() || !lacks.is_empty() || ocr_lang.is_some();
        if read {
            if let Err(e) = self.tesseract() {
                return Outcome::Fail(e);
            }
            if which("magick").is_none() {
                return Outcome::Fail("no `magick` (ImageMagick): nothing to read".into());
            }
        }
        // parse() refused a name without a letter or digit.
        let slug = sc::window_shot_stem(self.step_no, &s.label, name)
            .unwrap_or_else(|| format!("{}-window", sc::file_slug(self.step_no, &s.label)));
        let png = format!("{slug}.png");
        let path = self.out.join(&png);
        let t0 = Instant::now();
        let mut attempt = 0;
        let outcome = loop {
            let look = || -> Result<String, String> {
                let win = x_windows(&d, class)?
                    .into_iter()
                    .filter(|w| w.viewable && w.rect.2 > 0 && w.rect.3 > 0)
                    .max_by_key(|w| i64::from(w.rect.2) * i64::from(w.rect.3))
                    .ok_or_else(|| format!("no viewable X window of WM_CLASS «{class}»"))?;
                let (x, y, w, h) = win.rect;
                // The part on the screen: a window pushed past the top left
                // corner is cut there (the crop geometry takes no negative
                // place; past the other edges `import` clips it).
                let (cx, cy) = (x.max(0), y.max(0));
                let (cw, ch) = (w - (cx - x), h - (cy - y));
                if cw <= 0 || ch <= 0 {
                    return Err(format!("the window 0x{:x} is off the screen", win.id));
                }
                let st = Command::new(&import)
                    .args(["-display", &d, "-window", "root", "-crop"])
                    .arg(format!("{cw}x{ch}+{cx}+{cy}"))
                    .arg("+repage")
                    .arg(&path)
                    .stderr(Stdio::null())
                    .status()
                    .map_err(|e| e.to_string())?;
                if !st.success() {
                    return Err(format!("`import` failed ({st})"));
                }
                let seen = format!("window 0x{:x} {w}×{h} at {x},{y} in {png}", win.id);
                if !read {
                    return Ok(seen);
                }
                let lines = self.ocr_lines_of(&path, attempt, ocr_lang)?;
                let txt = self.out.join(format!("{slug}.txt"));
                let _ = std::fs::write(&txt, sc::window_text(&lines));
                sc::judge_window_text(&lines, contains, lacks)
                    .map(|m| format!("{seen}; {m}"))
                    .map_err(|m| format!("{seen}; {m}"))
            };
            match look() {
                Ok(m) => break Outcome::Pass(m),
                Err(e) if t0.elapsed() >= s.timeout => {
                    break Outcome::Fail(format!("{e} (after {:.0} s)", t0.elapsed().as_secs_f64()))
                }
                Err(_) => {
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis(400));
                }
            }
        };
        if path.exists() {
            self.shots.push(png);
        }
        outcome
    }

    /// Runs `cmd` (in a process group of its own, output into `log`) until it
    /// ends or the step's timeout; passes on exit 0 with every text of
    /// `contains` in the output and none of `lacks`.
    fn run_judged(
        &mut self,
        s: &Step,
        mut cmd: Command,
        log: &Path,
        contains: &[String],
        lacks: &[String],
    ) -> Outcome {
        use std::os::unix::process::CommandExt;
        let (out, err) = match std::fs::File::create(log).and_then(|f| Ok((f.try_clone()?, f))) {
            Ok(p) => p,
            Err(e) => return Outcome::Fail(format!("{}: {e}", log.display())),
        };
        let mut child = match cmd
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .process_group(0)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return Outcome::Fail(format!("sh: {e}")),
        };
        let t0 = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) if t0.elapsed() >= s.timeout => break None,
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => return Outcome::Fail(format!("sh: {e}")),
            }
        };
        if status.is_none() {
            // Our own child's group, by its pid.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
        }
        let text = std::fs::read(log)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let tail = {
            let lines: Vec<&str> = text.lines().collect();
            let t = lines[lines.len().saturating_sub(6)..].join(" | ");
            if t.is_empty() {
                "no output".to_string()
            } else {
                t
            }
        };
        match status {
            None => Outcome::Fail(format!(
                "still running after {:.0} s, stopped: {tail}",
                s.timeout.as_secs_f64()
            )),
            Some(st) if !st.success() => Outcome::Fail(format!(
                "exit {}: {tail}",
                st.code()
                    .map_or_else(|| "by a signal".to_string(), |c| c.to_string())
            )),
            Some(_) => {
                let missing: Vec<&String> = contains
                    .iter()
                    .filter(|c| !text.contains(c.as_str()))
                    .collect();
                let found: Vec<&String> =
                    lacks.iter().filter(|l| text.contains(l.as_str())).collect();
                if missing.is_empty() && found.is_empty() {
                    Outcome::Pass(format!(
                        "exit 0 in {:.1} s: {tail}",
                        t0.elapsed().as_secs_f64()
                    ))
                } else if !missing.is_empty() {
                    Outcome::Fail(format!(
                        "the output has no \"{}\": {tail}",
                        missing
                            .iter()
                            .map(|m| m.as_str())
                            .collect::<Vec<_>>()
                            .join("\", \"")
                    ))
                } else {
                    Outcome::Fail(format!(
                        "the output has \"{}\": {tail}",
                        found
                            .iter()
                            .map(|m| m.as_str())
                            .collect::<Vec<_>>()
                            .join("\", \"")
                    ))
                }
            }
        }
    }

    /// `guest_run`: see [`Action::GuestRun`]. The output goes to
    /// `<step>-guest-run.txt` in the output folder (brought back from the
    /// guest with it).
    fn guest_run(
        &mut self,
        s: &Step,
        command: &str,
        contains: &[String],
        background: bool,
    ) -> Outcome {
        use std::os::unix::process::CommandExt;
        if !self.vm_guest {
            return Outcome::Skipped(
                "a command for the VM's guest: this run is not inside one".into(),
            );
        }
        let log = self.out.join(format!(
            "{}-guest-run.txt",
            sc::file_slug(self.step_no, &s.label)
        ));
        let (out, err) = match std::fs::File::create(&log).and_then(|f| Ok((f.try_clone()?, f))) {
            Ok(p) => p,
            Err(e) => return Outcome::Fail(format!("{}: {e}", log.display())),
        };
        let mut child = match Command::new("sh")
            .arg("-c")
            .arg(command)
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .process_group(0)
            .spawn()
        {
            Ok(c) => c,
            Err(e) => return Outcome::Fail(format!("sh: {e}")),
        };
        if background {
            let pid = child.id();
            self.guest_background.push(child);
            return Outcome::Pass(format!("started, pid {pid}; output: {}", log.display()));
        }
        let t0 = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Some(st),
                Ok(None) if t0.elapsed() >= s.timeout => break None,
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => return Outcome::Fail(format!("sh: {e}")),
            }
        };
        if status.is_none() {
            // Our own child's group, by its pid.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
        }
        let text = std::fs::read(&log)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .unwrap_or_default();
        let tail = || {
            let lines: Vec<&str> = text.lines().collect();
            let from = lines.len().saturating_sub(6);
            let t = lines[from..].join(" | ");
            if t.is_empty() {
                "no output".to_string()
            } else {
                t
            }
        };
        match status {
            None => Outcome::Fail(format!(
                "still running after {:.0} s, stopped: {}",
                s.timeout.as_secs_f64(),
                tail()
            )),
            Some(st) if !st.success() => Outcome::Fail(format!(
                "exit {}: {}",
                st.code()
                    .map_or_else(|| "by a signal".to_string(), |c| c.to_string()),
                tail()
            )),
            Some(_) => {
                let missing: Vec<&String> = contains
                    .iter()
                    .filter(|c| !text.contains(c.as_str()))
                    .collect();
                if missing.is_empty() {
                    Outcome::Pass(format!(
                        "exit 0 in {:.1} s; output: {}",
                        t0.elapsed().as_secs_f64(),
                        log.display()
                    ))
                } else {
                    Outcome::Fail(format!(
                        "exit 0, but the output has no \"{}\": {}",
                        missing
                            .iter()
                            .map(|m| m.as_str())
                            .collect::<Vec<_>>()
                            .join("\" + \""),
                        tail()
                    ))
                }
            }
        }
    }

    /// `desktop_entry`: see [`Action::DesktopEntry`].
    fn desktop_entry(
        &mut self,
        s: &Step,
        path: &str,
        keys: &[String],
        language: Option<&str>,
        except: &[String],
    ) -> Outcome {
        use crate::desktop_entry as de;
        let t0 = Instant::now();
        let (real, found) = loop {
            let (real, found) = self.step_files(path);
            if !found.is_empty() || t0.elapsed() >= s.timeout {
                break (real, found);
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        if found.is_empty() {
            return Outcome::Fail(format!("{real}: no such file"));
        }
        let runs = |p: &str| {
            use std::os::unix::fs::PermissionsExt;
            let exec = |q: &Path| {
                q.metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            };
            if p.contains('/') {
                exec(Path::new(&self.dirs.expand(p)))
            } else {
                which(p).is_some_and(|q| exec(&q))
            }
        };
        let validator = which("desktop-file-validate");
        let mut bad = Vec::new();
        let mut report = Vec::new();
        for f in &found {
            let text = match std::fs::read_to_string(f) {
                Ok(t) => t,
                Err(e) => {
                    bad.push(format!("{}: {e}", f.display()));
                    continue;
                }
            };
            let mut issues = match de::parse(&text) {
                Ok(entry) => de::problems(&entry, keys, language, &runs),
                Err(e) => vec![e],
            };
            let mut excused = Vec::new();
            let mut warnings = Vec::new();
            if let Some(v) = &validator {
                if let Ok(o) = Command::new(v).arg(f).output() {
                    let (errors, warns) = de::validate_output(&format!(
                        "{}{}",
                        String::from_utf8_lossy(&o.stdout),
                        String::from_utf8_lossy(&o.stderr)
                    ));
                    issues.extend(errors);
                    warnings = warns;
                }
            }
            issues.retain(|i| {
                let known = except.iter().any(|e| i.contains(e.as_str()));
                if known {
                    excused.push(i.clone());
                }
                !known
            });
            report.push(format!(
                "{}: {}{}{}",
                f.display(),
                if issues.is_empty() {
                    "ok".to_string()
                } else {
                    issues.join("; ")
                },
                if warnings.is_empty() {
                    String::new()
                } else {
                    format!(" (validator warnings: {})", warnings.join("; "))
                },
                if excused.is_empty() {
                    String::new()
                } else {
                    format!(" (excused: {})", excused.join("; "))
                }
            ));
            if !issues.is_empty() {
                bad.push(format!("{}: {}", f.display(), issues.join("; ")));
            }
        }
        let file = format!("{}-desktop.txt", sc::file_slug(self.step_no, &s.label));
        let _ = std::fs::write(self.out.join(&file), report.join("\n") + "\n");
        let checked = format!(
            "{} shortcut(s){}",
            found.len(),
            if validator.is_some() {
                ", desktop-file-validate"
            } else {
                ", no desktop-file-validate here"
            }
        );
        if bad.is_empty() {
            Outcome::Pass(format!("{checked}: ok ({file})"))
        } else {
            Outcome::Fail(format!("{checked}: {}", bad.join(" | ")))
        }
    }

    /// `tray`: finds the window's item in the stand's tray (waiting up to the
    /// step's timeout for it to register), writes it and its menu into
    /// `NN-<step>-tray.txt`, then clicks the menu entry `menu`, checks the
    /// entries `names`, or activates the item.
    fn tray(
        &mut self,
        s: &Step,
        item: &[String],
        menu: &[String],
        names: &[String],
        settle: Duration,
    ) -> Outcome {
        use crate::tray as tr;
        let Some((reg, addr)) = self.tray.clone() else {
            return Outcome::Fail("no tray on the stand ([stand] tray = true)".into());
        };
        let conn = match zbus::blocking::connection::Builder::address(addr.as_str())
            .and_then(|b| b.build())
        {
            Ok(c) => c,
            Err(e) => return Outcome::Fail(format!("the stand's session bus: {e}")),
        };
        let t0 = Instant::now();
        let (found, seen) = loop {
            let keys = reg.lock().map(|k| k.clone()).unwrap_or_default();
            let items: Vec<tr::Item> = keys.iter().map(|k| tr::read_item(&conn, k)).collect();
            if let Some(it) = items.iter().find(|i| i.matches(item)) {
                break (Some(it.clone()), items);
            }
            if t0.elapsed() >= s.timeout {
                break (None, items);
            }
            std::thread::sleep(Duration::from_millis(300));
        };
        let Some(it) = found else {
            return Outcome::Fail(if seen.is_empty() {
                format!(
                    "no icon registered in the tray in {:.0} s",
                    s.timeout.as_secs_f64()
                )
            } else {
                format!(
                    "no tray icon {}; there: {}",
                    item.join(" | "),
                    seen.iter()
                        .map(tr::Item::describe)
                        .collect::<Vec<_>>()
                        .join("; ")
                )
            });
        };
        let entries = if it.menu.is_some() {
            tr::read_menu(&conn, &it)
        } else {
            Err("the item has no menu".to_string())
        };
        let file = format!("{}-tray.txt", sc::file_slug(self.step_no, &s.label));
        let _ = std::fs::write(
            self.out.join(&file),
            format!(
                "{}\n\nmenu:\n{}",
                it.describe(),
                match &entries {
                    Ok(es) => tr::describe_menu(es),
                    Err(e) => format!("({e})\n"),
                }
            ),
        );
        if !menu.is_empty() {
            let es = match entries {
                Ok(es) => es,
                Err(e) => return Outcome::Fail(format!("{}: {e}", it.describe())),
            };
            // Open the submenus on the way, as a person's pointer does.
            let mut level = es.as_slice();
            for (i, label) in menu.iter().enumerate() {
                let Some(e) = tr::find_entry(level, std::slice::from_ref(label)) else {
                    return Outcome::Fail(format!(
                        "no entry \"{}\" in the tray menu (see {file})",
                        menu[..=i].join(" → ")
                    ));
                };
                if i + 1 < menu.len() {
                    tr::about_to_show(&conn, &it, e.id);
                    level = &e.children;
                    continue;
                }
                if !e.enabled {
                    return Outcome::Fail(format!(
                        "the tray menu entry \"{}\" is disabled",
                        menu.join(" → ")
                    ));
                }
                if let Err(why) = sc::action_allowed(
                    "menu item",
                    &e.label,
                    "tray",
                    sc::Intent::Action,
                    "Press",
                    &self.drv.policy,
                ) {
                    return Outcome::Fail(format!("refused: tray menu \"{}\": {why}", e.label));
                }
                if let Err(err) = tr::click(&conn, &it, e.id) {
                    return Outcome::Fail(err);
                }
                self.drv.log(format!(
                    "tray: clicked the menu entry \"{}\" of {}",
                    menu.join(" → "),
                    it.describe()
                ));
                std::thread::sleep(settle);
                return Outcome::Pass(format!("clicked \"{}\" ({file})", menu.join(" → ")));
            }
            unreachable!("menu is not empty");
        }
        if !names.is_empty() {
            let es = match entries {
                Ok(es) => es,
                Err(e) => return Outcome::Fail(format!("{}: {e}", it.describe())),
            };
            fn anywhere(es: &[tr::MenuEntry], n: &str) -> bool {
                es.iter().any(|e| {
                    (e.visible && !e.separator && sc::same_name(&e.label, n))
                        || anywhere(&e.children, n)
                })
            }
            let missing: Vec<&String> = names.iter().filter(|n| !anywhere(&es, n)).collect();
            return if missing.is_empty() {
                Outcome::Pass(format!("the menu has {} ({file})", names.join(", ")))
            } else {
                Outcome::Fail(format!(
                    "the tray menu lacks {} (see {file})",
                    missing
                        .iter()
                        .map(|m| format!("\"{m}\""))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            };
        }
        let right = self.work_area.map_or(STAND_W as i32, |(x, _, w, _)| x + w);
        if let Err(e) = tr::poke(&conn, &it, "Activate", (right - 16, 16)) {
            return Outcome::Fail(format!("{}: {e}", it.describe()));
        }
        self.drv
            .log(format!("tray: activated {} (a left click)", it.describe()));
        std::thread::sleep(settle);
        Outcome::Pass(format!("activated {} ({file})", it.describe()))
    }

    /// `called`: a blocked call with every word of `contains` (or none, with
    /// `gone`) in the stand's journal of blocked calls; with `after_lock`,
    /// made after that lock was released.
    fn called(
        &mut self,
        s: &Step,
        contains: &[String],
        gone: bool,
        after_lock: Option<&str>,
    ) -> Outcome {
        let Some(log) = self.blocked_log.clone() else {
            return Outcome::Fail("no stand: blocked calls exist only there".into());
        };
        let t0 = self.started_epoch;
        let rel = |t: Option<f64>| {
            t.map(|t| format!("+{:.1} s", t - t0))
                .unwrap_or_else(|| "at an unknown time".into())
        };
        let start = Instant::now();
        loop {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            let found = crate::stand_system::calls_with(&text, contains);
            let all = text.lines().filter(|l| !l.trim().is_empty()).count();
            if gone {
                return if found.is_empty() {
                    Outcome::Pass(format!("none of the {all} blocked call(s) has it"))
                } else {
                    Outcome::Fail(format!(
                        "called: {}",
                        found
                            .iter()
                            .map(|(t, l)| format!("{} {}", rel(*t), short(l, 160)))
                            .collect::<Vec<_>>()
                            .join("; ")
                    ))
                };
            }
            if let Some((t, line)) = found.first() {
                let what = format!("{} {}", rel(*t), short(line, 200));
                let Some(path) = after_lock else {
                    return Outcome::Pass(what);
                };
                let released = self
                    .lock_releases
                    .as_ref()
                    .and_then(|m| m.lock().ok().and_then(|m| m.get(path).copied()));
                return match (released, t) {
                    (None, _) => Outcome::Fail(format!(
                        "{what} — while {path} was still held (not released yet)"
                    )),
                    (Some(_), None) => {
                        Outcome::Fail(format!("{what} — the call has no time to compare"))
                    }
                    (Some(r), Some(t)) if *t + 0.05 < r => Outcome::Fail(format!(
                        "{what} — before {path} was released ({})",
                        rel(Some(r))
                    )),
                    (Some(r), Some(_)) => Outcome::Pass(format!(
                        "{what} — after {path} was released ({})",
                        rel(Some(r))
                    )),
                };
            }
            if start.elapsed() >= s.timeout {
                return Outcome::Fail(format!(
                    "no blocked call with \"{}\" in {:.0} s ({all} call(s) in all{})",
                    contains.join("\" + \""),
                    s.timeout.as_secs_f64(),
                    if all == 0 {
                        String::new()
                    } else {
                        format!(": {}", short(text.lines().last().unwrap_or_default(), 160))
                    }
                ));
            }
            // A call the window makes while it waits is still seen by the
            // password door (written into the actions list).
            let _ = self.password_prompt();
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// The stand's screen read with tesseract (see `sc::parse_ocr_tsv`). The
    /// picture is enlarged three times and made grey: light text on the
    /// dark theme reads best inverted (the button labels on a tinted
    /// background were missed at 2× without the raised contrast). Languages: English and the window's own
    /// (`sc::ocr_languages`); `BRIGHELLA_TESSDATA_DIR` or
    /// `~/.cache/<app id>/tessdata` (a Russian model fetched by hand) wins over
    /// the system models.
    ///
    /// `attempt` picks the enlargement: tesseract is deterministic, so on an
    /// unchanged screen a missed line stays missed however often it is read
    /// again (measured: «Размер» and «Aemeath» missed for the whole 20 s,
    /// read fine in the next run). Each further look of one step therefore
    /// reads at another scale, 3× → 2× → 4×.
    fn ocr_read(&self, attempt: usize) -> Result<Vec<sc::OcrLine>, String> {
        self.ocr_read_picture(attempt).map(|(lines, _)| lines)
    }

    /// `ocr_read`, with the picture read and the place of its top left
    /// corner in screen pixels (the stand: 0,0; live: the window's).
    #[allow(clippy::type_complexity)]
    fn ocr_read_picture(
        &self,
        attempt: usize,
    ) -> Result<(Vec<sc::OcrLine>, Option<(visual_compare::Rgba, (i32, i32))>), String> {
        let import = which("import").ok_or("no `import` (ImageMagick): nothing to read")?;
        let raw = self.out.join(".ocr-screen.png");
        // The stand: its whole screen. Live: only the picture of the
        // application's own window, and only while it is the active one (the
        // lines are moved to screen pixels by the window's place).
        let offset = match &self.display {
            Some(d) => {
                let st = Command::new(&import)
                    .args(["-display", d, "-window", "root"])
                    .arg(&raw)
                    .stderr(Stdio::null())
                    .status()
                    .map_err(|e| e.to_string())?;
                if !st.success() {
                    return Err(format!("`import` failed ({st})"));
                }
                (0, 0)
            }
            None if self.live => {
                let w = self.live_window_picture(&raw)?;
                (w.rect.0, w.rect.1)
            }
            None => return Err("OCR reads the stand's screen or, live, the app window".into()),
        };
        let lines = match self.ocr_lines_of(&raw, attempt, None) {
            Ok(l) => l,
            Err(e) => {
                let _ = std::fs::remove_file(&raw);
                return Err(e);
            }
        };
        let lines = lines
            .into_iter()
            .map(|mut l| {
                l.x += offset.0;
                l.y += offset.1;
                l
            })
            .collect();
        let picture = visual_compare::load(&raw).ok().map(|p| (p, offset));
        let _ = std::fs::remove_file(&raw);
        Ok((lines, picture))
    }

    /// The lines tesseract reads in the picture `raw` (kept), in the
    /// picture's own pixels: enlarged by the scale `attempt` picks (see
    /// [`Run::ocr_read`]) and read in four preparations, merged. `languages`
    /// (`"eng+rus"`) replaces English and the window's language.
    fn ocr_lines_of(
        &self,
        raw: &Path,
        attempt: usize,
        languages: Option<&str>,
    ) -> Result<Vec<sc::OcrLine>, String> {
        const SCALES: [f32; 3] = [3.0, 2.0, 4.0];
        let scale = SCALES[attempt % SCALES.len()];
        let resize = format!("{:.0}%", scale * 100.0);
        let magick = which("magick").ok_or("no `magick` (ImageMagick): nothing to read")?;
        let (tesseract, dir, own) = self.tesseract()?;
        let languages = languages.unwrap_or(&own);
        let prepared = self.out.join(".ocr-prepared.png");
        // Four reads, merged: the inverted grey picture with raised contrast
        // reads text on the plain background, a hard threshold reads the
        // captions over wallpaper previews (measured on the stand: each
        // missed lines the other read), the grey picture as it is reads dark
        // text on a light button (the waywallen «Apply»: both others turn it
        // into light text on black and lose it).
        // The fourth, a white top-hat (at the screen's own size, before the
        // enlargement): light text kept against whatever lies under it, the
        // page or a picture — a caption over a light preview and the pale
        // «Untitled» over the grey gradient of a card without a picture; the
        // three others missed both on the waywallen Discover grid (measured
        // 10.12.2026: 2 of 6 titles and 0 of 3 «Untitled» against 6 and 3, at
        // 2×, 3× and 4× alike).
        let mut lines: Vec<sc::OcrLine> = Vec::new();
        for (before, filter) in [
            (&[][..], &["-negate", "-level", "20%,80%"][..]),
            (&[][..], &["-threshold", "70%", "-negate"][..]),
            (&[][..], &["-level", "20%,80%"][..]),
            (
                &["-morphology", "TopHat", "Disk:4", "-level", "0%,15%"][..],
                &["-negate"][..],
            ),
        ] {
            let st = Command::new(&magick)
                .arg(raw)
                .args(["-colorspace", "Gray"])
                .args(before)
                .args(["-resize", &resize])
                .args(filter)
                .arg(&prepared)
                .status()
                .map_err(|e| e.to_string())?;
            if !st.success() {
                return Err(format!("`magick` failed ({st})"));
            }
            let mut cmd = Command::new(&tesseract);
            cmd.arg(&prepared).arg("-");
            if let Some(dir) = &dir {
                cmd.arg("--tessdata-dir").arg(dir);
            }
            let o = cmd
                .args(["-l", languages])
                .args(["--psm", "11", "-c", "tessedit_create_tsv=1"])
                .stderr(Stdio::null())
                .output()
                .map_err(|e| e.to_string())?;
            let _ = std::fs::remove_file(&prepared);
            if !o.status.success() {
                return Err(format!("`tesseract` failed ({})", o.status));
            }
            for l in sc::parse_ocr_tsv(&String::from_utf8_lossy(&o.stdout), scale) {
                if !lines.iter().any(|m| m.text == l.text) {
                    lines.push(l);
                }
            }
        }
        Ok(lines)
    }

    /// tesseract, its model folder (`None`: the system one) and the
    /// languages to read in (the window's language and English).
    fn tesseract(&self) -> Result<(PathBuf, Option<PathBuf>, String), String> {
        let tesseract = which("tesseract").ok_or("no `tesseract`: OCR steps cannot run")?;
        let home = std::env::var("HOME").unwrap_or_default();
        // The application's own folder of models (a model the system package
        // lacks) — unless the window's model is not there and the system has
        // it: one tesseract call reads from one folder only, and the German
        // window read its words with English alone while the system had
        // `deu` and the folder only `eng` and `rus`.
        let own = sc::ocr_model(&self.language);
        let system = PathBuf::from("/usr/share/tessdata");
        let has = |d: &Path, m: &str| d.join(format!("{m}.traineddata")).exists();
        let dir = env_var("TESSDATA_DIR").map(PathBuf::from).or_else(|| {
            let p = Path::new(&home).join(format!(".cache/{}/tessdata", app().id()));
            let usable = has(&p, "eng");
            let lacks_own =
                !own.is_empty() && !has(&p, own) && has(&system, own) && has(&system, "eng");
            (usable && !lacks_own).then_some(p)
        });
        let installed = tesseract_models(dir.as_deref());
        let languages = sc::ocr_languages(&self.language, &installed);
        Ok((tesseract, dir, languages))
    }

    /// The text of a small picture (one element's rectangle) read with
    /// tesseract as a block of lines, once per preparation of the picture
    /// (see `ocr_read`: inverted grey, a hard threshold, plain grey), each
    /// read with its lines joined by a space.
    fn ocr_picture(
        &self,
        pic: &visual_compare::Rgba,
        slug: &str,
        expected: &str,
    ) -> Result<Vec<String>, String> {
        let magick = which("magick").ok_or("no `magick` (ImageMagick): nothing to read")?;
        let (tesseract, dir, languages) = self.tesseract()?;
        // The text looked for tells its script: a Latin name read with the
        // window's own model as well comes out in its letters ("SteamOS"
        // read «Зеато$» by rus+eng); English alone reads it.
        // A Latin-script window's own model reads them as well, accents and
        // all («Configurações»): it stays.
        let own_latin = sc::latin_script_model(sc::ocr_model(&self.language));
        let languages = if sc::latin_only(expected) && !own_latin {
            "eng".to_string()
        } else {
            languages
        };
        // A name of two scripts is read once more by each model alone
        // ([`sc::mixed_script`]): with both, tesseract reads the other
        // script's word in the letters of one («Обои НО» for «Обои HD»,
        // «GTK-Ttemmn» for «GTK-теми») whichever comes first; English alone
        // reads the Latin word, the window's model alone its own. The reads
        // are judged word by word.
        let mut orders = vec![languages.clone()];
        if sc::mixed_script(expected) {
            if let Some((own, rest)) = languages.split_once('+') {
                if own != "eng" && rest.split('+').any(|l| l == "eng") {
                    orders.push(own.to_string());
                    orders.push("eng".to_string());
                }
            }
        }
        let raw = self.out.join(format!(".{slug}-ocr.png"));
        let prepared = self.out.join(format!(".{slug}-ocr-prepared.png"));
        visual_compare::save(pic, &raw)?;
        let mut reads = Vec::new();
        // tesseract may read a crop as garbage at one size and right at the
        // next ("Steam Machine" → "N CEINRLYEEGE" at 400%, whole at 300% and
        // 500%): another size is tried while no read is the whole name. A
        // text really cut is cut at every size.
        for scale in sc::ocr_scales(pic.height as i32) {
            if reads
                .iter()
                .any(|r: &String| sc::judge_reading(expected, r) == sc::Reading::Whole)
                || (orders.len() > 1 && sc::whole_by_words(expected, &reads))
            {
                break;
            }
            for filter in [
                &["-negate", "-level", "20%,80%"][..],
                &["-threshold", "70%", "-negate"][..],
                &["-level", "20%,80%"][..],
            ] {
                // Larger, with a margin of the corner colour: tesseract reads
                // small interface text poorly and wants room around it.
                let st = Command::new(&magick)
                    .arg(&raw)
                    .args(["-colorspace", "Gray", "-resize", scale])
                    .args(filter)
                    .args(["-bordercolor", "%[pixel:p{0,0}]", "-border", "24"])
                    .arg(&prepared)
                    .status()
                    .map_err(|e| e.to_string())?;
                if !st.success() {
                    let _ = std::fs::remove_file(&raw);
                    return Err(format!("`magick` failed ({st})"));
                }
                for languages in &orders {
                    let mut cmd = Command::new(&tesseract);
                    cmd.arg(&prepared).arg("-");
                    if let Some(dir) = &dir {
                        cmd.arg("--tessdata-dir").arg(dir);
                    }
                    let o = cmd
                        .args(["-l", languages, "--psm", "6"])
                        .stderr(Stdio::null())
                        .output()
                        .map_err(|e| e.to_string())?;
                    if o.status.success() {
                        let text = String::from_utf8_lossy(&o.stdout);
                        reads.push(text.split_whitespace().collect::<Vec<_>>().join(" "));
                    }
                }
                let _ = std::fs::remove_file(&prepared);
            }
        }
        let _ = std::fs::remove_file(&raw);
        Ok(reads)
    }

    /// A `full_text` step: every element `target` selects is brought wholly
    /// into view (a card below the fold is scrolled to, as a press does —
    /// each of the names in turn), cropped from the stand's screen by its
    /// rectangle and read; the reads are judged by [`sc::judge_reading`],
    /// again within the timeout while the page is still being laid out. With
    /// `tooltip`, an element still cut at the end is hovered: a tool tip with
    /// its whole name lets it pass. The pictures of the cut ones are kept.
    fn full_text(&mut self, s: &Step, target: &Target, min: usize, tooltip: bool) -> Outcome {
        // The window's own words read with another language's model would
        // be "cut" everywhere (or whole by luck): no verdict without its model.
        if let Ok((_, dir, _)) = self.tesseract() {
            if let Some(model) =
                sc::ocr_model_missing(&self.language, &tesseract_models(dir.as_deref()))
            {
                return Outcome::Skipped(format!(
                    "no tesseract model \"{model}\" for the window language {}: install it (tesseract-data-{model})",
                    self.language
                ));
            }
        }
        let slug = sc::file_slug(self.step_no, &s.label);
        let t0 = Instant::now();
        loop {
            let last = t0.elapsed() >= s.timeout;
            let (whole, cut, missing) = match self.read_targets(target, &slug) {
                Ok(r) => r,
                Err(e) => return Outcome::Fail(e),
            };
            let seen = whole.len() + cut.len();
            let short = seen < min || !missing.is_empty();
            if !short && cut.is_empty() {
                return Outcome::Pass(format!("{seen} whole on screen: {}", whole.join(", ")));
            }
            if !last {
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            if short {
                return Outcome::Fail(format!(
                    "{seen} on screen, at least {min} wanted{}: {}",
                    if missing.is_empty() {
                        String::new()
                    } else {
                        format!(" (none of \"{}\")", missing.join("\", \""))
                    },
                    target.describe()
                ));
            }
            let mut bad = Vec::new();
            let mut helped = Vec::new();
            for (k, (node, said, pic)) in cut.iter().enumerate() {
                let f = self.keep(&slug, &format!("cut-{k}"), pic);
                self.drv.log(format!("{}: {said}; {f}", node.short()));
                let verdict = if tooltip {
                    match self.tooltip_of(node) {
                        Ok(true) => {
                            helped.push(format!(
                                "\"{}\" ({said}; the tool tip says it whole)",
                                node.name
                            ));
                            continue;
                        }
                        Ok(false) => format!("{said}, and no tool tip with the whole name"),
                        Err(e) => format!("{said}; the tool tip not checked: {e}"),
                    }
                } else {
                    said.clone()
                };
                bad.push(format!("\"{}\": {verdict}; see {f}", node.name));
            }
            return if bad.is_empty() {
                Outcome::Pass(format!(
                    "{} whole on screen ({}); cut, with a tool tip: {}",
                    whole.len(),
                    whole.join(", "),
                    helped.join(", ")
                ))
            } else {
                Outcome::Fail(format!(
                    "{} of {seen} not whole on screen: {}",
                    bad.len(),
                    bad.join("; ")
                ))
            };
        }
    }

    /// One look of `full_text`: the elements `target` selects, each of its
    /// names first waited for and scrolled to; every match brought wholly
    /// into view, then read. Returns the whole ones (described), the cut
    /// ones (what was read, the picture) and the names not found at all.
    #[allow(clippy::type_complexity)]
    fn read_targets(
        &mut self,
        target: &Target,
        slug: &str,
    ) -> Result<
        (
            Vec<String>,
            Vec<(Node, String, visual_compare::Rgba)>,
            Vec<String>,
        ),
        String,
    > {
        let tmp = self.out.join(format!("{slug}-screen.png"));
        let parts: Vec<Target> = if target.name.len() > 1 {
            target
                .name
                .iter()
                .map(|n| Target {
                    name: vec![n.clone()],
                    ..target.clone()
                })
                .collect()
        } else {
            vec![target.clone()]
        };
        let (mut whole, mut cut) = (Vec::new(), Vec::new());
        // Read once each, by the element itself: scrolling moves rectangles.
        let mut done: Vec<ObjRef> = Vec::new();
        let mut places: Vec<(String, (i32, i32, i32, i32))> = Vec::new();
        let mut seen = vec![false; parts.len()];
        // Scrolling to one name may bring another's card into view (its
        // first match was the large title above the grid): look again
        // while a pass finds something new.
        for _pass in 0..3 {
            let before = done.len();
            for (i, part) in parts.iter().enumerate() {
                if !matches!(
                    self.wait_for(part, false, Duration::from_secs(3)),
                    Ok(Some(_))
                ) {
                    continue;
                }
                seen[i] = true;
                for (node, ctx) in self.s.find(part) {
                    let Some(obj) = node.obj.clone() else {
                        continue;
                    };
                    if done.contains(&obj) {
                        continue;
                    }
                    let node = self.wholly_in_view(part, node, &ctx);
                    self.keep_desktop_below();
                    let Some((x, y, w, h)) = self.s.at.extents(&node) else {
                        continue;
                    };
                    // The same element may come back under another reference
                    // in a later pass: its name and place tell it too.
                    if w <= 0 || h <= 0 || places.contains(&(node.name.clone(), (x, y, w, h))) {
                        continue;
                    }
                    places.push((node.name.clone(), (x, y, w, h)));
                    done.push(obj);
                    let screen = self.capture_screen(&tmp)?;
                    // Two pixels around: the antialiased edges of the letters.
                    let r = visual_compare::Rect {
                        x: x as i64 - 2,
                        y: y as i64 - 2,
                        w: w as i64 + 4,
                        h: h as i64 + 4,
                    };
                    let pic = visual_compare::crop(&screen, r)
                        .map_err(|e| format!("{}: {e}", node.short()))?;
                    let reads =
                        self.ocr_picture(&pic, &format!("{slug}-{}", done.len()), &node.name)?;
                    let judged: Vec<sc::Reading> = reads
                        .iter()
                        .map(|r| sc::judge_reading(&node.name, r))
                        .collect();
                    if judged.contains(&sc::Reading::Whole)
                        || (sc::mixed_script(&node.name) && sc::whole_by_words(&node.name, &reads))
                    {
                        whole.push(format!("\"{}\" {w}x{h}", node.name));
                        continue;
                    }
                    let said = match judged.iter().position(|j| *j == sc::Reading::Cut) {
                        Some(i) => format!("cut: reads \"{}\"", reads[i]),
                        None => format!(
                            "not read: {}",
                            reads
                                .iter()
                                .map(|r| format!("\"{r}\""))
                                .collect::<Vec<_>>()
                                .join(" / ")
                        ),
                    };
                    cut.push((node.clone(), format!("{said} in {w}x{h} at {x},{y}"), pic));
                }
            }
            if done.len() == before {
                break;
            }
        }
        let missing = parts
            .iter()
            .zip(&seen)
            .filter(|(_, s)| !**s)
            .map(|(p, _)| p.name.first().cloned().unwrap_or_else(|| p.describe()))
            .collect();
        let _ = std::fs::remove_file(&tmp);
        Ok((whole, cut, missing))
    }

    /// Hovers the middle of `node` on the stand and waits up to 3 s for a
    /// tool tip whose name is the node's own; the pointer is then moved to
    /// the screen's corner.
    fn tooltip_of(&mut self, node: &Node) -> Result<bool, String> {
        let d = self.display.clone().ok_or("the stand only")?;
        let xdotool = which("xdotool").ok_or("no xdotool: the robot cannot hover")?;
        let (x, y, w, h) = self.s.at.extents(node).ok_or("no rectangle")?;
        let hover = |px: i32, py: i32| {
            Command::new(&xdotool)
                .args(["mousemove", &px.to_string(), &py.to_string()])
                .env("DISPLAY", &d)
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        // From outside first: a hover handler wants the pointer to come in.
        if !hover(0, 0) || !hover(x + w / 2, y + h / 2) {
            return Err("xdotool mousemove failed".into());
        }
        let tip = Target {
            name: vec![node.name.clone()],
            role: vec!["tool tip".into()],
            window: WindowSel::Any,
            ..Default::default()
        };
        let t0 = Instant::now();
        let mut seen = false;
        while t0.elapsed() < Duration::from_secs(3) {
            if !self.s.find(&tip).is_empty() {
                seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        self.drv.log(format!(
            "stand: hover {},{} over {}: {}",
            x + w / 2,
            y + h / 2,
            node.short(),
            if seen {
                "the tool tip with its name"
            } else {
                "no such tool tip"
            }
        ));
        hover(0, 0);
        Ok(seen)
    }

    /// A step with `ocr = true`: the same verbs, but the target is a line of
    /// text on the screen, not an element of the tree.
    fn ocr_step(&mut self, s: &Step, settle: Duration) -> Outcome {
        let t0 = Instant::now();
        // Every look is a full-screen read (about half a second): no need to
        // poll faster.
        let pause = Duration::from_millis(700);
        match &s.action {
            Action::Scroll {
                target,
                notches,
                until,
            } => {
                let mut attempt = 0;
                let found = loop {
                    let lines = match self.ocr_read(attempt) {
                        Ok(l) => l,
                        Err(e) => return Outcome::Fail(e),
                    };
                    if let Some(l) = lines
                        .into_iter()
                        .filter(|l| l.conf >= sc::OCR_MIN_CONF)
                        .find(|l| sc::ocr_line_matches(l, target))
                    {
                        break l;
                    }
                    if t0.elapsed() >= s.timeout {
                        return Outcome::Fail(format!(
                            "not on screen in {:.0} s: {} (OCR)",
                            s.timeout.as_secs_f64(),
                            target.describe()
                        ));
                    }
                    attempt += 1;
                    std::thread::sleep(pause);
                };
                let what = format!("\"{}\" (OCR)", found.text);
                let Some(until) = until else {
                    return self.scroll_at(what, found.center(), *notches, settle);
                };
                // The anchor may scroll away: the wheel keeps turning at the
                // point where it was read, which stays inside the same area.
                let at = found.center();
                let mut rounds = 0u32;
                loop {
                    let lines = match self.ocr_read(attempt) {
                        Ok(l) => l,
                        Err(e) => return Outcome::Fail(e),
                    };
                    attempt += 1;
                    if let Some(l) = lines
                        .into_iter()
                        .filter(|l| l.conf >= sc::OCR_MIN_CONF)
                        .find(|l| sc::ocr_line_matches(l, until))
                    {
                        return Outcome::Pass(format!(
                            "{what}: {} round(s) of {} notch(es) {}, then \"{}\" at {},{} (OCR)",
                            rounds,
                            notches.unsigned_abs(),
                            if *notches > 0 { "down" } else { "up" },
                            l.text,
                            l.x,
                            l.y
                        ));
                    }
                    if t0.elapsed() >= s.timeout {
                        return Outcome::Fail(format!(
                            "{what}: {} round(s) of {} notch(es), and still not on screen in {:.0} s: {} (OCR)",
                            rounds,
                            notches.unsigned_abs(),
                            s.timeout.as_secs_f64(),
                            until.describe()
                        ));
                    }
                    if let Outcome::Fail(e) = self.scroll_at(what.clone(), at, *notches, settle) {
                        return Outcome::Fail(e);
                    }
                    rounds += 1;
                }
            }
            Action::ClickAt {
                point: ClickPoint::Text { target, dx, dy },
                ..
            } => {
                let mut attempt = 0;
                let found = loop {
                    let lines = match self.ocr_read(attempt) {
                        Ok(l) => l,
                        Err(e) => return Outcome::Fail(e),
                    };
                    if let Some(l) = lines
                        .into_iter()
                        .filter(|l| l.conf >= sc::OCR_MIN_CONF)
                        .find(|l| sc::ocr_line_matches(l, target))
                    {
                        break l;
                    }
                    if t0.elapsed() >= s.timeout {
                        return Outcome::Fail(format!(
                            "not on screen in {:.0} s: {} (OCR)",
                            s.timeout.as_secs_f64(),
                            target.describe()
                        ));
                    }
                    attempt += 1;
                    std::thread::sleep(pause);
                };
                let (cx, cy) = found.center();
                let (x, y) = (cx + dx, cy + dy);
                let at = format!(
                    "{x},{y}: {dx:+},{dy:+} from \"{}\" at {},{} (OCR, {:.0} %)",
                    found.text, found.x, found.y, found.conf
                );
                let res = self.s.at.click(x, y);
                self.drv.log(format!("click {at}: {res:?}"));
                match res {
                    Ok(()) => {
                        std::thread::sleep(settle);
                        Outcome::Pass(format!("clicked {at}"))
                    }
                    Err(e) => Outcome::Fail(e),
                }
            }
            Action::Press(t)
            | Action::Wait { target: t, .. }
            | Action::Assert { target: t, .. } => {
                let gone = matches!(
                    s.action,
                    Action::Wait { gone: true, .. } | Action::Assert { gone: true, .. }
                );
                // Unlike the tree, a read can miss a line that IS on screen
                // (measured: «Размер» read in one run, missed in the next on
                // the same picture), so an assert looks again up to its
                // whole timeout too.
                let timeout = s.timeout;
                let mut attempt = 0;
                loop {
                    if let Some(p) = self.password_prompt() {
                        return Outcome::Password(p);
                    }
                    self.keep_desktop_below();
                    let lines = match self.ocr_read(attempt) {
                        Ok(l) => l,
                        Err(e) => return Outcome::Fail(e),
                    };
                    let hit = lines
                        .iter()
                        .filter(|l| l.conf >= sc::OCR_MIN_CONF)
                        .find(|l| sc::ocr_line_matches(l, t))
                        .cloned();
                    match (hit, gone) {
                        (None, true) => return Outcome::Pass("not on screen (OCR)".into()),
                        (Some(l), false) => {
                            let at = format!(
                                "\"{}\" at {},{} {}x{} (OCR, {:.0} %)",
                                l.text, l.x, l.y, l.w, l.h, l.conf
                            );
                            if !matches!(s.action, Action::Press(_)) {
                                return Outcome::Pass(at);
                            }
                            if let Err(e) = action_allowed(
                                "push button",
                                &l.text,
                                "",
                                Intent::Action,
                                "Press",
                                &self.drv.policy,
                            ) {
                                self.drv.log(format!("click {at}: REFUSED: {e}"));
                                return Outcome::Fail(format!("{at}: {e}"));
                            }
                            let (x, y) = l.center();
                            if self.live {
                                if let Err(e) = sc::live_ocr_click_allowed(&self.drv.policy, &l)
                                    .and_then(|()| self.live_guard((x, y)))
                                {
                                    self.drv.log(format!("click {at}: REFUSED: {e}"));
                                    return Outcome::Fail(format!("{at}: {e}"));
                                }
                            }
                            let res = self.s.at.click(x, y);
                            self.drv.log(format!("click {at}: {res:?}"));
                            return match res {
                                Ok(()) => {
                                    std::thread::sleep(settle);
                                    Outcome::Pass(format!("clicked {at}"))
                                }
                                Err(e) => Outcome::Fail(e),
                            };
                        }
                        (Some(l), true) if t0.elapsed() >= timeout => {
                            return Outcome::Fail(format!(
                                "still on screen: \"{}\" at {},{} (OCR)",
                                l.text, l.x, l.y
                            ))
                        }
                        (None, false) if t0.elapsed() >= timeout => {
                            let seen: Vec<String> = lines
                                .iter()
                                .filter(|l| l.conf >= sc::OCR_MIN_CONF)
                                .map(|l| l.text.clone())
                                .collect();
                            let file = format!("{}-ocr.txt", sc::file_slug(self.step_no, &s.label));
                            let _ = std::fs::write(self.out.join(&file), seen.join("\n"));
                            return Outcome::Fail(format!(
                                "not on screen in {:.0} s: {} (OCR; what it read: {file})",
                                timeout.as_secs_f64(),
                                t.describe()
                            ));
                        }
                        _ => {
                            attempt += 1;
                            std::thread::sleep(pause);
                        }
                    }
                }
            }
            Action::Untranslated { allow, .. } => {
                if !sc::language_needs_translation(&self.language) {
                    return Outcome::Pass(format!(
                        "the interface language is \"{}\": nothing to translate",
                        self.language
                    ));
                }
                let allow = match self.english_allow(allow) {
                    Ok(a) => a,
                    Err(e) => return Outcome::Fail(e),
                };
                loop {
                    self.keep_desktop_below();
                    // Always the calibrated 3×: other scales read more
                    // garbage, and garbage looks like untranslated English.
                    let lines = match self.ocr_read(0) {
                        Ok(l) => l,
                        Err(e) => return Outcome::Fail(e),
                    };
                    let found = sc::find_untranslated_ocr(&lines, &allow);
                    if found.is_empty() {
                        return Outcome::Pass(format!(
                            "no untranslated English among {} lines read off the screen (OCR, language {})",
                            lines.len(),
                            self.language
                        ));
                    }
                    if t0.elapsed() >= s.timeout {
                        let mut list = String::new();
                        for (l, reason) in &found {
                            let _ = writeln!(
                                list,
                                "  \"{}\" — on screen at {},{} {}x{} (OCR, {:.0} %; {reason})",
                                l.text, l.x, l.y, l.w, l.h, l.conf
                            );
                        }
                        let file =
                            format!("{}-untranslated.txt", sc::file_slug(self.step_no, &s.label));
                        let _ = std::fs::write(self.out.join(&file), &list);
                        return Outcome::Fail(format!(
                            "{} line(s) look like untranslated English (OCR, language {}, see {file}):\n{}",
                            found.len(),
                            self.language,
                            list.trim_end()
                        ));
                    }
                    std::thread::sleep(pause);
                }
            }
            Action::NoText {
                target,
                notches,
                max_rounds,
            } => self.no_text(s, target, *notches, *max_rounds, settle),
            _ => Outcome::Fail("internal: ocr on a step that does not take it".into()),
        }
    }

    /// The wheel at a point (positive notches: down), then the step's pause.
    /// `no_text`: every screen of the list read at every OCR scale; any line
    /// that reads like the target fails the step (its screen is kept as
    /// `NN-<step>-found.png`). A miss of tesseract is a false pass here, so
    /// unlike `assert gone` one look is not enough: all three scales, the
    /// low-confidence lines too, a misread letter forgiven
    /// (`sc::ocr_line_resembles`). With `notches` the wheel then turns over
    /// the middle of the main window, and the next screen is read, until
    /// the screen no longer changes — the end of the list.
    fn no_text(
        &mut self,
        s: &Step,
        target: &Target,
        notches: Option<i32>,
        max_rounds: u32,
        settle: Duration,
    ) -> Outcome {
        let slug = sc::file_slug(self.step_no, &s.label);
        let mut read_lines = 0usize;
        let mut screens = 0u32;
        let mut last_picture: Option<Vec<u8>> = None;
        let at = match notches {
            None => None,
            Some(_) => match self.main_window_point() {
                Some(p) => Some(p),
                None => return Outcome::Fail("no main window to turn the wheel over".into()),
            },
        };
        loop {
            if let Some(p) = self.password_prompt() {
                return Outcome::Password(p);
            }
            self.keep_desktop_below();
            screens += 1;
            for attempt in 0..3 {
                let lines = match self.ocr_read(attempt) {
                    Ok(l) => l,
                    Err(e) => return Outcome::Fail(e),
                };
                read_lines += lines.len();
                if let Some(l) = lines.iter().find(|l| sc::ocr_line_resembles(l, target)) {
                    let shot = self.shot(&format!("{slug}-found"));
                    return Outcome::Fail(format!(
                        "on screen {screens}: \"{}\" at {},{} {}x{} (OCR, {:.0} %) reads like {}; {shot}",
                        l.text,
                        l.x,
                        l.y,
                        l.w,
                        l.h,
                        l.conf,
                        target.describe()
                    ));
                }
            }
            let (Some(k), Some(at)) = (notches, at) else {
                return Outcome::Pass(format!(
                    "not on screen: {} lines read at three scales (OCR)",
                    read_lines
                ));
            };
            let picture = self.screen_bytes();
            if picture.is_some() && picture == last_picture {
                return Outcome::Pass(format!(
                    "not in the list: {screens} screen(s) to its end, {read_lines} lines read at three scales (OCR)"
                ));
            }
            if screens >= max_rounds {
                return Outcome::Pass(format!(
                    "not in the first {screens} screen(s) (max_rounds; the end of the list was not reached), {read_lines} lines read (OCR)"
                ));
            }
            last_picture = picture;
            if let Outcome::Fail(e) = self.scroll_at("the list".into(), at, k, settle) {
                return Outcome::Fail(e);
            }
        }
    }

    /// Live: the app window made the active one (`ensure_active`: activated
    /// and checked), then the picture of THAT window only into `file`. Another
    /// program in front that does not give way stops the step.
    fn live_window_picture(&self, file: &Path) -> Result<sc::XWin, String> {
        let import = which("import").ok_or("no `import` (ImageMagick): nothing to read")?;
        self.s.ensure_active()?;
        let w = self
            .s
            .live_active_xwin()
            .ok_or("live: the active window cannot be found (xdotool)")?;
        let middle = (w.rect.0 + w.rect.2 / 2, w.rect.1 + w.rect.3 / 2);
        sc::live_point_allowed(Some(&w), middle)?;
        let st = Command::new(&import)
            .args(["-window", &w.id])
            .arg(file)
            .stderr(Stdio::null())
            .status()
            .map_err(|e| e.to_string())?;
        if !st.success() {
            return Err(format!("`import -window {}` failed ({st})", w.id));
        }
        Ok(w)
    }

    /// Live: a click at `point` only while an app window is the active one
    /// (activated and checked) and the point lies inside it.
    fn live_guard(&self, point: (i32, i32)) -> Result<(), String> {
        if !self.live {
            return Ok(());
        }
        self.s.ensure_active()?;
        sc::live_point_allowed(self.s.live_active_xwin().as_ref(), point)
    }

    /// A point two thirds down the middle of the main window: where the
    /// wheel scrolls its content (`wheel search` uses the same point).
    fn main_window_point(&self) -> Option<(i32, i32)> {
        self.s.windows().iter().filter(|w| w.main).find_map(|w| {
            self.s
                .at
                .extents(&Node {
                    obj: Some(w.obj.clone()),
                    ..Default::default()
                })
                .map(|(wx, wy, ww, wh)| (wx + ww / 2, wy + wh * 2 / 3))
        })
    }

    /// The stand's whole screen as raw pixels (to tell whether a scroll
    /// moved anything); `None` off the stand or without ImageMagick.
    fn screen_bytes(&self) -> Option<Vec<u8>> {
        let import = which("import")?;
        let mut cmd = Command::new(&import);
        match &self.display {
            Some(d) => cmd.args(["-display", d, "-window", "root"]),
            None if self.live => {
                self.s.ensure_active().ok()?;
                let w = self.s.live_active_xwin()?;
                sc::live_point_allowed(
                    Some(&w),
                    (w.rect.0 + w.rect.2 / 2, w.rect.1 + w.rect.3 / 2),
                )
                .ok()?;
                cmd.args(["-window", &w.id])
            }
            None => return None,
        };
        let o = cmd
            .args(["-depth", "8", "rgb:-"])
            .stderr(Stdio::null())
            .output()
            .ok()?;
        (o.status.success() && !o.stdout.is_empty()).then_some(o.stdout)
    }

    fn scroll_at(
        &mut self,
        what: String,
        at: (i32, i32),
        notches: i32,
        settle: Duration,
    ) -> Outcome {
        let res = self.wheel_at(at, notches < 0, notches.unsigned_abs());
        self.drv
            .log(format!("wheel over {what} at {},{}: {res:?}", at.0, at.1));
        match res {
            Ok(how) => {
                std::thread::sleep(settle);
                Outcome::Pass(format!("{what}: {how}"))
            }
            Err(e) => Outcome::Fail(e),
        }
    }

    /// The strings that may stay English: the step's own and the shared file
    /// next to the scenario.
    fn english_allow(&self, extra: &[String]) -> Result<sc::EnglishAllow, String> {
        let mut allow = sc::EnglishAllow::new(extra.iter().cloned());
        let shared = self
            .scenario
            .parent()
            .map(|d| d.join(sc::ENGLISH_ALLOW_FILE));
        if let Some(p) = shared.filter(|p| p.exists()) {
            let t = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            allow.extend(&sc::EnglishAllow::parse_file(&t));
        }
        Ok(allow)
    }

    /// An `untranslated` step: the visible text of the window(s) holds no
    /// English nobody translated. Looks again every second until the page is
    /// clean or the step's timeout runs out (plugin labels come with a
    /// catalog a moment after the page), then lists what stayed English —
    /// the string, the role, the path in the tree — in the report and in
    /// `NN-untranslated.txt`; the step's screenshot shows the page.
    /// `do = "journal"`: the text of every text area of the window, judged by
    /// the application's journal lint ([`crate::app::App::lint_journal`]) in the window's language. The text is read
    /// until it holds still (two looks a second apart, within the step's
    /// timeout); each area goes into `NN-<step>-journal-K.txt`.
    fn journal(&mut self, s: &Step, window: WindowSel) -> Outcome {
        let t0 = Instant::now();
        let mut texts = journal_texts(self.s, window);
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let again = journal_texts(self.s, window);
            let still = again == texts;
            texts = again;
            if still || t0.elapsed() >= s.timeout {
                break;
            }
        }
        if texts.is_empty() {
            return Outcome::Fail("no text area with text on screen".to_string());
        }
        let mut findings: Vec<String> = Vec::new();
        let mut files = Vec::new();
        for (k, (where_, text)) in texts.iter().enumerate() {
            let file = format!(
                "{}-journal-{}.txt",
                sc::file_slug(self.step_no, &s.label),
                k + 1
            );
            let _ = std::fs::write(self.out.join(&file), text);
            files.push(format!("{file} ({where_}, {} lines)", text.lines().count()));
            for f in app().lint_journal(&self.language, text) {
                findings.push(format!("{file}: {f}"));
            }
        }
        if findings.is_empty() {
            Outcome::Pass(format!(
                "{} text area(s) read well (language {}): {}",
                texts.len(),
                self.language,
                files.join("; ")
            ))
        } else {
            Outcome::Fail(format!(
                "{} finding(s) in the journal (language {}; {}):\n{}",
                findings.len(),
                self.language,
                files.join("; "),
                findings.join("\n")
            ))
        }
    }

    /// The main window for the card checks: every element of the page,
    /// scrolled out parts too, with its depth and rectangle.
    fn laid(&self) -> Vec<sc::Laid> {
        self.s
            .at
            .walk(&self.s.main(), true)
            .iter()
            .map(|n| sc::Laid {
                depth: n.depth,
                role: n.role.clone(),
                name: n.name.clone(),
                rect: self.s.at.extents(n),
                visible: n.has(STATE_VISIBLE),
                showing: n.has(STATE_SHOWING),
            })
            .collect()
    }

    /// `no_overlap`: the cards and their parts do not run into each other
    /// (`sc::check_no_overlap`, the whole page — geometry, scrolled out cards
    /// too), looked at again within the step's timeout while a grid still
    /// lays itself out. With `ink`, then once the screen is read
    /// (`sc::check_ink`) over the cards wholly in view; the lines read and
    /// the cards they were held against go to `NN-<step>-ink.txt`.
    fn no_overlap(
        &mut self,
        s: &Step,
        target: &Target,
        inner: Option<&Target>,
        slack: i32,
        ink: bool,
    ) -> Outcome {
        let t0 = Instant::now();
        let (judged, parts, mut bad, nodes, laid) = loop {
            let nodes = self.s.at.walk(&self.s.main(), true);
            let laid: Vec<sc::Laid> = nodes
                .iter()
                .map(|n| sc::Laid {
                    depth: n.depth,
                    role: n.role.clone(),
                    name: n.name.clone(),
                    rect: self.s.at.extents(n),
                    visible: n.has(STATE_VISIBLE),
                    showing: n.has(STATE_SHOWING),
                })
                .collect();
            let (judged, parts, bad) = sc::check_no_overlap(&laid, target, inner, slack);
            if (judged > 0 && bad.is_empty()) || t0.elapsed() >= s.timeout {
                break (judged, parts, bad, nodes, laid);
            }
            std::thread::sleep(Duration::from_secs(1));
        };
        if judged == 0 {
            return Outcome::Fail(format!("no {} on screen to judge", target.describe()));
        }
        let mut said = format!(
            "{judged} × {}, {parts} part(s): none runs into another",
            target.describe()
        );
        if ink {
            match self.ink(s, target, inner, &nodes, &laid) {
                Ok((lines, cards, file)) => {
                    let (read, more) = &lines;
                    bad.extend(more.iter().cloned());
                    said.push_str(&format!(
                        "; {read} line(s) of text read over {cards} card(s) in view stay in their elements ({file})"
                    ));
                }
                Err(e) => bad.push(format!("the screen not read: {e}")),
            }
        }
        if bad.is_empty() {
            Outcome::Pass(said)
        } else {
            Outcome::Fail(bad.join("; "))
        }
    }

    /// The `ink` half of `no_overlap`: the cards wholly in view, the screen
    /// read once (`ocr_read`), `sc::check_ink`. Returns (lines judged,
    /// complaints), the number of cards held against and the file written.
    #[allow(clippy::type_complexity)]
    fn ink(
        &mut self,
        s: &Step,
        target: &Target,
        inner: Option<&Target>,
        nodes: &[Node],
        laid: &[sc::Laid],
    ) -> Result<((usize, Vec<String>), usize, String), String> {
        let win = self
            .s
            .windows()
            .into_iter()
            .find(|w| w.main)
            .ok_or("no main window")?;
        let in_view = |me: &Self, nodes: &[Node], laid: &[sc::Laid]| -> Vec<sc::LaidCard> {
            sc::laid_cards(laid, target, inner)
                .into_iter()
                .filter(|c| {
                    me.s.placed(&nodes[c.index], &win)
                        .is_some_and(|p| p.visible)
                })
                .collect()
        };
        let mut cards = in_view(self, nodes, laid);
        if cards.is_empty() {
            // A page whose cards stand below the fold of a small window: the
            // first card is scrolled wholly into view, as `compare` does.
            let Some(first) = sc::laid_cards(laid, target, inner).into_iter().next() else {
                return Err("no card to read".into());
            };
            let one = Target {
                name: vec![first.name.clone()],
                ..target.clone()
            };
            self.wholly_in_view(&one, nodes[first.index].clone(), "");
            std::thread::sleep(Duration::from_secs(1));
            let nodes = self.s.at.walk(&self.s.main(), true);
            let laid: Vec<sc::Laid> = nodes
                .iter()
                .map(|n| sc::Laid {
                    depth: n.depth,
                    role: n.role.clone(),
                    name: n.name.clone(),
                    rect: self.s.at.extents(n),
                    visible: n.has(STATE_VISIBLE),
                    showing: n.has(STATE_SHOWING),
                })
                .collect();
            cards = in_view(self, &nodes, &laid);
        }
        if cards.is_empty() {
            return Err("no card wholly in view, even scrolled to".into());
        }
        // The page may change between the walk of the tree and the read of
        // the screen: a grid of previews still arriving shows the "⏳" of a
        // tile in the tree and the tile's picture on the screen, and a word
        // read in the picture is then taken for text drawn over the "⏳".
        // The tree is walked again after the read; the read counts only when
        // the cards in view held still across it (a few reads at most).
        let mut reads = 0;
        let (read, picture) = loop {
            self.keep_desktop_below();
            let got = self.ocr_read_picture(0)?;
            reads += 1;
            let nodes = self.s.at.walk(&self.s.main(), true);
            let laid: Vec<sc::Laid> = nodes
                .iter()
                .map(|n| sc::Laid {
                    depth: n.depth,
                    role: n.role.clone(),
                    name: n.name.clone(),
                    rect: self.s.at.extents(n),
                    visible: n.has(STATE_VISIBLE),
                    showing: n.has(STATE_SHOWING),
                })
                .collect();
            let after = in_view(self, &nodes, &laid);
            if sc::same_cards(&cards, &after) || after.is_empty() || reads >= INK_READS {
                break got;
            }
            self.drv.log(format!(
                "ink: the cards in view changed while the screen was read (read {reads}), read again"
            ));
            cards = after;
            std::thread::sleep(Duration::from_millis(500));
        };
        // Held against the elements: the ink of each line, not the box
        // tesseract drew round it (`sc::ink_band`).
        let lines: Vec<sc::OcrLine> = match &picture {
            Some((pic, origin)) => read.iter().map(|l| sc::ink_band(pic, *origin, l)).collect(),
            None => read.clone(),
        };
        let (judged, bad) = sc::check_ink(&lines, &cards, sc::INK_SLACK);
        let slug = sc::file_slug(self.step_no, &s.label);
        let file = format!("{slug}-ink.txt");
        let mut text = String::new();
        for c in &cards {
            text.push_str(&format!(
                "card \"{}\" {}x{} at {},{}\n",
                c.name, c.rect.2, c.rect.3, c.rect.0, c.rect.1
            ));
            for p in &c.parts {
                let r = p.rect;
                text.push_str(&format!(
                    "  part [{}] \"{}\" {}x{} at {},{}\n",
                    p.role, p.name, r.2, r.3, r.0, r.1
                ));
            }
        }
        text.push_str("\nlines read (confidence):\n");
        for (r, l) in read.iter().zip(&lines) {
            let band = if (r.y, r.h) == (l.y, l.h) {
                String::new()
            } else {
                format!(", ink {} px at y {}", l.h, l.y)
            };
            text.push_str(&format!(
                "  \"{}\" {}x{} at {},{} ({:.0}{band})\n",
                r.text, r.w, r.h, r.x, r.y, r.conf
            ));
        }
        if !bad.is_empty() {
            text.push_str("\ncomplaints:\n");
            for b in &bad {
                text.push_str(&format!("  {b}\n"));
            }
        }
        std::fs::write(self.out.join(&file), text).map_err(|e| e.to_string())?;
        Ok(((judged, bad), cards.len(), file))
    }

    /// Every string on screen — names, descriptions, the text of text areas —
    /// is free of spelled-out home paths (`sc::home_path_in`); waits up to the
    /// step's timeout for a message on its way out.
    fn home_paths(&mut self, s: &Step, window: WindowSel) -> Outcome {
        let t0 = Instant::now();
        loop {
            self.keep_desktop_below();
            let texts = screen_texts(self.s, window);
            let found = sc::find_home_paths(&texts, &self.home);
            if found.is_empty() {
                return Outcome::Pass(format!(
                    "no home path spelled out among {} strings on screen (HOME {})",
                    texts.len(),
                    self.home
                ));
            }
            if t0.elapsed() >= s.timeout {
                let list: String = found
                    .iter()
                    .map(|f| format!("{}\n    in: {}\n", f.path, short(&f.text, 160)))
                    .collect();
                let file = format!("{}-home-paths.txt", sc::file_slug(self.step_no, &s.label));
                let _ = std::fs::write(self.out.join(&file), &list);
                return Outcome::Fail(format!(
                    "{} string(s) spell out a home path instead of ~ (HOME {}, see {file}):\n{}",
                    found.len(),
                    self.home,
                    list.trim_end()
                ));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// A `position` step: both elements are found as for `assert`, their
    /// rectangles read over AT-SPI and judged by [`sc::check_position`],
    /// again every half second within the grace (a page still laying out).
    /// `focus`: the keyboard brings the focus to the element, and the focus
    /// shows there. Two pictures of the element's band (its height and 16
    /// pixels above and below, the main window's width) — focused, then with
    /// one more press moving the focus on — must differ, and the columns they
    /// differ in are the focus mark, at most `max_width` wide. The focus is
    /// moved back to the element at the end.
    fn focus_step(
        &mut self,
        s: &Step,
        target: &Target,
        key: &str,
        presses: usize,
        max_width: Option<i32>,
    ) -> Outcome {
        let (node, _) = match self.wait_for(target, false, s.timeout) {
            Ok(Some(f)) => f,
            Ok(None) => return Outcome::Fail("internal: the element was not returned".into()),
            Err(o) => return o,
        };
        let Some(back) = sc::focus_back_key(key) else {
            return Outcome::Fail(format!("focus: key \"{key}\" is not a navigation key"));
        };
        let sym = sc::keysym(key).unwrap_or(KEYSYM_TAB);
        let back_sym = sc::keysym(back).unwrap_or(KEYSYM_TAB);
        let holds = |me: &Self| {
            focused_stop(&me.s.at, &me.s.main())
                .is_some_and(|f| f.obj.is_some() && f.obj == node.obj)
        };
        let mut pressed = 0;
        while !holds(self) {
            if pressed == presses {
                let now = focused_stop(&self.s.at, &self.s.main())
                    .map_or("nothing".to_string(), |f| f.short());
                return Outcome::Fail(format!(
                    "{key} pressed {presses} time(s) and {} never got the focus (it is on {now})",
                    node.short()
                ));
            }
            if let Err(e) = self.drv.key(key, sym, None) {
                return Outcome::Fail(e);
            }
            pressed += 1;
            std::thread::sleep(Duration::from_millis(250));
        }
        let settle = s.settle.unwrap_or(self.settle);
        // One round trip first: the press that moves the focus on may scroll
        // the page to show the next stop. After it both pictures below are
        // taken at the same scroll position.
        if self.drv.key(key, sym, None).is_ok() {
            std::thread::sleep(settle);
            let _ = self.drv.key(back, back_sym, None);
        }
        std::thread::sleep(settle);
        if !holds(self) {
            return Outcome::Fail(format!(
                "{} lost the focus after {key} and {back}: the way back does not return to it",
                node.short()
            ));
        }
        let Some((_, ny, _, nh)) = self.s.at.extents(&node) else {
            return Outcome::Fail(format!("{} has no place on screen", node.short()));
        };
        let Some((wx, _, ww, _)) = self.s.at.extents_of(&self.s.main()) else {
            return Outcome::Fail("the main window has no place on screen".into());
        };
        let band = visual_compare::Rect {
            x: i64::from(wx.max(0)),
            y: i64::from((ny - 16).max(0)),
            w: i64::from(ww),
            h: i64::from(nh + 32),
        };
        let slug = sc::file_slug(self.step_no, &s.label);
        let tmp = self.out.join(format!("{slug}-screen.png"));
        let grab = |me: &mut Self| -> Result<visual_compare::Rgba, String> {
            let screen = me.capture_screen(&tmp)?;
            let r = visual_compare::Rect {
                w: band.w.min(i64::from(screen.width) - band.x),
                h: band.h.min(i64::from(screen.height) - band.y),
                ..band
            };
            visual_compare::crop(&screen, r)
        };
        let on = match grab(self) {
            Ok(p) => p,
            Err(e) => return Outcome::Fail(e),
        };
        if let Err(e) = self.drv.key(key, sym, None) {
            return Outcome::Fail(e);
        }
        std::thread::sleep(settle);
        let moved = self.s.at.extents(&node).map(|r| r.1) != Some(ny);
        let off = grab(self);
        let _ = self.drv.key(back, back_sym, None);
        std::thread::sleep(Duration::from_millis(250));
        let off = match off {
            Ok(p) => p,
            Err(e) => return Outcome::Fail(e),
        };
        let f_on = self.keep(&slug, "focused", &on);
        let f_off = self.keep(&slug, "moved-on", &off);
        let mark = sc::focus_mark(&on, &off, 24);
        let reached = format!("{key} ×{pressed}");
        if moved {
            return Outcome::Fail(format!(
                "{reached}; the page scrolled when the focus moved on, even after a round trip: the two pictures do not compare; see {f_on}, {f_off}"
            ));
        }
        match sc::check_focus_mark(mark, band.x, 20, max_width) {
            Ok(said) => Outcome::Pass(format!("{reached}; {said}; see {f_on}, {f_off}")),
            Err(e) => Outcome::Fail(format!("{reached}; {e}; see {f_on}, {f_off}")),
        }
    }

    /// The target wherever it is in the tree — in view or not — with its
    /// window and its place: SHOWING ones first, then those out of view.
    fn locate(&self, target: &Target) -> Option<(Node, Win, Placement)> {
        let wins = self.s.windows();
        for (n, title) in self.s.find(target) {
            let win = wins.iter().find(|w| {
                if title.is_empty() {
                    w.main
                } else {
                    !w.main && w.title == title
                }
            });
            if let Some(w) = win {
                if let Some(p) = self.s.placed(&n, w) {
                    return Some((n, w.clone(), p));
                }
            }
        }
        self.s.find_offscreen(target)
    }

    /// `reachable`: the target is in view, or a scroll bar of its window
    /// brings it into view. Only the bars are moved — their action, else
    /// their value, as a person drags a bar with a touchpad that does not
    /// scroll; never the wheel, which the other steps fall back on for a list
    /// without a bar (and so pass where a person without a wheel is stuck).
    /// A bar that does not move the target (the page's, beside a side panel)
    /// is put back and the next one is tried.
    fn reachable(&mut self, s: &Step, target: &Target) -> Outcome {
        let t0 = Instant::now();
        let (node, win, place) = loop {
            if let Some(p) = self.password_prompt() {
                return Outcome::Password(p);
            }
            match self.locate(target) {
                // A list being filled moves its rows: take a place that holds still.
                Some(a) => {
                    std::thread::sleep(Duration::from_millis(300));
                    match self.locate(target) {
                        Some(b) if b.2.rect == a.2.rect => break b,
                        _ => {}
                    }
                }
                None if t0.elapsed() >= s.timeout => {
                    return Outcome::Fail(format!(
                        "not found in {:.0} s: {} (an element never made is not scrolled to here)",
                        s.timeout.as_secs_f64(),
                        target.describe()
                    ))
                }
                None => std::thread::sleep(Duration::from_millis(400)),
            }
        };
        let who = node.short();
        if place.visible {
            return Outcome::Pass(format!("{who} in view: {}", place.brief()));
        }
        let area = place.area.as_ref().map(|(a, _)| a.short());
        let bars = self.bars(&win, Some(place.rect.0 + place.rect.2 / 2));
        let mut tried = Vec::new();
        for (bar, rect) in bars {
            let Some(obj) = bar.obj.clone() else { continue };
            let start = self.s.at.value(&obj);
            let mut cur = place.clone();
            let mut mode = 0u8;
            let mut unmoved = 0;
            let mut moved = false;
            for step in 1..=40 {
                let (top, bottom) = cur
                    .port
                    .unwrap_or((cur.window.1, cur.window.1 + cur.window.3));
                let up = cur.rect.1 + cur.rect.3 / 2 < (top + bottom) / 2;
                let dir = if up { "Decrease" } else { "Increase" };
                let how = self.scroll_step_upto(&bar, dir, &mut mode, 1);
                std::thread::sleep(Duration::from_millis(250));
                let now = self.locate(target);
                self.drv.log(format!(
                    "reach {who} by the bar {rect:?} step {step}: {how}; target at {}",
                    now.as_ref().map_or("—".to_string(), |(_, _, p)| p.brief())
                ));
                let Some((_, _, p)) = now else { break };
                if p.visible {
                    return Outcome::Pass(format!(
                        "{who} brought into view by the scroll bar at {rect:?} in {step} step(s), without the wheel"
                    ));
                }
                if p.rect == cur.rect {
                    unmoved += 1;
                    // The first step tells whether this bar moves the target at all.
                    if !moved || unmoved >= 2 {
                        break;
                    }
                } else {
                    moved = true;
                    unmoved = 0;
                }
                cur = p;
            }
            tried.push(format!(
                "{rect:?}{}",
                if moved {
                    " (moved it, not into view)"
                } else {
                    ""
                }
            ));
            // Put the bar back: it may scroll another part of the window.
            if let Some(v) = start {
                let (_, line) = self.set_value(&bar, v);
                self.drv
                    .log(format!("reach {who}: the bar {rect:?} put back: {line}"));
            }
        }
        Outcome::Fail(format!(
            "{}; {}",
            wheel_only(&who, area.as_deref(), &tried),
            place.brief()
        ))
    }

    fn position(
        &mut self,
        s: &Step,
        target: &Target,
        relation: Option<&(sc::Side, Target)>,
        min_gap: i32,
        max_gap: Option<i32>,
        within_window: bool,
    ) -> Outcome {
        let grace = s.timeout.min(Duration::from_secs(5));
        let t0 = Instant::now();
        loop {
            let (a, ac) = match self.wait_for(target, false, s.timeout) {
                Ok(Some(f)) => f,
                Ok(None) => return Outcome::Fail("internal: the element was not returned".into()),
                Err(o) => return o,
            };
            let b = match relation {
                Some((side, t)) => match self.wait_for(t, false, s.timeout) {
                    Ok(Some((n, _))) => Some((*side, n)),
                    Ok(None) => {
                        return Outcome::Fail("internal: the element was not returned".into())
                    }
                    Err(o) => return o,
                },
                None => None,
            };
            let Some(ar) = self.s.at.extents(&a) else {
                return Outcome::Fail(format!("{} has no place on screen", a.short()));
            };
            let br = match &b {
                Some((side, n)) => match self.s.at.extents(n) {
                    Some(r) => Some((*side, r)),
                    None => return Outcome::Fail(format!("{} has no place on screen", n.short())),
                },
                None => None,
            };
            let win = if within_window {
                match self.s.at.extents_of(&self.s.main()) {
                    Some(r) => Some(r),
                    None => return Outcome::Fail("the main window has no place on screen".into()),
                }
            } else {
                None
            };
            let other = b
                .as_ref()
                .map(|(_, n)| format!(" / {}", n.short()))
                .unwrap_or_default();
            match sc::check_position(ar, br, min_gap, max_gap, win) {
                Ok(m) => return Outcome::Pass(format!("{}{other}: {m} {}", a.short(), ctx(&ac))),
                Err(e) if t0.elapsed() >= grace => {
                    return Outcome::Fail(format!("{}{other}: {e}", a.short()))
                }
                Err(_) => std::thread::sleep(Duration::from_millis(500)),
            }
        }
    }

    /// A `script` step: every element on screen in the windows the target
    /// selects, filtered by its role, `contains` and `in` (an ancestor of
    /// that name), whose name or description has a letter of `script`;
    /// polled within the timeout. The list goes into `NN-<step>-script.txt`.
    fn script(
        &mut self,
        s: &Step,
        target: &Target,
        script: sc::Script,
        min: usize,
        max: Option<usize>,
    ) -> Outcome {
        let t0 = Instant::now();
        loop {
            self.keep_desktop_below();
            let mut looked = 0usize;
            let mut found: Vec<String> = Vec::new();
            for w in self.s.windows() {
                let wanted = match target.window {
                    WindowSel::Any => !w.child,
                    WindowSel::Main => w.main,
                    WindowSel::Dialog => !w.main && !w.child,
                    WindowSel::Child => w.child,
                };
                if !wanted {
                    continue;
                }
                for n in self.s.at.walk(&w.obj, true) {
                    if !n.on_screen() || n.editable {
                        continue;
                    }
                    if !target.matches(&n.role, &n.name, &n.description, "") {
                        continue;
                    }
                    if !target.inside.is_empty()
                        && !n
                            .path
                            .iter()
                            .any(|p| target.inside.iter().any(|i| sc::same_name(i, p)))
                    {
                        continue;
                    }
                    if n.name.trim().is_empty() && n.description.trim().is_empty() {
                        continue;
                    }
                    looked += 1;
                    if script.in_text(&n.name) || script.in_text(&n.description) {
                        let line = format!("[{}] «{}» ({})", n.role, n.name, n.description);
                        if !found.contains(&line) {
                            found.push(line);
                        }
                    }
                }
            }
            let k = found.len();
            let ok = k >= min && max.is_none_or(|m| k <= m);
            if ok || t0.elapsed() >= s.timeout {
                let file = format!("{}-script.txt", sc::file_slug(self.step_no, &s.label));
                let _ = std::fs::write(self.out.join(&file), found.join("\n") + "\n");
                let want = match max {
                    Some(m) if m == min => format!("{m}"),
                    Some(m) => format!("{min}…{m}"),
                    None => format!("at least {min}"),
                };
                let said = format!(
                    "{k} of {looked} {} have {} letters (wanted {want}); see {file}",
                    if target.is_empty() && target.inside.is_empty() {
                        "elements".to_string()
                    } else {
                        target.describe()
                    },
                    script.word()
                );
                let head: Vec<&str> = found.iter().take(12).map(String::as_str).collect();
                return if ok {
                    Outcome::Pass(said)
                } else {
                    Outcome::Fail(format!("{said}:\n{}", head.join("\n")))
                };
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    /// `accessible`: every control on screen has a role and a name a person
    /// understands. Judged once (the page is what the scenario opened);
    /// "no keyboard focus" is listed but does not fail the step.
    fn accessible(
        &mut self,
        s: &Step,
        window: WindowSel,
        except: &[String],
        extra: &[String],
    ) -> Outcome {
        let english = if sc::language_needs_translation(&self.language) {
            match self.english_allow(extra) {
                Ok(a) => Some(a),
                Err(e) => return Outcome::Fail(e),
            }
        } else {
            None
        };
        self.keep_desktop_below();
        let mut lines: Vec<String> = Vec::new();
        let (mut judged, mut blocking, mut warnings) = (0usize, 0usize, 0usize);
        for w in self.s.windows() {
            let wanted = match window {
                WindowSel::Any => !w.child,
                WindowSel::Main => w.main,
                WindowSel::Dialog => !w.main && !w.child,
                WindowSel::Child => w.child,
            };
            if !wanted {
                continue;
            }
            let nodes = self.s.at.walk(&w.obj, true);
            let views: Vec<sc::ControlView> = nodes
                .iter()
                .map(|n| sc::ControlView {
                    role: n.role.clone(),
                    name: n.name.clone(),
                    description: n.description.clone(),
                    showing: n.on_screen(),
                    acts: n
                        .actions
                        .iter()
                        .any(|x| x != "SetFocus" && x != "Set Focus"),
                    sensitive: n.has(STATE_SENSITIVE),
                    focusable: n.has(STATE_FOCUSABLE),
                })
                .collect();
            judged += views
                .iter()
                .filter(|v| v.showing && sc::CONTROL_ROLES.contains(&v.role.as_str()))
                .count();
            // A grid of identical cards repeats a finding: one line with a count.
            let mut counted: Vec<(String, usize)> = Vec::new();
            for f in sc::find_inaccessible(&views, except, english.as_ref()) {
                let n = &nodes[f.node];
                if f.blocking {
                    blocking += 1;
                } else {
                    warnings += 1;
                }
                let line = format!(
                    "  {}{}: [{}] \"{}\" — {}; in {}",
                    if f.blocking { "" } else { "(warning) " },
                    f.problem,
                    n.role,
                    short(&n.name, 50),
                    f.why,
                    n.where_()
                );
                match counted.iter_mut().find(|(l, _)| *l == line) {
                    Some((_, c)) => *c += 1,
                    None => counted.push((line, 1)),
                }
            }
            for (l, c) in counted {
                lines.push(if c > 1 { format!("{l} ×{c}") } else { l });
            }
        }
        let list = lines.join("\n");
        if !lines.is_empty() {
            let file = format!("{}-accessible.txt", sc::file_slug(self.step_no, &s.label));
            let _ = std::fs::write(self.out.join(&file), format!("{list}\n"));
        }
        if blocking == 0 {
            Outcome::Pass(if warnings == 0 {
                format!("{judged} controls on screen, each with a role and a readable name")
            } else {
                format!("{judged} controls on screen, each with a role and a readable name; {warnings} warning(s):\n{list}")
            })
        } else {
            Outcome::Fail(format!(
                "{blocking} control(s) a screen reader cannot make out (of {judged}; language {}):\n{list}",
                self.language
            ))
        }
    }

    /// A `not_blank` step: the element's picture (as `compare` takes it,
    /// once it holds still) judged by [`visual_compare::variety`], again
    /// within the timeout while a picture is still loading. The picture is
    /// kept in the output folder either way.
    fn not_blank(
        &mut self,
        s: &Step,
        target: &Target,
        min_colors: usize,
        max_share: f64,
    ) -> Outcome {
        let slug = sc::file_slug(self.step_no, &s.label);
        let tmp = self.out.join(format!("{slug}-screen.png"));
        let t0 = Instant::now();
        loop {
            let (pic, what) = match self.steady_picture(s, Some(target), &tmp) {
                Ok(p) => p,
                Err(o) => return o,
            };
            let v = visual_compare::variety(&pic);
            let ok = v.colours >= min_colors && v.top_share <= max_share;
            let said = format!(
                "{what}; {} colours (at least {min_colors}), the most common covers {:.1} % (at most {:.1} %)",
                v.colours,
                v.top_share * 100.0,
                max_share * 100.0
            );
            if ok || t0.elapsed() >= s.timeout {
                let f = self.keep(&slug, "picture", &pic);
                return if ok {
                    Outcome::Pass(format!("{said}; {f}"))
                } else {
                    Outcome::Fail(format!("blank or nearly: {said}; see {f}"))
                };
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }

    fn untranslated(&mut self, s: &Step, window: WindowSel, extra: &[String]) -> Outcome {
        if !sc::language_needs_translation(&self.language) {
            return Outcome::Pass(format!(
                "the interface language is \"{}\": nothing to translate",
                self.language
            ));
        }
        let allow = match self.english_allow(extra) {
            Ok(a) => a,
            Err(e) => return Outcome::Fail(e),
        };
        let t0 = Instant::now();
        loop {
            self.keep_desktop_below();
            let (found, checked) = untranslated_on_screen(self.s, window, &allow);
            if found.is_empty() {
                return Outcome::Pass(format!(
                    "no untranslated English among {checked} strings on screen (language {})",
                    self.language
                ));
            }
            if t0.elapsed() >= s.timeout {
                let list = untranslated_list(&found);
                let file = format!("{}-untranslated.txt", sc::file_slug(self.step_no, &s.label));
                let _ = std::fs::write(self.out.join(&file), &list);
                return Outcome::Fail(format!(
                    "{} string(s) look like untranslated English (language {}, see {file}):\n{}",
                    found.len(),
                    self.language,
                    list.trim_end()
                ));
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

/// Every string a person reads in the windows `window` selects: the name
/// and the description of each element on screen, and the text of the
/// non-editable text areas ([`journal_texts`]).
fn screen_texts(session: &Session, window: WindowSel) -> Vec<String> {
    let mut out = Vec::new();
    for w in session.windows() {
        let wanted = match window {
            WindowSel::Any => !w.child,
            WindowSel::Main => w.main,
            WindowSel::Dialog => !w.main && !w.child,
            WindowSel::Child => w.child,
        };
        if !wanted {
            continue;
        }
        for n in session.at.walk(&w.obj, true) {
            if n.editable || !n.on_screen() {
                continue;
            }
            for t in [&n.name, &n.description] {
                if !t.trim().is_empty() {
                    out.push(t.clone());
                }
            }
        }
    }
    out.extend(journal_texts(session, window).into_iter().map(|(_, t)| t));
    out
}

/// Roles a text area has over AT-SPI (a Qt Quick `TextArea` is `text`).
const JOURNAL_ROLES: &[&str] = &["text", "paragraph", "terminal", "document text"];

/// The text of every non-editable text area on screen in the windows
/// `window` selects, with where it is: the journal of an operation window.
fn journal_texts(session: &Session, window: WindowSel) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for w in session.windows() {
        let wanted = match window {
            WindowSel::Any => !w.child,
            WindowSel::Main => w.main,
            WindowSel::Dialog => !w.main && !w.child,
            WindowSel::Child => w.child,
        };
        if !wanted {
            continue;
        }
        for n in session.at.walk(&w.obj, true) {
            if n.editable || !n.on_screen() || !JOURNAL_ROLES.contains(&n.role.as_str()) {
                continue;
            }
            let Some(obj) = n.obj.as_ref() else { continue };
            // Qt separates the paragraphs of a text area with U+2029.
            let text = session
                .at
                .text_of(obj)
                .replace(['\u{2029}', '\u{2028}'], "\n");
            if !text.trim().is_empty() {
                out.push((n.where_(), text));
            }
        }
    }
    out
}

/// The untranslated strings of the windows `window` selects, with the
/// element each came from, and how many strings were looked at. Editable
/// fields are skipped: what is typed there is the person's, not ours.
fn untranslated_on_screen(
    session: &Session,
    window: WindowSel,
    allow: &sc::EnglishAllow,
) -> (Vec<(Node, sc::UntranslatedFinding)>, usize) {
    let mut found: Vec<(Node, sc::UntranslatedFinding)> = Vec::new();
    let mut checked = 0usize;
    for w in session.windows() {
        let wanted = match window {
            WindowSel::Any => !w.child,
            WindowSel::Main => w.main,
            WindowSel::Dialog => !w.main && !w.child,
            WindowSel::Child => w.child,
        };
        if !wanted {
            continue;
        }
        let nodes = session.at.walk(&w.obj, true);
        let views: Vec<NodeView> = nodes
            .iter()
            .map(|n| {
                let mut v = n.view();
                v.showing = v.showing && !n.editable;
                v
            })
            .collect();
        checked += views
            .iter()
            .filter(|v| v.showing && !v.name.trim().is_empty())
            .count();
        for f in sc::find_untranslated(&views, allow) {
            if !found.iter().any(|(_, g)| g.text == f.text) {
                found.push((nodes[f.node].clone(), f));
            }
        }
    }
    (found, checked)
}

/// One line per untranslated string: the text, the element, where it is.
fn untranslated_list(found: &[(Node, sc::UntranslatedFinding)]) -> String {
    let mut out = String::new();
    for (n, f) in found {
        let path = if n.path.is_empty() {
            "(window root)".to_string()
        } else {
            n.path.join(" › ")
        };
        let _ = writeln!(
            out,
            "  \"{}\" — [{}] {}{}, in {path}{} ({})",
            f.text,
            n.role,
            f.field,
            if f.field == "name" {
                String::new()
            } else {
                format!(" of \"{}\"", short(&n.name, 40))
            },
            if n.near.is_empty() {
                String::new()
            } else {
                format!(", after \"{}\"", n.near)
            },
            f.reason
        );
    }
    out
}

/// Live: attaches to the running application window, or starts `--window` in the
/// session's own environment (left running afterwards — it is the person's
/// window).
fn attach_live(
    a: &Args,
    at: Atspi,
    language: Option<&str>,
    journal: &mut Journal,
) -> Result<Session, String> {
    let want = a.window_given.then_some(a.window.as_path());
    let found = match find_app(&at, None, want, Duration::from_secs(3)) {
        Some(f) => f,
        None => {
            if !a.window_given {
                return Err("no app window with accessibility on the session bus; start it or pass --window".into());
            }
            let mut cmd = Command::new(&a.window);
            cmd.env("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1")
                .stdin(Stdio::null())
                .stdout(log_file(&a.out, "window.log")?)
                .stderr(log_file(&a.out, "window.log")?)
                .process_group(0);
            if let Some(l) = language {
                let mut env: Vec<(String, String)> = Vec::new();
                set_language(&mut env, l);
                cmd.env_remove("LC_ALL").env_remove("LC_MESSAGES").envs(env);
            }
            let child = cmd
                .spawn()
                .map_err(|e| format!("{}: {e}", a.window.display()))?;
            journal.line(&format!(
                "started {} (pid {})",
                a.window.display(),
                child.id()
            ));
            find_app(&at, Some(child.id()), None, Duration::from_secs(60)).ok_or_else(|| {
                format!(
                    "the started app window did not appear on the accessibility bus in 60 s \
                     (another copy running without accessibility takes the start over: close it){}",
                    missing_bridge_hint(child.id())
                )
            })?
        }
    };
    journal.line(&format!(
        "{} window: pid {} ({})",
        app().name(),
        found.1,
        exe_of(found.1)
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    ));
    Ok(Session::new(at, found.0, found.1, found.2))
}

/// A `vm_only` scenario is skipped off its machine: on this machine's live
/// session or stand (`--live`, `--no-vm`). The robot INSIDE the machine
/// (`--vm-guest`, which is a live run there) is where it belongs.
fn vm_only_skipped(a: &Args, vm_only: bool) -> bool {
    vm_only && !a.vm_guest && (a.live || a.no_vm)
}

/// The label a `[[stand.hold_lock]]`'s `after` names: the step's label as
/// written, `{count}` and all — `parse` checks `after` against it — not the
/// label with the counted number in it ([`sc::Step::with_count`]).
fn lock_clock_label(written: &sc::Step) -> &str {
    &written.label
}

fn run_scenario(a: &Args, path: &Path) -> Result<(String, i32), String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut scen: Scenario = sc::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    sc::resolve_stand_files(path, &mut scen.stand);
    clean_out(&a.out)?;
    // A VM stand: the machine boots and the robot runs inside it.
    let vm = a.vm.as_deref().or(scen.stand.vm.as_deref());
    if vm_only_skipped(a, scen.stand.vm_only) {
        let why = format!(
            "SKIPPED: the scenario runs only in its virtual machine \"{}\" (use --with-vm)",
            vm.unwrap_or("?")
        );
        let r = format!(
            "{} accessibility robot — scenario \"{}\"\nfile: {}\n\n== Summary ==\n  {why}\n",
            app().name(),
            scen.name,
            path.display()
        );
        return Ok((r, sc::SKIPPED_CODE));
    }
    if let (Some(vm), false, false) = (vm, a.live, a.no_vm) {
        return crate::vm_stand::run(&crate::vm_stand::VmRun {
            scenario: path,
            vm,
            deliver: scen.stand.deliver.as_ref(),
            out: &a.out,
            language: a.language.as_deref(),
            window: a.window_given.then_some(a.window.as_path()),
            wait: a.vm_wait,
            update_golden: a.update_golden,
            as_root: scen
                .stand
                .session
                .as_deref()
                .is_some_and(|k| crate::session_stand::login_command(k).is_some()),
        });
    }
    let language = a.language.clone().or_else(|| scen.language.clone());
    let mut journal = Journal {
        file: log_file(&a.out, "journal.txt")?,
        start: Instant::now(),
    };
    journal.line(&format!(
        "scenario \"{}\" ({}) — {}",
        scen.name,
        path.display(),
        if a.vm_guest {
            "inside a VM stand"
        } else if a.live {
            "LIVE session"
        } else {
            "stand"
        }
    ));
    if a.vm_guest && scen.stand.desktop.is_some() {
        journal
            .line("VM stand: the session's desktop; [[stand.file]] goes into the guest's own home");
    } else if a.vm_guest && (!scen.stand.files.is_empty() || scen.stand.changes_system()) {
        journal.line(
            "VM stand: [[stand.file]], distro and system files are for this machine's stand; the guest is the real system",
        );
    }
    if let Some(b) = &scen.branch {
        journal.line(&format!("written for: {b}"));
    }
    for w in crate::in_sight::lint(&scen) {
        journal.line(&format!("lint: {w}"));
    }

    // A session stand (`[stand] session`): no window, a compositor session
    // of its own (crate::session_stand).
    if scen.stand.session.is_some() {
        if a.live && !a.vm_guest {
            return Err(
                "a session scenario runs on the stand only (it raises its own session)".into(),
            );
        }
        let (r, code) =
            crate::session_stand::run(&scen, path, &a.window, &a.out, a.vm_guest, &mut |l| {
                journal.line(l)
            });
        return Ok((r, code));
    }

    // A scenario about one kind of window (`[stand] window_kind`): another
    // kind has nothing of it to check.
    if let Some(want) = scen
        .stand
        .window_kind
        .as_deref()
        .and_then(sc::WindowKind::named)
    {
        let have = sc::WindowKind::of_window(&a.window);
        if have != want {
            let why = format!(
                "SKIPPED: the scenario is for the {} window only, this one is the {}",
                want.as_str(),
                have.as_str()
            );
            journal.line(&why);
            let r = format!(
                "{} accessibility robot — scenario \"{}\"\nfile: {}\n\n== Summary ==\n  {why}\n",
                app().name(),
                scen.name,
                path.display()
            );
            return Ok((r, sc::SKIPPED_CODE));
        }
    }
    // A scenario on this machine's live folders (`[stand] share`) cannot
    // run where they are not: skipped, as a desktop stand without its
    // programs.
    if let Some(wm) = scen.stand.window_manager.as_deref().filter(|_| !a.live) {
        if which(wm).is_none() {
            let why = format!("SKIPPED: this machine has no {wm} (the stand's window manager)");
            journal.line(&why);
            let r = format!(
                "{} accessibility robot — scenario \"{}\"\nfile: {}\n\n== Summary ==\n  {why}\n",
                app().name(),
                scen.name,
                path.display()
            );
            return Ok((r, sc::SKIPPED_CODE));
        }
    }
    if !a.live {
        let missing = sc::missing_system_files(&scen.stand);
        if !missing.is_empty() {
            let why = format!(
                "SKIPPED: this machine lacks the system files the stand copies: {}",
                missing.join("; ")
            );
            journal.line(&why);
            let r = format!(
                "{} accessibility robot — scenario \"{}\"\nfile: {}\n\n== Summary ==\n  {why}\n",
                app().name(),
                scen.name,
                path.display()
            );
            return Ok((r, sc::SKIPPED_CODE));
        }
    }
    if !a.live && !scen.stand.share.is_empty() {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_default());
        let (_, missing) = share_expanded(&scen.stand.share, &home, &a.out);
        if !missing.is_empty() {
            let why = format!(
                "SKIPPED: this machine lacks the live folders the scenario shares: {}",
                missing.join("; ")
            );
            journal.line(&why);
            let r = format!(
                "{} accessibility robot — scenario \"{}\"\nfile: {}\n\n== Summary ==\n  {why}\n",
                app().name(),
                scen.name,
                path.display()
            );
            return Ok((r, sc::SKIPPED_CODE));
        }
    }

    // Either the stand or the live session; both end up as a Session.
    let mut stand: Option<Stand> = None;
    let mut live_a11y: Option<LiveA11y> = None;
    let desktop = scen.stand.desktop.clone();
    if desktop.is_some() && a.live && !a.vm_guest {
        return Err("a desktop scenario runs on the stand only (it raises its own desktop)".into());
    }
    // A VM session's desktop: the daemon and the client the robot starts.
    let mut guest_procs: Option<GuestProcs> = None;
    // The application window of a desktop stand with `[stand] window` (its pid).
    let mut app_window: Option<u32> = None;
    // When the window started (epoch seconds): times of blocked calls.
    let mut window_epoch = epoch_now();
    let session = if let (Some(kind), true) = (desktop.as_deref(), a.vm_guest) {
        let (guard, at) = LiveA11y::connect()?;
        live_a11y = Some(guard);
        let (session, procs) = start_guest_desktop(a, &scen.stand, path, kind, at, &mut journal)?;
        guest_procs = Some(procs);
        session
    } else if let Some(kind) = desktop.as_deref() {
        // What the desktop needs; without it the scenario is skipped, not failed.
        let mut lacking = ds::missing(&ds::programs(kind), &|p| which(p).is_some());
        if ds::SESSION_KINDS.contains(&kind) {
            lacking.push(format!(
                "a {kind} session (the desktop of a [stand] vm machine)"
            ));
        }
        // A web page is shown by the application's wallpaper host; a
        // Wallpaper Engine wallpaper — by the waywallen daemon.
        let web_host = match &scen.stand.web_page {
            Some(_) => Some(app().web_page_host(&a.window).ok_or_else(|| {
                format!("[stand] web_page: {} has no wallpaper host", app().name())
            })?),
            None => None,
        };
        let daemon = if web_host.is_some() {
            None
        } else {
            wallpaper_daemon()
        };
        match &web_host {
            Some(h) if !h.binary.is_file() => lacking.push(h.binary.display().to_string()),
            Some(_) => {}
            None if daemon.is_none() => lacking.push("waywallen".into()),
            None => {}
        }
        let wanted = a
            .display_client
            .clone()
            .or_else(|| scen.stand.display_client.as_deref().map(user_path));
        let packaged = wanted.as_deref() == Some(Path::new(ds::PACKAGED));
        if scen.stand.window && !a.window.exists() {
            lacking.push(a.window.display().to_string());
        }
        let (client, packaged_note) = if packaged {
            // As a person has it: the package's client, or the application's own output.
            let x11 = Path::new(ds::PACKAGED_X11_CLIENT)
                .is_file()
                .then_some(ds::PACKAGED_X11_CLIENT);
            let host = app()
                .wallpaper_engine()
                .host_binary
                .map(|b| Path::new("/usr/bin").join(b))
                .filter(|h| h.is_file())
                .map(|h| h.to_string_lossy().into_owned());
            match ds::packaged_client(app().name(), x11, host.as_deref(), scen.stand.window) {
                Ok(note) => (None, Some(note)),
                Err(why) if lacking.is_empty() => {
                    let why = format!("FAIL: {why}");
                    journal.line(&why);
                    let r = format!(
                        "{} accessibility robot — scenario \"{}\"\nfile: {}\n\n== Summary ==\n  {why}\n",
                        app().name(),
                        scen.name,
                        path.display()
                    );
                    return Ok((r, 3));
                }
                Err(_) => (None, None),
            }
        } else if web_host.is_some() {
            (None, None)
        } else {
            let client = wanted.or_else(|| daemon.as_deref().and_then(default_display_client));
            match &client {
                Some(c) if !c.is_file() => lacking.push(c.display().to_string()),
                None => lacking.push("waywallen-x11".into()),
                _ => {}
            }
            (client, None)
        };
        if !lacking.is_empty() {
            let why = format!(
                "SKIPPED: this machine lacks what the {kind} desktop stand needs: {}",
                lacking.join(", ")
            );
            journal.line(&why);
            let r = format!(
                "{} accessibility robot — scenario \"{}\"\nfile: {}\n\n== Summary ==\n  {why}\n",
                app().name(),
                scen.name,
                path.display()
            );
            return Ok((r, sc::SKIPPED_CODE));
        }
        let daemon = daemon.unwrap_or_default();
        let mut st = Stand::start(&a.out, &scen.stand, language.as_deref())?;
        if packaged {
            let home = std::env::var("HOME").unwrap_or_default();
            for (k, v) in st.env.iter_mut() {
                if k == "PATH" {
                    *v = ds::packaged_path(v, &home);
                }
            }
            st.notes.push(
                "packaged: PATH without the folders of the live HOME (no ~/.local/bin, ~/.cargo/bin)"
                    .into(),
            );
        }
        if let Some(n) = packaged_note {
            st.notes.push(n);
        }
        let at = st.atspi(&a.out)?;
        let shows = match &web_host {
            Some(host) => Shows::Host(host),
            None => Shows::Daemon {
                client: client.as_deref(),
                daemon: &daemon,
            },
        };
        let started = st.start_desktop(&a.out, &scen.stand, shows);
        for n in &st.notes {
            journal.line(&format!("stand: {n}"));
        }
        let owner = started?;
        journal.line(&format!(
            "stand {}: {kind} desktop, {}",
            st.display,
            match (&web_host, client.as_deref()) {
                (Some(h), _) => format!("wallpaper host {}", h.binary.display()),
                (None, Some(c)) => format!("display client {}", c.display()),
                (None, None) => format!("display client {}", ds::PACKAGED),
            }
        ));
        let exe = ds::desktop_exe(kind);
        let (bus, pid, win) = find_desktop(&at, owner, exe, Duration::from_secs(60)).ok_or(
            format!("{exe} did not appear on the accessibility bus in 60 s (see desktop.log)"),
        )?;
        if scen.stand.window {
            let w = st.launch(&a.window, &a.out)?;
            let (_, rpid, _) = find_app(&at, Some(w), None, Duration::from_secs(60)).ok_or(
                "the app window did not appear on the accessibility bus in 60 s (see window.log)",
            )?;
            journal.line(&format!(
                "stand: {} window {} on the desktop, {}",
                app().name(),
                a.window.display(),
                st.maximize(rpid)
            ));
            app_window = Some(rpid);
        }
        stand = Some(st);
        Session::new(at, bus, pid, win)
    } else if a.live {
        let (guard, at) = LiveA11y::connect()?;
        if guard.switched_on() {
            journal
                .line("accessibility of the session switched on for the run (put back at the end)");
        }
        live_a11y = Some(guard);
        attach_live(a, at, language.as_deref(), &mut journal)?
    } else {
        if !a.window.exists() {
            return Err(format!(
                "window not found: {} (build it first)",
                a.window.display()
            ));
        }
        let mut st = Stand::start(&a.out, &scen.stand, language.as_deref())?;
        for n in &st.notes {
            journal.line(&format!("stand: {n}"));
        }
        let at = st.atspi(&a.out)?;
        let owner = st.launch(&a.window, &a.out)?;
        window_epoch = epoch_now();
        for l in st.start_lock_clocks(None) {
            journal.line(&l);
        }
        journal.line(&format!(
            "stand {}: {} (language {})",
            st.display,
            a.window.display(),
            language.as_deref().unwrap_or("as the session")
        ));
        if let Some(class) = scen.stand.x_class.as_deref() {
            // The window publishes nothing to AT-SPI: its X window is the
            // sign it is up; the steps never read the tree.
            let id = wait_x_window(&st.display, class, Duration::from_secs(60))?;
            journal.line(&format!(
                "stand: X window 0x{id:x} of WM_CLASS «{class}» (not on the accessibility bus)"
            ));
            stand = Some(st);
            let none = OwnedObjectPath::try_from("/").map_err(|e| e.to_string())?;
            Session::new(at, String::new(), owner, (String::new(), none))
        } else {
            let (bus, pid, win) = find_app(&at, Some(owner), None, Duration::from_secs(60))
            .ok_or_else(|| {
                format!(
                    "the app window did not appear on the accessibility bus in 60 s (see window.log){}",
                    missing_bridge_hint(owner)
                )
            })?;
            if !a.keep_size {
                journal.line(&format!(
                    "stand: {}",
                    st.resize(pid, scen.stand.window_size)
                ));
            }
            stand = Some(st);
            Session::new(at, bus, pid, win)
        }
    };
    std::thread::sleep(scen.settle.max(Duration::from_secs(2)));
    // Live, the robot attaches to the window that runs: the person's own,
    // the package's kind.
    let window_kind = if a.live && !a.vm_guest {
        sc::WindowKind::Package
    } else {
        sc::WindowKind::of_window(&a.window)
    };
    if window_kind != sc::WindowKind::Package {
        journal.line(&format!(
            "window kind: {} (its own golden pictures <what>.{}.png where they exist)",
            window_kind.as_str(),
            window_kind.as_str()
        ));
    }

    let mut run = Run {
        s: &session,
        drv: Driver {
            s: &session,
            policy: Policy::for_scenario(&scen),
            live: a.live,
            actions: Vec::new(),
        },
        out: a.out.clone(),
        live: a.live,
        // Inside a VM stand the guest's whole screen is the stand's.
        display: stand
            .as_ref()
            .map(|s| s.display.clone())
            .or_else(|| a.vm_guest.then(|| std::env::var("DISPLAY").ok()).flatten()),
        vm_guest: a.vm_guest,
        blocked_log: stand.as_ref().map(|s| s.blocked_log.clone()),
        blocked_seen: 0,
        blocked_stops: sc::blocked_call_stops(&scen.stand, a.live),
        settle: scen.settle,
        shots: Vec::new(),
        desktop_below: Vec::new(),
        desktop_checked: None,
        scenario: path.to_path_buf(),
        update_golden: a.update_golden,
        window_kind,
        step_no: 0,
        language: language.clone().unwrap_or_else(env_locale),
        home: match &stand {
            Some(st) => stand_dirs(&st.profile).home,
            None => std::env::var("HOME").unwrap_or_default(),
        },
        desktop_stand: desktop.is_some(),
        app_window,
        minimized: Vec::new(),
        marks: BTreeMap::new(),
        step_started: None,
        prev_step_started: None,
        in_sight: false,
        lock_releases: stand.as_ref().map(|s| s.released.clone()),
        started_epoch: window_epoch,
        procs: stand
            .as_ref()
            .map(|st| st.procs.clone())
            .or_else(|| guest_procs.as_ref().map(|g| g.0.clone())),
        work_area: (!a.live).then(|| scen.stand.work_area()),
        app: stand.as_ref().map(|_| a.window.clone()),
        dirs: match &stand {
            Some(st) => stand_dirs(&st.profile),
            None => sc::StandDirs::live(&std::env::var("HOME").unwrap_or_default(), |k| {
                std::env::var(k).ok()
            }),
        },
        tray: stand.as_ref().and_then(|st| {
            let reg = st.tray.as_ref()?.1.clone();
            let addr = st
                .env
                .iter()
                .rev()
                .find(|(k, _)| k == "DBUS_SESSION_BUS_ADDRESS")?
                .1
                .clone();
            Some((reg, addr))
        }),
        guest_background: Vec::new(),
    };
    let mut results: Vec<(usize, String, Outcome, bool)> = Vec::new();
    let mut stop: Option<(bool, String)> = None;
    for (i, s) in scen.steps.iter().enumerate() {
        let n = i + 1;
        let skip = match s.only {
            Only::Stand if a.live && !a.vm_guest => Some("stand only"),
            Only::Live if !a.live || a.vm_guest => Some("live only"),
            _ => None,
        };
        // `count_from`: the expected number from its source (the robot's
        // own HOME: the live data a stand shares), put in place of {count}.
        let mut counted_how: Option<Result<String, String>> = None;
        let counted = match (s.count_from.is_empty(), skip) {
            (false, None) => match crate::live_numbers::count_all(
                &s.count_from,
                &std::env::var("HOME").unwrap_or_default(),
            ) {
                Ok((k, how)) => {
                    counted_how = Some(Ok(how));
                    Some(s.with_count(k))
                }
                Err(e) => {
                    counted_how = Some(Err(e));
                    None
                }
            },
            _ => None,
        };
        let s = counted.as_ref().unwrap_or(s);
        let outcome = match skip {
            Some(why) => Outcome::Skipped(why.to_string()),
            None if matches!(counted_how, Some(Err(_))) => {
                journal.line(&format!("step {n}: {}", s.label));
                Outcome::Fail(
                    counted_how
                        .clone()
                        .and_then(Result::err)
                        .unwrap_or_default(),
                )
            }
            None => {
                journal.line(&format!("step {n}: {}", s.label));
                if let Some(Ok(how)) = &counted_how {
                    journal.line(&format!("       {how}"));
                }
                run.step_no = n;
                run.prev_step_started = run.step_started.replace(Instant::now());
                run.keep_desktop_below();
                let o = match &s.action {
                    // The window itself is replaced: the stand and the
                    // session, not the run, do it.
                    Action::Relaunch {
                        language: lang,
                        keep_profile,
                    } => match stand.as_mut() {
                        Some(st) => match relaunch(
                            st,
                            &session,
                            &scen.stand,
                            lang.as_deref(),
                            *keep_profile,
                            a,
                        ) {
                            Ok(m) => {
                                if let Some(l) = lang {
                                    run.language = l.clone();
                                }
                                std::thread::sleep(scen.settle.max(Duration::from_secs(2)));
                                Outcome::Pass(m)
                            }
                            Err(e) => Outcome::Fail(e),
                        },
                        None => Outcome::Fail("relaunch needs the stand".into()),
                    },
                    _ => run.step(s),
                };
                // A lock counted from this step's end starts its countdown
                // (named by the label as written, not the counted one).
                if let Some(st) = stand.as_mut() {
                    for l in st.start_lock_clocks(Some(lock_clock_label(&scen.steps[i]))) {
                        journal.line(&l);
                    }
                }
                // The report says where the expected number came from.
                match (o, &counted_how) {
                    (Outcome::Pass(m), Some(Ok(how))) => Outcome::Pass(format!("{m} ({how})")),
                    (Outcome::Fail(m), Some(Ok(how))) => Outcome::Fail(format!("{m} ({how})")),
                    (o, _) => o,
                }
            }
        };
        let shot = (s.shot && !matches!(outcome, Outcome::Skipped(_)))
            .then(|| run.shot(&sc::file_slug(n, &s.label)));
        let line = match &outcome {
            Outcome::Pass(m) => format!("  OK   {m}"),
            Outcome::Warn(m) => format!("  WARN {m}"),
            Outcome::Fail(m) => format!(
                "  FAIL {m}{}",
                if s.optional { " (optional step)" } else { "" }
            ),
            Outcome::Skipped(m) => format!("  skip step {n} ({m}): {}", s.label),
            Outcome::Password(m) => {
                format!("  STOP {m} — nothing was typed, the prompt is left alone")
            }
        };
        journal.line(&line);
        if let Some(sh) = shot {
            journal.line(&format!("       {sh}"));
        }
        let fatal = match &outcome {
            Outcome::Password(m) => {
                Some((true, format!("step {n}: stopped at a password prompt: {m}")))
            }
            Outcome::Fail(m) if !s.optional => {
                Some((false, format!("step {n} ({}): {m}", s.label)))
            }
            _ => None,
        };
        results.push((n, s.label.clone(), outcome, s.optional));
        if let Some(f) = fatal {
            // The tree at the failure: what WAS on screen.
            let mut dump = String::new();
            let mut seen: Vec<String> = Vec::new();
            for w in session.windows() {
                let _ = writeln!(
                    dump,
                    "=== window \"{}\"{}",
                    w.title,
                    if w.child { " (child process)" } else { "" }
                );
                // With the screen rectangle of every named element: where the
                // toolkit says it is, next to whether it says it is shown.
                let nodes = session.at.walk(&w.obj, true);
                seen.extend(nodes.iter().map(|n| n.name.clone()));
                for (line, n) in dump_tree(&nodes).lines().zip(nodes.iter()) {
                    let rect = if n.name.trim().is_empty() {
                        None
                    } else {
                        session.at.extents(n)
                    };
                    match rect {
                        Some((x, y, rw, rh)) => {
                            let _ = writeln!(dump, "{line} @{x},{y} {rw}×{rh}");
                        }
                        None => {
                            let _ = writeln!(dump, "{line}");
                        }
                    }
                }
            }
            let _ = std::fs::write(a.out.join(format!("tree-{n:02}-failure.txt")), dump);
            if let Some(hint) = language
                .as_deref()
                .and_then(|l| sc::language_mismatch(l, &seen))
            {
                journal.line(&format!("       hint: {hint}"));
            }
            stop = Some(f);
            break;
        }
    }
    // A blocked call after the last step is reported too.
    let late = run.password_prompt();
    // `[stand] warnings`: the window's whole output, judged once at the end.
    let mut warnings_line = None;
    let own_window_log = a.vm_guest || !(a.live || stand.is_none());
    if let (Some(mode), true) = (scen.stand.warnings.as_deref(), own_window_log) {
        let found = window_warnings(&a.out, 0, &scen.stand.warnings_allow);
        if found.is_empty() {
            warnings_line = Some("window output: no toolkit warnings".to_string());
        } else {
            let _ = std::fs::write(
                a.out.join("warnings.txt"),
                crate::window_log::describe(&found) + "\n",
            );
            let what = format!(
                "window output: {} toolkit warning(s) not in warnings_allow (warnings.txt): {}",
                found.len(),
                short(&found[0].line, 200)
            );
            journal.line(&what);
            if mode == "fail" && stop.is_none() {
                stop = Some((false, what.clone()));
            }
            warnings_line = Some(what);
        }
    }

    let passed = results
        .iter()
        .filter(|r| matches!(r.2, Outcome::Pass(_)))
        .count();
    // Warnings of the steps (`log_limit`): the run passes, the summary and
    // `step-warnings.txt` (read by `--all`) say them.
    let warned: Vec<String> = results
        .iter()
        .filter_map(|(n, label, o, _)| match o {
            Outcome::Warn(m) => Some(format!("step {n} ({label}): {m}")),
            _ => None,
        })
        .collect();
    let warn_file = a.out.join(sc::STEP_WARNINGS_FILE);
    if warned.is_empty() {
        let _ = std::fs::remove_file(&warn_file);
    } else if let Err(e) = std::fs::write(&warn_file, warned.join("\n") + "\n") {
        // `--all` reads the warnings from this file: say it is missing.
        journal.line(&format!(
            "  {} not written ({e}): --all will not show the warnings",
            warn_file.display()
        ));
    }
    let failed_opt = results
        .iter()
        .filter(|r| matches!(r.2, Outcome::Fail(_)) && r.3)
        .count();
    let skipped = results
        .iter()
        .filter(|r| matches!(r.2, Outcome::Skipped(_)))
        .count();
    let mut r = String::new();
    let _ = writeln!(
        r,
        "{} accessibility robot — scenario \"{}\"",
        app().name(),
        scen.name
    );
    if !scen.description.is_empty() {
        let _ = writeln!(r, "{}", scen.description.trim());
    }
    let _ = writeln!(r, "file: {}", path.display());
    let _ = writeln!(
        r,
        "mode: {}",
        if a.vm_guest {
            "inside a VM stand (the guest's live session, its whole screen)"
        } else if a.live {
            "LIVE session"
        } else {
            "stand (Xvfb, own buses and HOME)"
        }
    );
    let exe = exe_of(session.app_pid())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| a.window.display().to_string());
    let _ = writeln!(r, "window: pid {} {exe}", session.app_pid());
    if let Some(b) = &scen.branch {
        let _ = writeln!(r, "written for: {b}");
    }
    let _ = writeln!(
        r,
        "allowed dangerous controls: {}",
        if scen.allow.is_empty() {
            "none".to_string()
        } else {
            scen.allow.join(", ")
        }
    );
    if let Some(st) = &stand {
        for n in &st.notes {
            let _ = writeln!(r, "stand: {n}");
        }
    }
    let _ = writeln!(r, "\n== Steps ==");
    for (n, label, o, _) in &results {
        let (tag, msg) = match o {
            Outcome::Pass(m) => ("OK  ", m.as_str()),
            Outcome::Warn(m) => ("WARN", m.as_str()),
            Outcome::Fail(m) => ("FAIL", m.as_str()),
            Outcome::Skipped(m) => ("skip", m.as_str()),
            Outcome::Password(m) => ("STOP", m.as_str()),
        };
        let _ = writeln!(
            r,
            "  {n:2}. {tag} {label}{}{msg}",
            if msg.is_empty() { "" } else { " — " }
        );
    }
    let notes: Vec<&str> = scen
        .steps
        .iter()
        .filter_map(|s| {
            if let Action::Note(m) = &s.action {
                Some(m.as_str())
            } else {
                None
            }
        })
        .collect();
    if !notes.is_empty() {
        let _ = writeln!(r, "\n== Notes of the scenario ==");
        for m in notes {
            let _ = writeln!(r, "  * {m}");
        }
    }
    let _ = writeln!(r, "\n== Summary ==");
    let _ = writeln!(r, "  steps run: {} of {}, passed: {passed}, warnings: {}, skipped: {skipped}, optional failed: {failed_opt}", results.len(), scen.steps.len(), warned.len());
    let code = match &stop {
        Some((true, s)) => {
            let _ = writeln!(r, "  STOPPED: {s}");
            4
        }
        Some((false, s)) => {
            let _ = writeln!(r, "  FAILED: {s}");
            3
        }
        None if !warned.is_empty() => {
            let _ = writeln!(
                r,
                "  every step passed, {} with a WARNING (yellow, not a failure):",
                warned.len()
            );
            0
        }
        None => {
            let _ = writeln!(r, "  every step passed");
            0
        }
    };
    if stop.is_some() && !warned.is_empty() {
        let _ = writeln!(r, "  and {} WARNING(s):", warned.len());
    }
    for w in &warned {
        let _ = writeln!(r, "    WARNING {w}");
    }
    if let Some(l) = late {
        let _ = writeln!(r, "  after the last step: {l}");
    }
    if let Some(w) = warnings_line {
        let _ = writeln!(r, "  {w}");
    }
    if let Some(st) = &stand {
        let blocked = std::fs::read_to_string(&st.blocked_log).unwrap_or_default();
        if !blocked.trim().is_empty() {
            let _ = writeln!(
                r,
                "  blocked commands on the stand:\n{}",
                blocked
                    .lines()
                    .map(|l| format!("    {l}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            let _ = std::fs::write(a.out.join("blocked.log"), &blocked);
        }
    }
    let _ = writeln!(
        r,
        "  screenshots: {}",
        if run.shots.is_empty() {
            "none".to_string()
        } else {
            run.shots.join(", ")
        }
    );
    let _ = writeln!(r, "  journal: {}", a.out.join("journal.txt").display());
    let _ = writeln!(r, "\n== Robot actions ==\n{}", run.drv.actions.join("\n"));
    drop(run);
    drop(session);
    drop(stand);
    drop(live_a11y);
    Ok((r, code))
}

/// The file names in `dir` and, as `sub/name`, in its folders one level
/// down (a group of scenarios of their own, `brighella/`): what `--all`
/// picks its scenarios from.
fn names_in(dir: &Path) -> std::io::Result<Vec<String>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type().is_ok_and(|t| t.is_dir()) && !name.starts_with('.') {
            if let Ok(rd) = std::fs::read_dir(e.path()) {
                v.extend(
                    rd.flatten()
                        .filter(|f| f.file_type().is_ok_and(|t| t.is_file()))
                        .map(|f| format!("{name}/{}", f.file_name().to_string_lossy())),
                );
            }
        } else {
            v.push(name);
        }
    }
    Ok(v)
}

/// `--all`: every scenario of `dir` (and of its folders one level down) in
/// turn, each by a child robot of its own
/// (`--scenario FILE --out OUT/<name>` plus the other flags as given): its
/// own stand and profile, and a crash of one does not end the rest. The
/// summary goes to the screen and to `OUT/summary.txt`; the exit code is
/// `a11y_scenario::all_summary`'s.
fn run_all(a: &Args, dir: &Path, args: &[String]) -> i32 {
    let names = match names_in(dir) {
        Ok(v) => sc::scenario_files(v),
        Err(e) => {
            eprintln!("robot: {}: {e}", dir.display());
            return 2;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&a.out) {
        eprintln!("robot: {}: {e}", a.out.display());
        return 1;
    }
    // The flags every child gets: all but --all and --out (with its value).
    let mut pass: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(k) = it.next() {
        match k.split_once('=').map_or(k.as_str(), |(k, _)| k) {
            "--all" => {}
            "--out" => {
                if !k.contains('=') {
                    it.next();
                }
            }
            _ => pass.push(k.clone()),
        }
    }
    // The machines of `[stand] vm` boot only when asked for: a whole run
    // takes the same scenarios on this machine's stand.
    if !a.with_vm {
        pass.push("--no-vm".into());
    }
    // The machine was checked once for the whole run (`run`).
    if !a.skip_health {
        pass.push("--skip-health".into());
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(app().tool_name()));
    let mut results = Vec::new();
    let mut warned = Vec::new();
    for (i, file) in names.iter().enumerate() {
        let name = file.trim_end_matches(".toml").to_string();
        let out = a.out.join(&name);
        println!("[{}/{}] {name}", i + 1, names.len());
        let status = Command::new(&exe)
            .arg("--scenario")
            .arg(dir.join(file))
            .arg("--out")
            .arg(&out)
            .args(&pass)
            .stdout(Stdio::null())
            .status();
        let code = match status {
            Ok(s) => {
                use std::os::unix::process::ExitStatusExt;
                s.code().unwrap_or(128 + s.signal().unwrap_or(0))
            }
            Err(e) => {
                eprintln!("robot: {name}: {e}");
                1
            }
        };
        let warns = std::fs::read_to_string(out.join(sc::STEP_WARNINGS_FILE))
            .map(|t| t.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0);
        warned.push(warns);
        if code == 0 && warns > 0 {
            println!("      PASS ({warns} warning(s)) {name}");
        } else {
            println!("      {} {name}", sc::outcome_word(code));
        }
        results.push((
            name,
            code,
            out.join("report.txt").to_string_lossy().into_owned(),
        ));
    }
    let (summary, code) = sc::all_summary_warned(&results, &warned);
    print!("{summary}");
    let path = a.out.join("summary.txt");
    if let Err(e) = std::fs::write(&path, &summary) {
        eprintln!("robot: {}: {e}", path.display());
    }
    code
}

/// Runs the robot for `app` with the process's arguments and exits with the
/// robot's exit code (see the module documentation).
pub fn run(app_facts: Box<dyn crate::app::App>) -> ! {
    crate::keep_inherited_fds_from_children();
    crate::app::install(app_facts);
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Subcommands for every robot (playthrough, edge-check, …): src/commands.rs.
    crate::commands::dispatch(&args, crate::commands::Reach::AllRobots);
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            if !e.is_empty() {
                eprintln!("robot: {e}");
            }
            let r = app().tool_name();
            eprintln!(
                "usage: {r} [--out DIR] [--window PATH] [--sections a,b] [--query WORD] [--settle S] [--tabs N] [--language LANG]\n       {r} --scenario FILE [--out DIR] [--window PATH] [--language LANG] [--update-golden] [--display-client PATH] [--live {}] [--no-vm] [--vm-wait S] [--skip-health]\n       {r} --all[=DIR] [--out DIR] [--window PATH] [--language LANG] [--update-golden] [--display-client PATH] [--with-vm] [--skip-health]",
                sc::LIVE_CONFIRM_FLAG
            );
            eprint!(
                "{}",
                crate::commands::usage_lines(r, "       ", crate::commands::Reach::AllRobots)
            );
            std::process::exit(2);
        }
    };
    // A machine that lost its kernel modules, overheats or runs out of
    // room fails a run with errors that do not name the cause: check it
    // first. Not inside a VM stand (the host checked) nor for an audit.
    if (a.all.is_some() || a.scenario.is_some()) && !a.vm_guest && !a.skip_health {
        if let Err(e) = crate::machine_health::precheck() {
            eprintln!("robot: {e}");
            std::process::exit(1);
        }
    }
    if let Some(dir) = &a.all {
        std::process::exit(run_all(&a, dir, &args));
    }
    if let Some(vm) = &a.vm_console {
        match crate::vm_stand::console(vm, &a.out, a.vm_wait, 6) {
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("robot: {e}");
                std::process::exit(1);
            }
        }
    }
    let result = match &a.scenario {
        Some(p) => run_scenario(&a, p),
        None => run_audit(&a).map(|r| (r, 0)),
    };
    match result {
        Ok((report, code)) => {
            let path = a.out.join("report.txt");
            if let Err(e) = std::fs::write(&path, &report) {
                eprintln!("robot: {}: {e}", path.display());
                std::process::exit(1);
            }
            if a.scenario.is_none() {
                print!("{report}");
            }
            println!("report: {}", path.display());
            std::process::exit(code);
        }
        Err(e) => {
            eprintln!("robot: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xvfb_is_told_its_output_is_the_whole_screen() {
        assert_eq!(
            xvfb_crtc_args_for(true, (1920, 1200)),
            vec!["-crtcs".to_string(), "1@1920x1200".to_string()]
        );
        // An Xvfb that does not know the option is not given it: it would
        // refuse to start.
        assert!(xvfb_crtc_args_for(false, (1920, 1200)).is_empty());
    }

    #[test]
    fn a_scroll_bar_shows_only_what_the_window_shows() {
        // The page's bar of a 720 pixels high window says 200…771.
        assert_eq!(span_in_window((200, 771), (0, 720)), (200, 720));
        // A bar inside the window is its own span.
        assert_eq!(span_in_window((200, 600), (0, 720)), (200, 600));
        // Above the window's top too.
        assert_eq!(span_in_window((-40, 300), (0, 720)), (0, 300));
    }

    #[test]
    fn the_window_clips_the_items_of_a_flat_list() {
        let win = (0, 0, 800, 600);
        // Below the fold in the window's column: the window clips it.
        assert!(window_clips_flat_item((100, 900, 200, 40), win));
        // Above it too (a list scrolled down).
        assert!(window_clips_flat_item((100, -300, 200, 40), win));
        // Crossing the bottom edge, its middle inside: the window cuts it.
        assert!(window_clips_flat_item((100, 580, 200, 40), win));
        // Crossing the top edge too.
        assert!(window_clips_flat_item((100, -20, 200, 40), win));
        // On screen: nothing to scroll.
        assert!(!window_clips_flat_item((100, 100, 200, 40), win));
        // Touching the edge within the slack: whole.
        assert!(!window_clips_flat_item((100, 561, 200, 40), win));
        // Beside the window: not its column.
        assert!(!window_clips_flat_item((900, 900, 200, 40), win));
        // No place at all (an item hidden with visible: false).
        assert!(!window_clips_flat_item((100, 900, 0, 0), win));
    }

    #[test]
    fn a_strip_without_a_bar_clips_its_cards_across() {
        let win = (0, 1280);
        // Window ⊃ page 0…1280 ⊃ strip 200…900 (holds the cards' height).
        let ancestors = [(200, 300, 700, 120), (0, 0, 1280, 800)];
        // A card scrolled past the strip's left edge: the strip's span.
        assert_eq!(
            clip_across((60, 320, 120, 80), &ancestors, win),
            Some((200, 900))
        );
        assert_eq!(
            clip_across((950, 320, 120, 80), &ancestors, win),
            Some((200, 900))
        );
        // A card inside the strip: nothing clips it across.
        assert_eq!(clip_across((300, 320, 120, 80), &ancestors, win), None);
        // The strip reaches past the window: its span is cut to it.
        let wide = [(-400, 300, 2000, 120)];
        assert_eq!(
            clip_across((-600, 320, 120, 80), &wide, win),
            Some((0, 1280))
        );
        // Nested strips without a bar: every clip counts. The card overlaps
        // the inner strip (200…900) but the outer one ends at 800.
        let nested = [(200, 300, 700, 120), (0, 290, 800, 140)];
        let span = clip_across((850, 320, 100, 80), &nested, win).unwrap();
        assert_eq!(span, (200, 800));
        let mut f = crate::in_sight::SightFacts {
            showing: true,
            visible: true,
            rect: Some((850, 320, 100, 80)),
            window: Some((0, 0, 1280, 800)),
            port_x: Some(span),
            ..Default::default()
        };
        assert!(crate::in_sight::out_of_sight(&f).is_some());
        f.rect = Some((700, 320, 100, 80));
        assert_eq!(crate::in_sight::out_of_sight(&f), None);
        // An ancestor of no size says nothing.
        assert_eq!(clip_across((60, 320, 120, 80), &[(0, 0, 0, 0)], win), None);
    }

    #[test]
    fn the_wheel_turns_over_the_part_in_view() {
        let win = (0, 0, 1366, 700);
        // Wholly in view: its middle.
        assert_eq!(
            visible_middle((251, 300, 800, 62), win, None, None),
            Some((651, 331))
        );
        // Its lower part under the bottom of the window: the middle of the
        // 14 px that are seen, not 717 (below the window).
        assert_eq!(
            visible_middle((251, 686, 800, 62), win, Some((75, 700)), None),
            Some((651, 693))
        );
        // Cut by the visible span of its area and by the clipping ancestor.
        assert_eq!(
            visible_middle(
                (251, 50, 800, 62),
                win,
                Some((75, 700)),
                Some((0, 75, 1366, 625))
            ),
            Some((651, 93))
        );
        // Nothing of it is seen.
        assert_eq!(
            visible_middle((251, 780, 800, 62), win, Some((75, 700)), None),
            None
        );
        assert_eq!(visible_middle((1400, 300, 80, 20), win, None, None), None);
    }

    #[test]
    fn a_qt_without_the_bridge_is_told_apart() {
        assert!(has_atspi_bridge(b"..\0org.a11y.Bus\0.."));
        assert!(!has_atspi_bridge(b"org.gnome.desktop.a11y.interface"));
        assert!(!has_atspi_bridge(b""));
    }

    #[test]
    fn a_target_only_the_wheel_reaches_is_named_with_its_list() {
        let m = wheel_only("[page tab] «Wallpapers HD»", Some("[list] «»"), &[]);
        assert!(m.starts_with("[page tab] «Wallpapers HD» is reached only by the mouse wheel"));
        assert!(m.contains("its list [list] «» has no scroll bar"));
        assert!(m.contains("the window has no vertical scroll bar"));
        assert!(m.contains("touchpad"));
        // The page's bar beside a side panel moves the page, not the panel.
        let m = wheel_only("«Sounds»", None, &["(1350, 80, 12, 600)".to_string()]);
        assert!(m.contains("its list has no scroll bar"));
        assert!(m.contains("no scroll bar of the window moves it (1 tried: (1350, 80, 12, 600))"));
    }

    #[test]
    fn wheel_notches_are_spaced_but_the_first_is_not_delayed() {
        assert_eq!(notch_pause(0), Duration::ZERO);
        assert_eq!(notch_pause(1), WHEEL_NOTCH_PAUSE);
        assert_eq!(notch_pause(39), WHEEL_NOTCH_PAUSE);
        // Long enough to be separate wheel events, short enough that a
        // 50-notch step stays well under a second.
        assert!(WHEEL_NOTCH_PAUSE >= Duration::from_millis(10));
        assert!(WHEEL_NOTCH_PAUSE * 49 < Duration::from_secs(1));
    }

    #[test]
    fn role_numbers_have_the_role_names() {
        assert_eq!(role_name(43), Some("push button"));
        assert_eq!(role_name(37), Some("page tab"));
        assert_eq!(role_name(79), Some("entry"));
        assert_eq!(role_name(129), Some("push button menu"));
        assert_eq!(role_name(130), None);
    }

    #[test]
    fn xwininfo_children_are_read() {
        assert_eq!(
            xwininfo_child(
                "     0xc00000 \"waywallen screen\": (\"waywallen-x11\" \"waywallen-x11\")  1920x1200+0+0  +0+0"
            ),
            Some(("0xc00000", "waywallen screen"))
        );
        assert_eq!(
            xwininfo_child("     0x400001 (has no name): ()  1x1+-1+-1  +-1+-1"),
            Some(("0x400001", ""))
        );
        assert_eq!(
            xwininfo_child("  Root window id: 0x3c5 (the root window)"),
            None
        );
        assert_eq!(xwininfo_child("     12 children:"), None);
    }

    #[test]
    fn audit_counts_unnamed_and_unfocusable() {
        let on = |bits: &[u32]| bits.iter().fold(0u64, |s, b| s | 1u64 << b);
        let nodes = vec![
            Node {
                role: "push button".into(),
                states: on(&[STATE_SENSITIVE, STATE_SHOWING, STATE_FOCUSABLE]),
                ..Default::default()
            },
            Node {
                role: "push button".into(),
                name: "OK".into(),
                states: on(&[STATE_SENSITIVE, STATE_SHOWING]),
                ..Default::default()
            },
            Node {
                role: "check box".into(),
                description: "Dark theme".into(),
                states: on(&[STATE_SHOWING]),
                ..Default::default()
            },
            Node {
                role: "unknown".into(),
                actions: vec!["Press".into()],
                states: on(&[STATE_SHOWING]),
                ..Default::default()
            },
            Node {
                role: "label".into(),
                states: on(&[STATE_SHOWING]),
                ..Default::default()
            },
            Node {
                role: "push button".into(),
                name: "🔍".into(),
                states: on(&[STATE_SHOWING]),
                ..Default::default()
            },
            // A page of another section: in the tree, but not on screen.
            Node {
                role: "push button".into(),
                ..Default::default()
            },
        ];
        let a = audit(&nodes);
        assert_eq!((a.total, a.interactive), (6, 4));
        assert_eq!(a.symbol_only.len(), 1);
        assert_eq!(a.unnamed.len(), 1);
        assert_eq!(a.described_only.len(), 1);
        assert_eq!(a.not_focusable.len(), 1);
        assert_eq!(a.roleless.len(), 1);
    }

    #[test]
    fn args_inline_and_split() {
        let a = parse_args(&[
            "--sections=appear,steam".into(),
            "--query".into(),
            "cat".into(),
            "--tabs=5".into(),
        ])
        .unwrap();
        assert_eq!(a.sections, vec!["appear", "steam"]);
        assert_eq!(a.query, "cat");
        assert_eq!(a.tabs, 5);
        assert!(parse_args(&["--bogus".into()]).is_err());
    }

    #[test]
    fn a_vm_only_scenario_runs_in_its_guest_and_nowhere_else() {
        let with = |live: bool, no_vm: bool, guest: bool| {
            let mut a = parse_args(&[]).unwrap();
            (a.live, a.no_vm, a.vm_guest) = (live, no_vm, guest);
            a
        };
        // Inside the machine (--vm-guest is a live run there): it runs.
        assert!(!vm_only_skipped(&with(true, false, true), true));
        // On this machine's live session or stand: skipped.
        assert!(vm_only_skipped(&with(true, false, false), true));
        assert!(vm_only_skipped(&with(false, true, false), true));
        // The host that boots the machine, and scenarios without vm_only.
        assert!(!vm_only_skipped(&with(false, false, false), true));
        assert!(!vm_only_skipped(&with(true, false, false), false));
    }

    #[test]
    fn live_args_need_a_scenario_and_the_flag() {
        assert!(parse_args(&["--live".into()]).is_err());
        assert!(parse_args(&["--live".into(), "--scenario=x.toml".into()]).is_err());
        assert!(parse_args(&[sc::LIVE_CONFIRM_FLAG.into(), "--scenario=x.toml".into()]).is_err());
        let a = parse_args(&[
            "--live".into(),
            "--scenario=x.toml".into(),
            sc::LIVE_CONFIRM_FLAG.into(),
        ])
        .unwrap();
        assert!(a.live);
    }

    #[test]
    fn language_env() {
        let mut env = vec![
            ("LC_ALL".to_string(), "de_DE.UTF-8".to_string()),
            ("LANG".into(), "de_DE.UTF-8".into()),
        ];
        set_language(&mut env, "en");
        assert!(env.contains(&("LANGUAGE".into(), "en".into())));
        assert!(env.contains(&("LANG".into(), "en_US.UTF-8".into())));
        assert!(!env.iter().any(|(k, _)| k == "LC_ALL"));
        let mut env = Vec::new();
        set_language(&mut env, "de");
        assert!(env.contains(&("LANG".into(), "de_DE.UTF-8".into())));
    }

    #[test]
    fn app_daemon_names_and_ports() {
        let engine = crate::app::WallpaperEngine {
            system_daemon: Some("/usr/bin/waywallen".into()),
            fallback_daemons: vec![
                "/home/u/.local/share/flatpak/exports/bin/org.waywallen.waywallen".into(),
            ],
            ..Default::default()
        };
        let names = daemon_names(&engine);
        assert_eq!(names, ["waywallen", "org.waywallen.waywallen"]);
        assert!(is_daemon_process(
            "/usr/bin/waywallen",
            "/usr/bin/waywallen",
            &names
        ));
        // An AppImage runs its runtime but keeps its name in argv[0].
        assert!(is_daemon_process(
            "/tmp/.mount_x/AppRun",
            "waywallen",
            &names
        ));
        assert!(!is_daemon_process(
            "/usr/bin/waywallen-x11",
            "waywallen-x11",
            &names
        ));
        assert!(!is_daemon_process("/usr/bin/bwrap", "bwrap", &names));
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            ws_port(&argv(&["waywallen", "--ws-port", "4711"])),
            Some(4711)
        );
        assert_eq!(ws_port(&argv(&["waywallen", "--ws-port=4712"])), Some(4712));
        assert_eq!(ws_port(&argv(&["waywallen", "--no-ui"])), None);
        assert_eq!(ws_port(&argv(&["waywallen", "--ws-port"])), None);
    }

    /// The whole restart of a daemon the application started: found under
    /// the robot by name, stopped, started again with the same command line,
    /// environment and folder, now as the stand's own.
    #[test]
    fn restarts_a_daemon_the_application_started() {
        use std::os::unix::process::CommandExt;
        let name = format!("brighella-test-daemon-{}", std::process::id());
        let dir = std::env::temp_dir();
        let mut app_started = Command::new("sleep")
            .arg0(&name)
            .arg("30")
            .env("BRIGHELLA_TEST_MARK", "kept")
            .current_dir(&dir)
            .spawn()
            .unwrap();
        let names = vec![name.clone()];
        let pid = app_daemon(&names).unwrap();
        assert_eq!(pid, app_started.id());
        let out = std::env::temp_dir().join(format!("{name}-out"));
        std::fs::create_dir_all(&out).unwrap();
        let mut procs = StandProcs {
            out: out.clone(),
            ..Default::default()
        };
        let said = procs.stop_app_daemon(pid, "TERM").unwrap();
        assert!(said.contains(&format!("pid {pid}")), "{said}");
        assert!(app_started.try_wait().unwrap().is_some());
        assert!(app_daemon(&names).is_err(), "it is gone");
        // Its argv[0] names no file: the file it ran is started instead.
        assert_eq!(procs.daemon_argv[1..], ["30"]);
        assert_eq!(
            Path::new(&procs.daemon_argv[0]).file_name().unwrap(),
            "sleep"
        );
        assert!(procs
            .env
            .contains(&("BRIGHELLA_TEST_MARK".into(), "kept".into())));
        assert_eq!(procs.daemon_port, 0);
        let again = procs.start("daemon").unwrap();
        assert_ne!(again, pid);
        // Read it once it has run its program, not between fork and exec.
        std::thread::sleep(Duration::from_millis(300));
        let launch = process_launch(again).unwrap();
        assert_eq!(launch.0, procs.daemon_argv);
        assert!(launch
            .1
            .contains(&("BRIGHELLA_TEST_MARK".into(), "kept".into())));
        assert_eq!(
            launch.2.canonicalize().unwrap(),
            dir.canonicalize().unwrap()
        );
        // Now the stand's own: a second stop goes the usual way.
        procs.stop("daemon", "KILL").unwrap();
        assert!(process_gone(again));
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn descendants() {
        let me = std::process::id();
        assert!(is_descendant(me, me));
        assert!(parent_pid(me).is_some_and(|p| is_descendant(me, p)));
        assert!(!is_descendant(1, me));
    }
}

/// The tesseract models installed in `dir` (default: the system's
/// `/usr/share/tessdata`), by name: `eng`, `rus`, `chi_sim`…
fn tesseract_models(dir: Option<&Path>) -> Vec<String> {
    std::fs::read_dir(dir.unwrap_or(Path::new("/usr/share/tessdata")))
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .strip_suffix(".traineddata")
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `path` with every folder that holds one of `hide` replaced by a folder
/// under `farm` of links to all its OTHER entries: the window finds every
/// program of the machine but those. Nothing of the machine changes.
fn hide_programs(path: &str, hide: &[String], farm: &Path) -> Result<String, String> {
    if hide.is_empty() {
        return Ok(path.to_string());
    }
    let mut out = Vec::new();
    for (k, dir) in path.split(':').enumerate() {
        let d = Path::new(dir);
        if dir.is_empty() || !hide.iter().any(|h| d.join(h).exists()) {
            out.push(dir.to_string());
            continue;
        }
        let copy = farm.join(k.to_string());
        std::fs::create_dir_all(&copy).map_err(|e| format!("hide: {}: {e}", copy.display()))?;
        let entries = std::fs::read_dir(d).map_err(|e| format!("hide: {dir}: {e}"))?;
        for e in entries.flatten() {
            let name = e.file_name();
            if hide.iter().any(|h| name.to_str() == Some(h.as_str())) {
                continue;
            }
            let _ = std::os::unix::fs::symlink(e.path(), copy.join(&name));
        }
        out.push(copy.to_string_lossy().into_owned());
    }
    Ok(out.join(":"))
}

#[cfg(test)]
mod hide_tests {
    use super::hide_programs;

    #[test]
    fn a_hidden_program_leaves_the_path_and_the_rest_stays() {
        let base = std::env::temp_dir().join(format!("brighella-hide-{}", std::process::id()));
        let bin = base.join("bin");
        let other = base.join("other");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        for f in ["plasmashell", "kwin", "ls"] {
            std::fs::write(bin.join(f), "").unwrap();
        }
        std::fs::write(other.join("tool"), "").unwrap();
        let path = format!("{}:{}", bin.display(), other.display());
        let farm = base.join("farm");
        assert_eq!(hide_programs(&path, &[], &farm).unwrap(), path);
        let got = hide_programs(&path, &["plasmashell".into()], &farm).unwrap();
        let dirs: Vec<&str> = got.split(':').collect();
        assert_eq!(
            dirs[1],
            other.to_str().unwrap(),
            "a folder without it stays"
        );
        let copy = std::path::Path::new(dirs[0]);
        assert!(copy.starts_with(&farm));
        assert!(!copy.join("plasmashell").exists());
        assert!(copy.join("kwin").exists() && copy.join("ls").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_lock_after_a_counted_step_starts_by_the_label_as_written() {
        let scen = super::sc::parse(
            "name = \"t\"\n[stand]\nexpect_blocked = true\n[[stand.hold_lock]]\npath = \"/var/lib/dpkg/lock-frontend\"\nseconds = 5\nafter = \"clips: {count}\"\n\
             [[step]]\ndo = \"wait\"\nlabel = \"clips: {count}\"\ncontains = \"{count} clips\"\ncount_from = { command = [\"sh\", \"-c\", \"echo 3\"] }\n",
        )
        .unwrap();
        let after = scen.stand.hold_locks[0].after.as_deref();
        let written = &scen.steps[0];
        // What the step runs as: its counted label would never match.
        let counted = written.with_count(3);
        assert_eq!(counted.label, "clips: 3");
        assert_ne!(Some(counted.label.as_str()), after);
        assert_eq!(Some(super::lock_clock_label(written)), after);
    }
}
