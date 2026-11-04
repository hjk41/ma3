//! Public identifier generation.

use rand::Rng;

/// Generate `prefix` followed by 12 random lowercase hex characters.
///
/// Prefixes include their separator, e.g. `new_id("vk_")`.
pub fn new_id(prefix: &str) -> String {
    let mut rng = rand::thread_rng();
    let mut suffix = String::with_capacity(12);
    for _ in 0..12 {
        let nibble = rng.gen_range(0u8..16);
        suffix.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
    }
    format!("{prefix}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_have_prefix_and_twelve_lowercase_hex_chars() {
        let id = new_id("vk_");
        assert!(id.starts_with("vk_"));
        let suffix = &id[3..];
        assert_eq!(suffix.len(), 12);
        assert!(
            suffix
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(new_id("vk_"), new_id("vk_"));
    }
}
