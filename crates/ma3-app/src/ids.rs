//! Identifier generation for new rows.
//!
//! Ids are `prefix` + 12 lowercase base32 characters, e.g. `sp_mfrggzdfmy`.
//! Handles use [`random_hex`] (`u-1a2b3c`, `deleted-1a2b3c`).

use rand::Rng;

const BASE32_LOWER: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const HEX_LOWER: &[u8; 16] = b"0123456789abcdef";

/// Generate a new id with `prefix` (the caller includes a trailing `_` when
/// the conventional form has one, e.g. `new_id("key_")`).
pub fn new_id(prefix: &str) -> String {
    let mut rng = rand::thread_rng();
    let mut out = String::with_capacity(prefix.len() + 12);
    out.push_str(prefix);
    for _ in 0..12 {
        out.push(BASE32_LOWER[rng.gen_range(0..BASE32_LOWER.len())] as char);
    }
    out
}

/// `len` random lowercase hex characters.
pub fn random_hex(len: usize) -> String {
    let mut rng = rand::thread_rng();
    (0..len)
        .map(|_| HEX_LOWER[rng.gen_range(0..HEX_LOWER.len())] as char)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_have_prefix_and_fixed_length() {
        let id = new_id("key_");
        assert!(id.starts_with("key_"));
        assert_eq!(id.len(), 16);
        assert!(
            id[4..]
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        );
    }

    #[test]
    fn ids_are_distinct() {
        assert_ne!(new_id("sp_"), new_id("sp_"));
    }

    #[test]
    fn random_hex_has_requested_length() {
        let value = random_hex(6);
        assert_eq!(value.len(), 6);
        assert!(value.bytes().all(|b| HEX_LOWER.contains(&b)));
    }
}
