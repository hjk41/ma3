//! ma3 domain layer: zero-IO types, policies and pure functions.

pub mod error;
pub mod lifecycle;
pub mod model;
pub mod plans;
pub mod policy;
pub mod quota;
pub mod ranking;
pub mod secrets;
pub mod validate;

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    #[test]
    fn version_matches_cargo_package_version() {
        assert_eq!(crate::VERSION, env!("CARGO_PKG_VERSION"));
    }
}
