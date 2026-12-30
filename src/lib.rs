//! Brighella — drives a desktop application from outside, through the
//! accessibility tree (AT-SPI2 over D-Bus), the way a person or a screen
//! reader would: walks it, presses, types, scrolls, waits, asserts, takes and
//! compares screenshots, on an invisible stand of its own (Xvfb, private
//! buses and HOME) or live.
//!
//! The crate is the ONE home of every ability of the robot. A project that
//! uses it keeps only its scenarios (`tools/robot-scenarios/*.toml`) and, if
//! it needs any, a few facts about itself in an [`App`] (its window binary,
//! how to prepare a fresh profile, ...), and builds a small binary:
//!
//! ```no_run
//! struct MyApp;
//! impl brighella::App for MyApp {
//!     fn name(&self) -> &str { "MyApp" }
//!     fn window_exe(&self) -> &str { "myapp" }
//! }
//! fn main() { brighella::run(Box::new(MyApp)) }
//! ```
//!
//! A project with no facts of its own runs the `brighella` binary itself
//! (`brighella --window PATH ...`).
//!
//! Besides the accessibility tree, the robot has subcommands (`<robot> NAME
//! …`: playthroughs of games, ports against their recordings, our pull
//! requests, J2ME jars, ...): each is one line of the table in [`commands`],
//! which names its module and its usage.

pub mod agents;
pub mod app;
pub mod autoplay;
pub mod ci_lint;
pub mod codex_review;
pub mod commands;
pub mod desktop_entry;
pub mod desktop_stand;
pub mod gh;
pub mod inbox;
pub mod install_log;
pub mod j2me;
pub mod j2me_audit;
pub mod j2me_parity;
pub mod j2me_suite;
pub mod j2me_twins;
pub mod jar_info;
pub mod land;
pub mod load_watch;
pub mod machine_health;
pub mod merge_sanity;
pub mod mutate;
pub mod name_grade;
pub mod notifications;
pub mod package_watch;
pub mod palm;
pub mod path_robust;
pub mod pkg_cache;
pub mod playthrough;
pub mod po_status;
pub mod pre_review;
pub mod release_check;
pub mod reply_facts;
mod robot;
pub mod scenario;
pub mod secret;
pub mod session_stand;
pub mod stand_network;
pub mod stand_system;
#[cfg(test)]
mod test_support;
pub mod tools_refresh;
pub mod tray;
pub mod upstream_dupes;
pub mod upstream_main;
pub mod upstream_status;
pub mod util;
pub mod visual_compare;
pub mod vm_stand;
pub mod weblate_watch;
pub mod window_log;

pub use app::{App, DaemonRequest, Generic, WallpaperEngine, WebPageHost};
pub use robot::run;

/// Keeps every descriptor the robot inherited (above stderr) from its children.
///
/// A build queue such as heavy-run gives the robot its slot as an open lock
/// descriptor without close-on-exec. The robot holds the slot while it runs,
/// but the long-lived helpers it starts in groups of their own — Xvfb, sway,
/// a VM, a cache container — would inherit the lock too and, if the robot is
/// killed before it stops them, keep the slot for hours. Marking the inherited
/// descriptors close-on-exec once at start keeps them with the robot alone.
/// Called by [`run`] and by the `brighella` binary before anything else.
pub fn keep_inherited_fds_from_children() {
    // SAFETY: close_range only sets a flag on descriptors; no memory is touched.
    // The raw system call, not glibc's wrapper: that one exists only from
    // glibc 2.34, and a robot linked against an older C library (the
    // AppImage's glibc 2.28 sysroot) fails to link with "undefined reference
    // to close_range". On a kernel without it (before 5.9) the call fails
    // with ENOSYS and the descriptors stay as they were.
    unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3 as libc::c_uint,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        );
    }
}

#[cfg(test)]
mod glibc_wrapper_tests {
    /// The robot is linked into an AppImage built against glibc 2.28, so it
    /// must not call C library functions that came later. `close_range`
    /// (glibc 2.34) broke that link twice; the system call is used instead.
    #[test]
    fn no_glibc_close_range_wrapper_in_the_sources() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![root];
        let mut hits = Vec::new();
        let needle = ["libc::", "close_range("].concat();
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    let text = std::fs::read_to_string(&p).unwrap();
                    if text.contains(&needle) {
                        hits.push(p.display().to_string());
                    }
                }
            }
        }
        assert!(
            hits.is_empty(),
            "glibc's close_range wrapper used in {hits:?}"
        );
    }
}

#[cfg(test)]
mod inherited_fds_tests {
    use std::os::fd::AsRawFd;
    use std::process::Command;

    #[test]
    fn inherited_descriptors_stay_with_the_robot() {
        // A descriptor without close-on-exec, as a build queue's slot lock is.
        let f = std::fs::File::open("/dev/null").unwrap();
        let fd = f.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) };
        let probe = format!("test -e /proc/self/fd/{fd} && echo held || echo closed");
        let child = |p: &str| {
            let o = Command::new("sh").args(["-c", p]).output().unwrap();
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        assert_eq!(child(&probe), "held");
        super::keep_inherited_fds_from_children();
        assert_eq!(child(&probe), "closed");
        // The robot itself keeps it.
        assert_ne!(unsafe { libc::fcntl(fd, libc::F_GETFD) }, -1);
    }
}
