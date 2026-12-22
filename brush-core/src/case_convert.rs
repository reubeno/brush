//! Character-by-character case conversion matching Bash's behavior.
//!
//! Bash converts characters one at a time with the C library's `towupper` and
//! `towlower`, which map a character to at most one character. Rust's
//! `char::to_uppercase` and `char::to_lowercase` apply full Unicode mappings
//! instead: for example `ß` uppercases to `SS`, `ﬁ` to `FI`, and `İ`
//! lowercases to `i` followed by a combining dot above. Iterating over a
//! `str` adds context-dependent rules such as choosing the final sigma `ς`
//! when lowercasing Greek. None of those match how Bash expands `${var^^}`,
//! `${var,,}`, `${var@U}`, `${var@L}`, `declare -u`, `declare -l` or
//! `declare -c`, so those operations go through the helpers in this module.

/// Returns the uppercase form of `c` that Bash produces: at most one character.
pub(crate) fn to_uppercase_char(c: char) -> char {
    // Characters whose Unicode simple uppercase mapping is a single character
    // but whose full uppercase mapping expands to several characters, which is
    // what `char::to_uppercase` returns. These are the Greek letters with
    // ypogegrammeni; their simple mapping is the corresponding capital letter
    // with prosgegrammeni.
    let mapped = match c {
        '\u{1F80}'..='\u{1F87}' | '\u{1F90}'..='\u{1F97}' | '\u{1FA0}'..='\u{1FA7}' => {
            char::from_u32(u32::from(c) + 8)
        }
        '\u{1FB3}' | '\u{1FC3}' | '\u{1FF3}' => char::from_u32(u32::from(c) + 9),
        _ => None,
    };
    if let Some(mapped) = mapped {
        return mapped;
    }

    let mut chars = c.to_uppercase();
    match (chars.next(), chars.next()) {
        (Some(mapped), None) => mapped,
        // A mapping that expands (such as `ß` -> `SS`) is left unchanged.
        _ => c,
    }
}

/// Returns the lowercase form of `c` that Bash produces: at most one character.
pub(crate) fn to_lowercase_char(c: char) -> char {
    // `İ` has the simple lowercase mapping `i`, while `char::to_lowercase`
    // expands it to `i` plus a combining dot above.
    if c == '\u{0130}' {
        return 'i';
    }

    let mut chars = c.to_lowercase();
    match (chars.next(), chars.next()) {
        (Some(mapped), None) => mapped,
        _ => c,
    }
}

/// Converts each character of `s` to uppercase, as Bash's `${var^^}` and
/// `${var@U}` do.
pub(crate) fn to_uppercase(s: &str) -> String {
    s.chars().map(to_uppercase_char).collect()
}

/// Converts each character of `s` to lowercase, as Bash's `${var,,}` and
/// `${var@L}` do.
pub(crate) fn to_lowercase(s: &str) -> String {
    s.chars().map(to_lowercase_char).collect()
}

/// Uppercases the first character of `s`, leaving the rest unchanged.
pub(crate) fn uppercase_first_char(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => {
            let mut result = to_uppercase_char(first).to_string();
            result.extend(chars);
            result
        }
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uppercases_without_expanding() {
        assert_eq!(to_uppercase("héllo"), "HÉLLO");
        assert_eq!(to_uppercase("ß"), "ß");
        assert_eq!(to_uppercase("ﬁx"), "ﬁX");
        assert_eq!(to_uppercase("ß ﬁ ǰ"), "ß ﬁ ǰ");
        assert_eq!(to_uppercase("ᾀx"), "ᾈX");
    }

    #[test]
    fn lowercases_without_expanding() {
        assert_eq!(to_lowercase("HÉLLO"), "héllo");
        assert_eq!(to_lowercase("ΟΣ"), "οσ");
        assert_eq!(to_lowercase("İx"), "ix");
    }

    #[test]
    fn converts_only_the_first_char() {
        assert_eq!(uppercase_first_char("héllo"), "Héllo");
        assert_eq!(uppercase_first_char("ßx"), "ßx");
        assert_eq!(uppercase_first_char("ﬁx"), "ﬁx");
        assert_eq!(uppercase_first_char(""), "");
    }
}
