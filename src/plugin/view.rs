//! The shared plugin view-model: one Rust description of a plugin that both the
//! web dashboard (serialized over `GET /api/plugins`) and the native TUI
//! render from, so neither re-derives the shape.

use serde::Serialize;

use super::registry::LoadedPlugin;

/// The manager's view of one plugin. Built by [`LoadedPlugin::view`], consumed
/// directly by the TUI and serialized for the web (the `GET /api/plugins`
/// contract the web TypeScript mirrors).
#[derive(Debug, Clone, Serialize)]
pub struct PluginView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// Lucide kebab-case identity icon name, straight from the manifest.
    pub icon: Option<String>,
    /// Resolved URL for the manifest's `icon_asset`, only set when the plugin
    /// has both an on-disk install directory (not a builtin) and an
    /// `icon_asset` path: `GET /api/plugins/{id}/icon` streams it from the
    /// install directory.
    pub icon_asset_url: Option<String>,
    pub enabled: bool,
    /// First-party builtin (compiled in) versus an externally installed plugin.
    pub builtin: bool,
    /// Validation provenance: `builtin`, `featured`, `community`, or `local`.
    pub validation: String,
    /// Install source for an external plugin (`gh:owner/repo` or a path).
    pub source: Option<String>,
    /// Capabilities the plugin's manifest declares.
    pub capabilities: Vec<String>,
    /// UI slots the plugin declares it will render into (#2366). Disclosed
    /// alongside capabilities so a surface can show the user that the plugin
    /// modifies the dashboard, even though a UI contribution needs no grant.
    pub ui_contributions: Vec<UiContributionView>,
    /// Whether the user's grant covers the installed manifest (always true for
    /// builtins).
    pub granted: bool,
    /// Installed but inactive: a community plugin awaiting capability approval.
    pub needs_reapproval: bool,
}

/// A declared UI contribution, flattened for display: the kebab-case slot name
/// and the plugin-chosen entry id.
#[derive(Debug, Clone, Serialize)]
pub struct UiContributionView {
    pub slot: String,
    pub id: String,
}

impl LoadedPlugin {
    /// The view-model for this plugin: the single shape both UIs render from.
    pub fn view(&self) -> PluginView {
        PluginView {
            id: self.id().to_string(),
            name: self.manifest.name.clone(),
            version: self.manifest.version.clone(),
            description: self.manifest.description.clone(),
            icon: self.manifest.icon.clone(),
            icon_asset_url: (self.manifest.icon_asset.is_some() && self.dir.is_some())
                .then(|| format!("/api/plugins/{}/icon", self.id())),
            enabled: self.enabled,
            builtin: self.builtin(),
            validation: self.validation.as_str().to_string(),
            source: self.source.clone(),
            capabilities: self
                .manifest
                .capabilities
                .iter()
                .map(|c| c.as_str().to_string())
                .collect(),
            ui_contributions: self
                .manifest
                .ui
                .iter()
                .map(|u| UiContributionView {
                    slot: u.slot.as_str().to_string(),
                    id: u.id.clone(),
                })
                .collect(),
            granted: self.granted,
            needs_reapproval: self.needs_reapproval(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::registry::ValidationState;
    use super::*;
    use gato_plugin_api::{PluginManifest, TrustLevel};
    use std::path::PathBuf;

    fn plugin(
        manifest: &str,
        trust: TrustLevel,
        dir: Option<PathBuf>,
        granted: bool,
    ) -> LoadedPlugin {
        LoadedPlugin {
            manifest: PluginManifest::from_toml_str(manifest).unwrap(),
            enabled: true,
            trust,
            validation: if matches!(trust, TrustLevel::Builtin) {
                ValidationState::Builtin
            } else {
                ValidationState::Community
            },
            source: dir.as_ref().map(|_| "gh:acme/thing".to_string()),
            dir,
            manifest_hash: "sha256:abc".to_string(),
            granted,
        }
    }

    const WITH_ICON_ASSET: &str = r#"
id = "acme.thing"
name = "Thing"
version = "1.0.0"
api_version = 7
icon = "sparkles"
icon_asset = "assets/icon.png"
capabilities = ["net"]
"#;

    #[test]
    fn icon_asset_url_requires_both_asset_and_install_dir() {
        let installed = plugin(
            WITH_ICON_ASSET,
            TrustLevel::Community,
            Some(PathBuf::from("/tmp/plugins/acme.thing")),
            true,
        );
        let view = installed.view();
        assert_eq!(
            view.icon_asset_url.as_deref(),
            Some("/api/plugins/acme.thing/icon")
        );
        assert_eq!(view.icon.as_deref(), Some("sparkles"));
        assert_eq!(view.capabilities, vec!["net".to_string()]);

        // Same manifest without an on-disk dir (as for a builtin): no URL.
        let no_dir = plugin(WITH_ICON_ASSET, TrustLevel::Builtin, None, true);
        assert!(no_dir.view().icon_asset_url.is_none());

        // An install dir but no icon_asset: no URL.
        let no_asset = plugin(
            "id = \"acme.plain\"\nname = \"Plain\"\nversion = \"0.1.0\"\napi_version = 2\n",
            TrustLevel::Community,
            Some(PathBuf::from("/tmp/plugins/acme.plain")),
            true,
        );
        assert!(no_asset.view().icon_asset_url.is_none());
    }

    #[test]
    fn needs_reapproval_maps_from_trust_and_grant() {
        let ungranted = plugin(
            WITH_ICON_ASSET,
            TrustLevel::Community,
            Some(PathBuf::from("/tmp/p")),
            false,
        );
        let view = ungranted.view();
        assert!(view.needs_reapproval);
        assert!(!view.granted);
        assert!(!view.builtin);
        assert_eq!(view.validation, "community");

        let granted = plugin(
            WITH_ICON_ASSET,
            TrustLevel::Community,
            Some(PathBuf::from("/tmp/p")),
            true,
        );
        assert!(!granted.view().needs_reapproval);

        // A builtin never needs reapproval, even if `granted` were false.
        let builtin = plugin(WITH_ICON_ASSET, TrustLevel::Builtin, None, false);
        let view = builtin.view();
        assert!(view.builtin);
        assert!(!view.needs_reapproval);
        assert_eq!(view.validation, "builtin");
    }
}
