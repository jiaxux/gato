//! Small crate-internal utilities shared across modules.

use std::fs::{self, OpenOptions};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use fs2::FileExt;

/// Current Unix time in whole seconds, saturating to 0 if the clock is before
/// the epoch (which should never happen on a sane system).
pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whole milliseconds between `t` and the Unix epoch, saturating to 0 if `t`
/// predates the epoch.
pub(crate) fn system_time_to_ms(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// Current Unix time in whole milliseconds. Wall-clock (not a per-process
/// monotonic), so values are comparable across processes; saturating to 0 if
/// the clock is before the epoch.
pub(crate) fn now_ms() -> u64 {
    system_time_to_ms(SystemTime::now())
}

/// Acquire an exclusive advisory `flock` on `lock_path`, creating it if absent.
/// Lock is released automatically when the returned `File` is dropped.
pub(crate) fn exclusive_lock(lock_path: &Path) -> Result<fs::File> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_path)?;
    file.lock_exclusive()?;
    Ok(file)
}

/// Validate a canonical lowercase hyphenated UUID identifier. Enforcing
/// lowercase avoids APFS/case-insensitive filename stem collisions.
pub(crate) fn validate_uuid_id(id: &str, kind: &str) -> Result<()> {
    let parsed = uuid::Uuid::parse_str(id).with_context(|| format!("invalid {kind} id {id}"))?;
    if parsed.to_string() != id {
        bail!("{kind} id is not canonical");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn system_time_to_ms_at_epoch_is_zero() {
        assert_eq!(system_time_to_ms(UNIX_EPOCH), 0);
    }

    #[test]
    fn system_time_to_ms_converts_offset() {
        let t = UNIX_EPOCH + Duration::from_millis(1_500);
        assert_eq!(system_time_to_ms(t), 1_500);
    }

    #[test]
    fn pre_epoch_saturates_to_zero() {
        let before = UNIX_EPOCH - Duration::from_secs(1);
        assert_eq!(system_time_to_ms(before), 0);
    }

    #[test]
    fn now_ms_matches_seconds_at_same_instant() {
        let t = SystemTime::now();
        let ms = system_time_to_ms(t);
        let secs = t
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        assert_eq!(ms / 1_000, secs);
    }

    #[test]
    fn now_helpers_are_post_epoch() {
        assert!(now_secs() > 0);
        assert!(now_ms() > 0);
    }

    #[test]
    fn validate_uuid_id_enforces_canonical_lowercase() {
        let valid = "550e8400-e29b-41d4-a716-446655440000";
        assert!(validate_uuid_id(valid, "campaign").is_ok());
        assert!(validate_uuid_id(&valid.to_uppercase(), "campaign").is_err());
        assert!(validate_uuid_id("550e8400e29b41d4a716446655440000", "campaign").is_err());
        assert!(validate_uuid_id("not-a-uuid", "campaign").is_err());
    }
}
