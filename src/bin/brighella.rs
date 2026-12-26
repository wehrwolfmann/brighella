//! `brighella` — the robot for an application that needs no facts of its
//! own: the window binary is `--window PATH` (required), its name
//! `BRIGHELLA_APP_NAME` (default: the file name of the window binary).

use std::path::Path;

fn main() {
    brighella::keep_inherited_fds_from_children();
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Subcommands (playthrough, edge-check, land, …): src/commands.rs.
    brighella::commands::dispatch(&args, brighella::commands::Reach::Brighella);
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
        eprint!(
            "{}",
            brighella::commands::usage_lines(
                "brighella",
                "       ",
                brighella::commands::Reach::Brighella
            )
        );
        eprintln!(
            "\nBrighella helps you? A star on GitHub helps others find it: https://github.com/wehrwolfmann/brighella"
        );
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
