//! Input validation and sanitization.
//!
//! Ported one-to-one from the previous Node.js `validation.js` so that every
//! rule (usernames, emails, rooms, passwords, text cleaning) keeps identical
//! behaviour for existing clients.

use once_cell::sync::Lazy;
use regex::Regex;

static TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"<[^>]*>").unwrap());
static USERNAME_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[a-zA-Z0-9_]{3,24}$").unwrap());
static ROOM_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^[a-zA-Z0-9_-]{2,48}$").unwrap());
static EMAIL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)+$",
    )
    .unwrap()
});

const WEAK_PASSWORDS: [&str; 4] = ["password123", "qwerty1234", "1234567890", "password12"];

/// Strip HTML-style tags, trim surrounding whitespace and cap the length.
pub fn clean_text(value: &str, max: usize) -> String {
    let no_tags = TAG_RE.replace_all(value, "");
    no_tags.trim().chars().take(max).collect()
}

pub fn is_valid_username(value: &str) -> bool {
    USERNAME_RE.is_match(value)
}

pub fn is_valid_room(value: &str) -> bool {
    ROOM_RE.is_match(value)
}

pub fn is_valid_email(value: &str) -> bool {
    let email = value.trim().to_lowercase();

    if email.chars().count() > 254 || !email.contains('@') {
        return false;
    }

    // No consecutive dots, no leading dot, no dot right after "@".
    if email.contains("..") || email.starts_with('.') || email.contains("@.") {
        return false;
    }

    if !EMAIL_RE.is_match(&email) {
        return false;
    }

    // Domain must contain at least one dot.
    matches!(email.split('@').nth(1), Some(domain) if domain.contains('.'))
}

pub fn validate_password(value: &str) -> bool {
    let len = value.chars().count();
    if !(10..=128).contains(&len) {
        return false;
    }

    let lowered = value.to_lowercase();
    !WEAK_PASSWORDS.iter().any(|w| *w == lowered)
}

/// Remove control characters, trim whitespace and cap the length.
pub fn sanitize_input(value: &str, max_length: usize) -> String {
    let without_control: String = value
        .chars()
        .filter(|c| {
            let n = *c as u32;
            !(n <= 0x1F || n == 0x7F)
        })
        .collect();

    without_control.trim().chars().take(max_length).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_accepts_supported_values() {
        for value in ["ars", "ars_01", "A12345678901234567890123"] {
            assert!(is_valid_username(value), "should accept {value}");
        }
    }

    #[test]
    fn username_rejects_short_long_and_unsafe_values() {
        for value in [
            "",
            "ab",
            "name with spaces",
            "name<script>",
            &"x".repeat(25),
            "кириллица",
        ] {
            assert!(!is_valid_username(value), "should reject {value}");
        }
    }

    #[test]
    fn email_accepts_valid_addresses() {
        for email in [
            "user@example.com",
            "test.user@domain.co.uk",
            "name+tag@sub.domain.com",
            "user123@test-domain.org",
        ] {
            assert!(is_valid_email(email), "should accept {email}");
        }
    }

    #[test]
    fn email_rejects_invalid_addresses() {
        let too_long = format!("{}@test.com", "x".repeat(255));
        for email in [
            "",
            "notanemail",
            "@domain.com",
            "user@",
            "user @domain.com",
            "user@domain",
            "user..name@domain.com",
            too_long.as_str(),
        ] {
            assert!(!is_valid_email(email), "should reject {email}");
        }
    }

    #[test]
    fn room_accepts_supported_names() {
        for value in ["ab", "garage", "room-01", "team_room"] {
            assert!(is_valid_room(value), "should accept {value}");
        }
    }

    #[test]
    fn room_rejects_malformed_names() {
        for value in ["a", "room with spaces", &"x".repeat(49), "room<script>"] {
            assert!(!is_valid_room(value), "should reject {value}");
        }
    }

    #[test]
    fn password_enforces_length_bounds() {
        assert!(validate_password("MyPass1234"));
        assert!(validate_password(&"x".repeat(128)));
        assert!(!validate_password("short"));
        assert!(!validate_password(&"x".repeat(129)));
    }

    #[test]
    fn password_rejects_common_weak_values() {
        for pwd in ["password123", "qwerty1234", "1234567890"] {
            assert!(!validate_password(pwd), "should reject {pwd}");
        }
    }

    #[test]
    fn clean_text_strips_markup_and_enforces_length() {
        assert_eq!(clean_text("  <hello>world</hello>  ", 80), "world");
        assert_eq!(clean_text("abcdef", 3), "abc");
        assert_eq!(clean_text("", 80), "");
    }

    #[test]
    fn sanitize_input_removes_control_characters() {
        assert_eq!(sanitize_input("hello\x00world\x1F", 1000), "helloworld");
        assert_eq!(sanitize_input("  test  ", 1000), "test");
        assert_eq!(sanitize_input(&"x".repeat(2000), 100), "x".repeat(100));
    }
}
