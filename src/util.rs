//! Small helpers shared by several modules.

/// `s` as one word of a POSIX shell: in single quotes, each `'` of it
/// closed, escaped and reopened (`it's` → `'it'\''s'`). Spaces, `$`, `"`,
/// non-ASCII letters and newlines stay as they are.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::shell_quote;
    use std::process::Command;

    #[test]
    fn a_quoted_word_comes_back_as_it_was() {
        for s in [
            "plain",
            "odd dir ü",
            "it's",
            "'",
            "a'b'c",
            "$HOME \"x\" `y`",
            "two\nlines",
            "",
        ] {
            let o = Command::new("sh")
                .args(["-c", &format!("printf '%s' {}", shell_quote(s))])
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&o.stdout), s);
        }
    }
}
