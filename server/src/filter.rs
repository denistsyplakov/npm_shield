//! The single rule that decides whether a version is visible.

use chrono::{DateTime, TimeDelta, Utc};

use crate::db::Settings;

/// Weekly downloads of a package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Downloads {
    /// The downloads filter is off.
    NotChecked,
    Known(u64),
    /// The downloads API is unavailable and there is no stored value.
    Unavailable,
}

/// Whether a version is visible without an approval. An unknown publication date never passes.
pub fn passes_filters(
    published_at: Option<DateTime<Utc>>,
    downloads: Downloads,
    settings: &Settings,
    now: DateTime<Utc>,
) -> bool {
    let min_age = TimeDelta::days(settings.min_age_days.into());
    let old_enough = published_at.is_some_and(|at| now - at > min_age);
    let popular_enough = !settings.downloads_filter_enabled
        || match downloads {
            Downloads::NotChecked => true,
            Downloads::Known(count) => count >= settings.min_downloads,
            Downloads::Unavailable => false,
        };
    old_enough && popular_enough
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(downloads_filter_enabled: bool) -> Settings {
        Settings {
            min_age_days: 14,
            cache_limit_gb: 200,
            downloads_filter_enabled,
            min_downloads: 100,
        }
    }

    fn now() -> DateTime<Utc> {
        "2026-03-20T12:00:00Z".parse().unwrap()
    }

    #[test]
    fn age_must_be_strictly_greater_than_the_limit() {
        let passes = |age| {
            let published_at = Some(now() - age);
            passes_filters(published_at, Downloads::NotChecked, &settings(false), now())
        };
        let limit = TimeDelta::days(14);
        assert!(passes(limit + TimeDelta::milliseconds(1)));
        assert!(!passes(limit));
        assert!(!passes(limit - TimeDelta::milliseconds(1)));
        assert!(!passes(TimeDelta::days(-1)));
    }

    #[test]
    fn zero_days_shows_every_published_version() {
        let settings = Settings {
            min_age_days: 0,
            ..settings(false)
        };
        let published_at = Some(now() - TimeDelta::seconds(1));
        assert!(passes_filters(
            published_at,
            Downloads::NotChecked,
            &settings,
            now()
        ));
    }

    #[test]
    fn unknown_publication_date_is_hidden() {
        for min_age_days in [0, 14] {
            let settings = Settings {
                min_age_days,
                ..settings(false)
            };
            assert!(!passes_filters(
                None,
                Downloads::NotChecked,
                &settings,
                now()
            ));
        }
    }

    #[test]
    fn downloads_matter_only_when_the_filter_is_on() {
        let passes = |downloads, enabled| {
            let published_at = Some(now() - TimeDelta::days(30));
            passes_filters(published_at, downloads, &settings(enabled), now())
        };
        assert!(passes(Downloads::Known(100), true));
        assert!(!passes(Downloads::Known(99), true));
        assert!(!passes(Downloads::Unavailable, true));

        assert!(passes(Downloads::NotChecked, false));
        assert!(passes(Downloads::Known(0), false));
        assert!(passes(Downloads::Unavailable, false));
    }

    #[test]
    fn downloads_do_not_override_the_age() {
        let published_at = Some(now() - TimeDelta::days(1));
        assert!(!passes_filters(
            published_at,
            Downloads::Known(1_000_000),
            &settings(true),
            now()
        ));
    }
}
