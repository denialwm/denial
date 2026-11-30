//! Denial environment-variable compatibility helpers.

use std::env::{self, VarError};

const CANONICAL_PREFIX: &str = "DENIAL_";
const LEGACY_PREFIX: &str = "DENIA_";

/// Read a canonical `DENIAL_*` variable with its transitional `DENIA_*`
/// spelling as a fallback.
pub fn var(name: &str) -> Result<String, VarError> {
    match env::var(name) {
        Err(VarError::NotPresent) => {
            legacy_name(name).map_or_else(|| Err(VarError::NotPresent), |legacy| env::var(legacy))
        }
        result => result,
    }
}

/// Whether this compositor runs the mobile shell (`DENIAL_SHELL_PROFILE=mobile`).
pub fn mobile_shell_profile() -> bool {
    var("DENIAL_SHELL_PROFILE").as_deref() == Ok("mobile")
}

/// Read a Denial boolean flag. The canonical spelling takes precedence.
pub fn flag(name: &str) -> bool {
    var(name).is_ok_and(|value| parse_flag(&value))
}

fn legacy_name(name: &str) -> Option<String> {
    name.strip_prefix(CANONICAL_PREFIX)
        .map(|suffix| format!("{LEGACY_PREFIX}{suffix}"))
}

fn parse_flag(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Whether DENIAL_RENDER_AUDIT asks for per-frame render timing logs.
pub fn render_audit_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| flag("DENIAL_RENDER_AUDIT"))
}

/// What Denial does with the display's hardware planes
/// (`DENIAL_PLANES`, docs/direct_scanout_plan.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Planes {
    /// Composition only; nothing is observed.
    Off,
    /// Composition only; which client would go on a plane, and whether the
    /// display accepts it, is logged.
    Observe,
    /// As observe, and a full-screen client the display accepts goes on the
    /// primary plane (block 3).
    On,
}

/// `DENIAL_PLANES`: `off`, `observe` (the default while the blocks are
/// proved) or `on`.
pub fn planes() -> Planes {
    static PLANES: std::sync::OnceLock<Planes> = std::sync::OnceLock::new();
    *PLANES.get_or_init(|| match var("DENIAL_PLANES").as_deref().map(str::trim) {
        Ok("off") => Planes::Off,
        Ok("on") => Planes::On,
        _ => Planes::Observe,
    })
}
