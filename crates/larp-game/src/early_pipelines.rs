//! Clean-room seed list of early-drawn pipeline keys for Smart Pre-warm.
//!
//! Each line is a 32-hex BLAKE3 pipeline key observed on cold runs before
//! gameplay (no title bytes are stored). On a first cold start when no local
//! Played Set exists yet, Smart Pre-warm uses these keys to prioritize the
//! ~1,970 commonly drawn graphics pipelines ahead of ~60,000+ unused permutations.

use std::sync::OnceLock;

const DEFAULT_SEED_TEXT: &str = include_str!("early_pipelines/b99f876b74d4a77f.txt");

/// Parses newline-delimited 32-hex pipeline keys, ignoring `#` comments,
/// blank lines, and malformed entries.
pub fn parse_seed_keys(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with('#')
                && line.len() == 32
                && line.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .collect()
}

/// Default clean-room early-pipeline key seed for first-run Smart Pre-warm.
pub fn default_seed() -> &'static [&'static str] {
    static KEYS: OnceLock<Vec<&'static str>> = OnceLock::new();
    KEYS.get_or_init(|| parse_seed_keys(DEFAULT_SEED_TEXT))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_keys_and_skips_comments_and_junk() {
        let sample = "\
# comment line
0002de32eb160820dc1658b25b67dd56

  0034e9c5ab7181f1f00e4af4743f7628  
not-a-valid-key
004780ab1da56237314daef4d8b7129
zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz
";
        assert_eq!(
            parse_seed_keys(sample),
            vec![
                "0002de32eb160820dc1658b25b67dd56",
                "0034e9c5ab7181f1f00e4af4743f7628",
            ]
        );
    }

    #[test]
    fn default_seed_loads_all_clean_room_early_keys() {
        let seed = default_seed();
        assert_eq!(seed.len(), 1970);
        assert_eq!(seed[0], "0002de32eb160820dc1658b25b67dd56");
        assert!(seed.iter().all(|k| k.len() == 32 && k.bytes().all(|b| b.is_ascii_hexdigit())));
    }
}
