//! Keys from the desktop keyring (the Secret Service, through `secret-tool`)
//! for any part of Brighella that talks to a service needing one.
//!
//! A key is looked up by attributes — the same pairs `secret-tool store`
//! was given, e.g. `service = "bugs.winehq.org"`. In a TOML config:
//!
//! ```toml
//! secret = { service = "bugs.winehq.org" }
//! ```
//!
//! Its value lives in a [`Secret`], which prints as `***`: a `{}` or `{:?}`
//! in a log, a report or an error cannot spill it. Give it to a child
//! process on its stdin or in that child's own environment, never in its
//! arguments: anyone on the machine reads those in `/proc`. [`Secret::redact`]
//! scrubs it from any text that comes back from a child.

use std::collections::BTreeMap;
use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The attributes a key is stored under (`service`, `user`, …).
pub type Attributes = BTreeMap<String, String>;

/// A key's value. Shown only by [`Secret::expose`].
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Secret {
        Secret(value.into())
    }

    /// The value itself, for the one place that hands it over (a child's
    /// stdin or environment).
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// `text` with every occurrence of the value replaced by `***`.
    pub fn redact(&self, text: &str) -> String {
        if self.0.is_empty() {
            text.to_string()
        } else {
            text.replace(&self.0, "***")
        }
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl std::fmt::Display for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

/// What the keyring said.
#[derive(Debug)]
pub enum Lookup {
    Found(Secret),
    /// The keyring answered: no key under these attributes.
    Missing,
    /// No answer: `secret-tool` is missing, the keyring is locked or not
    /// running. Says why (never the value: there is none).
    Unavailable(String),
}

/// `service=bugs.winehq.org user=…`: the attributes, for messages (they are
/// not secret, the value is).
pub fn describe(attrs: &Attributes) -> String {
    attrs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Looks a key up: `<program> lookup K1 V1 K2 V2 …` (`program` is
/// `secret-tool`, or a stand-in in tests).
pub fn lookup(program: &str, attrs: &Attributes, timeout: Duration) -> Lookup {
    if attrs.is_empty() {
        return Lookup::Unavailable("no attributes to look the key up by".into());
    }
    let mut args = vec!["lookup".to_string()];
    for (k, v) in attrs {
        args.push(k.clone());
        args.push(v.clone());
    }
    let mut child = match Command::new(program)
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Lookup::Unavailable(format!("{program} is not installed"))
        }
        Err(e) => return Lookup::Unavailable(format!("{program}: {e}")),
    };
    let mut so = child.stdout.take().expect("piped stdout");
    let mut se = child.stderr.take().expect("piped stderr");
    let to = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = so.read_to_end(&mut b);
        b
    });
    let te = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = se.read_to_end(&mut b);
        b
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Lookup::Unavailable(format!(
                    "{program}: no answer within {} s (a locked keyring?)",
                    timeout.as_secs()
                ));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Lookup::Unavailable(format!("{program}: {e}")),
        }
    };
    let out = String::from_utf8_lossy(&to.join().unwrap_or_default()).into_owned();
    let err = String::from_utf8_lossy(&te.join().unwrap_or_default()).into_owned();
    let value = out.trim_end_matches(['\n', '\r']);
    if status.success() && !value.is_empty() {
        return Lookup::Found(Secret::new(value));
    }
    // `secret-tool lookup` exits 1, silent, when there is no such key.
    let why = err
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if (why.is_empty() && status.code() == Some(1)) || status.success() {
        Lookup::Missing
    } else {
        let why: String = Secret::new(value).redact(why).chars().take(160).collect();
        Lookup::Unavailable(format!(
            "{program}: exit {}: {why}",
            status.code().unwrap_or(-1)
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    fn fake(name: &str, body: &str) -> String {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/secret-tests")
            .join(format!("{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("secret-tool");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p.to_string_lossy().into_owned()
    }

    fn attrs(pairs: &[(&str, &str)]) -> Attributes {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_key_is_found_by_its_attributes_and_never_printed() {
        let st = fake(
            "found",
            "[ \"$*\" = 'lookup service bugs.example user me' ] && printf 'KEY-42\\n' && exit 0\nexit 1",
        );
        let a = attrs(&[("service", "bugs.example"), ("user", "me")]);
        let Lookup::Found(s) = lookup(&st, &a, Duration::from_secs(5)) else {
            panic!("no key");
        };
        assert_eq!(s.expose(), "KEY-42");
        assert_eq!(format!("{s} {s:?}"), "*** Secret(***)");
        assert_eq!(s.redact("x KEY-42 y"), "x *** y");
        assert_eq!(describe(&a), "service=bugs.example user=me");
    }

    #[test]
    fn no_key_and_no_keyring_are_told_apart() {
        let st = fake("missing", "exit 1");
        let a = attrs(&[("service", "x")]);
        assert!(matches!(
            lookup(&st, &a, Duration::from_secs(5)),
            Lookup::Missing
        ));
        let st = fake(
            "locked",
            "echo 'secret-tool: Cannot create an item in a locked collection' >&2; exit 1",
        );
        assert!(
            matches!(lookup(&st, &a, Duration::from_secs(5)), Lookup::Unavailable(w) if w.contains("locked"))
        );
        let none = lookup("/nonexistent/secret-tool", &a, Duration::from_secs(5));
        assert!(matches!(none, Lookup::Unavailable(w) if w.contains("not installed")));
        let st = fake("hang", "exec sleep 30");
        assert!(matches!(
            lookup(&st, &a, Duration::from_secs(1)),
            Lookup::Unavailable(w) if w.contains("no answer")
        ));
    }
}
