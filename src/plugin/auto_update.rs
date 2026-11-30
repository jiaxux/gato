//! Opt-in clean-only plugin auto-update sweep at startup.
//!
//! Gated on `updates.auto_update_plugins` (off by default). When on, the TUI and
//! `aoe serve` spawn [`spawn_if_enabled`] at startup; it checks installed
//! external plugins for updates and applies only the ones that need no new
//! consent. Anything that changes capabilities, build steps, or UI slots is
//! skipped and left for a manual `aoe plugin update`, so a background sweep never
//! grants new capabilities or runs a changed build step unattended, and never
//! deactivates a working plugin.
//!
//! ponytail: no cross-process lock around the sweep; it runs once at startup and
//! the pre-existing install/update path is itself unguarded. Add an on-disk
//! plugin-op lock if concurrent CLI/daemon mutation becomes a real problem.

use std::sync::Arc;

use crate::session::Config;

use super::{install, update_check};

/// Surfaces a consent-needed auto-update skip in-product. Kept abstract so this
/// module (which compiles in TUI-only builds) never references the serve-gated
/// plugin host. The `aoe serve` daemon implements it on `PluginHost`.
pub trait UpdateNotifier: Send + Sync {
    fn needs_approval(&self, plugin_id: &str, reason: &str);
}

#[cfg(feature = "serve")]
impl UpdateNotifier for super::host::PluginHost {
    fn needs_approval(&self, plugin_id: &str, reason: &str) {
        self.notify_host(
            plugin_id,
            super::ui_state::Tone::Warn,
            format!("Update for {plugin_id} needs approval"),
            Some(reason.to_string()),
        );
    }
}

/// What a sweep did, for logging and tests.
#[derive(Debug, Default)]
pub struct SweepSummary {
    pub applied: Vec<String>,
    pub skipped: Vec<(String, String)>,
    pub errors: Vec<(String, String)>,
}

/// Check outdated external plugins and apply only the clean updates. Logs each
/// outcome. Safe to call regardless of the setting; callers gate on it via
/// [`spawn_if_enabled`].
///
/// When a `notifier` is present (the `aoe serve` daemon), an update skipped
/// because it needs fresh consent also surfaces a notification so the dashboard
/// shows it in-product instead of only logging a CLI instruction, unless the
/// user already dismissed that exact version.
pub async fn sweep(notifier: Option<&Arc<dyn UpdateNotifier>>) -> SweepSummary {
    let mut summary = SweepSummary::default();
    for status in update_check::outdated().await {
        if let Some(error) = &status.error {
            tracing::warn!(
                target: "plugin.auto_update",
                plugin = %status.id,
                %error,
                "could not check plugin for updates",
            );
            summary.errors.push((status.id.clone(), error.clone()));
            continue;
        }
        if !status.needs_update {
            continue;
        }
        let outcome = install::update_clean(&status.id).await;
        record_outcome(
            &mut summary,
            notifier,
            status.id,
            outcome,
            already_dismissed,
        );
    }
    summary
}

/// Fold one `update_clean` result into the sweep summary, notifying a
/// consent-needed skip unless the user already dismissed that exact version.
/// Split out of [`sweep`] so the per-plugin decision is testable without the
/// network-bound update check.
fn record_outcome(
    summary: &mut SweepSummary,
    notifier: Option<&Arc<dyn UpdateNotifier>>,
    status_id: String,
    outcome: anyhow::Result<install::UpdateOutcome>,
    dismissed: impl Fn(&str, &str) -> bool,
) {
    match outcome {
        Ok(install::UpdateOutcome::Applied(report)) => {
            tracing::info!(
                target: "plugin.auto_update",
                plugin = %report.id,
                version = %report.version,
                "auto-updated plugin",
            );
            summary.applied.push(report.id);
        }
        Ok(install::UpdateOutcome::Skipped {
            id,
            reason,
            fingerprint,
        }) => {
            tracing::info!(
                target: "plugin.auto_update",
                plugin = %id,
                %reason,
                "skipped plugin auto-update; run `aoe plugin update` to review",
            );
            if let Some(notifier) = notifier {
                if !dismissed(&id, &fingerprint) {
                    notifier.needs_approval(&id, &reason);
                }
            }
            summary.skipped.push((id, reason));
        }
        Err(e) => {
            let error = format!("{e:#}");
            tracing::warn!(
                target: "plugin.auto_update",
                plugin = %status_id,
                %error,
                "plugin auto-update failed",
            );
            summary.errors.push((status_id, error));
        }
    }
}

/// Whether the user already dismissed in-app the exact version a sweep skipped,
/// so the sweep does not re-notify on every daemon restart.
fn already_dismissed(id: &str, fingerprint: &str) -> bool {
    Config::load()
        .ok()
        .and_then(|c| c.plugins.get(id).and_then(|p| p.dismissed_update.clone()))
        .as_deref()
        == Some(fingerprint)
}

/// Spawn the sweep in the background when the setting opts in. Non-blocking so
/// startup is never delayed by network or git; the registry is reloaded inside
/// `install::update_clean` as each update lands. `notifier` is the running
/// plugin host (`aoe serve`), used to surface consent-needed skips as
/// notifications; `None` in TUI-only contexts, where there is no ring.
pub fn spawn_if_enabled(config: &Config, notifier: Option<Arc<dyn UpdateNotifier>>) {
    if !config.updates.auto_update_plugins {
        return;
    }
    tokio::spawn(async move {
        let summary = sweep(notifier.as_ref()).await;
        tracing::info!(
            target: "plugin.auto_update",
            applied = summary.applied.len(),
            skipped = summary.skipped.len(),
            errors = summary.errors.len(),
            "plugin auto-update sweep complete",
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct RecordingNotifier {
        calls: Mutex<Vec<(String, String)>>,
    }

    impl UpdateNotifier for RecordingNotifier {
        fn needs_approval(&self, plugin_id: &str, reason: &str) {
            self.calls
                .lock()
                .unwrap()
                .push((plugin_id.to_string(), reason.to_string()));
        }
    }

    fn applied(id: &str) -> install::UpdateOutcome {
        install::UpdateOutcome::Applied(install::InstallReport {
            id: id.to_string(),
            version: "2.0.0".to_string(),
            capabilities: vec![],
            granted: true,
            validation: super::super::registry::ValidationState::Community,
        })
    }

    fn skipped(id: &str, fingerprint: &str) -> install::UpdateOutcome {
        install::UpdateOutcome::Skipped {
            id: id.to_string(),
            reason: "capabilities changed".to_string(),
            fingerprint: fingerprint.to_string(),
        }
    }

    #[test]
    fn clean_update_is_recorded_as_applied() {
        let mut summary = SweepSummary::default();
        record_outcome(
            &mut summary,
            None,
            "acme.a".into(),
            Ok(applied("acme.a")),
            |_, _| false,
        );
        assert_eq!(summary.applied, vec!["acme.a".to_string()]);
        assert!(summary.skipped.is_empty() && summary.errors.is_empty());
    }

    #[test]
    fn consent_skip_notifies_unless_dismissed() {
        let recorder = Arc::new(RecordingNotifier::default());
        let notifier: Arc<dyn UpdateNotifier> = recorder.clone();
        let mut summary = SweepSummary::default();

        record_outcome(
            &mut summary,
            Some(&notifier),
            "acme.a".into(),
            Ok(skipped("acme.a", "fp-new")),
            |_, fp| fp == "fp-dismissed",
        );
        record_outcome(
            &mut summary,
            Some(&notifier),
            "acme.b".into(),
            Ok(skipped("acme.b", "fp-dismissed")),
            |_, fp| fp == "fp-dismissed",
        );

        let calls = recorder.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            vec![("acme.a".to_string(), "capabilities changed".to_string())],
            "only the non-dismissed version notifies"
        );
        assert_eq!(summary.skipped.len(), 2, "both skips are still recorded");
    }

    #[test]
    fn consent_skip_without_notifier_is_only_recorded() {
        let mut summary = SweepSummary::default();
        record_outcome(
            &mut summary,
            None,
            "acme.a".into(),
            Ok(skipped("acme.a", "fp")),
            |_, _| panic!("no notifier, so dismissal is never consulted"),
        );
        assert_eq!(summary.skipped.len(), 1);
    }

    #[test]
    fn per_plugin_errors_are_isolated() {
        let mut summary = SweepSummary::default();
        record_outcome(
            &mut summary,
            None,
            "acme.bad".into(),
            Err(anyhow::anyhow!("network down")),
            |_, _| false,
        );
        record_outcome(
            &mut summary,
            None,
            "acme.good".into(),
            Ok(applied("acme.good")),
            |_, _| false,
        );
        assert_eq!(
            summary.errors,
            vec![("acme.bad".to_string(), "network down".to_string())]
        );
        assert_eq!(summary.applied, vec!["acme.good".to_string()]);
    }
}
