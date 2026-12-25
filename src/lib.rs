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
//! Besides the accessibility tree, the robot records and replays
//! playthroughs of games (`<robot> playthrough …`, [`playthrough`]) and checks
//! a port of a Palm OS game against the original's recordings (`<robot>
//! edge-check …`, [`palm`]), and checks the ports of J2ME games against
//! their recordings and scouts new games (`<robot> j2me-check …`, [`j2me`]).
//! Apart from all that, `<robot> upstream-status` sums up our pull
//! requests and bugs in other projects ([`upstream_status`]).
//! `<robot> jar-info` finds and identifies our J2ME jars ([`jar_info`]).
//! `brighella land` readies and merges a stack of our own pull requests
//! ([`land`]).
//! `<robot> upstream-dupes` looks for look-alikes of an issue or a pull
//! request we are about to file there ([`upstream_dupes`]).
//! `<robot> weblate-watch` lists the strings still waiting in our
//! translations on Weblate ([`weblate_watch`]).

pub mod agents;
pub mod app;
pub mod autoplay;
pub mod codex_review;
pub mod desktop_entry;
pub mod desktop_stand;
pub mod gh;
pub mod j2me;
pub mod j2me_audit;
pub mod j2me_parity;
pub mod j2me_suite;
pub mod j2me_twins;
pub mod jar_info;
pub mod land;
pub mod load_watch;
pub mod machine_health;
pub mod name_grade;
pub mod notifications;
pub mod package_watch;
pub mod palm;
pub mod pkg_cache;
pub mod playthrough;
mod robot;
pub mod scenario;
pub mod secret;
pub mod session_stand;
pub mod stand_network;
pub mod stand_system;
#[cfg(test)]
mod test_support;
pub mod tray;
pub mod upstream_dupes;
pub mod upstream_main;
pub mod upstream_status;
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
    unsafe {
        libc::close_range(
            3,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC as libc::c_int,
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
