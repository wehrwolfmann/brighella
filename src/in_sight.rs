//! In sight, not only in the tree: `visible = true` steps and the
//! `require_visible` scenarios, and the lint that asks for them.
//!
//! A tree lookup (`press`, `wait`, …) takes what the accessibility tree
//! offers and scrolls to it when it lies out of view. That is right for a
//! long list, and wrong for the question "can a person see it now?": a
//! button whose strip went `visible: false`, or that a fold left above the
//! top edge of the page, is still in the tree, and the step scrolled to it
//! and passed (Rexon's installed strip, 25.12.2026: «Show all» was in the
//! tree, not on the screen).
//!
//! A step in sight ([`crate::scenario::Sight::InSight`]) takes an element
//! only when [`out_of_sight`] has nothing against it, and never scrolls. When
//! nothing qualifies before the timeout, the step fails with "in the tree,
//! not on screen: <why>" and the run keeps its screenshot and tree as for
//! every failure.
//!
//! [`lint`] warns about the step that should have been one: a tree lookup
//! right after a press that folds, unfolds or switches the page.
//! `<robot> scenario-lint [FILE|DIR]…` ([`crate::live_numbers::main`]) prints
//! the warnings of the scenarios (and their parse errors) without running
//! anything, next to the numbers from live data.

use crate::scenario::{self as sc, Action, Scenario, Sight, Target};

/// A rectangle: x, y, width, height (screen pixels).
pub type Rect = (i32, i32, i32, i32);

/// What the robot knows about a found element when it judges whether a
/// person sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SightFacts {
    /// The element itself is SHOWING.
    pub showing: bool,
    /// It is not SHOWING itself, but it is VISIBLE inside an element that is
    /// on screen: Qt Quick marks the items of a grid delegate "offscreen"
    /// while the delegate is SHOWING. Its rectangle decides for it.
    pub showing_inherited: bool,
    /// The element is VISIBLE.
    pub visible: bool,
    /// Its rectangle as the toolkit gives it (`None`: no Component).
    pub rect: Option<Rect>,
    /// The rectangle of its window.
    pub window: Option<Rect>,
    /// The visible vertical span `(top, bottom)` of the scrolled area that
    /// holds it, cut to the window (`None`: not in a scrolled area).
    pub port: Option<(i32, i32)>,
    /// The visible horizontal span `(left, right)` of that area, cut to the
    /// window (`None`: not in a scrolled area, or its width is not known).
    pub port_x: Option<(i32, i32)>,
}

/// Why a person does not see the element, or `None` when they do: it is
/// VISIBLE and SHOWING (see [`SightFacts::showing_inherited`]), has a
/// rectangle of real size, and the rectangle meets the window and the
/// visible part (both spans) of its scrolled area. Meeting is enough: a row cut by the
/// bottom edge is seen.
pub fn out_of_sight(f: &SightFacts) -> Option<String> {
    if !f.visible {
        return Some("not VISIBLE (hidden by the toolkit: `visible: false`, a page not shown, or scrolled out of a list that drops what it does not show)".into());
    }
    if !f.showing && !f.showing_inherited {
        return Some("VISIBLE but not SHOWING (nothing of it is drawn)".into());
    }
    let Some((x, y, w, h)) = f.rect else {
        return Some("the toolkit gives it no rectangle".into());
    };
    if w <= 0 || h <= 0 {
        return Some(format!("zero size: {w}x{h} at {x},{y}"));
    }
    if let Some((wx, wy, ww, wh)) = f.window {
        if ww > 0 && wh > 0 {
            if y + h <= wy {
                return Some(format!(
                    "above the top edge of the window: {w}x{h} at {x},{y}, the window starts at y {wy}"
                ));
            }
            if y >= wy + wh {
                return Some(format!(
                    "below the bottom edge of the window: {w}x{h} at {x},{y}, the window ends at y {}",
                    wy + wh
                ));
            }
            if x + w <= wx {
                return Some(format!(
                    "left of the window: {w}x{h} at {x},{y}, the window starts at x {wx}"
                ));
            }
            if x >= wx + ww {
                return Some(format!(
                    "right of the window: {w}x{h} at {x},{y}, the window ends at x {}",
                    wx + ww
                ));
            }
        }
    }
    if let Some((top, bottom)) = f.port {
        if y + h <= top {
            return Some(format!(
                "scrolled away over the top of its area: {w}x{h} at {x},{y}, the area shows y {top}…{bottom}"
            ));
        }
        if y >= bottom {
            return Some(format!(
                "scrolled away under the bottom of its area: {w}x{h} at {x},{y}, the area shows y {top}…{bottom}"
            ));
        }
    }
    if let Some((left, right)) = f.port_x {
        if x + w <= left {
            return Some(format!(
                "scrolled away left of its area: {w}x{h} at {x},{y}, the area shows x {left}…{right}"
            ));
        }
        if x >= right {
            return Some(format!(
                "scrolled away right of its area: {w}x{h} at {x},{y}, the area shows x {left}…{right}"
            ));
        }
    }
    None
}

/// What `min_count` counts: for a step in sight only the matches a person
/// sees (`seen`), not every match of the tree (`all`), or a card scrolled
/// out of its area would make up the number.
pub fn counted(in_sight: bool, all: impl FnOnce() -> usize, seen: impl FnOnce() -> usize) -> usize {
    if in_sight {
        seen()
    } else {
        all()
    }
}

/// The words of a press that change the layout under it: it folds,
/// unfolds, shows or hides a part of the page, or switches a view.
const LAYOUT_PHRASES: &[&str] = &[
    "show all",
    "show more",
    "show less",
    "show fewer",
    "show one row",
    "see all",
    "view all",
    "показать",
    "свернуть",
    "развернуть",
    "скрыть",
    "переключ",
];

/// Whole words (case-insensitive) of such a press.
const LAYOUT_WORDS: &[&str] = &[
    "collapse", "expand", "fold", "unfold", "hide", "show", "more", "less", "toggle", "switch",
    "ещё", "еще",
];

/// Roles whose press changes what the page shows.
const LAYOUT_ROLES: &[&str] = &["toggle button", "page tab", "check box"];

/// Why a press of `t` changes the layout of the page, if it does.
fn layout_change(t: &Target) -> Option<String> {
    if let Some(r) = t.role.iter().find(|r| LAYOUT_ROLES.contains(&r.as_str())) {
        return Some(format!("a {r}"));
    }
    for name in t.name.iter().chain(&t.contains) {
        let low = name.to_lowercase();
        if let Some(p) = LAYOUT_PHRASES.iter().find(|p| low.contains(*p)) {
            return Some(format!("\"{name}\" ({p})"));
        }
        if let Some(w) = LAYOUT_WORDS.iter().find(|w| sc::has_word(&low, w)) {
            return Some(format!("\"{name}\" ({w})"));
        }
    }
    None
}

/// The element a step looks for in the tree, and whether it wants it gone.
fn lookup(a: &Action) -> Option<(&Target, bool)> {
    match a {
        Action::Press(t) | Action::Choose(t) | Action::Type { target: t, .. } => Some((t, false)),
        Action::Wait { target, gone, .. } | Action::Assert { target, gone, .. } => {
            Some((target, *gone))
        }
        _ => None,
    }
}

/// Warnings about a scenario: a tree lookup right after a press that
/// changes the layout (folds, unfolds, switches) takes the element as the
/// tree has it and scrolls to it, so it passes even when a person no longer
/// sees it. The first lookup after such a press should be in sight
/// (`visible = true`, `require_visible`), read the screen (`ocr = true`) or
/// say that scrolling is meant (`scroll = true`). Pauses and notes between
/// them, and lookups of what must be `gone`, are passed over; any other step
/// ends the watch.
pub fn lint(scen: &Scenario) -> Vec<String> {
    let mut out = Vec::new();
    let mut after: Option<(usize, String)> = None;
    for (i, s) in scen.steps.iter().enumerate() {
        let n = i + 1;
        if matches!(s.action, Action::Sleep(_) | Action::Note(_)) {
            continue;
        }
        if let Some((m, why)) = after.take() {
            match lookup(&s.action) {
                Some((_, true)) if !s.ocr => {
                    after = Some((m, why));
                }
                Some((t, false)) if !s.ocr && s.sight == Sight::Any => {
                    out.push(format!(
                        "step {n} ({}): looks for {} in the tree right after step {m} changed the layout ({why}); a tree lookup scrolls to what it finds and passes even when a person no longer sees it — add visible = true (or ocr = true, or require_visible with scroll = true where scrolling there is meant)",
                        s.label,
                        t.describe()
                    ));
                }
                _ => {}
            }
        }
        if let Action::Press(t) | Action::Choose(t) = &s.action {
            if let Some(why) = layout_change(t) {
                after = Some((n, why));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(rect: Rect) -> SightFacts {
        SightFacts {
            showing: true,
            showing_inherited: false,
            visible: true,
            rect: Some(rect),
            window: Some((0, 0, 1280, 800)),
            port: None,
            port_x: None,
        }
    }

    #[test]
    fn a_button_inside_the_window_is_in_sight() {
        assert_eq!(out_of_sight(&facts((347, 221, 60, 24))), None);
    }

    #[test]
    fn a_row_cut_by_the_bottom_edge_is_still_seen() {
        assert_eq!(out_of_sight(&facts((10, 790, 200, 30))), None);
    }

    #[test]
    fn showing_but_above_the_top_edge_is_out_of_sight() {
        let why = out_of_sight(&facts((347, -60, 60, 24))).unwrap();
        assert!(why.starts_with("above the top edge"), "{why}");
    }

    #[test]
    fn showing_but_beside_or_below_the_window_is_out_of_sight() {
        assert!(out_of_sight(&facts((10, 800, 60, 24)))
            .unwrap()
            .starts_with("below"));
        assert!(out_of_sight(&facts((-100, 10, 60, 24)))
            .unwrap()
            .starts_with("left"));
        assert!(out_of_sight(&facts((1300, 10, 60, 24)))
            .unwrap()
            .starts_with("right"));
    }

    #[test]
    fn zero_size_is_out_of_sight() {
        let why = out_of_sight(&facts((347, 221, 0, 24))).unwrap();
        assert!(why.starts_with("zero size: 0x24"), "{why}");
        let mut f = facts((0, 0, 1, 1));
        f.rect = None;
        assert!(out_of_sight(&f).unwrap().contains("no rectangle"));
    }

    #[test]
    fn showing_inside_the_window_but_scrolled_out_of_its_area() {
        // The page shows y 100…500; the button sits at 40…64, over its top:
        // inside the window, SHOWING, and still not seen.
        let mut f = facts((347, 40, 60, 24));
        f.port = Some((100, 500));
        let why = out_of_sight(&f).unwrap();
        assert!(why.starts_with("scrolled away over the top"), "{why}");
        f.rect = Some((347, 520, 60, 24));
        assert!(out_of_sight(&f).unwrap().starts_with("scrolled away under"));
        f.rect = Some((347, 490, 60, 24));
        assert_eq!(out_of_sight(&f), None);
    }

    #[test]
    fn showing_inside_the_window_but_beside_its_scrolled_area() {
        // A side list shows x 200…900 of a wider window; a card scrolled
        // past its left or right edge is inside the window and not seen.
        let mut f = facts((100, 300, 60, 24));
        f.port = Some((100, 500));
        f.port_x = Some((200, 900));
        let why = out_of_sight(&f).unwrap();
        assert!(why.starts_with("scrolled away left of its area"), "{why}");
        f.rect = Some((950, 300, 60, 24));
        let why = out_of_sight(&f).unwrap();
        assert!(why.starts_with("scrolled away right of its area"), "{why}");
        // Cut by the edge is seen, as a row cut by the bottom.
        f.rect = Some((880, 300, 60, 24));
        assert_eq!(out_of_sight(&f), None);
        f.rect = Some((150, 300, 60, 24));
        assert_eq!(out_of_sight(&f), None);
    }

    #[test]
    fn min_count_of_a_step_in_sight_counts_what_is_seen() {
        // Three cards in the tree, two of them scrolled out of their area.
        assert_eq!(counted(true, || 3, || 1), 1);
        assert_eq!(counted(false, || 3, || 1), 3);
    }
    #[test]
    fn hidden_states_come_first() {
        // The installed strip of 25.12.2026: «Show all» focused, neither
        // VISIBLE nor SHOWING, no rectangle.
        let f = SightFacts {
            showing: false,
            visible: false,
            ..Default::default()
        };
        assert!(out_of_sight(&f).unwrap().starts_with("not VISIBLE"));
        let f = SightFacts {
            visible: true,
            ..facts((0, 0, 10, 10))
        };
        assert_eq!(out_of_sight(&f), None);
        let f = SightFacts {
            showing: false,
            ..facts((0, 0, 10, 10))
        };
        assert!(out_of_sight(&f).unwrap().contains("not SHOWING"));
        let f = SightFacts {
            showing: false,
            showing_inherited: true,
            ..facts((0, 0, 10, 10))
        };
        assert_eq!(out_of_sight(&f), None);
    }

    const HEAD: &str = "name = \"t\"\nlanguage = \"en\"\n";

    fn parse(body: &str) -> Result<Scenario, String> {
        sc::parse(&format!("{HEAD}{body}"))
    }

    #[test]
    fn visible_and_scroll_set_the_sight_of_a_step() {
        let s = parse(
            "[[step]]\ndo = \"wait\"\nname = \"A\"\nvisible = true\n[[step]]\ndo = \"wait\"\nname = \"B\"\n",
        )
        .unwrap();
        assert_eq!(s.steps[0].sight, Sight::InSight);
        assert_eq!(s.steps[1].sight, Sight::Any);
        assert!(!s.require_visible);
    }

    #[test]
    fn require_visible_binds_every_lookup_but_scroll_and_gone() {
        let s = parse(
            "require_visible = true\n\
             [[step]]\ndo = \"press\"\nname = \"A\"\n\
             [[step]]\ndo = \"wait\"\nname = \"B\"\nscroll = true\n\
             [[step]]\ndo = \"wait\"\nname = \"C\"\ngone = true\n\
             [[step]]\ndo = \"sleep\"\nseconds = 1\n\
             [[step]]\ndo = \"assert\"\nname = \"D\"\n",
        )
        .unwrap();
        assert!(s.require_visible);
        let sights: Vec<Sight> = s.steps.iter().map(|s| s.sight).collect();
        assert_eq!(
            sights,
            vec![
                Sight::InSight,
                Sight::MayScroll,
                Sight::Any,
                Sight::Any,
                Sight::InSight
            ]
        );
    }

    #[test]
    fn visible_and_scroll_are_refused_where_they_mean_nothing() {
        for (body, want) in [
            (
                "[[step]]\ndo = \"wait\"\nname = \"A\"\nvisible = true\nscroll = true\n",
                "not both",
            ),
            (
                "[[step]]\ndo = \"wait\"\nname = \"A\"\ngone = true\nvisible = true\n",
                "not gone",
            ),
            (
                "[[step]]\ndo = \"wait\"\nname = \"A\"\nocr = true\nvisible = true\n",
                "ocr",
            ),
            (
                "[[step]]\ndo = \"sleep\"\nseconds = 1\nvisible = true\n",
                "press, choose",
            ),
            (
                "[[step]]\ndo = \"wait\"\nname = \"A\"\nscroll = true\n",
                "require_visible",
            ),
        ] {
            let e = parse(body).unwrap_err();
            assert!(e.contains(want), "{body}: {e}");
        }
    }

    /// The installed strip of Rexon, as it was before the fold was checked:
    /// «Show one row» pressed, then «Show all» looked for in the tree.
    const STRIP: &str = "[[step]]\ndo = \"press\"\nname = \"Show all\"\nrole = \"push button\"\n\
         [[step]]\ndo = \"wait\"\nname = \"Show one row\"\nrole = \"push button\"\n\
         [[step]]\ndo = \"press\"\nname = \"Show one row\"\nrole = \"push button\"\n\
         [[step]]\ndo = \"sleep\"\nseconds = 2\n\
         [[step]]\ndo = \"wait\"\nlabel = \"folded again\"\nname = \"Show all\"\nrole = \"push button\"\n";

    #[test]
    fn lint_warns_about_a_tree_lookup_after_a_fold() {
        let w = lint(&parse(STRIP).unwrap());
        assert_eq!(w.len(), 2, "{w:#?}");
        assert!(w[0].starts_with("step 2 ("), "{}", w[0]);
        assert!(w[1].starts_with("step 5 (folded again)"), "{}", w[1]);
        assert!(w[1].contains("after step 3"), "{}", w[1]);
        assert!(w[1].contains("show one row"), "{}", w[1]);
    }

    #[test]
    fn lint_is_quiet_when_the_lookup_is_in_sight_or_read_on_screen() {
        let seen = STRIP.replace(
            "label = \"folded again\"",
            "label = \"folded again\"\nvisible = true",
        );
        let seen = seen.replace(
            "name = \"Show one row\"\nrole = \"push button\"\n[[step]]\ndo = \"press\"",
            "name = \"Show one row\"\nrole = \"push button\"\nvisible = true\n[[step]]\ndo = \"press\"",
        );
        assert_eq!(lint(&parse(&seen).unwrap()), Vec::<String>::new());
        let all = format!("require_visible = true\n{STRIP}");
        assert_eq!(lint(&parse(&all).unwrap()), Vec::<String>::new());
        // A screen read right after the fold looks at what a person sees.
        let ocr = STRIP.replace(
            "[[step]]\ndo = \"sleep\"\nseconds = 2\n",
            "[[step]]\ndo = \"wait\"\nname = \"Show all\"\nocr = true\n",
        );
        let w = lint(&parse(&ocr).unwrap());
        assert_eq!(w.len(), 1, "{w:#?}");
        assert!(w[0].starts_with("step 2"));
    }

    #[test]
    fn lint_passes_over_gone_and_stops_at_another_action() {
        let gone = "[[step]]\ndo = \"press\"\nname = \"Collapse\"\n\
             [[step]]\ndo = \"wait\"\nname = \"Row 9\"\ngone = true\n\
             [[step]]\ndo = \"assert\"\nname = \"Expand\"\n";
        let w = lint(&parse(gone).unwrap());
        assert_eq!(w.len(), 1, "{w:#?}");
        assert!(
            w[0].starts_with("step 3") && w[0].contains("(collapse)"),
            "{}",
            w[0]
        );
        let key = "[[step]]\ndo = \"press\"\nname = \"Expand\"\n\
             [[step]]\ndo = \"key\"\nkey = \"Escape\"\n\
             [[step]]\ndo = \"wait\"\nname = \"Row 9\"\n";
        assert_eq!(lint(&parse(key).unwrap()), Vec::<String>::new());
        let plain = "[[step]]\ndo = \"press\"\nname = \"Save\"\n\
             [[step]]\ndo = \"wait\"\nname = \"Saved\"\n";
        assert_eq!(lint(&parse(plain).unwrap()), Vec::<String>::new());
    }

    #[test]
    fn a_toggle_or_a_tab_changes_the_layout() {
        let t = Target {
            role: vec!["toggle button".into()],
            ..Default::default()
        };
        assert_eq!(layout_change(&t).as_deref(), Some("a toggle button"));
        let t = Target {
            name: vec!["Свернуть всё".into()],
            ..Default::default()
        };
        assert!(layout_change(&t).is_some());
        let t = Target {
            name: vec!["Moreover".into()],
            ..Default::default()
        };
        assert_eq!(layout_change(&t), None);
    }

    #[test]
    fn scenario_lint_reports_errors_and_warnings_of_a_folder() {
        // on disk under target/, not in /tmp (RAM on the dev machine)
        let d = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("test-scenario-lint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("sub")).unwrap();
        std::fs::write(d.join("a.toml"), format!("{HEAD}{STRIP}")).unwrap();
        std::fs::write(d.join("sub/b.toml"), "name = \"\"\n").unwrap();
        std::fs::write(d.join("notes.txt"), "not a scenario").unwrap();
        let arg = vec![d.display().to_string()];
        assert_eq!(
            crate::live_numbers::main(&arg),
            1,
            "the broken one is an error"
        );
        std::fs::remove_file(d.join("sub/b.toml")).unwrap();
        assert_eq!(crate::live_numbers::main(&arg), 0, "warnings alone pass");
        // The strip has no number from live data: --strict fails on the
        // lookups that should be in sight, both looks are one command.
        let strip = format!("{HEAD}{STRIP}");
        assert!(crate::live_numbers::live_numbers(&strip)
            .unwrap()
            .is_empty());
        let strict = |p: &std::path::Path| {
            crate::live_numbers::main(&["--strict".to_string(), p.display().to_string()])
        };
        assert_eq!(strict(&d), 3);
        // And a number from live data alone fails it too.
        let numbers = d.join("numbers.toml");
        std::fs::write(
            &numbers,
            format!("{HEAD}[[step]]\ndo = \"wait\"\ncontains = \"available: 9\"\n"),
        )
        .unwrap();
        assert_eq!(
            crate::live_numbers::main(&[numbers.display().to_string()]),
            0
        );
        assert_eq!(strict(&numbers), 3);
        assert_eq!(crate::live_numbers::main(&["--bogus".to_string()]), 2);
        let _ = std::fs::remove_dir_all(&d);
    }
}
