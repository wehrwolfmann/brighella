//! `brighella` — the robot for an application that needs no facts of its
//! own: the window binary is `--window PATH` (required), its name
//! `BRIGHELLA_APP_NAME` (default: the file name of the window binary).

use std::path::Path;

fn main() {
    brighella::keep_inherited_fds_from_children();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Playthroughs drive a runtime of their own (`--runtime FACTS.toml`), not a window binary.
    if args.first().map(String::as_str) == Some("playthrough") {
        std::process::exit(brighella::playthrough::main(&args[1..]));
    }
    // A Palm port against the original's recordings: no window either.
    if args.first().map(String::as_str) == Some("edge-check") {
        std::process::exit(brighella::palm::main(&args[1..]));
    }
    // J2ME ports against their recordings, and scouting new games.
    if args.first().map(String::as_str) == Some("j2me-check") {
        std::process::exit(brighella::j2me::main(&args[1..]));
    }
    // The name guesser's grades and the corpus stand's tools.
    if args.first().map(String::as_str) == Some("grade") {
        std::process::exit(brighella::name_grade::main(&args[1..]));
    }
    // Our pull requests, merge requests, issues and bugs in other projects.
    if args.first().map(String::as_str) == Some("upstream-status") {
        std::process::exit(brighella::upstream_status::main(&args[1..]));
    }
    // Is the machine fit for a run (kernel modules, reboot, heat, room).
    if args.first().map(String::as_str) == Some("machine-health") {
        std::process::exit(brighella::machine_health::main(&args[1..]));
    }
    // A night watch over load and heat, and the summary of its log.
    if args.first().map(String::as_str) == Some("load-watch") {
        std::process::exit(brighella::load_watch::main(&args[1..]));
    }
    // Strings still waiting in our translations on Weblate (read only).
    if args.first().map(String::as_str) == Some("weblate-watch") {
        std::process::exit(brighella::weblate_watch::main(&args[1..]));
    }
    // What the background agents on this machine are busy with.
    if args.first().map(String::as_str) == Some("agents") {
        std::process::exit(brighella::agents::main(&args[1..]));
    }
    // Where a J2ME jar of ours lies and what made it.
    if args.first().map(String::as_str) == Some("jar-info") {
        std::process::exit(brighella::jar_info::main(&args[1..]));
    }
    // A stack of our own pull requests: a plan, or rebase-CI-merge of a given list.
    if args.first().map(String::as_str) == Some("land") {
        std::process::exit(brighella::land::main(&args[1..]));
    }
    // What GitHub notified us about, and Codex's findings on our open PRs.
    if args.first().map(String::as_str) == Some("notifications") {
        std::process::exit(brighella::notifications::main(&args[1..]));
    }
    if args.first().map(String::as_str) == Some("codex-review") {
        std::process::exit(brighella::codex_review::main(&args[1..]));
    }
    // An automatic player of J2ME games (Go-Explore on a port, or on the original).
    if args.first().map(String::as_str) == Some("autoplay") {
        std::process::exit(brighella::autoplay::main(&args[1..]));
    }
    // Look-alikes of an issue or PR in other projects' trackers, before filing ours.
    if args.first().map(String::as_str) == Some("upstream-dupes") {
        std::process::exit(brighella::upstream_dupes::main(&args[1..]));
    }
    // Merged changes in other projects' branches (docs/upstream-main.md).
    if args.first().map(String::as_str) == Some("upstream-main") {
        std::process::exit(brighella::upstream_main::main(&args[1..]));
    }
    // Re-checks of the cases that wait for a package, when it changes.
    if args.first().map(String::as_str) == Some("package-watch") {
        std::process::exit(brighella::package_watch::main(&args[1..]));
    }
    let window = args
        .iter()
        .enumerate()
        .filter_map(|(i, a)| match a.strip_prefix("--window=") {
            Some(v) => Some(v.to_string()),
            None => (a == "--window")
                .then(|| args.get(i + 1).cloned())
                .flatten(),
        })
        .next_back();
    let help = args.iter().any(|a| a == "-h" || a == "--help");
    let Some(window) = window.filter(|w| !w.is_empty()) else {
        if !help {
            eprintln!("brighella: --window PATH is required (the application's window binary)");
        }
        eprintln!("usage: brighella --window PATH [--scenario FILE | --all[=DIR]] [OPTIONS]");
        eprintln!("       brighella playthrough (record|replay|compare) ... --runtime FACTS.toml");
        eprintln!(
            "       brighella edge-check [--etalons DIR] [--port-bin PATH] [--frames] [-o OUT]"
        );
        eprintln!("       brighella agents [--config FILE] [--json] [--all] (see docs/agents.md)");
        eprintln!("       brighella machine-health [--json] [--strict] (see docs/robot.md)");
        eprintln!("       brighella load-watch [--every S] [--log FILE] [--once] | load-watch summary FILE");
        eprintln!("       brighella j2me-check [--config FILE] [--scout JAR…] (see docs/robot.md)");
        eprintln!("       brighella upstream-status [--config FILE] [--since-state FILE] [--json] [--all]");
        eprintln!("       brighella upstream-dupes (--where SPEC)… [--json] \"QUERY\"");
        eprintln!(
            "       brighella weblate-watch [--config FILE] [--json] [--since-last] [--tsv FILE]"
        );
        eprintln!("       brighella upstream-main --config FILE [--only NAME] [--build] [--json]");
        eprintln!("       brighella jar-info [--reindex] [--json] [--summary] NAME_OR_PATH… (see docs/jar-info.md)");
        eprintln!("       brighella package-watch [--config FILE] [--force NAME] [--updates FILE|-] [--json] (see docs/package-watch.md)");
        eprintln!("       brighella land --plan [--repo OWNER/REPO] [PR…] | --apply N,N,…");
        eprintln!("       brighella notifications [--since 12h] [--all] [--json] [--mark-read]");
        eprintln!("       brighella codex-review [--repo OWNER/REPO]… [--json]");
        std::process::exit(2);
    };
    let exe = Path::new(&window)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = std::env::var("BRIGHELLA_APP_NAME").unwrap_or_else(|_| exe.clone());
    brighella::run(Box::new(brighella::Generic {
        name,
        window_exe: exe,
    }))
}
