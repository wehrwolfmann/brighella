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

pub mod app;
pub mod autoplay;
pub mod desktop_entry;
pub mod desktop_stand;
pub mod j2me;
pub mod j2me_audit;
pub mod j2me_suite;
pub mod palm;
pub mod pkg_cache;
pub mod playthrough;
mod robot;
pub mod scenario;
pub mod session_stand;
pub mod stand_network;
pub mod stand_system;
pub mod tray;
pub mod visual_compare;
pub mod vm_stand;
pub mod window_log;

pub use app::{App, DaemonRequest, Generic, WallpaperEngine, WebPageHost};
pub use robot::run;
