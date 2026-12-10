//! Pure configuration syntax shared by init and the sysctl utility.
use alloc::{format, string::String};
#[derive(Debug, PartialEq, Eq)]
pub enum ParseError {
    InvalidKey,
    InvalidAssignment,
    TooLong,
}
pub const MAX_VALUE: usize = 4096;
pub const MAX_FILE: usize = 65536;

pub fn path(key: &str) -> Result<String, ParseError> {
    if key.len() > 128
        || key.split('.').any(|part| {
            part.is_empty() || !part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
    {
        return Err(ParseError::InvalidKey);
    }
    Ok(format!("/proc/sys/{}", key.replace('.', "/")))
}
pub fn assignment(line: &str) -> Result<Option<(&str, &str)>, ParseError> {
    if line.len() > MAX_VALUE + 130 {
        return Err(ParseError::TooLong);
    }
    let line = line.split('#').next().unwrap_or("").trim_ascii();
    if line.is_empty() {
        return Ok(None);
    }
    let (key, value) = line.split_once('=').ok_or(ParseError::InvalidAssignment)?;
    let key = key.trim_ascii();
    let value = value.trim_ascii();
    path(key)?;
    if value.len() > MAX_VALUE {
        return Err(ParseError::TooLong);
    }
    Ok(Some((key, value)))
}

/// Apply independent assignments in order, retaining successful updates.
/// Callers supply OS writes and diagnostics; no I/O is hidden in this parser.
pub fn apply<E: Copy>(
    text: &str,
    mut write: impl FnMut(&str, &str) -> Result<(), E>,
    mut report: impl FnMut(usize, &str, E),
    invalid: E,
) -> Result<(), E> {
    let mut failed = false;
    for (index, line) in text.lines().enumerate() {
        match assignment(line) {
            Ok(Some((key, value))) => {
                if let Err(error) = write(key, value) {
                    report(index + 1, key, error);
                    failed = true;
                }
            }
            Ok(None) => {}
            Err(_) => {
                report(index + 1, "invalid assignment", invalid);
                failed = true;
            }
        }
    }
    if failed { Err(invalid) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys_reject_traversal_empty_segments_and_unbounded_names() {
        assert_eq!(
            path("crypto.user_api_enabled").unwrap(),
            "/proc/sys/crypto/user_api_enabled"
        );
        for key in [
            "",
            ".",
            "..",
            "crypto..x",
            ".crypto",
            "crypto.",
            "../etc/shadow",
            "crypto/x",
            "crypto.x\0",
            "crypto.é",
            "crypto.x y",
        ] {
            assert!(path(key).is_err(), "{key:?}");
        }
        assert!(path(&"x".repeat(129)).is_err());
        assert!(path(&"x".repeat(128)).is_ok());
    }
    #[test]
    fn assignments_comments_empty_values_and_bounds() {
        assert_eq!(assignment(" # comment"), Ok(None));
        assert_eq!(assignment(" \t"), Ok(None));
        assert_eq!(
            assignment(" crypto.allowed_algorithms = sha256 hmac(sha256) # comment"),
            Ok(Some(("crypto.allowed_algorithms", "sha256 hmac(sha256)")))
        );
        assert_eq!(
            assignment("crypto.allowed_algorithms="),
            Ok(Some(("crypto.allowed_algorithms", "")))
        );
        assert!(assignment("crypto.x").is_err());
        assert!(assignment("=x").is_err());
        assert!(assignment(&format!("crypto.x={}", "x".repeat(MAX_VALUE))).is_ok());
        assert!(assignment(&format!("crypto.x={}", "x".repeat(MAX_VALUE + 1))).is_err());
        // Preserve Unicode values for subsystem validation rather than
        // silently converting an unknown algorithm name into a valid one.
        assert_eq!(
            assignment("crypto.allowed_algorithms=\u{a0}sha256"),
            Ok(Some(("crypto.allowed_algorithms", "\u{a0}sha256")))
        );
        assert_eq!(assignment("\u{a0}crypto.x=1"), Err(ParseError::InvalidKey));
    }
    #[test]
    fn file_load_continues_errors_and_last_successful_value_wins() {
        let mut applied = std::collections::BTreeMap::new();
        let mut errors = Vec::new();
        let result = apply(
            "# config\ncrypto.x=1\nbroken\ncrypto.missing=2\ncrypto.x=3\ncrypto.allowed_algorithms=\n",
            |key, value| {
                if key == "crypto.missing" {
                    return Err(2);
                }
                applied.insert(key.to_string(), value.to_string());
                Ok(())
            },
            |line, key, error| errors.push((line, key.to_string(), error)),
            22,
        );
        assert_eq!(result, Err(22));
        assert_eq!(applied["crypto.x"], "3");
        assert_eq!(applied["crypto.allowed_algorithms"], "");
        assert_eq!(
            errors,
            [
                (3, "invalid assignment".into(), 22),
                (4, "crypto.missing".into(), 2)
            ]
        );
        assert_eq!(
            apply::<u8>("", |_, _| panic!(), |_, _, _| panic!(), 1),
            Ok(())
        );
    }
}
