//! `brighella weblate-watch` through the binary, on stand-ins for curl and
//! secret-tool: the message without a key, and no key in any output.

use brighella::util::shell_quote as q;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const KEY: &str = "wlu_SECRET0123456789abcdef";
const STATS: &str =
    r#"{"total":437,"translated":436,"translated_percent":99.8,"fuzzy":0,"failing":6}"#;

fn dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target/weblate-tests")
        .join(format!("it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn script(d: &Path, name: &str, body: &str) -> String {
    let p = d.join(name);
    // Written out of process: a test that writes the script itself races the
    // others, whose forked children hold its write descriptor until they exec,
    // and running it then fails with ETXTBSY ("Text file busy").
    let side = d.join(format!("{name}.txt"));
    std::fs::write(&side, format!("#!/bin/sh\n{body}\n")).unwrap();
    let ok = Command::new("install")
        .args(["-m", "755"])
        .arg(&side)
        .arg(&p)
        .status()
        .unwrap()
        .success();
    assert!(ok, "install {}", p.display());
    p.to_string_lossy().into_owned()
}

fn config(d: &Path, curl: &str, secret_tool: &str) -> PathBuf {
    let conf = d.join("weblate.toml");
    std::fs::write(
        &conf,
        format!(
            "retry_delay_s = 0\n[tools]\ncurl = \"{curl}\"\nsecret_tool = \"{secret_tool}\"\n\
             [[component]]\nproject = \"p\"\ncomponent = \"c\"\nlang = \"ru\"\n"
        ),
    )
    .unwrap();
    conf
}

fn brighella(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_brighella"))
        .arg("weblate-watch")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn without_a_key_it_says_how_to_store_one() {
    let d = dir("nokey");
    let st = script(&d, "secret-tool", "exit 1");
    let curl = script(&d, "curl", "exit 7");
    let conf = config(&d, &curl, &st);
    let out = brighella(&["--config", &conf.to_string_lossy()]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(
        err.contains(
            "no API key in the keyring (service=hosted.weblate.org) for hosted.weblate.org/p/c/ru"
        ),
        "{err}"
    );
    assert!(
        err.contains("secret-tool store --label='Weblate API key' service hosted.weblate.org"),
        "{err}"
    );
}

#[test]
fn the_key_stays_out_of_every_output() {
    let d = dir("e2e");
    let st = script(&d, "secret-tool", &format!("printf '{KEY}\\n'"));
    let stats = d.join("stats.json");
    std::fs::write(&stats, STATS).unwrap();
    // A unit whose text happens to carry the key: still scrubbed.
    let units = d.join("units.json");
    std::fs::write(
        &units,
        format!(
            r#"{{"count":1,"next":null,"results":[{{"id":7,"state":0,"source":["leak {KEY}"],"target":[""],"context":"","location":"a.py:1","note":""}}]}}"#
        ),
    )
    .unwrap();
    let args_log = d.join("args.txt");
    let curl = script(
        &d,
        "curl",
        &format!(
            "echo \"$*\" >> {}\ncat > /dev/null\nfor u; do :; done\ncase \"$u\" in\n  *statistics/) cat {}; printf '\\n200' ;;\n  *) cat {}; printf '\\n200' ;;\nesac",
            q(&args_log.to_string_lossy()),
            q(&stats.to_string_lossy()),
            q(&units.to_string_lossy())
        ),
    );
    let conf = config(&d, &curl, &st);
    let state = d.join("state.json");
    let tsv = d.join("out.tsv");
    let run = |extra: &str| {
        brighella(&[
            "--config",
            &conf.to_string_lossy(),
            "--state",
            &state.to_string_lossy(),
            "--tsv",
            &tsv.to_string_lossy(),
            extra,
        ])
    };
    for extra in ["--since-last", "--json"] {
        let out = run(extra);
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(out.status.code(), Some(0), "{all}");
        assert!(all.contains("#7") || all.contains("\"id\": 7"), "{all}");
        assert!(all.contains("leak ***"), "{all}");
        assert!(!all.contains(KEY), "{all}");
        assert_eq!(std::fs::read_to_string(&tsv).unwrap(), "7\tleak ***\t\n");
    }
    let s = std::fs::read_to_string(&state).unwrap();
    assert!(
        s.contains("hosted.weblate.org/p/c/ru") && !s.contains(KEY),
        "{s}"
    );
    assert!(!std::fs::read_to_string(&args_log).unwrap().contains(KEY));
    // The second --since-last run has nothing new to show.
    let out = run("--since-last");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("— 0 new since the last run") && !text.contains("#7"),
        "{text}"
    );
}
