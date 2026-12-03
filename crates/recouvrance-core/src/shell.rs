//! Words quoted for a shell, for the commands the app shows and runs.

/// `s` in single quotes, for a shell.
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A word in a shell command shown to the user, quoted only when it has to be.
pub fn shell_word(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:@=,+".contains(c)) {
        s.to_string()
    } else {
        shell_quote(s)
    }
}
