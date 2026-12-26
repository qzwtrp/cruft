//! Human-readable byte formatting and size parsing.

/// Binary unit suffixes, from smallest to largest.
const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];

/// Formats a byte count using binary units (1 KiB = 1024 B).
///
/// Whole bytes are printed without decimals (`512 B`), larger values keep two
/// decimals (`1.50 KiB`). Values are promoted before rounding would print
/// `1024.00 KiB`, so output never looks like `1024.00 MiB`.
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }

    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1023.995 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.2} {}", UNITS[unit])
}

/// Returns `"<n> <singular>"` for 1 and `"<n> <plural>"` otherwise.
pub fn count_label(n: usize, singular: &str, plural: &str) -> String {
    format!("{n} {}", if n == 1 { singular } else { plural })
}

/// Parses a size such as `4096`, `64KiB`, `10M` or `2 GiB`.
///
/// Suffixes are case-insensitive. `K`/`M`/`G`/`T` and the `*iB` forms are
/// binary (1024-based); `KB`/`MB`/`GB`/`TB` are decimal (1000-based).
pub fn parse_size(input: &str) -> Result<u64, String> {
    let trimmed = input.trim();
    let digits_end = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    if digits_end == 0 {
        return Err(format!(
            "invalid size `{input}`: expected a whole number optionally followed by B, K/KiB, M/MiB, G/GiB or T/TiB"
        ));
    }

    let number: u64 = trimmed[..digits_end]
        .parse()
        .map_err(|_| format!("invalid size `{input}`: number is too large"))?;
    let suffix = trimmed[digits_end..].trim().to_ascii_lowercase();
    let multiplier: u64 = match suffix.as_str() {
        "" | "b" => 1,
        "k" | "kib" => 1024,
        "m" | "mib" => 1024u64.pow(2),
        "g" | "gib" => 1024u64.pow(3),
        "t" | "tib" => 1024u64.pow(4),
        "kb" => 1_000,
        "mb" => 1_000_000,
        "gb" => 1_000_000_000,
        "tb" => 1_000_000_000_000,
        _ => {
            return Err(format!(
                "invalid size `{input}`: unknown unit `{}` (expected B, K/KiB, M/MiB, G/GiB or T/TiB)",
                trimmed[digits_end..].trim()
            ));
        }
    };

    number
        .checked_mul(multiplier)
        .ok_or_else(|| format!("invalid size `{input}`: value is too large"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_small_values_as_plain_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1), "1 B");
        assert_eq!(format_bytes(1023), "1023 B");
    }

    #[test]
    fn formats_binary_units_with_two_decimals() {
        assert_eq!(format_bytes(1024), "1.00 KiB");
        assert_eq!(format_bytes(1536), "1.50 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MiB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3.00 GiB");
        assert_eq!(format_bytes(2 * 1024u64.pow(4)), "2.00 TiB");
    }

    #[test]
    fn promotes_values_instead_of_printing_1024() {
        assert_eq!(format_bytes(1024 * 1024 - 1), "1.00 MiB");
        assert_eq!(format_bytes(1024u64.pow(4) - 1), "1.00 TiB");
    }

    #[test]
    fn caps_display_unit_at_tib() {
        assert_eq!(format_bytes(2048 * 1024u64.pow(4)), "2048.00 TiB");
    }

    #[test]
    fn labels_counts_with_matching_plural() {
        assert_eq!(count_label(0, "file", "files"), "0 files");
        assert_eq!(count_label(1, "file", "files"), "1 file");
        assert_eq!(count_label(2, "file", "files"), "2 files");
    }

    #[test]
    fn parses_plain_bytes_and_binary_suffixes() {
        assert_eq!(parse_size("0"), Ok(0));
        assert_eq!(parse_size("4096"), Ok(4096));
        assert_eq!(parse_size("1b"), Ok(1));
        assert_eq!(parse_size("8K"), Ok(8 * 1024));
        assert_eq!(parse_size("8KiB"), Ok(8 * 1024));
        assert_eq!(parse_size("3mib"), Ok(3 * 1024 * 1024));
        assert_eq!(parse_size("2G"), Ok(2 * 1024u64.pow(3)));
        assert_eq!(parse_size("1 TiB"), Ok(1024u64.pow(4)));
    }

    #[test]
    fn parses_decimal_suffixes() {
        assert_eq!(parse_size("5KB"), Ok(5_000));
        assert_eq!(parse_size("2MB"), Ok(2_000_000));
        assert_eq!(parse_size("7gb"), Ok(7_000_000_000));
        assert_eq!(parse_size("1TB"), Ok(1_000_000_000_000));
    }

    #[test]
    fn rejects_malformed_sizes() {
        for bad in ["", "   ", "KiB", "-1", "1.5MiB", "12XB"] {
            assert!(parse_size(bad).is_err(), "expected `{bad}` to be rejected");
        }
        assert!(parse_size("18446744073709551616").is_err());
        assert!(parse_size("18446744073709551615TiB").is_err());
    }
}
