//! The subcommands of the robot (`<robot> NAME ARGS…`), in one table.
//!
//! A new subcommand is ONE line in [`COMMANDS`], in its alphabetical place:
//! its name, its usage line and its `main`. Both the `brighella` binary and
//! the robot of a project ([`crate::run`]) look the first argument up here,
//! and the usage text is printed from the same table, so nothing else needs
//! to change. The module itself goes into the `pub mod` list of `lib.rs`,
//! its documentation into `docs/`.

/// Which robots know a subcommand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// The `brighella` binary and the robot of every project that builds its
    /// own ([`crate::run`]).
    AllRobots,
    /// The `brighella` binary only: tools of ours that have nothing to do
    /// with the application a project's robot drives.
    Brighella,
}

/// One subcommand: `<robot> NAME ARGS…` runs `run(ARGS)` and exits with its code.
pub struct Command {
    /// The first argument that names it.
    pub name: &'static str,
    /// Its usage line without the robot's name: starts with `name`.
    pub usage: &'static str,
    /// Which robots know it.
    pub reach: Reach,
    /// Its entry point: the arguments after the name, the exit code.
    pub run: fn(&[String]) -> i32,
}

use Reach::{AllRobots, Brighella};

/// Every subcommand, sorted by name, one per line.
#[rustfmt::skip]
pub const COMMANDS: &[Command] = &[
    Command { name: "agents", reach: Brighella, run: crate::agents::main, usage: "agents [--config FILE] [--json] [--all] (see docs/agents.md)" },
    Command { name: "autoplay", reach: Brighella, run: crate::autoplay::main, usage: "autoplay (build|run|export|edge-check|witness|status|service|install-service) [GAME.toml] … (see docs/autoplay.md)" },
    Command { name: "ci-lint", reach: Brighella, run: crate::ci_lint::main, usage: "ci-lint [--repo DIR] [--no-actionlint] [--json] (see docs/ci-lint.md)" },
    Command { name: "codex-review", reach: Brighella, run: crate::codex_review::main, usage: "codex-review [--repo OWNER/REPO]… [--json]" },
    Command { name: "edge-check", reach: AllRobots, run: crate::palm::main, usage: "edge-check [--etalons DIR] [--port-bin PATH] [--frames] [-o OUT]" },
    Command { name: "grade", reach: Brighella, run: crate::name_grade::main, usage: "grade (metrics|truth|twin|map|corpus-sum|…) … (see brighella grade --help)" },
    Command { name: "inbox", reach: Brighella, run: crate::inbox::main, usage: "inbox [--owner LOGIN] [--repo OWNER/REPO]… [--config FILE] [--quiet-days N] [--json] (see docs/inbox.md)" },
    Command { name: "j2me-check", reach: Brighella, run: crate::j2me::main, usage: "j2me-check [--config FILE] [--scout JAR…] (see docs/robot.md)" },
    Command { name: "jar-info", reach: Brighella, run: crate::jar_info::main, usage: "jar-info [--reindex] [--json] [--summary] [--arlecchino BIN | --no-arlecchino] NAME_OR_PATH… (see docs/jar-info.md)" },
    Command { name: "land", reach: Brighella, run: crate::land::main, usage: "land --plan [--repo OWNER/REPO] [PR…] | --apply N,N,…" },
    Command { name: "load-watch", reach: Brighella, run: crate::load_watch::main, usage: "load-watch [--every S] [--log FILE] [--once] | load-watch summary FILE" },
    Command { name: "machine-health", reach: AllRobots, run: crate::machine_health::main, usage: "machine-health [--json] [--strict] (see docs/robot.md)" },
    Command { name: "merge-sanity", reach: Brighella, run: crate::merge_sanity::main, usage: "merge-sanity [--repo DIR] [--since REV] [--json] (see docs/merge-sanity.md)" },
    Command { name: "mutate", reach: Brighella, run: crate::mutate::main, usage: "mutate [--repo DIR] [--base REV] [--max N] [--timeout SECS] [--json] [-- TEST_CMD…] (see docs/mutate.md)" },
    Command { name: "notifications", reach: Brighella, run: crate::notifications::main, usage: "notifications [--since 12h] [--all] [--json] [--mark-read]" },
    Command { name: "package-watch", reach: Brighella, run: crate::package_watch::main, usage: "package-watch [--config FILE] [--force NAME] [--updates FILE|-] [--json] (see docs/package-watch.md)" },
    Command { name: "path-robust", reach: Brighella, run: crate::path_robust::main, usage: "path-robust --repo DIR [--work DIR] [--name NAME]… [--no-heavy] [--no-control] [--keep] [-- CMD…] (see docs/path-robust.md)" },
    Command { name: "playthrough", reach: AllRobots, run: crate::playthrough::main, usage: "playthrough (record|replay|compare) ... --runtime FACTS.toml" },
    Command { name: "po-status", reach: Brighella, run: crate::po_status::main, usage: "po-status --dir PO_DIR [--pot FILE] [--json] [--show N|all] [--no-msgfmt] (see docs/po-status.md)" },
    Command { name: "pre-review", reach: Brighella, run: crate::pre_review::main, usage: "pre-review [--repo DIR] [--base REV] [--head REV] [--json] | --replay PR… (see docs/pre-review.md)" },
    Command { name: "release-check", reach: Brighella, run: crate::release_check::main, usage: "release-check --config FILE [--version X.Y.Z] [--after] [--only STEP]… [--dry-run] [--json] (see docs/release-check.md)" },
    Command { name: "reply-facts", reach: Brighella, run: crate::reply_facts::main, usage: "reply-facts OWNER/REPO#N [--config FILE] [--repo DIR] [--draft FILE] [--no-run] [--json] (see docs/reply-facts.md)" },
    Command { name: "thermal-guard", reach: Brighella, run: crate::thermal_guard::main, usage: "thermal-guard [--once] [--slice NAME] [--log FILE] (see docs/robot.md)" },
    Command { name: "tools-refresh", reach: Brighella, run: crate::tools_refresh::main, usage: "tools-refresh [--config FILE] [--dry-run] (see docs/tools-refresh.md)" },
    Command { name: "upstream-dupes", reach: Brighella, run: crate::upstream_dupes::main, usage: "upstream-dupes (--where SPEC)… [--json] \"QUERY\"" },
    Command { name: "upstream-main", reach: Brighella, run: crate::upstream_main::main, usage: "upstream-main --config FILE [--only NAME] [--build] [--json]" },
    Command { name: "upstream-status", reach: AllRobots, run: crate::upstream_status::main, usage: "upstream-status [--config FILE] [--since-state FILE] [--json] [--all]" },
    Command { name: "weblate-watch", reach: AllRobots, run: crate::weblate_watch::main, usage: "weblate-watch [--config FILE] [--json] [--since-last] [--tsv FILE]" },
];

/// The subcommand `args[0]` names, if a robot of `reach` knows it.
///
/// A project's robot ([`Reach::AllRobots`]) knows only the commands for
/// every robot; the `brighella` binary ([`Reach::Brighella`]) knows all.
pub fn find(args: &[String], reach: Reach) -> Option<&'static Command> {
    let name = args.first()?;
    COMMANDS
        .iter()
        .find(|c| c.name == name && (reach == Reach::Brighella || c.reach == Reach::AllRobots))
}

/// Runs the subcommand `args[0]` names and exits with its code; returns if
/// there is none (the arguments are the robot's own).
///
/// A command of [`crate::thermal_guard::AUTOSTART_COMMANDS`] starts the
/// thermal guard first (not for `--help`).
pub fn dispatch(args: &[String], reach: Reach) {
    if let Some(c) = find(args, reach) {
        let help = args.iter().any(|a| a == "-h" || a == "--help");
        if !help && crate::thermal_guard::AUTOSTART_COMMANDS.contains(&c.name) {
            crate::thermal_guard::autostart();
        }
        std::process::exit((c.run)(&args[1..]));
    }
}

/// The usage lines of the subcommands a robot of `reach` knows, each as
/// `{indent}{robot} {usage}`.
pub fn usage_lines(robot: &str, indent: &str, reach: Reach) -> String {
    COMMANDS
        .iter()
        .filter(|c| reach == Reach::Brighella || c.reach == Reach::AllRobots)
        .map(|c| format!("{indent}{robot} {}\n", c.usage))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_table_is_sorted_and_has_no_repeats() {
        for w in COMMANDS.windows(2) {
            assert!(
                w[0].name < w[1].name,
                "COMMANDS out of order or repeated: {:?} before {:?}",
                w[0].name,
                w[1].name
            );
        }
    }

    #[test]
    fn every_usage_line_starts_with_its_name() {
        for c in COMMANDS {
            assert!(
                c.usage == c.name || c.usage.starts_with(&format!("{} ", c.name)),
                "usage of {:?} does not start with it: {:?}",
                c.name,
                c.usage
            );
            assert!(
                !c.usage.contains('\n'),
                "usage of {:?} is not one line",
                c.name
            );
        }
    }

    #[test]
    fn every_command_is_found_by_its_name() {
        for c in COMMANDS {
            let found = find(&args(&[c.name, "--help"]), Reach::Brighella).unwrap();
            assert_eq!(found.name, c.name);
            assert!(std::ptr::fn_addr_eq(found.run, c.run));
            assert_eq!(
                find(&args(&[c.name]), Reach::AllRobots).is_some(),
                c.reach == Reach::AllRobots,
                "{}",
                c.name
            );
        }
        assert!(find(&args(&["no-such-command"]), Reach::Brighella).is_none());
        assert!(find(&args(&["--window", "x"]), Reach::Brighella).is_none());
        assert!(find(&[], Reach::Brighella).is_none());
    }

    #[test]
    fn a_projects_robot_keeps_the_commands_it_had() {
        let names: Vec<&str> = COMMANDS
            .iter()
            .filter(|c| c.reach == Reach::AllRobots)
            .map(|c| c.name)
            .collect();
        assert_eq!(
            names,
            [
                "edge-check",
                "machine-health",
                "playthrough",
                "upstream-status",
                "weblate-watch"
            ]
        );
    }

    #[test]
    fn the_usage_names_every_command() {
        let all = usage_lines("brighella", "  ", Reach::Brighella);
        for c in COMMANDS {
            assert!(
                all.contains(&format!("  brighella {}\n", c.usage)),
                "{}",
                c.name
            );
        }
        let robot = usage_lines("rexon-robot", "", Reach::AllRobots);
        assert!(robot.contains("rexon-robot machine-health "));
        assert!(!robot.contains("jar-info"));
    }
}
