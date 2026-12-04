//! Placeholder for `nexus-screen`; see docs/ONBOARDING.md and docs/TASKS.md.

/// Crate version, for the build summary and the About page.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_matches_workspace() {
        assert_eq!(super::version(), nexus_core::version());
    }
}
