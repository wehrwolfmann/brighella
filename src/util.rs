//! Small helpers shared by several modules.

/// `s` as one word of a POSIX shell: in single quotes, each `'` of it
/// closed, escaped and reopened (`it's` → `'it'\''s'`). Spaces, `$`, `"`,
/// non-ASCII letters and newlines stay as they are.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The first file named `cmd` in a directory of `PATH`.
pub fn which(cmd: &str) -> Option<std::path::PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(cmd))
        .find(|p| p.is_file())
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
