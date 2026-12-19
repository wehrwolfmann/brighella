//! The language of what the player writes for a person: reports, statuses,
//! milestones, log lines. English by default; `language = "ru"` in the queue's
//! `[service]` switches to Russian. Machine files (`*.json`) and everything the
//! player parses back stay language-neutral: milestones are kept in English and
//! translated only when shown.

use std::sync::atomic::{AtomicBool, Ordering};

static RU: AtomicBool = AtomicBool::new(false);

/// Sets the language from the queue's `[service] language` ("en", "ru").
pub fn set(language: &str) {
    RU.store(
        language.trim().to_ascii_lowercase().starts_with("ru"),
        Ordering::Relaxed,
    );
}

pub fn ru() -> bool {
    RU.load(Ordering::Relaxed)
}

/// `t!("English {x}", "Русский {x}", args…)`: a `format!` in the report's language.
macro_rules! t {
    ($en:literal, $ru:literal $(, $a:expr)* $(,)?) => {
        if $crate::autoplay::lang::ru() {
            format!($ru $(, $a)*)
        } else {
            format!($en $(, $a)*)
        }
    };
}
pub(crate) use t;

/// File and folder names of the reports. Russian ones are kept for `ru`, so the
/// reports of an existing queue stay where they were.
pub fn progress_md() -> &'static str {
    if ru() {
        "ХОД.md"
    } else {
        "PROGRESS.md"
    }
}
pub fn progress_json() -> &'static str {
    if ru() {
        "ход.json"
    } else {
        "progress.json"
    }
}
pub fn coverage_md() -> &'static str {
    if ru() {
        "покрытие.md"
    } else {
        "coverage.md"
    }
}
pub fn milestones_md() -> &'static str {
    if ru() {
        "вехи.md"
    } else {
        "milestones.md"
    }
}
pub fn recordings_dir() -> &'static str {
    if ru() {
        "записи"
    } else {
        "recordings"
    }
}

/// The search is still on (compared after the loop).
pub fn status_searching() -> String {
    t!("searching", "идёт поиск")
}

/// Milestone words, English (stored) ↔ Russian (shown). Earlier versions stored
/// the Russian words; `to_en` reads those too.
const WORDS: &[(&str, &str)] = &[
    (
        "root: end of the load script",
        "корень: конец сценария загрузки",
    ),
    ("branch start", "старт ветки"),
    ("map ", "карта "),
    ("level ", "уровень "),
    ("victory", "победа"),
    (" total)", " всего)"),
    ("quest ", "квест "),
    (" done", " выполнен"),
    (" taken", " взят"),
    ("stage ", "стадия "),
    ("items ", "вещей "),
    ("tile ", "клетка "),
];

/// A milestone as stored: English, also from an older Russian `why.json`.
pub fn to_en(w: &str) -> String {
    WORDS
        .iter()
        .fold(w.to_string(), |s, (en, ru)| s.replace(ru, en))
}

/// A stored milestone as shown in the report's language.
pub fn show(w: &str) -> String {
    let en = to_en(w);
    if ru() {
        WORDS.iter().fold(en, |s, (en, ru)| s.replace(en, ru))
    } else {
        en
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn milestones_round_trip_and_old_russian_ones_read() {
        let en = "map 3, quest 2 taken (stage 4), quest 1 done, victory (5 total), items 7";
        assert_eq!(
            to_en("карта 3, квест 2 взят (стадия 4), квест 1 выполнен, победа (5 всего), вещей 7"),
            en
        );
        assert_eq!(to_en("квест 0: стадия 9"), "quest 0: stage 9");
        assert_eq!(to_en("клетка (3, 4)"), "tile (3, 4)");
        assert_eq!(to_en(en), en, "English stays as it is");
    }
}
