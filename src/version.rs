//! Which build this is.

/// Taken from `Cargo.toml`, which the release workflow stamps from the git tag.
/// It stays `0.0.0` in the repository.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A build from the repository rather than a release. It runs in dev mode,
/// never replaces itself, and installs nothing for Claude unasked.
pub fn is_source_build() -> bool {
    VERSION == "0.0.0"
}
