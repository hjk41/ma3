//! Random identifier helper shared by services.
//!
//! New ids are `prefix + 12 lowercase hex characters`, e.g. `sp_1a2b3c4d5e6f`.
//! Kebab-case prefixes (`u-`, `deleted-`) are used for handles, which have
//! different character rules.

use uuid::Uuid;

/// Generate a new opaque identifier with the given prefix.
pub fn new_id(prefix: &str) -> String {
    let random = Uuid::new_v4().simple().to_string();
    format!("{prefix}{}", &random[..12])
}

/// Generate `count` lowercase hex characters (handles use 6).
pub fn random_hex(len: usize) -> String {
    let random = Uuid::new_v4().simple().to_string();
    random[..len.min(random.len())].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_have_prefix_and_twelve_lowercase_hex_chars() {
        let id = new_id("sp_");
        assert!(id.starts_with("sp_"));
        let suffix = &id[3..];
        assert_eq!(suffix.len(), 12);
        assert!(
            suffix
                .chars()
                .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
        );
        assert_ne!(new_id("sp_"), id);
    }

    #[test]
    fn random_hex_has_requested_length() {
        let value = random_hex(6);
        assert_eq!(value.len(), 6);
        assert!(value.chars().all(|ch| ch.is_ascii_hexdigit()));
    }
}
