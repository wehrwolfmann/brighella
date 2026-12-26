//! `brighella autoplay`: an automatic player that plays a J2ME game to its end
//! by itself — Go-Explore on the game's deterministic Rust port (or, slower, on
//! the original in midp-rt; a Palm OS game in the deterministic cp-uarm), with the path it finds written as chapters that
//! the original must replay frame for frame (`arlecchino check-chapters`).
//!
//! See `docs/autoplay.md`.

pub mod build;
pub mod cells;
pub mod config;
pub mod exec;
pub mod explore;
pub mod lang;
pub mod palm;
pub mod palm_record;
pub mod probe;
pub mod report;
pub mod service;
pub mod sh;

/// `brighella autoplay …`.
pub fn main(args: &[String]) -> i32 {
    service::cli(args)
}
