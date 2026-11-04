//! Identifier generation for new rows.
//!
//! Ids are `prefix` + 12 lowercase base32 characters, e.g. `sp_mfrggzdfmy`.

use rand::Rng;

const BASE32_LOWER: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";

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
}
