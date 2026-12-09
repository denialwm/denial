//! Lightweight `RUST_LOG` filter without `tracing-subscriber`'s regex engine.
//!
//! Supports comma-separated directives of the form:
//! - `<level>`: default level for unmatched targets (`off`, `error`, `warn`,
//!   `info`, `debug`, `trace`, case-insensitive).
//! - `<target>=<level>`: level for targets starting with `target` (matching
//!   `EnvFilter` prefix semantics, so `denial=info` covers `deniald` and
//!   `denial_*` crates).
//! - `<target>`: `trace` level for targets starting with `target`.
//!
//! Longest matching target prefix wins. When only targeted directives are
//! given, unmatched targets default to `error`, matching `EnvFilter`.

use tracing::Subscriber;
use tracing::level_filters::LevelFilter;
use tracing::metadata::Metadata;
use tracing::subscriber::Interest;
use tracing_subscriber::layer::{Context, Filter};

/// Static target/level filter parsed from `RUST_LOG` or a default directive string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LogFilter {
    default_level: LevelFilter,
    directives: Vec<TargetDirective>,
    max_level: LevelFilter,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TargetDirective {
    target: String,
    level: LevelFilter,
}

impl LogFilter {
    /// Parses `RUST_LOG` from the environment, falling back to `default` when
    /// unset, empty, or containing no valid directives.
    pub fn from_default_env_or(default: &str) -> Self {
        std::env::var("RUST_LOG")
            .ok()
            .and_then(|value| Self::try_parse(&value))
            .unwrap_or_else(|| Self::new(default))
    }

    /// Parses a comma-separated directive string; falls back to `info` if empty
    /// or completely invalid.
    pub fn new(spec: &str) -> Self {
        Self::try_parse(spec).unwrap_or_else(|| Self {
            default_level: LevelFilter::INFO,
            directives: Vec::new(),
            max_level: LevelFilter::INFO,
        })
    }

    /// Parses a comma-separated directive string. Returns `None` if empty or if
    /// any directive is malformed.
    pub fn try_parse(spec: &str) -> Option<Self> {
        let mut default_level: Option<LevelFilter> = None;
        let mut directives: Vec<TargetDirective> = Vec::new();
        let mut parsed_any = false;

        for raw in spec.split(',') {
            let entry = raw.trim();
            if entry.is_empty() {
                continue;
            }
            if let Some((target, level)) = entry.split_once('=') {
                let target = target.trim();
                let level = parse_level(level.trim())?;
                if target.is_empty() {
                    default_level = Some(level);
                } else {
                    if !is_valid_target(target) {
                        return None;
                    }
                    upsert_directive(&mut directives, target, level);
                }
                parsed_any = true;
            } else if let Some(level) = parse_level(entry) {
                default_level = Some(level);
                parsed_any = true;
            } else {
                if !is_valid_target(entry) {
                    return None;
                }
                upsert_directive(&mut directives, entry, LevelFilter::TRACE);
                parsed_any = true;
            }
        }

        if !parsed_any {
            return None;
        }

        // Longest target prefix first so the first match is the most specific.
        directives.sort_by(|left, right| {
            right
                .target
                .len()
                .cmp(&left.target.len())
                .then_with(|| left.target.cmp(&right.target))
        });

        let default_level = default_level.unwrap_or(LevelFilter::ERROR);
        let max_level = directives
            .iter()
            .map(|directive| directive.level)
            .fold(default_level, std::cmp::max);

        Some(Self {
            default_level,
            directives,
            max_level,
        })
    }

    /// Returns whether an event or span with `(target, level)` passes this filter.
    pub fn allows(&self, target: &str, level: tracing::Level) -> bool {
        let effective = self
            .directives
            .iter()
            .find(|directive| target_matches(&directive.target, target))
            .map_or(self.default_level, |directive| directive.level);
        level <= effective
    }

    /// The highest level enabled for any target.
    pub fn max_level(&self) -> LevelFilter {
        self.max_level
    }
}

impl<S: Subscriber> Filter<S> for LogFilter {
    fn enabled(&self, meta: &Metadata<'_>, _cx: &Context<'_, S>) -> bool {
        self.allows(meta.target(), *meta.level())
    }

    fn callsite_enabled(&self, meta: &'static Metadata<'static>) -> Interest {
        if self.allows(meta.target(), *meta.level()) {
            Interest::always()
        } else {
            Interest::never()
        }
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(self.max_level)
    }
}

fn upsert_directive(directives: &mut Vec<TargetDirective>, target: &str, level: LevelFilter) {
    if let Some(existing) = directives
        .iter_mut()
        .find(|directive| directive.target == target)
    {
        existing.level = level;
    } else {
        directives.push(TargetDirective {
            target: target.to_owned(),
            level,
        });
    }
}

fn parse_level(text: &str) -> Option<LevelFilter> {
    if text.eq_ignore_ascii_case("off") {
        Some(LevelFilter::OFF)
    } else if text.eq_ignore_ascii_case("error") {
        Some(LevelFilter::ERROR)
    } else if text.eq_ignore_ascii_case("warn") {
        Some(LevelFilter::WARN)
    } else if text.eq_ignore_ascii_case("info") {
        Some(LevelFilter::INFO)
    } else if text.eq_ignore_ascii_case("debug") {
        Some(LevelFilter::DEBUG)
    } else if text.eq_ignore_ascii_case("trace") {
        Some(LevelFilter::TRACE)
    } else {
        None
    }
}

fn is_valid_target(target: &str) -> bool {
    !target.is_empty()
        && target
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b':'))
}

fn target_matches(prefix: &str, target: &str) -> bool {
    target.starts_with(prefix)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing::Level;

    #[test]
    fn parses_bare_levels_case_insensitively() {
        let info = LogFilter::new("INFO");
        assert!(info.allows("anything", Level::ERROR));
        assert!(info.allows("anything", Level::INFO));
        assert!(!info.allows("anything", Level::DEBUG));
        assert_eq!(info.max_level(), LevelFilter::INFO);

        let off = LogFilter::new("off");
        assert!(!off.allows("denial", Level::ERROR));
        assert_eq!(off.max_level(), LevelFilter::OFF);
    }

    #[test]
    fn matches_target_prefixes_like_env_filter() {
        let filter = LogFilter::new("denial=info,denial_stagecraft=debug,smithay=info");
        assert!(filter.allows("denial", Level::INFO));
        assert!(filter.allows("deniald::kms_pipeline", Level::INFO));
        assert!(!filter.allows("deniald::kms_pipeline", Level::DEBUG));
        assert!(filter.allows("denial_kms::kms_state", Level::INFO));
        assert!(filter.allows("denial_stagecraft::device", Level::DEBUG));
        assert!(!filter.allows("denial_stagecraft::device", Level::TRACE));
        assert!(filter.allows("smithay::backend::drm", Level::INFO));
        assert!(!filter.allows("smithay::backend::drm", Level::DEBUG));
        assert!(filter.allows("unrelated", Level::ERROR));
        assert!(!filter.allows("unrelated", Level::WARN));
    }

    #[test]
    fn longest_prefix_wins_and_later_duplicate_overrides() {
        let filter = LogFilter::new("warn,denial=info,denial::kms=trace,denial=debug");
        assert!(filter.allows("other", Level::WARN));
        assert!(!filter.allows("other", Level::INFO));
        assert!(filter.allows("denial::wayland", Level::DEBUG));
        assert!(!filter.allows("denial::wayland", Level::TRACE));
        assert!(filter.allows("denial::kms::flip", Level::TRACE));
        assert_eq!(filter.max_level(), LevelFilter::TRACE);
    }

    #[test]
    fn bare_target_enables_trace_for_that_target() {
        let filter = LogFilter::new("denial_stagecraft");
        assert!(filter.allows("denial_stagecraft", Level::TRACE));
        assert!(filter.allows("denial_stagecraft::device", Level::TRACE));
        assert!(filter.allows("other", Level::ERROR));
        assert!(!filter.allows("other", Level::WARN));
    }

    #[test]
    fn rejects_empty_and_malformed_directives() {
        assert_eq!(LogFilter::try_parse(""), None);
        assert_eq!(LogFilter::try_parse("   , , "), None);
        assert_eq!(LogFilter::try_parse("denial=bogus"), None);
        assert_eq!(LogFilter::try_parse("denial[span]=debug"), None);
        // `new` falls back cleanly to info on invalid specs.
        assert_eq!(LogFilter::new("denial=bogus").max_level(), LevelFilter::INFO);
    }
}
