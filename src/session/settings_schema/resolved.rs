//! Settings resolution with provenance (#2094).
//!
//! A setting's effective value can come from more than one layer.
//!
//! For a **core** key at Tier 0 the effective value is the user's value (when it
//! differs from the baseline default), else the core schema default. A plugin's
//! `setting_defaults` override of a core key is surfaced as a *candidate* so it
//! is observable, but it does NOT win: nothing applies it during real `Config`
//! load or merge yet, so the running app uses the user value or the struct
//! default. The runtime host applies these overrides for real (#2095); until
//! then a `plugin_default` candidate is "declared, not yet in effect".
//!
//! For a **plugin's own** setting the effective value is the stored value, else
//! the plugin's manifest default.
//!
//! [`resolve`] returns the winning value, its [`SettingSource`], and every
//! candidate that was considered, so `aoe settings explain` and
//! `GET /api/settings/resolved` can show exactly why a value is what it is.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use super::registry::schema_ref;
use super::{plugin_section_id, section_plugin_id};

/// Where a resolved value came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SettingSource {
    /// The user's stored value (a core field changed from its default, or a
    /// stored plugin setting value).
    User,
    /// A plugin's `setting_defaults` override of a core setting. At Tier 0 this
    /// only ever appears as a candidate, never as the winning source: it is
    /// declared but not yet applied at runtime (the runtime host applies it,
    /// #2095).
    PluginDefault { plugin: String },
    /// The owning plugin's manifest default for one of its own settings.
    ManifestDefault { plugin: String },
    /// The core schema (struct) default.
    SchemaDefault,
}

/// One layer that contributed a candidate value, in precedence order.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Candidate {
    pub source: SettingSource,
    pub value: Value,
}

/// A setting's resolved value plus the full provenance chain.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResolvedSetting {
    /// Canonical key: `section.field` for core, `plugin:<id>.<key>` for plugin.
    pub key: String,
    pub value: Value,
    pub source: SettingSource,
    /// Every candidate considered, highest precedence first. The first entry
    /// equals `source`/`value`.
    pub candidates: Vec<Candidate>,
}

/// Split a canonical key into `(section, field)`. The field is the last dotted
/// segment; the section is everything before it (so `plugin:acme.kit.retries`
/// splits into `plugin:acme.kit` + `retries`, and `acp.default_agent` into
/// `acp` + `default_agent`).
fn split_key(key: &str) -> Option<(&str, &str)> {
    key.rsplit_once('.')
}

/// Resolve one setting by canonical key against the live config and the active
/// plugin set. `None` if the key is not a known setting.
pub fn resolve(key: &str) -> Option<ResolvedSetting> {
    let (section, field) = split_key(key)?;
    let reg = crate::plugin::registry();
    let cfg = serde_json::to_value(crate::session::Config::load_or_warn()).ok()?;

    if let Some(plugin_id) = section_plugin_id(section) {
        let plugin = reg.active().find(|p| p.id() == plugin_id)?;
        let setting = plugin.manifest.settings.iter().find(|s| s.key == field)?;
        let manifest_default = setting
            .default
            .as_ref()
            .and_then(|tv| serde_json::to_value(tv).ok());
        return Some(resolve_plugin_own_inner(
            key,
            plugin_id,
            field,
            &cfg,
            manifest_default,
        ));
    }

    if !schema_ref()
        .iter()
        .any(|d| d.section == section && d.field == field)
    {
        return None;
    }

    let default_cfg = serde_json::to_value(crate::session::Config::default()).ok()?;
    let plugin_defaults: Vec<(&str, &BTreeMap<String, toml::Value>)> = reg
        .active()
        .map(|p| (p.id(), &p.manifest.setting_defaults))
        .collect();
    Some(resolve_core_inner(
        key,
        section,
        field,
        &cfg,
        &default_cfg,
        &plugin_defaults,
    ))
}

/// Resolve every known setting (core plus active-plugin). Used by
/// `GET /api/settings/resolved`. Loads the config, schema, and active plugin
/// list once for the whole set rather than per field.
pub fn resolve_all() -> Vec<ResolvedSetting> {
    let cfg = serde_json::to_value(crate::session::Config::load_or_warn()).unwrap_or(Value::Null);
    let default_cfg =
        serde_json::to_value(crate::session::Config::default()).unwrap_or(Value::Null);
    let reg = crate::plugin::registry();
    let active_plugins: Vec<_> = reg.active().collect();
    let plugin_defaults: Vec<(&str, &BTreeMap<String, toml::Value>)> = active_plugins
        .iter()
        .map(|p| (p.id(), &p.manifest.setting_defaults))
        .collect();

    let core = schema_ref();
    let plugin_field_count: usize = active_plugins
        .iter()
        .map(|p| p.manifest.settings.len())
        .sum();
    let mut out = Vec::with_capacity(core.len() + plugin_field_count);

    for d in core {
        let key = format!("{}.{}", d.section, d.field);
        out.push(resolve_core_inner(
            &key,
            &d.section,
            &d.field,
            &cfg,
            &default_cfg,
            &plugin_defaults,
        ));
    }

    for p in active_plugins {
        let section = plugin_section_id(p.id());
        for s in &p.manifest.settings {
            let key = format!("{section}.{}", s.key);
            let manifest_default = s
                .default
                .as_ref()
                .and_then(|tv| serde_json::to_value(tv).ok());
            out.push(resolve_plugin_own_inner(
                &key,
                p.id(),
                &s.key,
                &cfg,
                manifest_default,
            ));
        }
    }

    out
}

fn resolve_core_inner(
    key: &str,
    section: &str,
    field: &str,
    cfg: &Value,
    default_cfg: &Value,
    plugin_defaults: &[(&str, &BTreeMap<String, toml::Value>)],
) -> ResolvedSetting {
    let schema_default = default_cfg
        .get(section)
        .and_then(|s| s.get(field))
        .cloned()
        .unwrap_or(Value::Null);
    let stored = cfg.get(section).and_then(|s| s.get(field)).cloned();

    // A user value is one that differs from the baseline default.
    let user = stored.filter(|v| *v != schema_default);

    let mut candidates = Vec::new();
    if let Some(v) = &user {
        candidates.push(Candidate {
            source: SettingSource::User,
            value: v.clone(),
        });
    }

    // Plugin overrides, in active-plugin order (builtins first). At Tier 0 these
    // are recorded as candidates so they are observable, but they do NOT win:
    // nothing applies a plugin's core-default override during real Config load
    // or merge yet, so the running app uses the user value or the struct
    // default. The runtime host applies these for real (#2095). Reporting one
    // as the effective value here would misrepresent what every core consumer
    // actually reads.
    for (plugin_id, defaults) in plugin_defaults {
        if let Some(tv) = defaults.get(key) {
            if let Ok(v) = serde_json::to_value(tv) {
                candidates.push(Candidate {
                    source: SettingSource::PluginDefault {
                        plugin: (*plugin_id).to_string(),
                    },
                    value: v,
                });
            }
        }
    }

    candidates.push(Candidate {
        source: SettingSource::SchemaDefault,
        value: schema_default.clone(),
    });

    // The effective value is what the app actually uses today: the user value,
    // else the struct default. Plugin core-default overrides stay in
    // `candidates` only.
    let (source, value) = match user {
        Some(v) => (SettingSource::User, v),
        None => (SettingSource::SchemaDefault, schema_default),
    };
    ResolvedSetting {
        key: key.to_string(),
        value,
        source,
        candidates,
    }
}

fn resolve_plugin_own_inner(
    key: &str,
    plugin_id: &str,
    field: &str,
    cfg: &Value,
    manifest_default: Option<Value>,
) -> ResolvedSetting {
    let mut candidates = Vec::new();

    if let Some(v) = super::plugin_storage_value(cfg, plugin_id, field) {
        candidates.push(Candidate {
            source: SettingSource::User,
            value: v.clone(),
        });
    }

    if let Some(v) = manifest_default {
        candidates.push(Candidate {
            source: SettingSource::ManifestDefault {
                plugin: plugin_id.to_string(),
            },
            value: v,
        });
    }

    if candidates.is_empty() {
        candidates.push(Candidate {
            source: SettingSource::ManifestDefault {
                plugin: plugin_id.to_string(),
            },
            value: Value::Null,
        });
    }

    finish(key, candidates)
}

fn finish(key: &str, candidates: Vec<Candidate>) -> ResolvedSetting {
    let winner = candidates.first().cloned().unwrap_or(Candidate {
        source: SettingSource::SchemaDefault,
        value: Value::Null,
    });
    ResolvedSetting {
        key: key.to_string(),
        value: winner.value,
        source: winner.source,
        candidates,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::test_support::isolate_app_dir;
    use serde_json::json;
    use serial_test::serial;

    #[test]
    fn split_key_takes_last_segment() {
        assert_eq!(
            split_key("acp.default_agent"),
            Some(("acp", "default_agent"))
        );
        assert_eq!(
            split_key("plugin:acme.kit.retries"),
            Some(("plugin:acme.kit", "retries"))
        );
        assert_eq!(split_key("nodot"), None);
    }

    #[test]
    #[serial]
    fn unknown_key_resolves_to_none() {
        let _guard = isolate_app_dir();
        assert!(resolve("acp.totally_made_up").is_none());
        assert!(resolve("nodot").is_none());
        assert!(resolve("plugin:nonexistent.kit.retries").is_none());
    }

    #[test]
    #[serial]
    fn core_field_falls_back_to_schema_default() {
        let _guard = isolate_app_dir();
        // With no user override and no plugin setting_defaults, a core field
        // resolves to its schema default.
        let r = resolve("acp.default_agent").expect("known core key");
        assert_eq!(r.source, SettingSource::SchemaDefault);
        assert_eq!(
            r.candidates.last().unwrap().source,
            SettingSource::SchemaDefault
        );
    }

    #[test]
    #[serial]
    fn resolve_all_covers_every_core_field_and_reflects_user_override() {
        let _guard = isolate_app_dir();
        crate::session::update_config(|cfg| {
            cfg.acp.default_agent = "codex".to_string();
        })
        .unwrap();

        let all = resolve_all();
        assert!(all.len() >= schema_ref().len());
        let entry = all
            .iter()
            .find(|r| r.key == "acp.default_agent")
            .expect("acp.default_agent present in resolve_all");
        assert_eq!(entry.source, SettingSource::User);
        assert_eq!(entry.value, json!("codex"));
        assert_eq!(entry.candidates[0].source, SettingSource::User);
        assert_eq!(
            entry.candidates.last().unwrap().source,
            SettingSource::SchemaDefault
        );
    }

    #[test]
    fn core_resolution_orders_user_then_plugin_defaults_then_schema_default() {
        let default_cfg = json!({ "acp": { "default_agent": "claude" } });
        let p1_defaults = BTreeMap::from([(
            "acp.default_agent".to_string(),
            toml::Value::String("gemini".to_string()),
        )]);
        let p2_defaults = BTreeMap::from([(
            "acp.default_agent".to_string(),
            toml::Value::String("codex".to_string()),
        )]);
        let plugins: Vec<(&str, &BTreeMap<String, toml::Value>)> =
            vec![("builtin.one", &p1_defaults), ("ext.two", &p2_defaults)];

        // Without user change, schema default still wins at Tier 0 while plugin
        // defaults appear as candidates in active-plugin order.
        let without_user = resolve_core_inner(
            "acp.default_agent",
            "acp",
            "default_agent",
            &default_cfg,
            &default_cfg,
            &plugins,
        );
        assert_eq!(without_user.source, SettingSource::SchemaDefault);
        assert_eq!(without_user.value, json!("claude"));
        assert_eq!(
            without_user
                .candidates
                .iter()
                .map(|c| &c.source)
                .collect::<Vec<_>>(),
            vec![
                &SettingSource::PluginDefault {
                    plugin: "builtin.one".into()
                },
                &SettingSource::PluginDefault {
                    plugin: "ext.two".into()
                },
                &SettingSource::SchemaDefault,
            ]
        );

        // With user change, User is first and wins, followed by plugin defaults, then SchemaDefault.
        let user_cfg = json!({ "acp": { "default_agent": "opencode" } });
        let with_user = resolve_core_inner(
            "acp.default_agent",
            "acp",
            "default_agent",
            &user_cfg,
            &default_cfg,
            &plugins,
        );
        assert_eq!(with_user.source, SettingSource::User);
        assert_eq!(with_user.value, json!("opencode"));
        assert_eq!(with_user.candidates.len(), 4);
        assert_eq!(with_user.candidates[0].source, SettingSource::User);
        assert_eq!(
            with_user.candidates[1].source,
            SettingSource::PluginDefault {
                plugin: "builtin.one".into()
            }
        );
        assert_eq!(
            with_user.candidates[2].source,
            SettingSource::PluginDefault {
                plugin: "ext.two".into()
            }
        );
        assert_eq!(with_user.candidates[3].source, SettingSource::SchemaDefault);
    }

    #[test]
    fn resolve_plugin_own_prefers_user_then_manifest_default_then_null() {
        let cfg_with_user = json!({
            "plugins": {
                "acme.kit": {
                    "settings": { "retries": 9 }
                }
            }
        });
        let r = resolve_plugin_own_inner(
            "plugin:acme.kit.retries",
            "acme.kit",
            "retries",
            &cfg_with_user,
            Some(json!(3)),
        );
        assert_eq!(r.source, SettingSource::User);
        assert_eq!(r.value, json!(9));
        assert_eq!(r.candidates.len(), 2);
        assert_eq!(
            r.candidates[1],
            Candidate {
                source: SettingSource::ManifestDefault {
                    plugin: "acme.kit".into()
                },
                value: json!(3),
            }
        );

        let empty_cfg = json!({});
        let fallback = resolve_plugin_own_inner(
            "plugin:acme.kit.retries",
            "acme.kit",
            "retries",
            &empty_cfg,
            Some(json!(3)),
        );
        assert_eq!(
            fallback.source,
            SettingSource::ManifestDefault {
                plugin: "acme.kit".into()
            }
        );
        assert_eq!(fallback.value, json!(3));

        let no_default =
            resolve_plugin_own_inner("plugin:acme.kit.note", "acme.kit", "note", &empty_cfg, None);
        assert_eq!(
            no_default.source,
            SettingSource::ManifestDefault {
                plugin: "acme.kit".into()
            }
        );
        assert_eq!(no_default.value, Value::Null);
    }
}
