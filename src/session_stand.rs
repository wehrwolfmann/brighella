//! The session stand (`[stand] session = "<kind>"`): a compositor session
//! of its own instead of the application window — for what happens AT LOGIN
//! (autostart records, compositor startup lines, the session's systemd
//! units), which no window step can see.
//!
//! What the stand raises, nothing of it shared with the person's session:
//!
//! * a `systemd --user` manager of its own (its own `XDG_RUNTIME_DIR`, HOME,
//!   config folders; units that would touch the machine — sound, keyring,
//!   updates — masked) in a delegated scope, with its own session bus;
//! * a headless compositor (`WLR_BACKENDS=headless`) started the way the
//!   kind names: bare, with the distribution's config, through sway-systemd,
//!   through uwsm, as niri's systemd service (`niri-session`)…
//!
//! Before the compositor starts, the application runs once with
//! [`crate::scenario::StandConfig::sync_args`] in the environment the session
//! will have, so it writes its autostart files by its own rules. Then the
//! PROGRAM of the records named in `[stand] beacon` is swapped for a beacon
//! (in the record's `Exec=` and in the application's managed blocks of the
//! compositor configs; the arguments, guards and units stay as written): the
//! beacon writes down every start and how it came (`how=direct`, or
//! `how=unit:<unit>` from its cgroup), so `starts` counts starts without a
//! heavy window per start.
//!
//! The stand also serves `org.freedesktop.Notifications` on the session
//! bus: it keeps what was shown and "clicks" a button (`ActionInvoked`) when
//! a `notification` step says so; `clipboard` reads the session's clipboard
//! (`wl-paste`).
//!
//! Some kinds need programs that distributions do not ship everywhere
//! (uwsm, sway-systemd's scripts): they come from a folder named by
//! `BRIGHELLA_SESSION_ASSETS` (`uwsm-prefix/`, `sway-systemd/`); without it
//! such a scenario is skipped, as a desktop stand without its desktop.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The kinds of session the stand starts.
pub const SESSION_KINDS: &[&str] = &[
    "sway",
    "sway-archconf",
    "sway-systemd",
    "sway-systemd-late",
    "sway-uwsm",
    "sway-dex",
    "labwc",
    "labwc-target",
    "labwc-uwsm",
    "wayfire",
    "river",
    "niri",
    "niri-session",
];

/// A REAL login instead of a stand session: `login:<command>` — inside a
/// VM stand's guest only (`--vm-guest`, the robot as root there): the user
/// [`LOGIN_USER`] logs in on tty[`LOGIN_TTY`] by the getty's autologin, as a
/// person at the console, and its login shell runs `<command>`
/// (`niri-session`, `Hyprland`, `sway`, `uwsm start hyprland-uwsm.desktop`).
/// The person's real systemd manager, logind session, seat and GPU — what
/// no headless stand has.
pub const LOGIN_PREFIX: &str = "login:";
/// The guest user of a real login (made if missing; the guest is thrown away).
pub const LOGIN_USER: &str = "bglogin";
/// The console of a real login.
pub const LOGIN_TTY: u32 = 3;

/// The command of a `login:` kind.
pub fn login_command(kind: &str) -> Option<&str> {
    kind.strip_prefix(LOGIN_PREFIX).map(str::trim)
}

/// Whether a `login:` command is plain words a login shell may run.
pub fn login_command_ok(cmd: &str) -> bool {
    !cmd.is_empty()
        && cmd
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || " -_.:/=".contains(c))
}

/// `login:gdm`: the user is logged in by the display manager GDM's own
/// autologin (an installed GNOME machine booted to a console): GDM starts
/// GNOME as it does after a person types the password.
pub const LOGIN_GDM: &str = "gdm";

/// GDM's configuration with the automatic login of `user` (the keys of the
/// `[daemon]` section replaced, the rest kept).
pub fn gdm_autologin(conf: &str, user: &str) -> String {
    let ours = format!("AutomaticLoginEnable=True\nAutomaticLogin={user}\n");
    let mut out = String::new();
    let mut section = String::new();
    let mut put = false;
    for line in conf.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            if section == "[daemon]" && !put {
                out.push_str(&ours);
                put = true;
            }
            section = t.to_string();
            out.push_str(line);
            out.push('\n');
            if section == "[daemon]" {
                out.push_str(&ours);
                put = true;
            }
            continue;
        }
        let key = t.split('=').next().unwrap_or("").trim();
        if section == "[daemon]" && (key == "AutomaticLoginEnable" || key == "AutomaticLogin") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    if !put {
        out.push_str("[daemon]\n");
        out.push_str(&ours);
    }
    out
}

/// The guest's OWN desktop session (`session = "here"`, a VM stand's guest
/// only): the session the live user is logged into (Plasma, GNOME…) with
/// its real notification service and clipboard; the scenario's files go
/// into the real HOME, `[stand] env` is added to the application's runs.
/// Nothing is counted by beacons there — the steps see what a person sees.
pub const HERE: &str = "here";

/// Whether the kind is valid: one of [`SESSION_KINDS`], `here` or
/// `login:<command>`.
pub fn kind_ok(kind: &str) -> bool {
    SESSION_KINDS.contains(&kind)
        || kind == HERE
        || login_command(kind).is_some_and(login_command_ok)
}

/// Desktop shells that show notifications, by their accessibility name.
pub const NOTIFICATION_HOSTS: &[&str] = &[
    "plasmashell",
    "gnome-shell",
    "Plasma",
    "cinnamon",
    "budgie-panel",
];

/// `XDG_CURRENT_DESKTOP` a real login's command gives its session.
pub fn login_desktop(cmd: &str) -> &'static str {
    let c = cmd.to_ascii_lowercase();
    if c == LOGIN_GDM {
        "GNOME"
    } else if c.contains("hyprland") {
        "Hyprland"
    } else if c.contains("niri") {
        "niri"
    } else if c.contains("labwc") {
        "labwc:wlroots"
    } else if c.contains("wayfire") {
        "Wayfire:wlroots"
    } else if c.contains("river") {
        "river"
    } else if c.contains("gnome") {
        "GNOME"
    } else {
        "sway"
    }
}

/// The getty drop-in's name: drop-ins apply in name order and the last
/// ExecStart wins, and a live ISO autologins its own user on every console
/// (LMDE: `getty@.service.d/zz-live-config_autologin.conf`), so it sorts
/// after any of theirs.
pub const AUTOLOGIN_DROPIN: &str = "zzzz-brighella-autologin.conf";

/// The getty drop-in that logs [`LOGIN_USER`] in on the console.
pub fn autologin_dropin(user: &str) -> String {
    format!(
        "[Service]\nExecStart=\nExecStart=-/sbin/agetty --autologin {user} --noclear %I $TERM\n"
    )
}

/// What the login shell's profile runs: the command, once (its exit does
/// not start it again), on that console only.
pub fn login_profile(cmd: &str, tty: u32) -> String {
    format!(
        "\n# brighella: a real login runs the session\n\
         if [ \"$(tty)\" = /dev/tty{tty} ] && [ ! -e \"$HOME/.brighella-login-done\" ]; then\n\
         \x20 touch \"$HOME/.brighella-login-done\"\n\
         \x20 exec {cmd} > \"$HOME/.brighella-login.log\" 2>&1\n\
         fi\n"
    )
}

/// Seconds the session runs before the first step: long enough for
/// sway-systemd's late start (6 s) and the guards' 5 s wait.
pub const DEFAULT_SESSION_WAIT_S: f64 = 16.0;

/// The folder of the programs some kinds need (see the module text).
pub const ASSETS_ENV: &str = "BRIGHELLA_SESSION_ASSETS";

/// Units of the stand's manager that would touch the machine (sound,
/// keyring, updates…): masked.
pub const MASKED_UNITS: &[&str] = &[
    "arch-update.timer",
    "dmemcg-booster-user.service",
    "xdg-user-dirs.service",
    "pipewire.socket",
    "pipewire.service",
    "pipewire-pulse.socket",
    "pipewire-pulse.service",
    "wireplumber.service",
    "speech-dispatcher.socket",
    "gnome-keyring-daemon.socket",
    "gnome-keyring-daemon.service",
    "p11-kit-server.socket",
    "pipewire-session-manager.service",
];

/// The compositor of a kind.
pub fn compositor_of(kind: &str) -> &'static str {
    match kind.split('-').next().unwrap_or("") {
        "sway" => "sway",
        "labwc" => "labwc",
        "wayfire" => "wayfire",
        "river" => "river",
        _ => "niri",
    }
}

/// `XDG_CURRENT_DESKTOP` of the session.
pub fn desktop_of(kind: &str) -> &'static str {
    if let Some(c) = login_command(kind) {
        return login_desktop(c);
    }
    match compositor_of(kind) {
        "sway" => "sway:wlroots",
        "labwc" => "labwc:wlroots",
        "wayfire" => "Wayfire:wlroots",
        "river" => "river",
        _ => "niri",
    }
}

/// Programs of this machine the kind needs (a niri session runs nested in a
/// headless sway: niri has no headless backend).
pub fn programs(kind: &str) -> Vec<&'static str> {
    let mut p = vec!["systemd-run", "systemctl", compositor_of(kind)];
    if compositor_of(kind) == "niri" {
        p.push("sway");
    }
    p
}

/// Whether the kind needs [`ASSETS_ENV`] (uwsm, sway-systemd).
pub fn needs_assets(kind: &str) -> bool {
    kind.ends_with("-uwsm") || kind.starts_with("sway-systemd")
}

/// The beacon: writes `<time> STAYS id=<id> how=<direct|unit:…> args=[…]`
/// into `log` and stays (as a tray program does).
pub fn beacon_script(id: &str, log: &str) -> String {
    format!(
        "#!/bin/sh\n\
         how=direct\n\
         [ -n \"${{INVOCATION_ID:-}}\" ] && how=\"unit:$(sed 's#.*/##' /proc/self/cgroup)\"\n\
         echo \"$(date +%T.%N) STAYS id={id} how=$how args=[$*] XDG_CURRENT_DESKTOP=${{XDG_CURRENT_DESKTOP:-}} WAYLAND_DISPLAY=${{WAYLAND_DISPLAY:-}}\" >> {log}\n\
         exec sleep 600\n",
        log = crate::util::shell_quote(log)
    )
}

/// The starts of `id` in the beacon log: the `how=` of each.
pub fn starts_of(log: &str, id: &str) -> Vec<String> {
    let tag = format!(" id={id} ");
    log.lines()
        .filter(|l| l.contains(" STAYS ") && l.contains(&tag))
        .filter_map(|l| {
            let h = l.split(" how=").nth(1)?;
            Some(h.split_whitespace().next()?.to_string())
        })
        .collect()
}

/// Whether the starts meet the step: `expect` of them, all by `how`.
pub fn judge_starts(starts: &[String], expect: u32, how: Option<&str>) -> Result<String, String> {
    let seen = format!("{} start(s): {}", starts.len(), starts.join(", "));
    if starts.len() != expect as usize {
        return Err(format!("expected {expect}, {seen}"));
    }
    if let Some(h) = how {
        let ok = starts.iter().all(|s| match h {
            "unit" => s.starts_with("unit:"),
            _ => s == "direct",
        });
        if !ok {
            return Err(format!("expected every start by {h}, {seen}"));
        }
    }
    Ok(seen)
}

/// The program (first word) of a record's `Exec=` and the value, `None` —
/// no `Exec=` in `[Desktop Entry]`.
pub fn exec_program(record: &str) -> Option<(String, String)> {
    let mut main = false;
    for l in record.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            main = t == "[Desktop Entry]";
            continue;
        }
        if let Some(v) = t.strip_prefix("Exec=").filter(|_| main) {
            let p = if let Some(rest) = v.strip_prefix('"') {
                rest.split('"').next().unwrap_or("").to_string()
            } else {
                v.split_whitespace().next().unwrap_or("").to_string()
            };
            return Some((p, v.to_string()));
        }
    }
    None
}

/// The record with its program swapped: `Err` — the program is not an
/// absolute path without spaces and quotes (only such a path is found again,
/// unambiguously, in the compositor lines).
pub fn swap_record(record: &str, beacon: &str) -> Result<(String, String), String> {
    let (prog, _) = exec_program(record).ok_or("the record has no Exec=")?;
    if !prog.starts_with('/') || prog.contains([' ', '\'', '"', '\\']) {
        return Err(format!(
            "the program \"{prog}\" is not an absolute path without spaces and quotes"
        ));
    }
    let mut out = String::new();
    let mut main = false;
    for l in record.split_inclusive('\n') {
        let t = l.trim();
        if t.starts_with('[') {
            main = t == "[Desktop Entry]";
        }
        if main && t.starts_with("Exec=") {
            out.push_str(&l.replacen(&prog, beacon, 1));
        } else {
            out.push_str(l);
        }
    }
    Ok((out, prog))
}

/// A `[stand] beacon` entry: `"<desktop id>"` or `"<desktop id>@<block>"`
/// — the application's managed block of the compositor configs whose lines
/// start the program (`rexon@rexon:tray` — the block `>>> rexon:tray`).
pub fn beacon_spec(entry: &str) -> (&str, Option<&str>) {
    match entry.split_once('@') {
        Some((id, block)) => (id, Some(block)),
        None => (entry, None),
    }
}

fn has_marker(line: &str, arrows: &str, marker: &str) -> bool {
    let tag = format!("{arrows} {marker}");
    line.match_indices(&tag).any(|(i, _)| {
        line[i + tag.len()..]
            .chars()
            .next()
            .is_none_or(|c| c.is_whitespace())
    })
}

/// A config with `program` swapped for `beacon` inside the application's
/// managed block `marker` (`… >>> <marker> …` to `… <<< <marker> …`) and in
/// the lines outside every block of the application (the person's own
/// lines: a start too). The application's OTHER blocks (`<prefix>:<other>`,
/// the same binary with other arguments) stay as they are.
pub fn swap_in_blocks(config: &str, marker: &str, program: &str, beacon: &str) -> String {
    let prefix = match marker.split_once(':') {
        Some((p, _)) => format!("{p}:"),
        None => marker.to_string(),
    };
    let opens_any = |l: &str| l.contains(&format!(">>> {prefix}"));
    let closes_any = |l: &str| l.contains(&format!("<<< {prefix}"));
    // None: outside the application's blocks; Some(true): in `marker`.
    let mut block: Option<bool> = None;
    let mut out = String::with_capacity(config.len());
    for l in config.split_inclusive('\n') {
        if opens_any(l) {
            block = Some(has_marker(l, ">>>", marker));
        } else if closes_any(l) {
            block = None;
        } else if block != Some(false) {
            out.push_str(&l.replace(program, beacon));
            continue;
        }
        out.push_str(l);
    }
    out
}

/// `KEY=VALUE` lines of `env` output (a value on one line only).
pub fn parse_env(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            let ok = !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            ok.then(|| (k.to_string(), v.to_string()))
        })
        .collect()
}

/// Folders of one session stand.
#[derive(Clone, Debug)]
pub struct Layout {
    /// Root of everything (short: sockets live in `rt`).
    pub root: PathBuf,
    pub home: PathBuf,
    pub rt: PathBuf,
    /// The beacons' log.
    pub beacon_log: PathBuf,
    /// The compositor's environment, written by the stand's own line.
    pub session_env: PathBuf,
}

impl Layout {
    pub fn new(root: &Path) -> Self {
        Layout {
            root: root.to_path_buf(),
            home: root.join("home"),
            rt: root.join("rt"),
            beacon_log: root.join("beacons.log"),
            session_env: root.join("session.env"),
        }
    }
    pub fn config(&self) -> PathBuf {
        self.home.join(".config")
    }
    pub fn data(&self) -> PathBuf {
        self.home.join(".local/share")
    }
    pub fn cache(&self) -> PathBuf {
        self.home.join(".cache")
    }
    pub fn state(&self) -> PathBuf {
        self.home.join(".local/state")
    }
    pub fn beacons(&self) -> PathBuf {
        self.root.join("beacons")
    }
    pub fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }

    /// The environment every process of the stand starts from (`env -i`).
    pub fn base_env(&self) -> Vec<(String, String)> {
        let p = |p: PathBuf| p.to_string_lossy().into_owned();
        vec![
            ("PATH".into(), "/usr/bin".into()),
            ("HOME".into(), p(self.home.clone())),
            ("USER".into(), std::env::var("USER").unwrap_or_default()),
            ("LANG".into(), "C.UTF-8".into()),
            ("XDG_RUNTIME_DIR".into(), p(self.rt.clone())),
            ("XDG_CONFIG_HOME".into(), p(self.config())),
            ("XDG_CONFIG_DIRS".into(), p(self.root.join("none"))),
            ("XDG_DATA_HOME".into(), p(self.data())),
            ("XDG_CACHE_HOME".into(), p(self.cache())),
            ("XDG_STATE_HOME".into(), p(self.state())),
        ]
    }

    /// The session bus of the stand's manager.
    pub fn bus(&self) -> String {
        format!("unix:path={}", self.rt.join("bus").display())
    }
}

/// One file the stand writes for the session (`mode` — `0o755` for scripts).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionFile {
    pub path: PathBuf,
    pub text: String,
    pub mode: u32,
}

/// The compositor's config files and the stand's own helpers for `kind`,
/// before the application's sync: the stand's line writes the compositor's
/// environment into [`Layout::session_env`]. `assets` — [`ASSETS_ENV`].
pub fn session_files(
    kind: &str,
    l: &Layout,
    assets: Option<&Path>,
) -> Result<Vec<SessionFile>, String> {
    let cfg = l.config();
    let envf = l.session_env.display().to_string();
    let f = |path: PathBuf, text: String| SessionFile {
        path,
        text,
        mode: 0o644,
    };
    let x = |path: PathBuf, text: String| SessionFile {
        path,
        text,
        mode: 0o755,
    };
    let asset = |rel: &str| -> Result<PathBuf, String> {
        let a = assets.ok_or_else(|| format!("{kind} needs {ASSETS_ENV}"))?;
        let p = a.join(rel);
        if p.exists() {
            Ok(p)
        } else {
            Err(format!("{ASSETS_ENV}: no {}", p.display()))
        }
    };
    let mut out = Vec::new();
    match compositor_of(kind) {
        "sway" => {
            let mut c = format!("output HEADLESS-1 resolution 1280x800\nexec env > {envf}\n");
            match kind {
                "sway-uwsm" => {
                    let uwsm = asset("uwsm-prefix/bin/uwsm")?;
                    c.push_str(&format!("exec {} finalize\n", uwsm.display()));
                }
                "sway-archconf" | "sway-dex" => {
                    let sys = std::fs::read_to_string("/etc/sway/config.d/50-systemd-user.conf")
                        .map_err(|e| format!("/etc/sway/config.d/50-systemd-user.conf: {e}"))?;
                    c.push_str(&sys);
                    if !c.ends_with('\n') {
                        c.push('\n');
                    }
                    if kind == "sway-dex" {
                        // dex itself is not on this machine: a stand stub of
                        // the same name runs the records as `dex -a` would.
                        let dex = l.bin().join("dex");
                        c.push_str(&format!("exec {} -a\n", dex.display()));
                        out.push(x(dex, dex_stub(&cfg)));
                    }
                }
                "sway-systemd" | "sway-systemd-late" => {
                    let ss = asset("sway-systemd")?;
                    for t in ["sway-session.target", "sway-session-shutdown.target", "sway-xdg-autostart.target"] {
                        let text = std::fs::read_to_string(ss.join("units").join(t))
                            .map_err(|e| format!("sway-systemd {t}: {e}"))?;
                        out.push(f(cfg.join("systemd/user").join(t), text));
                    }
                    let src = ss.join("src");
                    let conf = |name: &str| -> Result<String, String> {
                        std::fs::read_to_string(ss.join("config.d").join(name))
                            .map_err(|e| format!("sway-systemd {name}: {e}"))
                    };
                    let wait = l.bin().join("wait-sni-ready");
                    let delay = if kind == "sway-systemd-late" { 6 } else { 0 };
                    out.push(x(wait.clone(), format!("#!/bin/sh\nsleep {delay}\n")));
                    for (name, text) in [
                        ("10-systemd-session.conf.in", conf("10-systemd-session.conf.in")?),
                        ("95-xdg-desktop-autostart.conf.in", conf("95-xdg-desktop-autostart.conf.in")?),
                    ] {
                        let _ = name;
                        let t = text
                            .replace("@execdir@/wait-sni-ready", &wait.display().to_string())
                            .replace("@execdir@", &src.display().to_string());
                        for line in t.lines().filter(|l| !l.starts_with('#')) {
                            c.push_str(line);
                            c.push('\n');
                        }
                    }
                }
                _ => {}
            }
            out.push(f(cfg.join("sway/config"), c));
        }
        "labwc" => {
            let mut a = format!("env > {envf} &\n");
            if kind == "labwc-target" {
                a.push_str("systemctl --user --no-block start labwc-session.target\n");
            }
            if kind == "labwc-uwsm" {
                asset("uwsm-prefix/bin/uwsm")?;
            }
            out.push(f(cfg.join("labwc/autostart"), a));
        }
        "wayfire" => out.push(f(
            cfg.join("wayfire.ini"),
            format!("[core]\nplugins = autostart\n\n[autostart]\nautostart_wf_shell = false\nstand_env = env > {envf}\n"),
        )),
        "river" => out.push(x(cfg.join("river/init"), format!("#!/bin/sh\nenv > {envf} &\n"))),
        _ => {
            let mut c = String::new();
            if kind == "niri-session" {
                // What niri-session does, emulated (`niri --session` panics
                // nested in another compositor): niri imports its environment
                // into the manager, and only then is the service ready. A
                // READY from a spawned `systemd-notify` is not used: niri
                // moves what it spawns into scopes of their own, outside the
                // service's cgroup, and the manager ignores it (a stuck
                // `activating`, 09.12.2026). The service's own ExecStartPost
                // waits for the import instead.
                c.push_str(
                    "spawn-sh-at-startup \"systemctl --user import-environment WAYLAND_DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE NIRI_SOCKET\"\n",
                );
                out.push(f(
                    cfg.join("systemd/user/niri.service.d/stand.conf"),
                    format!(
                        "[Service]\nType=simple\nExecStart=\nExecStart=/usr/bin/niri -c {}/niri/config.kdl\nExecStartPost=/bin/sh -c 'until systemctl --user show-environment | grep -q ^NIRI_SOCKET=; do sleep 0.1; done'\nTimeoutStartSec=30\nEnvironment=WAYLAND_DISPLAY=wayland-1 XDG_CURRENT_DESKTOP=niri XDG_SESSION_TYPE=wayland NIRI_DISABLE_SYSTEM_MANAGER_NOTIFY=1\n",
                        cfg.display()
                    ),
                ));
            }
            c.push_str(&format!("spawn-sh-at-startup \"env > {envf}\"\n"));
            out.push(f(cfg.join("niri/config.kdl"), c));
            out.push(f(
                cfg.join("psway/config"),
                "output HEADLESS-1 resolution 1280x800\n".into(),
            ));
        }
    }
    for u in MASKED_UNITS {
        out.push(SessionFile {
            path: cfg.join("systemd/user").join(u),
            text: String::new(),
            mode: 0, // a link to /dev/null
        });
    }
    if needs_assets(kind) && kind.ends_with("-uwsm") {
        let units = asset("uwsm-prefix/lib/systemd/user")?;
        for e in std::fs::read_dir(&units)
            .map_err(|e| format!("{}: {e}", units.display()))?
            .flatten()
        {
            let text = std::fs::read_to_string(e.path()).unwrap_or_default();
            out.push(f(l.data().join("systemd/user").join(e.file_name()), text));
        }
    }
    Ok(out)
}

/// The `dex -a` stand-in: runs every record of `~/.config/autostart` that is
/// not `Hidden=true` and whose `OnlyShowIn=`/`NotShowIn=` let the session's
/// desktop through (the first word of `XDG_CURRENT_DESKTOP`).
fn dex_stub(cfg: &Path) -> String {
    format!(
        r#"#!/bin/sh
# Stand stand-in for `dex -a` (dex is not installed here).
d=${{XDG_CURRENT_DESKTOP%%:*}}
for f in "{}"/autostart/*.desktop; do
  [ -f "$f" ] || continue
  grep -qx 'Hidden=true' "$f" && continue
  o=$(sed -n 's/^OnlyShowIn=//p' "$f"); n=$(sed -n 's/^NotShowIn=//p' "$f")
  if [ -n "$o" ]; then case ";$o" in *";$d;"*) ;; *) continue ;; esac; fi
  if [ -n "$n" ]; then case ";$n" in *";$d;"*) continue ;; esac; fi
  e=$(sed -n 's/^Exec=//p' "$f" | head -n 1)
  sh -c "exec $e" &
done
"#,
        cfg.display()
    )
}

// ── the stand's notification service ────────────────────────────────────

/// One notification the stand received.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Note {
    pub id: u32,
    pub summary: String,
    pub body: String,
    /// `(key, label)` pairs.
    pub actions: Vec<(String, String)>,
}

impl Note {
    /// Whether the title and text hold every word.
    pub fn matches(&self, words: &[String]) -> bool {
        let t = format!("{}\n{}", self.summary, self.body);
        words.iter().all(|w| t.contains(w.as_str()))
    }
}

/// `actions` of `Notify` (`[key, label, key, label…]`) as pairs.
pub fn action_pairs(raw: &[String]) -> Vec<(String, String)> {
    raw.chunks(2)
        .map(|c| (c[0].clone(), c.get(1).cloned().unwrap_or_default()))
        .collect()
}

pub type Notes = Arc<Mutex<Vec<Note>>>;

struct Notifications {
    notes: Notes,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        _app_name: String,
        replaces_id: u32,
        _app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        _hints: HashMap<String, zbus::zvariant::OwnedValue>,
        _expire_timeout: i32,
    ) -> u32 {
        let mut n = self.notes.lock().unwrap();
        let id = if replaces_id > 0 {
            replaces_id
        } else {
            n.len() as u32 + 1
        };
        n.push(Note {
            id,
            summary,
            body,
            actions: action_pairs(&actions),
        });
        id
    }

    fn get_capabilities(&self) -> Vec<String> {
        vec!["actions".into(), "body".into()]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "brighella".into(),
            "brighella".into(),
            "1".into(),
            "1.2".into(),
        )
    }

    fn close_notification(&self, _id: u32) {}
}

/// Serves the notification service on `address`; the connection serves
/// while it is kept.
pub fn serve_notifications(address: &str) -> Result<(zbus::blocking::Connection, Notes), String> {
    let notes: Notes = Default::default();
    let conn = zbus::blocking::connection::Builder::address(address)
        .and_then(|b| {
            b.name("org.freedesktop.Notifications")?
                .serve_at(
                    "/org/freedesktop/Notifications",
                    Notifications {
                        notes: notes.clone(),
                    },
                )?
                .build()
        })
        .map_err(|e| format!("the notification service: {e}"))?;
    Ok((conn, notes))
}

/// "Clicks" the button `key` of notification `id`: `ActionInvoked`, then
/// `NotificationClosed` (reason 2: dismissed by the user).
pub fn press(conn: &zbus::blocking::Connection, id: u32, key: &str) -> Result<(), String> {
    let path = "/org/freedesktop/Notifications";
    let iface = "org.freedesktop.Notifications";
    conn.emit_signal(
        None::<zbus::names::BusName>,
        path,
        iface,
        "ActionInvoked",
        &(id, key),
    )
    .and_then(|()| {
        conn.emit_signal(
            None::<zbus::names::BusName>,
            path,
            iface,
            "NotificationClosed",
            &(id, 2u32),
        )
    })
    .map_err(|e| format!("pressing {key}: {e}"))
}

// ── the run ─────────────────────────────────────────────────────────────

use crate::scenario::{Action, Scenario, StandDirs};
use std::fmt::Write as _;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn which(p: &str) -> Option<PathBuf> {
    std::env::var("PATH")
        .ok()?
        .split(':')
        .map(|d| Path::new(d).join(p))
        .find(|f| f.is_file())
}

/// The processes of this user whose environment has `HOME=<home>`: what the
/// stand started (its HOME is its own), never anything of the person.
pub fn stand_pids(home: &Path) -> Vec<u32> {
    let me = std::process::id();
    let tag = format!("HOME={}", home.display());
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    rd.flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&p| p != me)
        .filter(|p| {
            std::fs::read(format!("/proc/{p}/environ"))
                .map(|b| b.split(|&c| c == 0).any(|v| v == tag.as_bytes()))
                .unwrap_or(false)
        })
        .collect()
}

/// The stand while it runs; dropping it ends the session and every process
/// of the stand (by PID, found by the stand's own HOME).
pub struct SessionStand {
    pub kind: String,
    pub l: Layout,
    /// The compositor's environment (from [`Layout::session_env`]).
    pub env: Vec<(String, String)>,
    pub notes: Vec<String>,
    children: Vec<Child>,
    notifications: Option<(zbus::blocking::Connection, Notes)>,
    /// A real login (`login:`): its user (name, uid, gid).
    login: Option<(String, u32, u32)>,
    /// The guest's own session (`here`): the robot's environment with the
    /// scenario's `[stand] env` on top.
    here_env: Option<Vec<(String, String)>>,
}

impl SessionStand {
    /// The environment a process of the session starts from: the stand's
    /// own, or the login user's as a login gives it.
    fn base_env(&self) -> Vec<(String, String)> {
        if let Some(e) = &self.here_env {
            return e.clone();
        }
        match &self.login {
            None => self.l.base_env(),
            Some((user, _, _)) => {
                let p = |p: &PathBuf| p.to_string_lossy().into_owned();
                vec![
                    ("PATH".into(), "/usr/local/bin:/usr/bin:/bin".into()),
                    ("HOME".into(), p(&self.l.home)),
                    ("USER".into(), user.clone()),
                    ("LOGNAME".into(), user.clone()),
                    ("LANG".into(), "C.UTF-8".into()),
                    ("XDG_RUNTIME_DIR".into(), p(&self.l.rt)),
                ]
            }
        }
    }

    /// A command of the session: as the login user in a real login.
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut c = Command::new(program);
        if let Some((_, uid, gid)) = &self.login {
            use std::os::unix::process::CommandExt;
            c.uid(*uid).gid(*gid);
        }
        c
    }

    fn systemctl(&self, args: &[&str]) -> std::process::Output {
        let mut c = self.command("systemctl");
        c.env_clear()
            .envs(self.base_env())
            .env("DBUS_SESSION_BUS_ADDRESS", self.l.bus());
        c.arg("--user").args(args);
        c.output().unwrap_or_else(|e| std::process::Output {
            status: Default::default(),
            stdout: Vec::new(),
            stderr: e.to_string().into_bytes(),
        })
    }

    /// The environment the session's programs have: the base, the bus, the
    /// compositor's variables.
    pub fn session_env(&self) -> Vec<(String, String)> {
        if let Some(e) = &self.here_env {
            return e.clone();
        }
        let mut e = self.base_env();
        e.push(("DBUS_SESSION_BUS_ADDRESS".into(), self.l.bus()));
        e.push(("XDG_CURRENT_DESKTOP".into(), desktop_of(&self.kind).into()));
        e.push(("XDG_SESSION_TYPE".into(), "wayland".into()));
        const TAKE: &[&str] = &[
            "WAYLAND_DISPLAY",
            "SWAYSOCK",
            "NIRI_SOCKET",
            "LABWC_PID",
            "WAYFIRE_CONFIG_FILE",
            "XDG_CURRENT_DESKTOP",
            "DISPLAY",
        ];
        for (k, v) in &self.env {
            if TAKE.contains(&k.as_str()) {
                e.retain(|(x, _)| x != k);
                e.push((k.clone(), v.clone()));
            }
        }
        e
    }
}

impl Drop for SessionStand {
    fn drop(&mut self) {
        if self.here_env.is_some() {
            // The guest's own desktop: nothing of it is the stand's to end.
            return;
        }
        if self.login.is_some() {
            // A real login stays: the guest's last screen shows it, and the
            // whole machine goes down after the run.
            return;
        }
        let _ = self.systemctl(&["exit"]);
        std::thread::sleep(Duration::from_secs(1));
        for c in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
        // Everything left with the stand's HOME: by PID, ours only.
        for _ in 0..3 {
            let left = stand_pids(&self.l.home);
            if left.is_empty() {
                break;
            }
            for p in left {
                unsafe {
                    libc::kill(p as i32, libc::SIGKILL);
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        self.notifications = None;
    }
}

/// The least time a foreground `run` gets before it is stopped (its step's
/// `timeout` when longer): a program of the session may take a while, but
/// one that waits for an answer nobody gives must not hang the run.
pub const FOREGROUND_RUN_MIN: Duration = Duration::from_secs(120);

fn spawn(cmd: &mut Command, log: &Path) -> Result<Child, String> {
    let f = std::fs::File::create(log).map_err(|e| format!("{}: {e}", log.display()))?;
    let g = f.try_clone().map_err(|e| e.to_string())?;
    cmd.stdin(Stdio::null()).stdout(f).stderr(g);
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn()
        .map_err(|e| format!("{:?}: {e}", cmd.get_program()))
}

fn wait_for(what: impl Fn() -> bool, secs: f64) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        if what() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    what()
}

fn write_file(f: &SessionFile) -> Result<(), String> {
    if let Some(d) = f.path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    if f.mode == 0 {
        let _ = std::fs::remove_file(&f.path);
        return std::os::unix::fs::symlink("/dev/null", &f.path)
            .map_err(|e| format!("{}: {e}", f.path.display()));
    }
    std::fs::write(&f.path, &f.text).map_err(|e| format!("{}: {e}", f.path.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&f.path, std::fs::Permissions::from_mode(f.mode))
        .map_err(|e| e.to_string())
}

/// The application's files of the session after the sync: its autostart
/// records and the compositor configs (what the report shows).
fn written_files(l: &Layout) -> Vec<PathBuf> {
    let c = l.config();
    let mut v: Vec<PathBuf> = std::fs::read_dir(c.join("autostart"))
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.sort();
    for f in [
        "sway/config",
        "labwc/autostart",
        "wayfire.ini",
        "river/init",
        "niri/config.kdl",
        "hypr/hyprland.conf",
    ] {
        if c.join(f).is_file() {
            v.push(c.join(f));
        }
    }
    v
}

/// Swaps the programs of `[stand] beacon` for beacons; notes what it did.
fn place_beacons(l: &Layout, beacons: &[String], notes: &mut Vec<String>) -> Result<(), String> {
    let configs = written_files(l);
    for entry in beacons {
        let (id, block) = beacon_spec(entry);
        let rec_path = l.config().join("autostart").join(format!("{id}.desktop"));
        let rec = std::fs::read_to_string(&rec_path)
            .map_err(|e| format!("beacon {id}: {}: {e}", rec_path.display()))?;
        let (_, prog) = swap_record(&rec, "/x").map_err(|e| format!("beacon {id}: {e}"))?;
        let name = Path::new(&prog)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = l.beacons().join(id);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let b = dir.join(name);
        write_file(&SessionFile {
            path: b.clone(),
            text: beacon_script(id, &l.beacon_log.display().to_string()),
            mode: 0o755,
        })?;
        let bs = b.display().to_string();
        let (new, _) = swap_record(&rec, &bs)?;
        std::fs::write(&rec_path, new).map_err(|e| e.to_string())?;
        let mut swapped = vec![rec_path.display().to_string()];
        if let Some(m) = block {
            for c in configs
                .iter()
                .filter(|c| !c.starts_with(l.config().join("autostart")))
            {
                let t = std::fs::read_to_string(c).unwrap_or_default();
                let n = swap_in_blocks(&t, m, &prog, &bs);
                if n != t {
                    std::fs::write(c, n).map_err(|e| e.to_string())?;
                    swapped.push(c.display().to_string());
                }
            }
        }
        notes.push(format!(
            "beacon {id}: {prog} → {bs} in {}",
            swapped.join(", ")
        ));
    }
    Ok(())
}

impl SessionStand {
    /// Raises the stand: files, the application's sync, beacons, the
    /// manager, the notification service, the compositor.
    pub fn start(
        kind: &str,
        scen: &Scenario,
        app_bin: &Path,
        root: &Path,
        out: &Path,
        assets: Option<&Path>,
        journal: &mut dyn FnMut(&str),
    ) -> Result<SessionStand, String> {
        let l = Layout::new(root);
        let _ = std::fs::remove_dir_all(root);
        for d in [
            l.config().join("autostart"),
            l.data(),
            l.cache(),
            l.state(),
            l.rt.clone(),
            l.bin(),
            root.join("none"),
        ] {
            std::fs::create_dir_all(&d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&l.rt, std::fs::Permissions::from_mode(0o700));
        let mut st = SessionStand {
            kind: kind.to_string(),
            l: l.clone(),
            env: Vec::new(),
            notes: Vec::new(),
            children: Vec::new(),
            notifications: None,
            login: None,
            here_env: None,
        };
        for f in session_files(kind, &l, assets)? {
            write_file(&f)?;
        }
        let dirs = st.dirs();
        for f in &scen.stand.files {
            let p = dirs
                .resolve(&f.path)
                .ok_or_else(|| format!("[[stand.file]] {}", f.path))?;
            let text = match &f.from {
                Some(from) => std::fs::read_to_string(from).map_err(|e| format!("{from}: {e}"))?,
                // `{app}`: the application's binary (the record's program).
                None => dirs.fill(&f.text, &app_bin.display().to_string()),
            };
            // At a config the stand writes for the session (the compositor's):
            // the scenario's text is the person's part, the stand's own lines
            // (the screen, the environment, the session's kind) follow it.
            let p = PathBuf::from(p);
            let (text, mode) = match std::fs::read_to_string(&p) {
                Ok(own) if p.starts_with(l.config()) => {
                    use std::os::unix::fs::PermissionsExt;
                    let m = std::fs::metadata(&p)
                        .map(|m| m.permissions().mode() & 0o777)
                        .unwrap_or(0o644);
                    (format!("{}\n{own}", text.trim_end()), m)
                }
                _ => (text, if f.exec { 0o755 } else { 0o644 }),
            };
            write_file(&SessionFile {
                path: p,
                text,
                mode,
            })?;
        }
        let desk = desktop_of(kind);
        if !scen.stand.sync_args.is_empty() {
            let o = Command::new(app_bin)
                .env_clear()
                .envs(l.base_env())
                .envs(scen.stand.env.iter())
                .env("XDG_CURRENT_DESKTOP", desk)
                .env("XDG_SESSION_TYPE", "wayland")
                .args(&scen.stand.sync_args)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("{}: {e}", app_bin.display()))?;
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            let _ = std::fs::write(out.join("sync.txt"), &text);
            journal(&format!(
                "sync: {} {} → exit {} ({} line(s) of output, sync.txt)",
                app_bin.display(),
                scen.stand.sync_args.join(" "),
                o.status.code().unwrap_or(-1),
                text.lines().count()
            ));
            if !o.status.success() {
                return Err(format!("the sync failed: {}", text.trim()));
            }
        }
        // What the application wrote, before the beacons: for the report.
        let mut written = String::new();
        for f in written_files(&l) {
            let _ = writeln!(
                written,
                "== {}\n{}",
                f.display(),
                std::fs::read_to_string(&f).unwrap_or_default()
            );
        }
        let _ = std::fs::write(out.join("written.txt"), written);
        let mut notes = Vec::new();
        place_beacons(&l, &scen.stand.beacon, &mut notes)?;
        st.notes.extend(notes);

        // The manager: a delegated scope of its own, nothing of the person's.
        let unit = format!(
            "brighella-session-{}-{}",
            std::process::id(),
            root.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        );
        let mut m = Command::new("systemd-run");
        m.args([
            "--user",
            "--scope",
            "-p",
            "Delegate=yes",
            "--quiet",
            &format!("--unit={unit}"),
            "--",
            "env",
            "-i",
        ]);
        m.args(l.base_env().iter().map(|(k, v)| format!("{k}={v}")));
        m.arg("/usr/lib/systemd/systemd").arg("--user");
        st.children.push(spawn(&mut m, &out.join("manager.log"))?);
        let rt = l.rt.clone();
        if !wait_for(
            || rt.join("systemd/private").exists() && rt.join("bus").exists(),
            15.0,
        ) {
            return Err("the stand's systemd --user did not start (manager.log)".into());
        }
        st.notes.push(format!(
            "systemd --user of the stand in scope {unit}.scope, bus {}",
            l.bus()
        ));
        st.notifications = Some(serve_notifications(&l.bus())?);

        // The compositor.
        let mut cenv = l.base_env();
        cenv.extend(scen.stand.env.iter().map(|(k, v)| (k.clone(), v.clone())));
        cenv.extend([
            ("DBUS_SESSION_BUS_ADDRESS".to_string(), l.bus()),
            ("XDG_CURRENT_DESKTOP".into(), desk.into()),
            ("XDG_SESSION_TYPE".into(), "wayland".into()),
            ("WLR_BACKENDS".into(), "headless".into()),
            ("WLR_RENDERER".into(), "pixman".into()),
            ("WLR_LIBINPUT_NO_DEVICES".into(), "1".into()),
            ("LABWC_UPDATE_ACTIVATION_ENV".into(), "1".into()),
        ]);
        let cfg = l.config();
        let clog = out.join("compositor.log");
        let comp = compositor_of(kind);
        if comp == "niri" {
            // niri has no headless backend: it runs as a window of a headless sway.
            let mut p = Command::new("sway");
            p.env_clear().envs(l.base_env()).envs([
                ("WLR_BACKENDS", "headless"),
                ("WLR_RENDERER", "gles2"),
                ("WLR_LIBINPUT_NO_DEVICES", "1"),
            ]);
            p.arg("-c").arg(cfg.join("psway/config"));
            st.children.push(spawn(&mut p, &out.join("parent.log"))?);
            if !wait_for(|| rt.join("wayland-1").exists(), 10.0) {
                return Err("the headless sway under niri did not start (parent.log)".into());
            }
        }
        match kind {
            "niri-session" => {
                st.systemctl(&["daemon-reload"]);
                let o = st.systemctl(&["start", "--no-block", "niri.service"]);
                if !o.status.success() {
                    return Err(format!(
                        "niri.service: {}",
                        String::from_utf8_lossy(&o.stderr)
                    ));
                }
            }
            "sway-uwsm" | "labwc-uwsm" => {
                let prefix = assets.ok_or("no assets")?.join("uwsm-prefix/bin");
                let mut c = Command::new(prefix.join("uwsm"));
                cenv.retain(|(k, _)| k != "PATH");
                cenv.push(("PATH".into(), format!("{}:/usr/bin", prefix.display())));
                c.env_clear()
                    .envs(cenv.clone())
                    .args(["start", "-e", "-D", desk, "--", comp]);
                st.children.push(spawn(&mut c, &clog)?);
            }
            _ => {
                let mut c = Command::new(comp);
                c.env_clear().envs(cenv.clone());
                if comp == "niri" {
                    c.env("WAYLAND_DISPLAY", "wayland-1");
                }
                match comp {
                    "sway" => {
                        c.arg("-c").arg(cfg.join("sway/config"));
                    }
                    "wayfire" => {
                        c.arg("-c").arg(cfg.join("wayfire.ini"));
                    }
                    "niri" => {
                        c.arg("-c").arg(cfg.join("niri/config.kdl"));
                    }
                    _ => {}
                }
                st.children.push(spawn(&mut c, &clog)?);
            }
        }
        let envf = l.session_env.clone();
        if !wait_for(|| std::fs::metadata(&envf).is_ok_and(|m| m.len() > 0), 20.0) {
            st.collect(out);
            return Err(format!(
                "the {kind} session did not start (compositor.log, jobs.txt)"
            ));
        }
        std::thread::sleep(Duration::from_millis(300));
        st.env = parse_env(&std::fs::read_to_string(&envf).unwrap_or_default());
        let wd = st
            .env
            .iter()
            .find(|(k, _)| k == "WAYLAND_DISPLAY")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        journal(&format!("session {kind}: up, WAYLAND_DISPLAY={wd}"));
        Ok(st)
    }

    fn dirs(&self) -> StandDirs {
        let s = |p: PathBuf| p.to_string_lossy().into_owned();
        StandDirs {
            home: s(self.l.home.clone()),
            config: s(self.l.config()),
            data: s(self.l.data()),
            cache: s(self.l.cache()),
            state: s(self.l.state()),
        }
    }

    /// Writes down what the session ended with: units, the manager's
    /// environment, the beacons, the guard's logs.
    pub fn collect(&self, out: &Path) {
        let u = self.systemctl(&[
            "list-units",
            "--no-pager",
            "--all",
            "app-*",
            "xdg-desktop-autostart.target",
            "graphical-session.target",
        ]);
        let e = self.systemctl(&["show-environment"]);
        let _ = std::fs::write(out.join("units.txt"), [u.stdout, u.stderr].concat());
        let _ = std::fs::write(out.join("manager-env.txt"), e.stdout);
        // Jobs left waiting and the session's own unit: why a unit did not run.
        let j = self.systemctl(&["list-jobs", "--no-pager"]);
        let mut st = self.systemctl(&[
            "status",
            "--no-pager",
            "-n",
            "0",
            "graphical-session.target",
            "xdg-desktop-autostart.target",
        ]);
        if self.kind == "niri-session" {
            st.stdout.extend(
                self.systemctl(&["status", "--no-pager", "-n", "0", "niri.service"])
                    .stdout,
            );
        }
        let _ = std::fs::write(out.join("jobs.txt"), [j.stdout, st.stdout].concat());
        let _ = std::fs::copy(&self.l.beacon_log, out.join("beacons.log"));
        let helpers = self.l.rt.join("autostart-helpers");
        let mut h = String::new();
        if let Ok(rd) = std::fs::read_dir(&helpers) {
            for f in rd.flatten() {
                let _ = writeln!(
                    h,
                    "== {}\n{}",
                    f.path().display(),
                    std::fs::read_to_string(f.path()).unwrap_or_default()
                );
            }
        }
        let _ = std::fs::write(out.join("guard-logs.txt"), h);
    }
}

enum Outcome {
    Pass(String),
    Fail(String),
}

/// Runs one step of a session stand.
fn step(
    st: &mut SessionStand,
    a: &Action,
    timeout: Duration,
    app_bin: &Path,
    out: &Path,
    n: usize,
) -> Outcome {
    match a {
        Action::Sleep(d) => {
            std::thread::sleep(*d);
            Outcome::Pass(String::new())
        }
        Action::Note(_) => Outcome::Pass(String::new()),
        Action::Starts {
            program,
            expect,
            how,
        } => {
            let read = || {
                starts_of(
                    &std::fs::read_to_string(&st.l.beacon_log).unwrap_or_default(),
                    program,
                )
            };
            let _ = wait_for(|| read().len() >= *expect as usize, timeout.as_secs_f64());
            // A second start comes late (a guard's wait, a late target):
            // the count is taken once more after a pause.
            std::thread::sleep(Duration::from_secs(3));
            match judge_starts(&read(), *expect, how.as_deref()) {
                Ok(m) => Outcome::Pass(m),
                Err(m) => Outcome::Fail(m),
            }
        }
        Action::RunApp {
            args,
            expect,
            contains,
            background,
            program,
        } => {
            let dirs = st.dirs();
            let fill = |a: &str| dirs.fill(a, &app_bin.display().to_string());
            let prog = program.as_deref().map(fill);
            let mut c = st.command(prog.as_deref().map_or(app_bin, Path::new));
            c.env_clear()
                .envs(st.session_env())
                .args(args.iter().map(|a| fill(a)));
            let log = out.join(format!("run-{n:02}.txt"));
            if *background {
                return match spawn(&mut c, &log) {
                    Ok(ch) => {
                        st.children.push(ch);
                        Outcome::Pass(format!("started, output in {}", log.display()))
                    }
                    Err(e) => Outcome::Fail(e),
                };
            }
            // A program that waits for something nobody gives it (a
            // notification's answer, 19.12.2026) must fail the step, not hang
            // the run: it gets the step's timeout, at least FOREGROUND_RUN_MIN.
            let mut child = match spawn(&mut c, &log) {
                Ok(ch) => ch,
                Err(e) => return Outcome::Fail(e),
            };
            let limit = timeout.max(FOREGROUND_RUN_MIN);
            let started = Instant::now();
            let status = loop {
                match child.try_wait() {
                    Ok(Some(st)) => break Some(st),
                    Ok(None) if started.elapsed() < limit => {
                        std::thread::sleep(Duration::from_millis(100))
                    }
                    _ => break None,
                }
            };
            let Some(status) = status else {
                // `spawn` made it a session leader: its whole group goes.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.wait();
                return Outcome::Fail(format!(
                    "did not end in {} s (stopped), output {}",
                    limit.as_secs(),
                    log.display()
                ));
            };
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            let code = status.code().unwrap_or(-1);
            let missing: Vec<&String> = contains
                .iter()
                .filter(|w| !text.contains(w.as_str()))
                .collect();
            let seen = format!("exit {code}, output {}", log.display());
            if expect.is_some_and(|e| e != code) {
                Outcome::Fail(format!("expected exit {}, {seen}", expect.unwrap_or(0)))
            } else if !missing.is_empty() {
                Outcome::Fail(format!("the output lacks {missing:?}; {seen}"))
            } else {
                Outcome::Pass(seen)
            }
        }
        Action::Notification {
            contains,
            press: key,
            button,
        } => {
            if st.kind == HERE {
                return here_notification(contains, button, timeout, out, n);
            }
            let Some((conn, notes)) = &st.notifications else {
                return Outcome::Fail("no notification service on the stand".into());
            };
            let find = || {
                notes
                    .lock()
                    .unwrap()
                    .iter()
                    .rev()
                    .find(|n| n.matches(contains))
                    .cloned()
            };
            if !wait_for(|| find().is_some(), timeout.as_secs_f64()) {
                let all: Vec<String> = notes
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|n| format!("«{}»", n.summary))
                    .collect();
                return Outcome::Fail(format!(
                    "no such notification; came: {}",
                    if all.is_empty() {
                        "none".into()
                    } else {
                        all.join(", ")
                    }
                ));
            }
            let note = find().unwrap_or_default();
            let _ = std::fs::write(
                out.join(format!("notification-{n:02}.txt")),
                format!(
                    "{}\n\n{}\n\nbuttons: {:?}\n",
                    note.summary, note.body, note.actions
                ),
            );
            let buttons: Vec<String> = note
                .actions
                .iter()
                .map(|(k, l)| format!("{k}=«{l}»"))
                .collect();
            let seen = format!("«{}», buttons {}", note.summary, buttons.join(", "));
            match key {
                Some(k) if !note.actions.iter().any(|(x, _)| x == k) => {
                    Outcome::Fail(format!("no button {k}: {seen}"))
                }
                Some(k) => match press(conn, note.id, k) {
                    Ok(()) => Outcome::Pass(format!("{seen}; pressed {k}")),
                    Err(e) => Outcome::Fail(e),
                },
                None => Outcome::Pass(seen),
            }
        }
        Action::Clipboard { contains } => {
            let read = || {
                st.command("wl-paste")
                    .args(["--no-newline"])
                    .env_clear()
                    .envs(st.session_env())
                    .stdin(Stdio::null())
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    .unwrap_or_default()
            };
            let ok = |t: &str| contains.iter().all(|w| t.contains(w.as_str()));
            let _ = wait_for(|| ok(&read()), timeout.as_secs_f64());
            let t = read();
            let _ = std::fs::write(out.join(format!("clipboard-{n:02}.txt")), &t);
            let missing: Vec<&String> = contains
                .iter()
                .filter(|w| !t.contains(w.as_str()))
                .collect();
            if missing.is_empty() {
                Outcome::Pass(format!("{} line(s), every word there", t.lines().count()))
            } else {
                Outcome::Fail(format!(
                    "the clipboard ({} chars) lacks {missing:?}",
                    t.len()
                ))
            }
        }
        Action::File {
            path,
            contains,
            gone,
            min_count,
            lacks,
        } => {
            let Some(real) = st.dirs().resolve(path) else {
                return Outcome::Fail(format!("{path}: not a stand path"));
            };
            let p = Path::new(&real);
            let files: Vec<PathBuf> = match p.file_name().map(|n| n.to_string_lossy().into_owned())
            {
                Some(name) if name.contains('*') => {
                    std::fs::read_dir(p.parent().unwrap_or(Path::new("/")))
                        .map(|rd| {
                            rd.flatten()
                                .filter(|e| {
                                    crate::scenario::name_matches(
                                        &name,
                                        &e.file_name().to_string_lossy(),
                                    )
                                })
                                .map(|e| e.path())
                                .collect()
                        })
                        .unwrap_or_default()
                }
                _ => p.exists().then(|| p.to_path_buf()).into_iter().collect(),
            };
            if *gone {
                return if files.is_empty() {
                    Outcome::Pass("no such file".into())
                } else {
                    Outcome::Fail(format!("there: {}", files[0].display()))
                };
            }
            let good: Vec<&PathBuf> = files
                .iter()
                .filter(|f| {
                    let t = std::fs::read_to_string(f).unwrap_or_default();
                    contains.iter().all(|w| t.contains(w.as_str()))
                        && !lacks.iter().any(|w| t.contains(w.as_str()))
                })
                .collect();
            if good.len() >= min_count.unwrap_or(1) {
                Outcome::Pass(format!("{} file(s)", good.len()))
            } else {
                Outcome::Fail(format!(
                    "{} file(s), {} with every word of {contains:?} and none of {lacks:?}",
                    files.len(),
                    good.len()
                ))
            }
        }
        other => Outcome::Fail(format!("{other:?}: not a step of a session stand")),
    }
}

fn root_run(args: &[&str]) -> Result<String, String> {
    let o = Command::new(args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", args[0]))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(format!(
            "{}: {}",
            args.join(" "),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// The environment of the login user's process that has `WAYLAND_DISPLAY`
/// — the compositor first (its name is in `prefer`), else any.
fn login_session_env(uid: u32, prefer: &[&str]) -> Option<Vec<(String, String)>> {
    use std::os::unix::fs::MetadataExt;
    let mut any = None;
    for e in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        if std::fs::metadata(format!("/proc/{pid}"))
            .map(|m| m.uid())
            .ok()
            != Some(uid)
        {
            continue;
        }
        let Ok(raw) = std::fs::read(format!("/proc/{pid}/environ")) else {
            continue;
        };
        let env: Vec<(String, String)> = raw
            .split(|&c| c == 0)
            .filter_map(|v| {
                let v = String::from_utf8_lossy(v);
                let (k, x) = v.split_once('=')?;
                Some((k.to_string(), x.to_string()))
            })
            .collect();
        if !env
            .iter()
            .any(|(k, v)| k == "WAYLAND_DISPLAY" && !v.is_empty())
        {
            continue;
        }
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if prefer.iter().any(|p| comm.trim().eq_ignore_ascii_case(p)) {
            return Some(env);
        }
        any.get_or_insert(env);
    }
    any
}

impl SessionStand {
    /// A real login (`login:<command>`, see [`LOGIN_PREFIX`]): the user,
    /// the scenario's files in its HOME, the application's sync as that
    /// user, the beacons, then the getty's autologin on the console and the
    /// command from the login shell. The robot runs as root in the guest.
    pub fn start_login(
        kind: &str,
        scen: &Scenario,
        app_bin: &Path,
        out: &Path,
        journal: &mut dyn FnMut(&str),
    ) -> Result<SessionStand, String> {
        let cmd = login_command(kind)
            .filter(|c| login_command_ok(c))
            .ok_or("login: no command")?;
        let user = LOGIN_USER;
        if root_run(&["id", "-u", user]).is_err() {
            root_run(&["useradd", "-m", "-s", "/bin/bash", user])?;
        }
        let uid: u32 = root_run(&["id", "-u", user])?
            .trim()
            .parse()
            .map_err(|_| "id -u")?;
        let gid: u32 = root_run(&["id", "-g", user])?
            .trim()
            .parse()
            .map_err(|_| "id -g")?;
        let home = PathBuf::from(format!("/home/{user}"));
        let root = PathBuf::from("/var/tmp/brighella-login");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let l = Layout {
            root: root.clone(),
            home: home.clone(),
            rt: PathBuf::from(format!("/run/user/{uid}")),
            beacon_log: root.join("beacons.log"),
            session_env: root.join("session.env"),
        };
        let mut st = SessionStand {
            kind: kind.to_string(),
            l: l.clone(),
            env: Vec::new(),
            notes: Vec::new(),
            children: Vec::new(),
            notifications: None,
            login: Some((user.to_string(), uid, gid)),
            here_env: None,
        };
        // The application must be where the user reaches it.
        let app_dir = root.join("app");
        std::fs::create_dir_all(&app_dir).map_err(|e| e.to_string())?;
        let app = app_dir.join(app_bin.file_name().ok_or("the application's file name")?);
        // A hard link first: a live guest's root is a small overlay in memory.
        if std::fs::hard_link(app_bin, &app).is_err() {
            std::fs::copy(app_bin, &app).map_err(|e| format!("{}: {e}", app.display()))?;
        }
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755));
        let dirs = st.dirs();
        for f in &scen.stand.files {
            let p = dirs
                .resolve(&f.path)
                .ok_or_else(|| format!("[[stand.file]] {}", f.path))?;
            let text = match &f.from {
                Some(from) => std::fs::read_to_string(from).map_err(|e| format!("{from}: {e}"))?,
                None => dirs.fill(&f.text, &app.display().to_string()),
            };
            write_file(&SessionFile {
                path: PathBuf::from(p),
                text,
                mode: if f.exec { 0o755 } else { 0o644 },
            })?;
        }
        let gdm = cmd == LOGIN_GDM;
        if gdm {
            // GNOME's first-login assistant would stand before the desktop
            let done = home.join(".config/gnome-initial-setup-done");
            let _ = std::fs::create_dir_all(home.join(".config"));
            std::fs::write(&done, "yes").map_err(|e| format!("{}: {e}", done.display()))?;
        } else {
            let profile = home.join(".bash_profile");
            let mut prof = std::fs::read_to_string(&profile).unwrap_or_default();
            if !prof.contains("# brighella: a real login") {
                prof.push_str(&login_profile(cmd, LOGIN_TTY));
            }
            std::fs::write(&profile, prof).map_err(|e| e.to_string())?;
        }
        let _ = std::fs::remove_file(home.join(".brighella-login-done"));
        let chown = format!("{uid}:{gid}");
        root_run(&["chown", "-R", &chown, &home.display().to_string()])?;
        let desk = scen
            .stand
            .env
            .iter()
            .find(|(k, _)| *k == "XDG_CURRENT_DESKTOP")
            .map(|(_, v)| v.clone())
            .unwrap_or_else(|| desktop_of(kind).to_string());
        if !scen.stand.sync_args.is_empty() {
            let o = st
                .command(&app)
                .env_clear()
                .envs(st.base_env())
                .envs(scen.stand.env.iter())
                .env("XDG_CURRENT_DESKTOP", &desk)
                .env("XDG_SESSION_TYPE", "wayland")
                .args(&scen.stand.sync_args)
                .current_dir(&home)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("{}: {e}", app.display()))?;
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            let _ = std::fs::write(out.join("sync.txt"), &text);
            journal(&format!(
                "sync as {user}: {} {} → exit {} (sync.txt)",
                app.display(),
                scen.stand.sync_args.join(" "),
                o.status.code().unwrap_or(-1)
            ));
            if !o.status.success() {
                return Err(format!("the sync failed: {}", text.trim()));
            }
        }
        let mut written = String::new();
        for f in written_files(&l) {
            let _ = writeln!(
                written,
                "== {}\n{}",
                f.display(),
                std::fs::read_to_string(&f).unwrap_or_default()
            );
        }
        let _ = std::fs::write(out.join("written.txt"), written);
        let mut notes = Vec::new();
        place_beacons(&l, &scen.stand.beacon, &mut notes)?;
        st.notes.extend(notes);
        std::fs::write(&l.beacon_log, "").map_err(|e| e.to_string())?;
        for p in [root.clone(), home.clone()] {
            root_run(&["chown", "-R", &chown, &p.display().to_string()])?;
        }
        if gdm {
            // GDM's own automatic login (Debian's gdm3 keeps it elsewhere)
            let conf = if Path::new("/etc/gdm3").is_dir() {
                "/etc/gdm3/daemon.conf"
            } else {
                "/etc/gdm/custom.conf"
            };
            let old = std::fs::read_to_string(conf).unwrap_or_default();
            std::fs::write(conf, gdm_autologin(&old, user)).map_err(|e| format!("{conf}: {e}"))?;
            root_run(&["systemctl", "restart", "display-manager.service"])
                .or_else(|_| root_run(&["systemctl", "restart", "gdm.service"]))?;
            st.notes.push(format!(
                "a real login: {user} (uid {uid}) by GDM's automatic login ({conf}), GDM starts GNOME"
            ));
        } else {
            // The console logs the user in; its profile runs the command.
            let dropin = format!("/etc/systemd/system/getty@tty{LOGIN_TTY}.service.d");
            std::fs::create_dir_all(&dropin).map_err(|e| format!("{dropin}: {e}"))?;
            std::fs::write(
                format!("{dropin}/{AUTOLOGIN_DROPIN}"),
                autologin_dropin(user),
            )
            .map_err(|e| e.to_string())?;
            root_run(&["systemctl", "daemon-reload"])?;
            root_run(&[
                "systemctl",
                "restart",
                &format!("getty@tty{LOGIN_TTY}.service"),
            ])?;
            let _ = root_run(&["chvt", &LOGIN_TTY.to_string()]);
            st.notes.push(format!(
                "a real login: {user} (uid {uid}) on tty{LOGIN_TTY} by autologin, the login shell runs `{cmd}`"
            ));
        }
        let prefer = [
            "Hyprland",
            "niri",
            "sway",
            "labwc",
            "wayfire",
            "river",
            ".Hyprland-wrapped",
            "gnome-shell",
        ];
        // The compositor's socket first; a process of the session with its
        // environment then (a compositor sets WAYLAND_DISPLAY for what it
        // starts, not in its own /proc environment).
        let socket = || {
            std::fs::read_dir(&l.rt).ok().and_then(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .find(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))
            })
        };
        if wait_for(|| socket().is_some(), 120.0) {
            let _ = wait_for(|| login_session_env(uid, &prefer).is_some(), 20.0);
        }
        if socket().is_none() {
            let log =
                std::fs::read_to_string(home.join(".brighella-login.log")).unwrap_or_default();
            let _ = std::fs::write(out.join("compositor.log"), &log);
            st.collect(out);
            return Err(format!(
                "the login's session did not come up in 120 s (compositor.log: {})",
                log.lines().rev().take(3).collect::<Vec<_>>().join(" | ")
            ));
        }
        st.env = login_session_env(uid, &prefer).unwrap_or_else(|| {
            vec![
                ("WAYLAND_DISPLAY".into(), socket().unwrap_or_default()),
                ("XDG_CURRENT_DESKTOP".into(), desk.clone()),
            ]
        });
        let wd = st
            .env
            .iter()
            .find(|(k, _)| k == "WAYLAND_DISPLAY")
            .map(|(_, v)| v.clone())
            .unwrap_or_default();
        journal(&format!("a real login `{cmd}`: up, WAYLAND_DISPLAY={wd}"));
        Ok(st)
    }
}

impl SessionStand {
    /// The guest's own session (`here`): the scenario's files into the real
    /// HOME, the application's sync in the session's environment.
    pub fn start_here(
        scen: &Scenario,
        app_bin: &Path,
        out: &Path,
        journal: &mut dyn FnMut(&str),
    ) -> Result<SessionStand, String> {
        let mut env: Vec<(String, String)> = std::env::vars().collect();
        for (k, v) in &scen.stand.env {
            env.retain(|(x, _)| x != k);
            env.push((k.clone(), v.clone()));
        }
        let get = |k: &str| env.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
        let home = PathBuf::from(get("HOME").ok_or("no HOME")?);
        let rt = PathBuf::from(get("XDG_RUNTIME_DIR").ok_or("no XDG_RUNTIME_DIR")?);
        let root = std::env::temp_dir().join(format!("brs-here-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let l = Layout {
            root: root.clone(),
            home,
            rt,
            beacon_log: root.join("beacons.log"),
            session_env: root.join("session.env"),
        };
        let st = SessionStand {
            kind: HERE.to_string(),
            l: l.clone(),
            env: env.clone(),
            notes: vec![format!(
                "the guest's own session: XDG_CURRENT_DESKTOP={} WAYLAND_DISPLAY={} (the scenario's env on top: {})",
                std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default(),
                get("WAYLAND_DISPLAY").unwrap_or_default(),
                scen.stand.env.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
            )],
            children: Vec::new(),
            notifications: None,
            login: None,
            here_env: Some(env.clone()),
        };
        let dirs = st.dirs();
        for f in &scen.stand.files {
            let p = dirs
                .resolve(&f.path)
                .ok_or_else(|| format!("[[stand.file]] {}", f.path))?;
            let text = match &f.from {
                Some(from) => std::fs::read_to_string(from).map_err(|e| format!("{from}: {e}"))?,
                None => dirs.fill(&f.text, &app_bin.display().to_string()),
            };
            write_file(&SessionFile {
                path: PathBuf::from(p),
                text,
                mode: if f.exec { 0o755 } else { 0o644 },
            })?;
        }
        if !scen.stand.sync_args.is_empty() {
            let o = Command::new(app_bin)
                .env_clear()
                .envs(env.iter().cloned())
                .args(&scen.stand.sync_args)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("{}: {e}", app_bin.display()))?;
            let text = format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            let _ = std::fs::write(out.join("sync.txt"), &text);
            journal(&format!(
                "sync: {} {} → exit {} (sync.txt)",
                app_bin.display(),
                scen.stand.sync_args.join(" "),
                o.status.code().unwrap_or(-1)
            ));
            if !o.status.success() {
                return Err(format!("the sync failed: {}", text.trim()));
            }
        }
        let mut written = String::new();
        for f in written_files(&l) {
            let _ = writeln!(
                written,
                "== {}\n{}",
                f.display(),
                std::fs::read_to_string(&f).unwrap_or_default()
            );
        }
        let _ = std::fs::write(out.join("written.txt"), written);
        Ok(st)
    }
}

type A11yObj = (String, zbus::zvariant::OwnedObjectPath);

fn a11y_call<B, R>(
    bus: &zbus::blocking::Connection,
    o: &A11yObj,
    iface: &str,
    m: &str,
    body: &B,
) -> Option<R>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: serde::de::DeserializeOwned + zbus::zvariant::Type,
{
    let msg = bus
        .call_method(Some(o.0.as_str()), o.1.as_str(), Some(iface), m, body)
        .ok()?;
    let b = msg.body();
    b.deserialize::<R>().ok()
}

fn a11y_name(bus: &zbus::blocking::Connection, o: &A11yObj) -> String {
    let v: Option<zbus::zvariant::OwnedValue> = a11y_call(
        bus,
        o,
        "org.freedesktop.DBus.Properties",
        "Get",
        &("org.a11y.atspi.Accessible", "Name"),
    );
    v.and_then(|v| String::try_from(v).ok()).unwrap_or_default()
}

/// What an element says: its name, else its description, else its text
/// (Plasma's notification body is a read-only text field with no name: its
/// words are only in the Text interface).
fn a11y_label(bus: &zbus::blocking::Connection, o: &A11yObj) -> String {
    let name = a11y_name(bus, o);
    let desc: Option<zbus::zvariant::OwnedValue> = a11y_call(
        bus,
        o,
        "org.freedesktop.DBus.Properties",
        "Get",
        &("org.a11y.atspi.Accessible", "Description"),
    );
    let desc = desc
        .and_then(|v| String::try_from(v).ok())
        .unwrap_or_default();
    let text: String =
        a11y_call(bus, o, "org.a11y.atspi.Text", "GetText", &(0i32, -1i32)).unwrap_or_default();
    label_of(&name, &desc, &text)
}

/// The words of an element: its name, and its description and text when they
/// say more than the name.
pub fn label_of(name: &str, desc: &str, text: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in [name.trim(), desc.trim(), text.trim()] {
        if !p.is_empty() && !parts.iter().any(|q| q.contains(p)) {
            parts.push(p);
        }
    }
    parts.join(" — ")
}

/// The guest session's accessibility bus, with accessibility turned on.
fn here_a11y() -> Result<zbus::blocking::Connection, String> {
    let s = zbus::blocking::Connection::session().map_err(|e| format!("session bus: {e}"))?;
    let _ = s.call_method(
        Some("org.a11y.Bus"),
        "/org/a11y/bus",
        Some("org.freedesktop.DBus.Properties"),
        "Set",
        &(
            "org.a11y.Status",
            "IsEnabled",
            zbus::zvariant::Value::from(true),
        ),
    );
    let r = s
        .call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.a11y.Bus"),
            "GetAddress",
            &(),
        )
        .map_err(|e| format!("org.a11y.Bus.GetAddress: {e}"))?;
    let addr: String = r.body().deserialize().map_err(|e| e.to_string())?;
    zbus::blocking::connection::Builder::address(addr.as_str())
        .and_then(|b| b.method_timeout(Duration::from_secs(3)).build())
        .map_err(|e| format!("accessibility bus: {e}"))
}

/// One element of a notification host: role, name, the object.
struct HostNode {
    role: String,
    name: String,
    obj: A11yObj,
    /// The index of its top-level window in the host.
    window: usize,
}

/// Every element of the notification hosts on the accessibility bus.
fn host_nodes(bus: &zbus::blocking::Connection) -> Vec<HostNode> {
    let root: A11yObj = (
        "org.a11y.atspi.Registry".into(),
        zbus::zvariant::OwnedObjectPath::try_from("/org/a11y/atspi/accessible/root").unwrap(),
    );
    let apps: Vec<A11yObj> =
        a11y_call(bus, &root, "org.a11y.atspi.Accessible", "GetChildren", &()).unwrap_or_default();
    let mut out = Vec::new();
    let mut window = 0;
    for app in apps {
        let n = a11y_name(bus, &app);
        if !NOTIFICATION_HOSTS.iter().any(|h| n.eq_ignore_ascii_case(h)) {
            continue;
        }
        let tops: Vec<A11yObj> =
            a11y_call(bus, &app, "org.a11y.atspi.Accessible", "GetChildren", &())
                .unwrap_or_default();
        for top in tops {
            window += 1;
            let mut queue = vec![(top, 0usize)];
            while let Some((o, depth)) = queue.pop() {
                if out.len() > 20000 || depth > 40 {
                    break;
                }
                let role: String =
                    a11y_call(bus, &o, "org.a11y.atspi.Accessible", "GetRoleName", &())
                        .unwrap_or_default();
                let name = a11y_label(bus, &o);
                let kids: Vec<A11yObj> =
                    a11y_call(bus, &o, "org.a11y.atspi.Accessible", "GetChildren", &())
                        .unwrap_or_default();
                out.push(HostNode {
                    role,
                    name,
                    obj: o,
                    window,
                });
                queue.extend(kids.into_iter().map(|k| (k, depth + 1)));
            }
        }
    }
    out
}

/// The window of the hosts' elements whose names hold every word.
pub fn window_with_words(names: &[(usize, String)], words: &[String]) -> Option<usize> {
    let mut wins: Vec<usize> = names.iter().map(|(w, _)| *w).collect();
    wins.dedup();
    wins.into_iter().find(|w| {
        let text: String = names
            .iter()
            .filter(|(x, _)| x == w)
            .map(|(_, n)| n.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        words.iter().all(|x| text.contains(x.as_str()))
    })
}

/// `notification` on the guest's own desktop: the notification on the
/// screen (the desktop shell's accessibility tree), its button pressed.
/// Presses an element by its own action: the one named `click` (GNOME
/// Shell's buttons have press, release, click), `press` or `activate`,
/// else the first. The name of the action taken, or every error seen.
fn a11y_press(bus: &zbus::blocking::Connection, o: &A11yObj) -> Result<String, String> {
    let n: i32 = a11y_call(bus, o, "org.a11y.atspi.Action", "GetNActions", &()).unwrap_or(0);
    let names: Vec<String> = (0..n.max(1))
        .map(|i| a11y_call(bus, o, "org.a11y.atspi.Action", "GetName", &(i,)).unwrap_or_default())
        .collect();
    let mut errors = Vec::new();
    for i in action_order(&names) {
        let r = bus.call_method(
            Some(o.0.as_str()),
            o.1.as_str(),
            Some("org.a11y.atspi.Action"),
            "DoAction",
            &(i as i32,),
        );
        match r {
            Ok(_) => return Ok(names.get(i).cloned().unwrap_or_default()),
            Err(e) => errors.push(format!("{}: {e}", names.get(i).map_or("?", |x| x.as_str()))),
        }
    }
    Err(format!("{} action(s) {names:?}: {}", n, errors.join("; ")))
}

/// A left click at the middle of an element by the host (a VM guest's
/// channel, `BRIGHELLA_CHANNEL`, `POST /click`): the point clicked.
fn host_click(bus: &zbus::blocking::Connection, o: &A11yObj) -> Result<(u32, u32), String> {
    let chan =
        std::env::var("BRIGHELLA_CHANNEL").map_err(|_| "no host to click (not a VM guest)")?;
    // Screen coordinates (ATSPI_COORD_TYPE_SCREEN = 0); on Wayland they are
    // unknown (i32::MIN), and the desktop shell's one window — GNOME's "Main
    // stage" — covers the screen: its window coordinates (1) are the same.
    let mut seen = Vec::new();
    let mut point = None;
    for kind in [0u32, 1] {
        let e: Option<(i32, i32, i32, i32)> =
            a11y_call(bus, o, "org.a11y.atspi.Component", "GetExtents", &(kind,));
        seen.push(format!("{e:?}"));
        if let Some(p) = e.and_then(middle) {
            point = Some(p);
            break;
        }
    }
    let (x, y) = point.ok_or_else(|| {
        format!(
            "the element has no place on the screen: {}",
            seen.join(", ")
        )
    })?;
    let out = Command::new("curl")
        .args(["-sf", "--max-time", "20", "--data-binary"])
        .arg(format!("{x} {y}"))
        .arg(format!("{chan}/click"))
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    if out.status.success() {
        Ok((x, y))
    } else {
        Err(format!("the host did not click ({})", out.status))
    }
}

/// Asks the VM host for input (`POST /keys`, `/click-text`): its answer.
fn host_post(path: &str, body: &str) -> Result<String, String> {
    let chan = std::env::var("BRIGHELLA_CHANNEL").map_err(|_| "no host (not a VM guest)")?;
    let out = Command::new("curl")
        .args([
            "-s",
            "--max-time",
            "70",
            "-w",
            "\n%{http_code}",
            "--data-binary",
        ])
        .arg(body)
        .arg(format!("{chan}{path}"))
        .output()
        .map_err(|e| format!("curl: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (said, code) = text.rsplit_once('\n').unwrap_or((&text, ""));
    if code.trim() == "200" {
        Ok(said.to_string())
    } else {
        Err(format!("the host answered {}: {said}", code.trim()))
    }
}

/// AT-SPI's state "focused" (ATSPI_STATE_FOCUSED).
pub const STATE_FOCUSED: u32 = 12;

/// Whether a state set (`GetState`: bits in 32-bit words) has a state.
pub fn has_state(words: &[u32], state: u32) -> bool {
    words
        .get((state / 32) as usize)
        .is_some_and(|w| w & (1 << (state % 32)) != 0)
}

/// The name of the hosts' button with one of these names that has the
/// keyboard focus.
fn focused_button(bus: &zbus::blocking::Connection, names: &[String]) -> Option<String> {
    host_nodes(bus).into_iter().find_map(|x| {
        if !x.role.contains("button") || !names.iter().any(|l| x.name.trim() == l.trim()) {
            return None;
        }
        let st: Vec<u32> = a11y_call(bus, &x.obj, "org.a11y.atspi.Accessible", "GetState", &())?;
        has_state(&st, STATE_FOCUSED).then_some(x.name)
    })
}

/// Every element of the hosts with the keyboard focus: "[role] name".
fn focused_nodes(bus: &zbus::blocking::Connection) -> Vec<String> {
    host_nodes(bus)
        .into_iter()
        .filter(|x| {
            a11y_call::<_, Vec<u32>>(bus, &x.obj, "org.a11y.atspi.Accessible", "GetState", &())
                .is_some_and(|st| has_state(&st, STATE_FOCUSED))
        })
        .map(|x| format!("[{}] {}", x.role, x.name))
        .collect()
}

/// The ways a person reaches a notification's button with the keyboard:
/// the key that brings the notification under the keyboard, the key that
/// moves the focus and how many times. GNOME: Super+N focuses the banner on
/// the screen, Super+V opens the list (the calendar comes first in Tab
/// order, the notifications before it in Shift+Tab's).
pub const KEYBOARD_ROUTES: &[(&str, &str, usize)] = &[
    ("meta_l+n", "tab", 6),
    ("meta_l+n", "down", 4),
    ("meta_l+n", "right", 4),
    ("meta_l+v", "shift+tab", 12),
    ("meta_l+v", "tab", 24),
];

/// Presses a notification button as a person with the keyboard does: a
/// route of [`KEYBOARD_ROUTES`], Tab until the accessibility tree says the
/// button has the focus, then Enter. Without the focus seen nothing is
/// pressed (a blind Enter could press another button).
fn keyboard_press(bus: &zbus::blocking::Connection, names: &[String]) -> Result<String, String> {
    let mut tried = Vec::new();
    for (open, step, tabs) in KEYBOARD_ROUTES {
        host_post("/keys", open)?;
        std::thread::sleep(Duration::from_millis(800));
        for k in 0..=*tabs {
            if k > 0 {
                host_post("/keys", step)?;
                std::thread::sleep(Duration::from_millis(400));
            }
            if let Some(name) = focused_button(bus, names) {
                host_post("/keys", "ret")?;
                return Ok(format!(
                    "{open} and {step}×{k}: the focus on «{name}» (accessibility), then Enter"
                ));
            }
        }
        let f = focused_nodes(bus);
        tried.push(format!(
            "{open} and {step}×{tabs}, the focus then: {}",
            if f.is_empty() {
                "nowhere in the shell".to_string()
            } else {
                f.join(", ")
            }
        ));
        let _ = host_post("/keys", "esc");
        std::thread::sleep(Duration::from_millis(500));
    }
    Err(format!(
        "the keyboard did not bring the focus to the button ({})",
        tried.join("; ")
    ))
}

/// The middle of an element's extents (x, y, width, height).
pub fn middle(e: (i32, i32, i32, i32)) -> Option<(u32, u32)> {
    let (x, y, w, h) = e;
    (w > 0 && h > 0 && x >= 0 && y >= 0).then(|| ((x + w / 2) as u32, (y + h / 2) as u32))
}

/// The order actions are tried in: click, press, activate, then the rest.
pub fn action_order(names: &[String]) -> Vec<usize> {
    let rank = |x: &str| match x.to_ascii_lowercase().as_str() {
        "click" => 0,
        "press" => 1,
        "activate" => 2,
        _ => 3,
    };
    let mut idx: Vec<usize> = (0..names.len().max(1)).collect();
    idx.sort_by_key(|&i| names.get(i).map_or(3, |x| rank(x)));
    idx
}

fn here_notification(
    contains: &[String],
    button: &[String],
    timeout: Duration,
    out: &Path,
    n: usize,
) -> Outcome {
    let bus = match here_a11y() {
        Ok(b) => b,
        Err(e) => return Outcome::Fail(e),
    };
    let end = Instant::now() + timeout;
    loop {
        let nodes = host_nodes(&bus);
        let names: Vec<(usize, String)> = nodes
            .iter()
            .filter(|x| !x.name.is_empty())
            .map(|x| (x.window, x.name.clone()))
            .collect();
        if let Some(w) = window_with_words(&names, contains) {
            let seen: Vec<String> = nodes
                .iter()
                .filter(|x| x.window == w && !x.name.is_empty())
                .map(|x| format!("[{}] {}", x.role, x.name))
                .collect();
            let _ = std::fs::write(
                out.join(format!("notification-{n:02}.txt")),
                seen.join("\n") + "\n",
            );
            if button.is_empty() {
                return Outcome::Pass(format!("on the screen: {}", seen.join(" | ")));
            }
            let b = nodes.iter().find(|x| {
                x.window == w
                    && (x.role.contains("button"))
                    && button.iter().any(|l| x.name.trim() == l.trim())
            });
            let Some(b) = b else {
                return Outcome::Fail(format!(
                    "the notification has no button {button:?}: {}",
                    seen.join(" | ")
                ));
            };
            return match a11y_press(&bus, &b.obj) {
                Ok(how) => Outcome::Pass(format!(
                    "on the screen: {}; pressed «{}» (its own action «{how}»)",
                    seen.join(" | "),
                    b.name
                )),
                // No action (GNOME Shell's notification buttons): a mouse
                // click at its middle by the host of a VM guest; without a
                // place on the screen, the keyboard as a person uses it;
                // last, the words read on the host's screen (OCR).
                Err(e) => {
                    let mut why = vec![format!("no action of its own: {}", e.trim())];
                    let how = match host_click(&bus, &b.obj) {
                        Ok((x, y)) => Ok(format!("clicked at {x},{y}")),
                        Err(c) => {
                            why.push(format!("clicking: {c}"));
                            match keyboard_press(&bus, button) {
                                Ok(k) => Ok(format!("pressed with the keyboard: {k}")),
                                Err(k) => {
                                    why.push(format!("keyboard: {k}"));
                                    host_post("/click-text", &b.name)
                                        .map(|o| format!("clicked by the words on the screen: {o}"))
                                }
                            }
                        }
                    };
                    match how {
                        Ok(how) => Outcome::Pass(format!(
                            "on the screen: {}; «{}» {how} ({})",
                            seen.join(" | "),
                            b.name,
                            why.join("; ")
                        )),
                        Err(o) => Outcome::Fail(format!(
                            "pressing «{}» failed: {}; OCR: {o}",
                            b.name,
                            why.join("; ")
                        )),
                    }
                }
            };
        }
        if Instant::now() >= end {
            let all: Vec<String> = names.iter().map(|(_, x)| x.clone()).take(60).collect();
            let _ = std::fs::write(
                out.join(format!("notification-{n:02}.txt")),
                format!("not found; the hosts show:\n{}\n", all.join("\n")),
            );
            return Outcome::Fail(format!(
                "no notification with {contains:?} on the screen ({} element(s) of the desktop shell seen)",
                nodes.len()
            ));
        }
        std::thread::sleep(Duration::from_millis(700));
    }
}

/// Where distributions put sway-systemd's config snippets.
pub const SWAY_CONFIG_DIRS: &[&str] = &["/etc/sway/config.d", "/usr/share/sway/config.d"];
/// Where a distribution keeps sway-systemd's snippets it does not enable.
pub const SWAY_SYSTEMD_EXAMPLE_DIRS: &[&str] =
    &["/usr/share/sway-systemd", "/usr/share/doc/sway-systemd"];

/// The folder of the scripts named by sway-systemd's installed snippet
/// `10-systemd-session.conf` (`exec /usr/lib/sway-systemd/session.sh` →
/// `/usr/lib/sway-systemd`).
pub fn sway_systemd_execdir(snippet: &str) -> Option<String> {
    snippet.lines().find_map(|l| {
        let l = l.trim();
        if l.starts_with('#') {
            return None;
        }
        l.split_whitespace()
            .find(|w| w.starts_with('/') && w.ends_with("/session.sh"))
            .map(|w| w.trim_end_matches("/session.sh").to_string())
    })
}

/// [`ASSETS_ENV`]'s folder made from what this system has installed (the
/// `uwsm` and `sway-systemd` packages), in `dir`: `uwsm-prefix/bin/uwsm`
/// and its units, `sway-systemd/{units,config.d,src}` with the snippets
/// turned back into their templates (`@execdir@`). `None` — neither is
/// installed. What is missing of one stays missing (the kind is skipped).
pub fn system_assets(dir: &Path) -> Option<PathBuf> {
    let units = Path::new("/usr/lib/systemd/user");
    let mut any = false;
    let _ = std::fs::remove_dir_all(dir);
    if let Some(uwsm) = which("uwsm") {
        let bin = dir.join("uwsm-prefix/bin");
        let ud = dir.join("uwsm-prefix/lib/systemd/user");
        if std::fs::create_dir_all(&bin).is_ok() && std::fs::create_dir_all(&ud).is_ok() {
            let _ = std::os::unix::fs::symlink(&uwsm, bin.join("uwsm"));
            for e in std::fs::read_dir(units).into_iter().flatten().flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with("wayland-") {
                    let _ = std::fs::copy(e.path(), ud.join(&n));
                }
            }
            any = true;
        }
    }
    let targets = [
        "sway-session.target",
        "sway-session-shutdown.target",
        "sway-xdg-autostart.target",
    ];
    // Fedora keeps the autostart snippet out of config.d (an example in
    // /usr/share/sway-systemd): the stand's kind is sway-systemd with it.
    let find = |name: &str| {
        SWAY_CONFIG_DIRS
            .iter()
            .chain(SWAY_SYSTEMD_EXAMPLE_DIRS)
            .find_map(|d| std::fs::read_to_string(Path::new(d).join(name)).ok())
    };
    let snippet = find("10-systemd-session.conf")
        .and_then(|s| Some((s, find("95-xdg-desktop-autostart.conf")?)));
    if let (Some((s, x)), true) = (snippet, targets.iter().all(|t| units.join(t).is_file())) {
        if let Some(exec) = sway_systemd_execdir(&s) {
            let ss = dir.join("sway-systemd");
            let _ = std::fs::create_dir_all(ss.join("units"));
            let _ = std::fs::create_dir_all(ss.join("config.d"));
            for t in targets {
                let _ = std::fs::copy(units.join(t), ss.join("units").join(t));
            }
            for (name, text) in [
                ("10-systemd-session.conf.in", s),
                ("95-xdg-desktop-autostart.conf.in", x),
            ] {
                let _ = std::fs::write(
                    ss.join("config.d").join(name),
                    text.replace(&exec, "@execdir@"),
                );
            }
            let _ = std::os::unix::fs::symlink(&exec, ss.join("src"));
            any = true;
        }
    }
    any.then(|| dir.to_path_buf())
}

/// Whether `assets` has what `kind` needs.
pub fn assets_have(kind: &str, assets: &Path) -> bool {
    if kind.ends_with("-uwsm") {
        assets.join("uwsm-prefix/bin/uwsm").exists()
    } else if kind.starts_with("sway-systemd") {
        assets
            .join("sway-systemd/config.d/10-systemd-session.conf.in")
            .is_file()
            && assets.join("sway-systemd/src").exists()
    } else {
        true
    }
}

/// Runs a scenario with `[stand] session`: the report and the exit code
/// (as `run_scenario`'s).
pub fn run(
    scen: &Scenario,
    path: &Path,
    app_bin: &Path,
    out: &Path,
    vm_guest: bool,
    journal: &mut dyn FnMut(&str),
) -> (String, i32) {
    let kind = scen.stand.session.clone().unwrap_or_default();
    let head = format!(
        "{} accessibility robot — scenario \"{}\"\nfile: {}\nmode: session stand ({kind}: {})\n",
        crate::app::app().name(),
        scen.name,
        path.display(),
        if kind == HERE {
            "the VM guest's own desktop session"
        } else if login_command(&kind).is_some() {
            "a real login on the VM guest's console"
        } else {
            "own systemd --user, bus and HOME; headless compositor"
        }
    );
    if kind == HERE {
        if !vm_guest {
            let why = "SKIPPED: session = \"here\" is the VM guest's own desktop (a VM stand only)";
            journal(why);
            return (
                format!("{head}\n== Summary ==\n  {why}\n"),
                crate::scenario::SKIPPED_CODE,
            );
        }
        let st = match SessionStand::start_here(scen, app_bin, out, journal) {
            Ok(st) => st,
            Err(e) => {
                journal(&format!("stand: {e}"));
                return (format!("{head}\n== Summary ==\n  STAND FAILED: {e}\n"), 1);
            }
        };
        return run_steps(st, scen, app_bin, out, head, journal, None);
    }
    if let Some(cmd) = login_command(&kind) {
        let prog = cmd.split_whitespace().next().unwrap_or("");
        let mut lacking: Vec<String> = Vec::new();
        if !vm_guest {
            lacking.push("a VM stand's guest (a real login changes the machine)".into());
        } else if unsafe { libc::geteuid() } != 0 {
            lacking.push("root in the guest".into());
        }
        for p in [prog, "useradd", "chvt", "systemctl"] {
            if which(p).is_none() && !Path::new(p).is_file() {
                lacking.push(p.to_string());
            }
        }
        if !lacking.is_empty() {
            let why = format!(
                "SKIPPED: this machine lacks what a real login `{cmd}` needs: {}",
                lacking.join(", ")
            );
            journal(&why);
            return (
                format!("{head}\n== Summary ==\n  {why}\n"),
                crate::scenario::SKIPPED_CODE,
            );
        }
        let st = match SessionStand::start_login(&kind, scen, app_bin, out, journal) {
            Ok(st) => st,
            Err(e) => {
                journal(&format!("stand: {e}"));
                return (format!("{head}\n== Summary ==\n  STAND FAILED: {e}\n"), 1);
            }
        };
        let app = PathBuf::from("/var/tmp/brighella-login/app")
            .join(app_bin.file_name().unwrap_or_default());
        return run_steps(st, scen, &app, out, head, journal, None);
    }
    let assets = std::env::var_os(ASSETS_ENV).map(PathBuf::from).or_else(|| {
        // No folder given: what this system has installed (a VM guest).
        needs_assets(&kind)
            .then(|| {
                system_assets(
                    &std::env::temp_dir().join(format!("brs-assets-{}", std::process::id())),
                )
            })
            .flatten()
    });
    let mut lacking: Vec<String> = programs(&kind)
        .into_iter()
        .filter(|p| which(p).is_none())
        .map(str::to_string)
        .collect();
    if (!scen.stand.sync_args.is_empty()
        || scen
            .steps
            .iter()
            .any(|s| matches!(s.action, Action::RunApp { .. })))
        && !app_bin.is_file()
    {
        lacking.push(app_bin.display().to_string());
    }
    if needs_assets(&kind) && !assets.as_deref().is_some_and(|a| assets_have(&kind, a)) {
        lacking.push(format!(
            "{ASSETS_ENV} or the installed packages (uwsm, sway-systemd)"
        ));
    }
    if scen
        .steps
        .iter()
        .any(|s| matches!(s.action, Action::Clipboard { .. }))
        && which("wl-paste").is_none()
    {
        lacking.push("wl-paste".into());
    }
    if !lacking.is_empty() {
        let why = format!(
            "SKIPPED: this machine lacks what the {kind} session stand needs: {}",
            lacking.join(", ")
        );
        journal(&why);
        return (
            format!("{head}\n== Summary ==\n  {why}\n"),
            crate::scenario::SKIPPED_CODE,
        );
    }
    // Short: the sockets of the session live under it (108 bytes at most).
    let root = std::env::temp_dir().join(format!("brs-{}", std::process::id()));
    let started = SessionStand::start(&kind, scen, app_bin, &root, out, assets.as_deref(), journal);
    let st = match started {
        Ok(st) => st,
        Err(e) => {
            journal(&format!("stand: {e}"));
            let _ = std::fs::remove_dir_all(&root);
            return (format!("{head}\n== Summary ==\n  STAND FAILED: {e}\n"), 1);
        }
    };
    run_steps(st, scen, app_bin, out, head, journal, Some(root))
}

/// The steps of a raised session, the files it leaves, the report.
fn run_steps(
    mut st: SessionStand,
    scen: &Scenario,
    app_bin: &Path,
    out: &Path,
    head: String,
    journal: &mut dyn FnMut(&str),
    root: Option<PathBuf>,
) -> (String, i32) {
    for n in &st.notes {
        journal(&format!("stand: {n}"));
    }
    let wait = scen
        .stand
        .session_wait
        .map(f64::from)
        .unwrap_or(DEFAULT_SESSION_WAIT_S);
    journal(&format!("the session runs {wait} s before the steps"));
    std::thread::sleep(Duration::from_secs_f64(wait));
    let mut results = Vec::new();
    let mut failed = None;
    for (i, s) in scen.steps.iter().enumerate() {
        let n = i + 1;
        let o = step(&mut st, &s.action, s.timeout, app_bin, out, n);
        let (tag, msg) = match &o {
            Outcome::Pass(m) => ("OK  ", m.clone()),
            Outcome::Fail(m) => ("FAIL", m.clone()),
        };
        journal(&format!(
            "{n:2}. {tag} {}{}{msg}",
            s.label,
            if msg.is_empty() { "" } else { " — " }
        ));
        results.push(format!(
            "  {n:2}. {tag} {}{}{msg}",
            s.label,
            if msg.is_empty() { "" } else { " — " }
        ));
        if let Outcome::Fail(m) = o {
            if !s.optional {
                failed = Some(format!("step {n} ({}): {m}", s.label));
                break;
            }
        }
    }
    st.collect(out);
    let mut r = head;
    for n in &st.notes {
        let _ = writeln!(r, "stand: {n}");
    }
    let _ = writeln!(r, "\n== Steps ==\n{}", results.join("\n"));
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
    let _ = writeln!(
        r,
        "\n== Summary ==\n  steps run: {} of {}",
        results.len(),
        scen.steps.len()
    );
    let code = match &failed {
        Some(f) => {
            let _ = writeln!(r, "  FAILED: {f}");
            3
        }
        None => {
            let _ = writeln!(r, "  every step passed");
            0
        }
    };
    let _ = writeln!(r, "  files: sync.txt, written.txt, units.txt, manager-env.txt, beacons.log, guard-logs.txt in {}", out.display());
    drop(st);
    // systemd's `inaccessible/` nodes cannot be removed by the user: left
    // in the temporary folder, harmless.
    if let Some(root) = root {
        let _ = Command::new("rm")
            .arg("-rf")
            .arg(&root)
            .stderr(Stdio::null())
            .status();
    }
    (r, code)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log in a folder with a space, a quote and a non-ASCII letter is
    /// still the one the beacon writes to.
    #[test]
    fn the_beacon_writes_to_a_log_with_a_quote_in_its_path() {
        let d = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-tmp")
            .join(format!("beacon it's ü {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let log = d.join("beacon.log");
        let script = beacon_script("rexon", &log.to_string_lossy()).replace("exec sleep 600\n", "");
        let ok = std::process::Command::new("sh")
            .args(["-c", &script, "beacon", "--tray"])
            .env_remove("INVOCATION_ID")
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let text = std::fs::read_to_string(&log).unwrap();
        assert_eq!(starts_of(&text, "rexon"), ["direct"], "{text}");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn gdm_logs_the_user_in_by_its_own_config() {
        let fedora = "# GDM configuration storage\n\n[daemon]\n# Uncomment the line below to force the login screen to use Xorg\n#WaylandEnable=false\n\n[security]\n\n[xdmcp]\n";
        let c = gdm_autologin(fedora, "bglogin");
        assert!(c.contains("[daemon]\nAutomaticLoginEnable=True\nAutomaticLogin=bglogin\n"));
        assert!(c.contains("#WaylandEnable=false") && c.contains("[xdmcp]"));
        // another user's autologin is replaced, not doubled
        let again = gdm_autologin(
            "[daemon]\nAutomaticLogin=liveuser\nAutomaticLoginEnable=False\n",
            "bglogin",
        );
        assert_eq!(
            again,
            "[daemon]\nAutomaticLoginEnable=True\nAutomaticLogin=bglogin\n"
        );
        assert_eq!(
            gdm_autologin("", "u"),
            "[daemon]\nAutomaticLoginEnable=True\nAutomaticLogin=u\n"
        );
    }

    #[test]
    fn focus_is_read_from_the_state_words() {
        assert!(has_state(&[1 << STATE_FOCUSED, 0], STATE_FOCUSED));
        assert!(!has_state(&[1 << 11, 0], STATE_FOCUSED));
        assert!(has_state(&[0, 1 << 1], 33));
        assert!(!has_state(&[], STATE_FOCUSED));
        // every route opens with keys the host knows
        for (open, step, _) in KEYBOARD_ROUTES {
            assert!(crate::vm_stand::parse_keys(open).is_some(), "{open}");
            assert!(crate::vm_stand::parse_keys(step).is_some(), "{step}");
        }
    }

    #[test]
    fn kinds_have_a_compositor_and_a_desktop() {
        for k in SESSION_KINDS {
            assert!(!desktop_of(k).is_empty());
            assert!(programs(k).contains(&compositor_of(k)), "{k}");
        }
        assert_eq!(compositor_of("niri-session"), "niri");
        assert_eq!(desktop_of("labwc-uwsm"), "labwc:wlroots");
        assert!(
            needs_assets("sway-systemd-late")
                && needs_assets("labwc-uwsm")
                && !needs_assets("sway-dex")
        );
    }

    #[test]
    fn starts_are_counted_per_id_and_judged() {
        let log = "1 STAYS id=rexon how=direct args=[--tray] X\n\
                   2 STAYS id=rexon how=unit:app-rexon@autostart.service args=[--tray] X\n\
                   3 STAYS id=rexon-conky-w how=direct args=[] X\n";
        let s = starts_of(log, "rexon");
        assert_eq!(s, vec!["direct", "unit:app-rexon@autostart.service"]);
        assert!(judge_starts(&s, 1, None).is_err());
        assert!(judge_starts(&s[1..], 1, Some("unit")).is_ok());
        assert!(judge_starts(&s[..1], 1, Some("unit")).is_err());
        assert_eq!(starts_of(log, "rexon-conky-w").len(), 1);
    }

    #[test]
    fn the_program_is_swapped_in_the_record_its_block_and_the_persons_lines() {
        let rec = "[Desktop Entry]\nType=Application\nExec=/usr/lib/rexon/rexon --tray\n";
        let (new, prog) = swap_record(rec, "/b/rexon").unwrap();
        assert_eq!(prog, "/usr/lib/rexon/rexon");
        assert!(new.contains("Exec=/b/rexon --tray\n"));
        assert!(swap_record("[Desktop Entry]\nExec=rexon --tray\n", "/b").is_err());
        let cfg = "exec /usr/lib/rexon/rexon --tray\n# >>> rexon:tray >>> managed\nexec sh /h/start-once rexon /usr/lib/rexon/rexon --tray\n# <<< rexon:tray <<<\n";
        let cfg = format!(
            "{cfg}# >>> rexon:tray-x >>>\nexec /usr/lib/rexon/rexon --x\n# <<< rexon:tray-x <<<\n"
        );
        let out = swap_in_blocks(&cfg, "rexon:tray", &prog, "/b/rexon");
        assert!(
            out.starts_with("exec /b/rexon --tray\n"),
            "the person's line is a start too"
        );
        assert!(out.contains("start-once rexon /b/rexon --tray"));
        assert!(
            out.contains("exec /usr/lib/rexon/rexon --x"),
            "another block stays"
        );
        assert_eq!(
            beacon_spec("rexon@rexon:tray"),
            ("rexon", Some("rexon:tray"))
        );
        assert_eq!(beacon_spec("rexon"), ("rexon", None));
    }

    #[test]
    fn notification_actions_and_matching() {
        let n = Note {
            id: 1,
            summary: "Autostart of Rexon isn't working correctly".into(),
            body: "Rexon started 2 times".into(),
            actions: action_pairs(&[
                "copy".into(),
                "Copy report".into(),
                "close".into(),
                "Close".into(),
            ]),
        };
        assert_eq!(
            n.actions[0],
            ("copy".to_string(), "Copy report".to_string())
        );
        assert!(n.matches(&["Autostart of".into(), "2 times".into()]));
        assert!(!n.matches(&["3 times".into()]));
    }

    #[test]
    fn session_files_write_the_environment_line() {
        let l = Layout::new(Path::new("/s"));
        for k in [
            "sway",
            "labwc",
            "wayfire",
            "river",
            "niri",
            "niri-session",
            "labwc-target",
        ] {
            let files = session_files(k, &l, None).unwrap();
            assert!(
                files
                    .iter()
                    .any(|f| f.text.contains("env > /s/session.env")),
                "{k}"
            );
            assert!(files
                .iter()
                .any(|f| f.path.ends_with("pipewire.service") && f.mode == 0));
        }
        assert!(session_files("sway-uwsm", &l, None).is_err());
        let river = session_files("river", &l, None).unwrap();
        assert!(river
            .iter()
            .any(|f| f.path.ends_with("river/init") && f.mode == 0o755));
    }

    #[test]
    fn env_lines_parse() {
        let e = parse_env("A=1\nWAYLAND_DISPLAY=wayland-1\n continued\nBAD KEY=x\n");
        assert_eq!(
            e,
            vec![
                ("A".into(), "1".into()),
                ("WAYLAND_DISPLAY".into(), "wayland-1".into())
            ]
        );
    }

    #[test]
    fn installed_sway_systemd_is_found_by_its_snippet() {
        let arch =
            "# comment exec /x/session.sh\nexec /usr/lib/sway-systemd/session.sh --with-cleanup\n";
        assert_eq!(
            sway_systemd_execdir(arch).as_deref(),
            Some("/usr/lib/sway-systemd")
        );
        let fedora = "exec_always /usr/libexec/sway-systemd/session.sh";
        assert_eq!(
            sway_systemd_execdir(fedora).as_deref(),
            Some("/usr/libexec/sway-systemd")
        );
        assert_eq!(sway_systemd_execdir("exec swaybar"), None);
    }

    #[test]
    fn assets_are_judged_per_kind() {
        let d = std::env::temp_dir().join(format!("brs-assets-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("uwsm-prefix/bin")).unwrap();
        std::fs::write(d.join("uwsm-prefix/bin/uwsm"), "").unwrap();
        assert!(assets_have("sway-uwsm", &d) && assets_have("labwc-uwsm", &d));
        assert!(!assets_have("sway-systemd", &d) && !assets_have("sway-systemd-late", &d));
        assert!(assets_have("sway", &d));
        std::fs::create_dir_all(d.join("sway-systemd/config.d")).unwrap();
        std::fs::create_dir_all(d.join("sway-systemd/src")).unwrap();
        std::fs::write(
            d.join("sway-systemd/config.d/10-systemd-session.conf.in"),
            "",
        )
        .unwrap();
        assert!(assets_have("sway-systemd-late", &d));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_real_login_kind_is_checked() {
        assert!(kind_ok("login:niri-session"));
        assert!(kind_ok("login:uwsm start -e -D Hyprland hyprland.desktop"));
        assert!(!kind_ok("login:"));
        assert!(!kind_ok("login:sway; rm -rf ~"));
        assert!(!kind_ok("login:$(id)"));
        assert!(!kind_ok("gnome"));
        assert_eq!(desktop_of("login:Hyprland"), "Hyprland");
        assert_eq!(
            desktop_of("login:uwsm start -e -D Hyprland hyprland.desktop"),
            "Hyprland"
        );
        assert_eq!(desktop_of("login:niri-session"), "niri");
        assert_eq!(desktop_of("login:sway"), "sway");
    }

    #[test]
    fn a_click_goes_to_the_middle() {
        assert_eq!(middle((100, 40, 80, 20)), Some((140, 50)));
        assert_eq!(middle((0, 0, 0, 10)), None);
        assert_eq!(middle((-1, 0, 10, 10)), None);
    }

    #[test]
    fn a_button_is_clicked_before_pressed() {
        let n = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            action_order(&n(&["press", "release", "click"])),
            vec![2, 0, 1]
        );
        assert_eq!(action_order(&n(&["activate"])), vec![0]);
        assert_eq!(action_order(&[]), vec![0]);
    }

    #[test]
    fn a_gnome_login_is_a_gnome_desktop() {
        assert_eq!(
            login_desktop("env XDG_SESSION_TYPE=wayland gnome-session"),
            "GNOME"
        );
        assert_eq!(login_desktop("niri-session"), "niri");
        assert_eq!(login_desktop("gdm"), "GNOME");
        assert!(kind_ok("login:gdm"));
        assert!(login_command_ok(
            "env XDG_SESSION_TYPE=wayland gnome-session"
        ));
    }

    #[test]
    fn the_autologin_dropin_sorts_after_a_live_isos_own() {
        let mut names = [
            AUTOLOGIN_DROPIN,
            "zz-live-config_autologin.conf",
            "autologin.conf",
            "override.conf",
        ];
        names.sort();
        assert_eq!(names.last(), Some(&AUTOLOGIN_DROPIN));
    }

    #[test]
    fn the_login_runs_the_command_once_on_its_console() {
        let p = login_profile("niri-session", 3);
        assert!(p.contains("[ \"$(tty)\" = /dev/tty3 ]"), "{p}");
        assert!(p.contains("exec niri-session >"), "{p}");
        assert!(p.contains(".brighella-login-done"), "{p}");
        let d = autologin_dropin("bglogin");
        assert!(
            d.contains("ExecStart=\nExecStart=-/sbin/agetty --autologin bglogin"),
            "{d}"
        );
    }

    #[test]
    fn an_element_says_its_name_description_and_text() {
        assert_eq!(label_of("Close", "", ""), "Close");
        assert_eq!(
            label_of("", "", "The report is copied."),
            "The report is copied."
        );
        assert_eq!(label_of("Copy report", "Copy report", ""), "Copy report");
        assert_eq!(
            label_of("Body", "", "The report is copied."),
            "Body — The report is copied."
        );
    }

    #[test]
    fn a_notification_is_the_window_with_every_word() {
        let names = vec![
            (1, "Clock".to_string()),
            (2, "Autostart of Rexon isn't working correctly".to_string()),
            (
                2,
                "Rexon started 2 times when you logged in instead of once.".to_string(),
            ),
            (2, "Copy report".to_string()),
            (3, "Rexon".to_string()),
        ];
        let w = |x: &[&str]| {
            window_with_words(&names, &x.iter().map(|s| s.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(w(&["Autostart of", "2 times"]), Some(2));
        assert_eq!(
            w(&["Autostart of", "Clock"]),
            None,
            "words of two windows are not one notification"
        );
        assert!(kind_ok(HERE));
    }
}
