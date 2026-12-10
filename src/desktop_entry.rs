//! A `.desktop` file as a menu reads it (`do = "desktop_entry"`): the keys
//! of its `[Desktop Entry]` group, their translations, and whether the
//! program it starts exists. A shortcut that "Install for everyone" left
//! pointing at a removed binary, or a description only in English, is a
//! defect of the program that wrote it.

use std::collections::BTreeMap;

/// The `[Desktop Entry]` group: key (with its `[locale]`) → value.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopEntry {
    pub keys: BTreeMap<String, String>,
}

impl DesktopEntry {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.keys.get(key).map(String::as_str)
    }
}

/// Parses the `[Desktop Entry]` group (comments, blank lines and other
/// groups are skipped). `Err`: no such group.
pub fn parse(text: &str) -> Result<DesktopEntry, String> {
    let mut in_main = false;
    let mut seen = false;
    let mut keys = BTreeMap::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if l.starts_with('[') && l.ends_with(']') {
            in_main = l == "[Desktop Entry]";
            seen |= in_main;
            continue;
        }
        if !in_main {
            continue;
        }
        if let Some((k, v)) = l.split_once('=') {
            keys.entry(k.trim().to_string())
                .or_insert_with(|| v.trim().to_string());
        }
    }
    if !seen {
        return Err("no [Desktop Entry] group".to_string());
    }
    Ok(DesktopEntry { keys })
}

/// The program an `Exec` line starts: the first word, without `env` and
/// its `NAME=value` words, quotes undone. `None`: nothing to start.
pub fn exec_program(exec: &str) -> Option<String> {
    let mut words = split_words(exec).into_iter().peekable();
    if words.peek().map(String::as_str) == Some("env") {
        words.next();
        while let Some(w) = words.peek() {
            if w == "-u" || w == "--unset" || w == "-C" || w == "--chdir" {
                words.next();
                words.next();
            } else if (w.contains('=') && !w.starts_with('/')) || w.starts_with('-') {
                words.next();
            } else {
                break;
            }
        }
    }
    words.next().filter(|w| !w.is_empty())
}

/// Splits an `Exec` value into words: spaces separate, double quotes group,
/// a backslash escapes the next character inside quotes.
fn split_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = s.chars();
    let mut started = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if started || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => cur.push(c),
        }
    }
    if started || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// What is wrong with `entry` for a menu in `language` (`None`: no
/// translation asked for): a key of `keys` missing or empty, its
/// `key[language]` missing (for `Name`, `GenericName`, `Comment` and
/// `Keywords` only — the translatable ones), `Exec`/`TryExec` naming a
/// program `runs` does not find. `Type=Link` has no `Exec`.
pub fn problems(
    entry: &DesktopEntry,
    keys: &[String],
    language: Option<&str>,
    runs: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    const TRANSLATABLE: &[&str] = &["Name", "GenericName", "Comment", "Keywords"];
    let mut out = Vec::new();
    for k in keys {
        match entry.get(k) {
            None => out.push(format!("no {k}")),
            Some("") => out.push(format!("{k} is empty")),
            Some(_) => {}
        }
        if let Some(lang) = language {
            if TRANSLATABLE.contains(&k.as_str()) && entry.get(k).is_some() {
                // ru_RU asks for ru_RU or ru, as a menu falls back.
                let short = lang.split(['_', '.', '@']).next().unwrap_or(lang);
                let has = [lang, short].iter().any(|l| {
                    entry
                        .get(&format!("{k}[{l}]"))
                        .is_some_and(|v| !v.is_empty())
                });
                if !has {
                    out.push(format!("no {k}[{lang}]: shown untranslated"));
                }
            }
        }
    }
    if entry.get("Type") != Some("Link") {
        for k in ["TryExec", "Exec"] {
            if let Some(v) = entry.get(k) {
                match exec_program(v) {
                    Some(p) if !runs(&p) => out.push(format!(
                        "{k} starts \"{p}\", which is not there: the shortcut does nothing"
                    )),
                    None if k == "Exec" => out.push("Exec names no program".to_string()),
                    _ => {}
                }
            }
        }
    }
    out
}

/// The errors and the warnings of `desktop-file-validate`'s output.
pub fn validate_output(out: &str) -> (Vec<String>, Vec<String>) {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();
    for l in out.lines() {
        if l.contains(": error: ") {
            errors.push(l.trim().to_string());
        } else if l.contains(": warning: ") {
            warnings.push(l.trim().to_string());
        }
    }
    (errors, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = "\
# made by the installer
[Desktop Entry]
Type=Application
Name=Rexon
Name[ru]=Rexon
Comment=Desktops, themes, wallpapers and widgets in one place
Exec=env QT_QPA_PLATFORM=xcb \"/opt/rexon/bin/rexon main\" --tab %U
Icon=rexon

[Desktop Action settings]
Name=Settings
Exec=/nowhere
";

    #[test]
    fn the_main_group_only() {
        let e = parse(ENTRY).unwrap();
        assert_eq!(e.get("Name"), Some("Rexon"));
        assert_eq!(
            e.get("Exec").unwrap().split_whitespace().next(),
            Some("env")
        );
        assert_eq!(e.get("Name[ru]"), Some("Rexon"));
        assert!(parse("[Other]\nName=x\n").is_err());
    }

    #[test]
    fn the_program_of_an_exec_line() {
        let e = parse(ENTRY).unwrap();
        assert_eq!(
            exec_program(e.get("Exec").unwrap()).as_deref(),
            Some("/opt/rexon/bin/rexon main")
        );
        assert_eq!(exec_program("rexon %U").as_deref(), Some("rexon"));
        assert_eq!(
            exec_program("env -u X A=1 conky -c x").as_deref(),
            Some("conky")
        );
        assert_eq!(exec_program("  ").as_deref(), None);
    }

    #[test]
    fn missing_translations_and_programs_are_named() {
        let e = parse(ENTRY).unwrap();
        let keys: Vec<String> = ["Name", "Comment", "Exec", "Icon"]
            .map(String::from)
            .to_vec();
        let none = |_: &str| false;
        let all = |_: &str| true;
        let p = problems(&e, &keys, Some("ru_RU"), &none);
        assert_eq!(
            p,
            [
                "no Comment[ru_RU]: shown untranslated",
                "Exec starts \"/opt/rexon/bin/rexon main\", which is not there: the shortcut does nothing"
            ]
        );
        assert!(problems(&e, &keys, None, &all).is_empty());
        let keys2: Vec<String> = vec!["GenericName".into()];
        assert_eq!(problems(&e, &keys2, None, &all), ["no GenericName"]);
        let link = parse("[Desktop Entry]\nType=Link\nURL=https://x\nName=x\n").unwrap();
        assert!(problems(&link, &[], None, &none).is_empty());
    }

    #[test]
    fn validator_lines_are_sorted() {
        let out = "/x.desktop: error: value \"x\" for key \"Type\" is invalid\n\
                   /x.desktop: warning: key \"Encoding\" is deprecated\n\
                   /x.desktop: hint: whatever\n";
        let (e, w) = validate_output(out);
        assert_eq!(e.len(), 1);
        assert_eq!(w.len(), 1);
    }
}
