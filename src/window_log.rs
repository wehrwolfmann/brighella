//! Warnings of the toolkit in the window's own output (`window.log` of the
//! stand): a binding loop, a value of the wrong type, a script error. Qt and
//! QML print them and go on, so a screenshot shows nothing — and yet each is
//! a defect a person meets somewhere: a page that flickers, a field left
//! empty, a button that does nothing. `do = "no_warnings"` and
//! `[stand] warnings = "fail"` read the log with [`find_warnings`].

/// What a warning line holds, in Qt 5/6 and QML wording. Each is a defect of
/// the program, not of the machine it runs on.
pub const WARNING_PATTERNS: &[&str] = &[
    "Binding loop detected",
    "Unable to assign",
    "ReferenceError",
    "TypeError",
    "is not a type",
    "Cannot read property",
];

/// One warning found, with how many lines said the same.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WarningFinding {
    /// The pattern of [`WARNING_PATTERNS`] the line holds.
    pub pattern: &'static str,
    /// The line without its time and process prefix.
    pub line: String,
    pub count: usize,
}

/// A log line without the prefix a logger puts before every line: a date
/// and time (`2026-12-08 17:54:33.964`), a `[pid]`, a level word (`INFO`,
/// `WARN`, `warning:`), so two runs of the same warning read the same.
pub fn strip_prefix(line: &str) -> &str {
    let mut rest = line.trim();
    // A date, then a time.
    for _ in 0..2 {
        let token_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..token_end];
        let datey = !token.is_empty()
            && token
                .chars()
                .all(|c| c.is_ascii_digit() || "-:.T+Z".contains(c))
            && token.chars().any(|c| c.is_ascii_digit());
        if !datey {
            break;
        }
        rest = rest[token_end..].trim_start();
    }
    if let Some(r) = rest.strip_prefix('[') {
        if let Some(end) = r.find(']') {
            if r[..end].chars().all(|c| c.is_ascii_digit()) {
                rest = r[end + 1..].trim_start();
            }
        }
    }
    for level in [
        "INFO", "WARN", "WARNING", "ERROR", "DEBUG", "warning:", "Warning:",
    ] {
        if let Some(r) = rest.strip_prefix(level) {
            if r.starts_with(char::is_whitespace) {
                rest = r.trim_start();
                break;
            }
        }
    }
    rest
}

/// The warnings of `log` not excused by `allow` (an entry excuses every
/// line that contains it), one finding per distinct line, in the order they
/// first came.
pub fn find_warnings(log: &str, allow: &[String]) -> Vec<WarningFinding> {
    let mut out: Vec<WarningFinding> = Vec::new();
    for raw in log.lines() {
        let Some(pattern) = WARNING_PATTERNS.iter().find(|p| raw.contains(*p)) else {
            continue;
        };
        if allow
            .iter()
            .any(|a| !a.trim().is_empty() && raw.contains(a.as_str()))
        {
            continue;
        }
        let line = strip_prefix(raw).to_string();
        match out.iter_mut().find(|f| f.line == line) {
            Some(f) => f.count += 1,
            None => out.push(WarningFinding {
                pattern,
                line,
                count: 1,
            }),
        }
    }
    out
}

/// The findings as report lines: `[pattern] ×N line`.
pub fn describe(found: &[WarningFinding]) -> String {
    found
        .iter()
        .map(|f| {
            format!(
                "[{}]{} {}",
                f.pattern,
                if f.count > 1 {
                    format!(" ×{}", f.count)
                } else {
                    String::new()
                },
                f.line
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
2026-12-08 17:54:33.964 [1637828] INFO  lang: choice \"system\" → language ru
2026-12-08 17:54:35.100 [1637828] WARN  qt: qml: file:///usr/lib/rexon/qml/Card.qml:42:5: QML Text: Binding loop detected for property \"width\"
2026-12-08 17:54:35.300 [1637828] WARN  qt: qml: file:///usr/lib/rexon/qml/Card.qml:42:5: QML Text: Binding loop detected for property \"width\"
2026-12-08 17:54:36.000 [1637828] WARN  qt: qml: file:///usr/lib/rexon/qml/Page.qml:10: Unable to assign [undefined] to QString
qrc:/Main.qml:77: TypeError: Cannot read property 'name' of null
qrc:/Main.qml:80: ReferenceError: rexon is not defined
qrc:/Other.qml:3:1: Foo is not a type
nothing to see here
";

    #[test]
    fn each_kind_of_warning_is_found_once_per_line() {
        let found = find_warnings(LOG, &[]);
        let pats: Vec<&str> = found.iter().map(|f| f.pattern).collect();
        assert_eq!(
            pats,
            [
                "Binding loop detected",
                "Unable to assign",
                "TypeError",
                "ReferenceError",
                "is not a type"
            ]
        );
        assert_eq!(found[0].count, 2);
        assert!(found[0]
            .line
            .starts_with("qt: qml: file:///usr/lib/rexon/qml/Card.qml:42:5"));
        let text = describe(&found);
        assert!(
            text.contains("[Binding loop detected] ×2 qt: qml:"),
            "{text}"
        );
    }

    #[test]
    fn an_allowed_warning_is_left_out() {
        let allow = vec![
            "Card.qml:42".to_string(),
            "rexon is not defined".to_string(),
        ];
        let found = find_warnings(LOG, &allow);
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found.iter().all(|f| !f.line.contains("Card.qml")));
        // An empty entry excuses nothing.
        assert_eq!(find_warnings(LOG, &[" ".to_string()]).len(), 5);
        assert!(find_warnings("all fine\n", &[]).is_empty());
    }

    #[test]
    fn prefixes_of_time_pid_and_level_go() {
        assert_eq!(
            strip_prefix("2026-12-08 17:54:33.964 [1637828] WARN  qt: x"),
            "qt: x"
        );
        assert_eq!(
            strip_prefix("qrc:/a.qml:1: TypeError"),
            "qrc:/a.qml:1: TypeError"
        );
        assert_eq!(strip_prefix("[12] warning: y"), "y");
        assert_eq!(strip_prefix("[abc] y"), "[abc] y");
    }
}
