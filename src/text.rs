//! Sizes, numbers and paths, as written for people.

use std::fmt::Write;

const UNITS: [&str; 6] = ["B", "kB", "MB", "GB", "TB", "PB"];
const STEP: u64 = 1000;

/// Writes a size with one decimal in the largest unit that fits, rounded down.
/// Units are powers of 1000, as printed on a disk.
pub(crate) fn size(bytes: u64) -> String {
    let mut unit = 0;
    let mut divisor = 1;
    while bytes / divisor >= STEP && unit + 1 < UNITS.len() {
        divisor *= STEP;
        unit += 1;
    }
    if unit == 0 {
        return format!("{bytes} B");
    }
    let whole = bytes / divisor;
    let tenth = (bytes % divisor) / (divisor / 10);
    format!("{whole}.{tenth} {}", UNITS[unit])
}

/// Writes a number with its thousands apart.
pub(crate) fn number(number: u64) -> String {
    let digits = number.to_string();
    let mut text = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}

/// Writes a number with its noun, in the plural where it needs one.
pub(crate) fn count(amount: u64, one: &str, many: &str) -> String {
    let noun = if amount == 1 { one } else { many };
    format!("{} {noun}", number(amount))
}

/// Writes a name so that it can neither break a line nor control a terminal.
///
/// Control characters, characters that are invisible or reorder text, and bytes
/// that are not UTF-8 become escapes. A backslash is doubled, so that the result
/// is unambiguous.
pub(crate) fn escape(name: &[u8]) -> String {
    let mut text = String::new();
    for chunk in name.utf8_chunks() {
        for character in chunk.valid().chars() {
            if character == '\\' || character.is_control() || deceives(character) {
                text.extend(character.escape_default());
            } else {
                text.push(character);
            }
        }
        for byte in chunk.invalid() {
            let _ = write!(text, "\\x{byte:02x}");
        }
    }
    text
}

fn deceives(character: char) -> bool {
    matches!(
        character,
        '\u{a0}' | '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
            | '\u{180b}'..='\u{180f}' | '\u{2000}'..='\u{200f}' | '\u{2028}'..='\u{202f}'
            | '\u{205f}'..='\u{206f}' | '\u{3000}' | '\u{3164}' | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}' | '\u{ffa0}' | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_have_one_decimal_and_are_rounded_down() {
        for (bytes, text) in [
            (0, "0 B"),
            (999, "999 B"),
            (1000, "1.0 kB"),
            (1999, "1.9 kB"),
            (999_999, "999.9 kB"),
            (38_249_999_999, "38.2 GB"),
            (u64::MAX, "18446.7 PB"),
        ] {
            assert_eq!(size(bytes), text);
        }
    }

    #[test]
    fn numbers_have_their_thousands_apart() {
        assert_eq!(number(0), "0");
        assert_eq!(number(999), "999");
        assert_eq!(number(1204), "1,204");
        assert_eq!(number(22_000_000), "22,000,000");
        assert_eq!(count(1, "file", "files"), "1 file");
        assert_eq!(count(2, "directory", "directories"), "2 directories");
    }

    #[test]
    fn escapes_what_deceives_a_reader() {
        assert_eq!(escape("plain name \u{e9}".as_bytes()), "plain name \u{e9}");
        assert_eq!(escape(b"a\nb\x1b[31m"), "a\\nb\\u{1b}[31m");
        assert_eq!(escape(b"back\\slash"), "back\\\\slash");
        assert_eq!(escape("\u{202e}gpj.exe".as_bytes()), "\\u{202e}gpj.exe");
        assert_eq!(escape("a\u{200b}b".as_bytes()), "a\\u{200b}b");
        assert_eq!(escape(b"a\xffb"), "a\\xffb");
    }
}
