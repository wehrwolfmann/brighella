//! The automatic player on a synthetic game (`tests/fixtures/autoplay/MazeMidlet.java`:
//! fetch the key, open the door, reach the exit): the maze is compiled, ported
//! with `arlecchino port-rust`, the explore build is made, `brighella autoplay
//! run` must find the end, and the chapter it writes must replay frame for
//! frame in the original (`arlecchino check-chapters`: verdict OK).
//!
//! Needs Arlecchino's pieces, given by the environment (else the test is
//! skipped): `BRIGHELLA_AUTOPLAY_ARLECCHINO` (the binary),
//! `BRIGHELLA_AUTOPLAY_MIDP_RT` (midp-rt.jar), `BRIGHELLA_AUTOPLAY_JRT` (the
//! jrt crate with the explore hooks), and java/javac/jar on PATH.

use std::path::{Path, PathBuf};
use std::process::Command;

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

fn run(cmd: &mut Command, what: &str) {
    let out = cmd.output().unwrap_or_else(|e| panic!("{what}: {e}"));
    assert!(
        out.status.success(),
        "{what} failed:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn the_player_finds_the_end_of_a_maze_and_the_original_replays_it() {
    let (Some(arl), Some(midp), Some(jrt)) = (
        env("BRIGHELLA_AUTOPLAY_ARLECCHINO"),
        env("BRIGHELLA_AUTOPLAY_MIDP_RT"),
        env("BRIGHELLA_AUTOPLAY_JRT"),
    ) else {
        eprintln!("skipped: BRIGHELLA_AUTOPLAY_ARLECCHINO / _MIDP_RT / _JRT not set");
        return;
    };
    let w = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("autoplay-synth");
    let _ = std::fs::remove_dir_all(&w);
    std::fs::create_dir_all(w.join("classes")).unwrap();
    std::fs::create_dir_all(w.join("src")).unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/autoplay/MazeMidlet.java");
    std::fs::copy(&fixture, w.join("src/MazeMidlet.java")).unwrap();
    run(
        Command::new("javac")
            .args([
                "--release",
                "8",
                "-nowarn",
                "-proc:none",
                "-cp",
                &midp,
                "-d",
            ])
            .arg(w.join("classes"))
            .arg(w.join("src/MazeMidlet.java")),
        "javac",
    );
    std::fs::write(
        w.join("manifest.txt"),
        "Manifest-Version: 1.0\nMIDlet-Name: Maze\nMIDlet-Vendor: Brighella\nMIDlet-Version: 1.0\nMIDlet-1: Maze, , MazeMidlet\nMicroEdition-Configuration: CLDC-1.1\nMicroEdition-Profile: MIDP-2.0\n",
    )
    .unwrap();
    run(
        Command::new("jar")
            .arg("cfm")
            .arg(w.join("maze.jar"))
            .arg(w.join("manifest.txt"))
            .arg("-C")
            .arg(w.join("classes"))
            .arg("."),
        "jar",
    );
    run(
        Command::new(&arl)
            .args(["port-rust", "--src"])
            .arg(w.join("src"))
            .arg("--crate-dir")
            .arg(w.join("port"))
            .args([
                "--crate-name",
                "maze-port",
                "--jrt",
                &jrt,
                "--names",
                "off",
                "--midp-stub",
                &midp,
            ]),
        "port-rust",
    );
    let q = w.join("q.toml");
    std::fs::write(
        &q,
        format!(
            "[tools]\narlecchino = \"{arl}\"\nmidp_rt = \"{midp}\"\njrt = \"{jrt}\"\ncargo_target = \"{}\"\nrunner = []\n[service]\nmains_only = false\nreports = \"{}\"\n",
            w.join("target").display(),
            w.join("reports").display()
        ),
    )
    .unwrap();
    let g = w.join("maze.toml");
    std::fs::write(
        &g,
        format!(
            r#"name = "Maze"
jar = "{}"
port_crate = "{}"
work = "{}"
[search]
branches = 16
branch_ticks = [10, 40]
sample_every = 2
gap = [1, 2]
sticky = 0.5
seed = 1
[cells]
fields = ["PX", "PY", "HAS_KEY"]
finale = "WON"
show = [["клетка", "PX"], ["ряд", "PY"], ["ключ", "HAS_KEY"]]
[[cells.score]]
expr = "HAS_KEY"
weight = 10
[[action]]
keys = ["NUM2", "NUM4", "NUM6", "NUM8"]
hold = [1, 1]
"#,
            w.join("maze.jar").display(),
            w.join("port").display(),
            w.join("work").display()
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_brighella"))
        .args(["autoplay", "run"])
        .arg(&g)
        .arg("--queue")
        .arg(&q)
        .args(["--rounds", "600"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("ФИНАЛ НАЙДЕН"), "{stdout}");
    let j: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(w.join("reports/Maze/progress.json")).unwrap(),
    )
    .unwrap();
    assert!(j["finale"]["tick"].as_i64().unwrap() > 0);
    let check = j["check"].as_str().unwrap_or("");
    assert!(check.contains("check-chapters: OK"), "{check}");
    assert!(check.contains("оригинал MATCH"), "{check}");
    // the chapter that matched is kept with its end stores
    assert!(w.join("work/found/p1.json").exists());
}
