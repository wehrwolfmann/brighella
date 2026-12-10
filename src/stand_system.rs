//! The system the stand window believes it runs on: another distribution's
//! `/etc/os-release` (`[stand] distro`), files at system paths
//! (`[[stand.system_file]]`) and package manager locks held by someone else
//! (`[[stand.hold_lock]]`). Pure decisions with tests; the robot puts them
//! into the bubblewrap command line and holds the locks.
//!
//! Nothing here touches the real system: every file lives in the stand
//! profile and is bound over the system path inside the window's mount
//! namespace only. A path whose folder does not exist on this machine
//! (`/var/lib/dpkg` on Arch) is reached through a throw-away overlay of the
//! nearest folder that does (`--overlay-src A --tmp-overlay A`): the window
//! sees the folder as it is plus the new path, and what it writes there goes
//! with the stand.

use serde::Deserialize;

/// The distributions `[stand] distro` knows: the name and the text of the
/// `os-release` the window reads (what a fresh install of that release
/// ships, the fields programs look at: `ID`, `ID_LIKE`, `NAME`,
/// `VERSION_ID`, `VERSION_CODENAME`).
pub const DISTROS: &[(&str, &str)] = &[
    (
        "arch",
        "NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nID=arch\nBUILD_ID=rolling\n\
         HOME_URL=\"https://archlinux.org/\"\nLOGO=archlinux-logo\n",
    ),
    (
        "debian",
        "PRETTY_NAME=\"Debian GNU/Linux 12 (bookworm)\"\nNAME=\"Debian GNU/Linux\"\n\
         VERSION_ID=\"12\"\nVERSION=\"12 (bookworm)\"\nVERSION_CODENAME=bookworm\nID=debian\n\
         HOME_URL=\"https://www.debian.org/\"\n",
    ),
    (
        "ubuntu",
        "PRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nNAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\n\
         VERSION=\"24.04.1 LTS (Noble Numbat)\"\nVERSION_CODENAME=noble\nID=ubuntu\nID_LIKE=debian\n\
         UBUNTU_CODENAME=noble\nHOME_URL=\"https://www.ubuntu.com/\"\n",
    ),
    (
        "mint",
        "NAME=\"Linux Mint\"\nVERSION=\"22 (Wilma)\"\nID=linuxmint\nID_LIKE=\"ubuntu debian\"\n\
         PRETTY_NAME=\"Linux Mint 22\"\nVERSION_ID=\"22\"\nVERSION_CODENAME=wilma\n\
         UBUNTU_CODENAME=noble\nHOME_URL=\"https://www.linuxmint.com/\"\n",
    ),
    (
        "lmde",
        "PRETTY_NAME=\"LMDE 6 (faye)\"\nNAME=\"LMDE\"\nVERSION_ID=\"6\"\nVERSION=\"6 (faye)\"\n\
         VERSION_CODENAME=faye\nID=linuxmint\nID_LIKE=debian\nDEBIAN_CODENAME=bookworm\n\
         HOME_URL=\"https://www.linuxmint.com/\"\n",
    ),
    (
        "fedora",
        "NAME=\"Fedora Linux\"\nVERSION=\"41 (Workstation Edition)\"\nID=fedora\nVERSION_ID=41\n\
         PRETTY_NAME=\"Fedora Linux 41 (Workstation Edition)\"\nVARIANT_ID=workstation\n\
         HOME_URL=\"https://fedoraproject.org/\"\n",
    ),
    (
        "opensuse",
        "NAME=\"openSUSE Tumbleweed\"\nID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n\
         VERSION_ID=\"20261201\"\nPRETTY_NAME=\"openSUSE Tumbleweed\"\n\
         HOME_URL=\"https://www.opensuse.org/\"\n",
    ),
    (
        "steamos",
        "NAME=\"SteamOS\"\nPRETTY_NAME=\"SteamOS\"\nVERSION_CODENAME=holo\nID=steamos\nID_LIKE=arch\n\
         VARIANT_ID=steamdeck\nHOME_URL=\"https://www.steampowered.com/\"\n",
    ),
];

/// The `os-release` text of a known distribution.
pub fn os_release_of(distro: &str) -> Option<&'static str> {
    DISTROS
        .iter()
        .find(|(n, _)| *n == distro)
        .map(|(_, text)| *text)
}

/// The names of [`DISTROS`], for messages.
pub fn distro_names() -> String {
    DISTROS
        .iter()
        .map(|(n, _)| *n)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Where the window reads the distribution from: both places of the
/// os-release spec (the first that exists wins for a program; both get the
/// stand's text).
pub const OS_RELEASE_PATHS: &[&str] = &["/etc/os-release", "/usr/lib/os-release"];

/// One file of `[[stand.system_file]]`: `text` shown READ-ONLY at the
/// absolute `path` to the window (`/etc/debian_version`,
/// `/etc/apt/sources.list`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SystemFile {
    pub path: String,
    #[serde(default)]
    pub text: String,
}

/// How a `[[stand.hold_lock]]` is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockKind {
    /// A POSIX record lock on the whole file (`fcntl F_SETLK`, F_WRLCK):
    /// dpkg's `lock-frontend`, apt's `lists/lock`. Shown in `/proc/locks`
    /// as POSIX.
    Fcntl,
    /// A BSD lock (`flock LOCK_EX`): `/proc/locks` shows FLOCK.
    Flock,
    /// The file exists while it is held and is removed when released
    /// (pacman's `db.lck`).
    File,
}

impl LockKind {
    pub fn parse(s: &str) -> Option<LockKind> {
        match s {
            "fcntl" => Some(LockKind::Fcntl),
            "flock" => Some(LockKind::Flock),
            "file" => Some(LockKind::File),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            LockKind::Fcntl => "fcntl",
            LockKind::Flock => "flock",
            LockKind::File => "file",
        }
    }
}

/// One `[[stand.hold_lock]]`: the stand holds a lock on `path` as another
/// program would (an update running in the background), for `seconds`
/// counted from the window's start or, with `after`, from the end of the
/// step with that label.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct HoldLock {
    pub path: String,
    /// `fcntl` (default), `flock` or `file`.
    #[serde(default)]
    pub kind: Option<String>,
    /// Whole seconds (1…3600).
    pub seconds: u64,
    /// The label of the step whose end starts the countdown.
    #[serde(default)]
    pub after: Option<String>,
}

impl HoldLock {
    pub fn kind(&self) -> LockKind {
        self.kind
            .as_deref()
            .and_then(LockKind::parse)
            .unwrap_or(LockKind::Fcntl)
    }
}

/// System folders a stand file may not be put under: the kernel's views,
/// devices, the runtime and temporary folders (the stand's own sockets and
/// profile live there) and homes (the stand has `[[stand.file]]` for those).
const FORBIDDEN_ROOTS: &[&str] = &[
    "/proc", "/sys", "/dev", "/run", "/tmp", "/var/tmp", "/home", "/root", "/mnt", "/media",
];

/// Checks an absolute system path of a stand file or lock: plain (no `..`,
/// `.`, empty parts), not the root, not under [`FORBIDDEN_ROOTS`].
pub fn check_system_path(path: &str) -> Result<(), String> {
    let rel = path
        .strip_prefix('/')
        .ok_or_else(|| format!("\"{path}\" is not an absolute path"))?;
    if rel.is_empty()
        || rel
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return Err(format!("\"{path}\" is not a plain path"));
    }
    if FORBIDDEN_ROOTS
        .iter()
        .any(|r| path == *r || path.starts_with(&format!("{r}/")))
    {
        return Err(format!(
            "\"{path}\" is under {} (only system folders: /etc, /usr, /var/lib, /opt…)",
            FORBIDDEN_ROOTS.join(", ")
        ));
    }
    if !rel.contains('/') {
        return Err(format!("\"{path}\" is a folder of the root itself"));
    }
    Ok(())
}

/// What the window sees at one system path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SystemView {
    /// The file `src` of the stand profile at the path (`rw`: the window
    /// may open it for writing — a lock file is opened `O_RDWR`).
    Bind { src: String, rw: bool },
    /// Nothing bound: the path must only be creatable inside the sandbox (a
    /// presence lock the stand's helper creates and removes there).
    Creatable,
}

/// The bubblewrap arguments that show `views` (`(path, view)`) to the
/// window. `exists` says whether a path exists on this machine. An existing
/// path is bound over; a missing one needs a writable folder above it: the
/// nearest existing folder gets a throw-away overlay (`--overlay-src A
/// --tmp-overlay A`, once per folder, before every bind). A
/// [`SystemView::Creatable`] path always gets the overlay (on its existing
/// parent too: the file is created and removed there).
pub fn system_bind_args(
    views: &[(String, SystemView)],
    exists: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>, String> {
    let mut overlays: Vec<String> = Vec::new();
    let mut binds: Vec<String> = Vec::new();
    for (path, view) in views {
        check_system_path(path)?;
        let creatable = matches!(view, SystemView::Creatable);
        if creatable || !exists(path) {
            let mut dir = parent(path);
            while !exists(&dir) {
                dir = parent(&dir);
            }
            if dir == "/" {
                return Err(format!(
                    "\"{path}\": no folder above it exists but the root"
                ));
            }
            // An overlay of a folder above already covers this one.
            let covered = overlays
                .iter()
                .any(|o| dir == *o || dir.starts_with(&format!("{o}/")));
            if !covered {
                overlays.retain(|o| !o.starts_with(&format!("{dir}/")));
                overlays.push(dir);
            }
        }
        if let SystemView::Bind { src, rw } = view {
            binds.extend([
                if *rw { "--bind" } else { "--ro-bind" }.to_string(),
                src.clone(),
                path.clone(),
            ]);
        }
    }
    let mut out = Vec::new();
    for o in overlays {
        out.extend([
            "--overlay-src".to_string(),
            o.clone(),
            "--tmp-overlay".into(),
            o,
        ]);
    }
    out.extend(binds);
    Ok(out)
}

/// The folder of `path` ("/" for a folder of the root).
fn parent(path: &str) -> String {
    match path.rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((p, _)) => p.to_string(),
    }
}

/// The shell script that starts the window inside the sandbox when the
/// scenario holds presence locks ([`LockKind::File`]): each lock file is
/// created first and removed when the robot drops its flag file — from the
/// inside, because the overlay that holds it is the sandbox's own. Then the
/// window replaces the shell (`exec "$@"`).
pub fn presence_lock_script(locks: &[(String, String)]) -> String {
    let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let mut s = String::from("set -e\n");
    for (path, flag) in locks {
        s.push_str(&format!(
            "mkdir -p {dir}\n: > {p}\n( while [ ! -e {f} ]; do sleep 0.2; done; rm -f {p} ) &\n",
            dir = q(&parent(path)),
            p = q(path),
            f = q(flag)
        ));
    }
    s.push_str("exec \"$@\"\n");
    s
}

/// The lines of the blocked-command journal (`<epoch seconds> <command>
/// <arguments>`) that `contains` every word of `words`, as
/// `(time, line without the time)`. Lines without a time (an older stub)
/// get none.
pub fn calls_with(journal: &str, words: &[String]) -> Vec<(Option<f64>, String)> {
    journal
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let (t, rest) = match l.split_once(' ') {
                Some((t, rest)) => match t.parse::<f64>() {
                    Ok(t) => (Some(t), rest),
                    Err(_) => (None, l),
                },
                None => (None, l),
            };
            (t, rest.to_string())
        })
        .filter(|(_, rest)| words.iter().all(|w| rest.contains(w.as_str())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_distro_has_an_id() {
        for (name, text) in DISTROS {
            assert!(
                text.lines().any(|l| l.starts_with("ID=")),
                "{name} has no ID"
            );
            assert!(text.ends_with('\n'));
        }
        assert!(os_release_of("lmde").unwrap().contains("ID_LIKE=debian"));
        assert!(os_release_of("debian").unwrap().contains("ID=debian"));
        assert_eq!(os_release_of("gentoo"), None);
        assert!(distro_names().contains("opensuse"));
    }

    #[test]
    fn system_paths_are_plain_and_outside_the_stand() {
        assert!(check_system_path("/etc/os-release").is_ok());
        assert!(check_system_path("/var/lib/dpkg/lock-frontend").is_ok());
        for bad in [
            "etc/os-release",
            "/",
            "/etc",
            "/etc/../root/x",
            "/etc//x",
            "/tmp/x",
            "/proc/locks",
            "/home/u/.bashrc",
            "/run/lock/x",
        ] {
            assert!(check_system_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_missing_folder_is_reached_through_an_overlay_of_the_one_above() {
        // Arch: /var/lib exists, /var/lib/dpkg does not.
        let exists = |p: &str| {
            [
                "/",
                "/etc",
                "/etc/os-release",
                "/var",
                "/var/lib",
                "/var/lib/pacman",
            ]
            .contains(&p)
        };
        let views = vec![
            (
                "/etc/os-release".to_string(),
                SystemView::Bind {
                    src: "/p/os".into(),
                    rw: false,
                },
            ),
            (
                "/var/lib/dpkg/lock-frontend".to_string(),
                SystemView::Bind {
                    src: "/p/l0".into(),
                    rw: true,
                },
            ),
            (
                "/var/lib/dpkg/lock".to_string(),
                SystemView::Bind {
                    src: "/p/l1".into(),
                    rw: true,
                },
            ),
        ];
        let args = system_bind_args(&views, &exists).unwrap();
        assert_eq!(
            args,
            [
                "--overlay-src",
                "/var/lib",
                "--tmp-overlay",
                "/var/lib",
                "--ro-bind",
                "/p/os",
                "/etc/os-release",
                "--bind",
                "/p/l0",
                "/var/lib/dpkg/lock-frontend",
                "--bind",
                "/p/l1",
                "/var/lib/dpkg/lock",
            ]
        );
    }

    #[test]
    fn a_presence_lock_overlays_its_existing_folder_and_binds_nothing() {
        let exists = |p: &str| ["/", "/var", "/var/lib", "/var/lib/pacman"].contains(&p);
        let views = vec![("/var/lib/pacman/db.lck".to_string(), SystemView::Creatable)];
        assert_eq!(
            system_bind_args(&views, &exists).unwrap(),
            [
                "--overlay-src",
                "/var/lib/pacman",
                "--tmp-overlay",
                "/var/lib/pacman"
            ]
        );
        // A wider overlay later replaces the narrower one.
        let views = vec![
            ("/var/lib/pacman/db.lck".to_string(), SystemView::Creatable),
            ("/var/lib/dpkg/lock".to_string(), SystemView::Creatable),
        ];
        assert_eq!(
            system_bind_args(&views, &exists).unwrap(),
            ["--overlay-src", "/var/lib", "--tmp-overlay", "/var/lib"]
        );
        // Nothing above but the root.
        let none = |p: &str| p == "/";
        assert!(
            system_bind_args(&[("/opt/x/y".to_string(), SystemView::Creatable)], &none).is_err()
        );
    }

    #[test]
    fn the_presence_script_creates_waits_and_removes_then_runs_the_window() {
        let s = presence_lock_script(&[(
            "/var/lib/pacman/db.lck".to_string(),
            "/p/flag-0".to_string(),
        )]);
        assert!(s.contains("mkdir -p '/var/lib/pacman'"));
        assert!(s.contains(": > '/var/lib/pacman/db.lck'"));
        assert!(s.contains("[ ! -e '/p/flag-0' ]"));
        assert!(s.contains("rm -f '/var/lib/pacman/db.lck'"));
        assert!(s.ends_with("exec \"$@\"\n"));
    }

    #[test]
    fn calls_are_found_by_all_their_words_with_their_times() {
        let j = "1765200000.250000000 pkexec bash -c apt-get install -y conky-all\n\
                 1765200001.5 pkexec true\n\
                 pkexec old line conky-all\n";
        let w = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let found = calls_with(j, &w(&["apt-get", "conky-all"]));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].0, Some(1765200000.25));
        assert!(found[0].1.starts_with("pkexec bash"));
        let old = calls_with(j, &w(&["old"]));
        assert_eq!(old, vec![(None, "pkexec old line conky-all".to_string())]);
        assert_eq!(calls_with(j, &w(&["conky-all"])).len(), 2);
        assert!(calls_with(j, &w(&["dnf"])).is_empty());
    }

    #[test]
    fn lock_kinds_parse() {
        assert_eq!(LockKind::parse("fcntl"), Some(LockKind::Fcntl));
        assert_eq!(LockKind::parse("flock"), Some(LockKind::Flock));
        assert_eq!(LockKind::parse("file"), Some(LockKind::File));
        assert_eq!(LockKind::parse("posix"), None);
        let l = HoldLock {
            path: "/x/y".into(),
            kind: None,
            seconds: 1,
            after: None,
        };
        assert_eq!(l.kind(), LockKind::Fcntl);
    }
}
