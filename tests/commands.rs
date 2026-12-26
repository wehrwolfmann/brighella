//! Every subcommand of the table reaches its own `main` through the
//! `brighella` binary (its `--help` answers, not the robot's "--window PATH
//! is required"), and an unknown one gets the usage with all of them.

use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use brighella::commands::COMMANDS;

const NOT_A_COMMAND: &str = "--window PATH is required";

/// Runs the binary with a HOME of its own (nothing of the user's is read or
/// written); kills it if it does not answer within a minute.
fn brighella(args: &[&str]) -> Output {
    let home = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/commands-tests")
        .join(format!("home-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_brighella"))
        .args(args)
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        // No thermal guard from a test (heavy commands start one otherwise).
        .env("NO_THERMAL_GUARD", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if start.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            panic!("brighella {args:?} did not answer within a minute");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn every_command_reaches_its_own_main() {
    for c in COMMANDS {
        let o = brighella(&[c.name, "--help"]);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        assert!(
            !text.contains(NOT_A_COMMAND),
            "`brighella {} --help` fell through to the robot:\n{text}",
            c.name
        );
        assert!(
            text.contains(c.name),
            "`brighella {} --help` does not name it:\n{text}",
            c.name
        );
    }
}

#[test]
fn an_unknown_command_gets_the_usage_with_every_command() {
    let o = brighella(&["no-such-command"]);
    assert_eq!(o.status.code(), Some(2));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains(NOT_A_COMMAND), "{err}");
    assert!(err.contains("usage: brighella --window PATH"), "{err}");
    for c in COMMANDS {
        assert!(
            err.contains(&format!("       brighella {}\n", c.usage)),
            "usage lacks {}:\n{err}",
            c.name
        );
    }
}
