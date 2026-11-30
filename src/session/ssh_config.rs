//! `~/.ssh/config` host parser and recent-host autocomplete discovery.
//!
//! Designed to be fast, side-effect free, and resilient when `~/.ssh/config`
//! does not exist or is unreadable (e.g., restricted environments): discovery
//! always degrades gracefully to an empty list rather than failing UI dialogs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Maximum `Include` recursion depth to guard against cyclic SSH config files.
const MAX_INCLUDE_DEPTH: usize = 4;

/// A candidate SSH host discovered from `~/.ssh/config` or recent history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHostEntry {
    /// Host alias (from `Host <alias>`) or raw recent destination string.
    pub alias: String,
    /// Optional resolved `HostName` from `~/.ssh/config`.
    pub hostname: Option<String>,
    /// Optional `User` from `~/.ssh/config`.
    pub user: Option<String>,
    /// Optional `Port` from `~/.ssh/config`.
    pub port: Option<u16>,
    /// True when this host appeared in the user's recently used SSH sessions.
    pub recent: bool,
}

impl SshHostEntry {
    /// Compact label for fuzzy host pickers, e.g.
    /// `"gpu-box  (ubuntu@10.0.0.5)"` or `"devbox"`.
    pub fn picker_label(&self) -> String {
        let mut detail = String::new();
        if let Some(ref user) = self.user {
            detail.push_str(user);
            detail.push('@');
        }
        if let Some(ref hostname) = self.hostname {
            if hostname != &self.alias || !detail.is_empty() {
                detail.push_str(hostname);
            }
        } else if !detail.is_empty() {
            detail.push_str(&self.alias);
        }
        if let Some(port) = self.port {
            if port != 22 {
                detail.push_str(&format!(":{port}"));
            }
        }

        if detail.is_empty() {
            self.alias.clone()
        } else {
            format!("{}  ({})", self.alias, detail)
        }
    }
}

/// Strip inline `#` comments outside double quotes and trim whitespace.
fn strip_ssh_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return line[..idx].trim(),
            _ => {}
        }
    }
    line.trim()
}

/// Split an SSH config line into `(keyword_lowercase, value_rest)`.
///
/// OpenSSH accepts both whitespace separation (`Host foo`) and `=` separation
/// (`Host=foo`, `Host = foo`).
fn split_ssh_directive(line: &str) -> Option<(String, &str)> {
    let trimmed = strip_ssh_comment(line);
    if trimmed.is_empty() {
        return None;
    }
    let sep_pos = trimmed.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = trimmed[..sep_pos].trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    let rest = trimmed[sep_pos..].trim_start();
    let rest = rest.strip_prefix('=').unwrap_or(rest).trim();
    if rest.is_empty() {
        return None;
    }
    Some((key, rest))
}

/// True when a `Host` pattern is a concrete host alias (not a wildcard `*`/`?`
/// or negation `!`).
fn is_concrete_host_pattern(pattern: &str) -> bool {
    let p = pattern.trim_matches('"');
    !p.is_empty()
        && !p.starts_with('!')
        && !p.starts_with('-')
        && !p.contains('*')
        && !p.contains('?')
}

/// Parse concrete `Host` entries from an SSH config string without following
/// `Include` directives. Pure and side-effect free.
pub fn parse_ssh_config_str(content: &str) -> Vec<SshHostEntry> {
    let mut entries: Vec<SshHostEntry> = Vec::new();
    let mut active_indices: Vec<usize> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for raw_line in content.lines() {
        let Some((key, value)) = split_ssh_directive(raw_line) else {
            continue;
        };

        match key.as_str() {
            "host" => {
                active_indices.clear();
                for token in value.split_whitespace() {
                    let alias = token.trim_matches('"');
                    if !is_concrete_host_pattern(alias) {
                        continue;
                    }
                    let lower = alias.to_ascii_lowercase();
                    if seen.insert(lower) {
                        let idx = entries.len();
                        entries.push(SshHostEntry {
                            alias: alias.to_string(),
                            hostname: None,
                            user: None,
                            port: None,
                            recent: false,
                        });
                        active_indices.push(idx);
                    } else if let Some(idx) = entries
                        .iter()
                        .position(|e| e.alias.eq_ignore_ascii_case(alias))
                    {
                        active_indices.push(idx);
                    }
                }
            }
            "match" => {
                // `Match` starts a conditional block; stop attributing keys to
                // the preceding `Host` stanza.
                active_indices.clear();
            }
            "hostname" => {
                let val = value.trim_matches('"').to_string();
                if !val.is_empty() {
                    for &idx in &active_indices {
                        if entries[idx].hostname.is_none() {
                            entries[idx].hostname = Some(val.clone());
                        }
                    }
                }
            }
            "user" => {
                let val = value.trim_matches('"').to_string();
                if !val.is_empty() {
                    for &idx in &active_indices {
                        if entries[idx].user.is_none() {
                            entries[idx].user = Some(val.clone());
                        }
                    }
                }
            }
            "port" => {
                if let Ok(port) = value.trim_matches('"').parse::<u16>() {
                    if port > 0 {
                        for &idx in &active_indices {
                            if entries[idx].port.is_none() {
                                entries[idx].port = Some(port);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    entries
}

/// Resolve an `Include` pattern relative to the directory containing the
/// current SSH config file (matching OpenSSH semantics: relative paths resolve
/// under `~/.ssh` / config parent dir, leading `~/` expands to `$HOME`).
fn resolve_include_patterns(raw_value: &str, base_dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let tokens = shell_words::split(raw_value)
        .unwrap_or_else(|_| raw_value.split_whitespace().map(str::to_string).collect());

    for token in tokens {
        let expanded = if let Some(rest) = token.strip_prefix("~/") {
            match dirs::home_dir() {
                Some(home) => home.join(rest),
                None => continue,
            }
        } else {
            let p = PathBuf::from(&token);
            if p.is_absolute() {
                p
            } else {
                base_dir.join(p)
            }
        };

        let pattern_str = expanded.to_string_lossy();
        match glob::glob(&pattern_str) {
            Ok(paths) => {
                let mut matched: Vec<PathBuf> = paths.flatten().filter(|p| p.is_file()).collect();
                matched.sort();
                out.extend(matched);
            }
            Err(_) => {
                if expanded.is_file() {
                    out.push(expanded);
                }
            }
        }
    }
    out
}

/// Parse an SSH config file on disk, following `Include` directives up to
/// [`MAX_INCLUDE_DEPTH`] levels deep. Missing or unreadable files return an
/// empty list without erroring.
pub fn parse_ssh_config_file(path: &Path) -> Vec<SshHostEntry> {
    let mut visited = HashSet::new();
    let mut entries = Vec::new();
    let mut seen_aliases = HashSet::new();
    parse_ssh_config_recursive(path, 0, &mut visited, &mut entries, &mut seen_aliases);
    entries
}

fn parse_ssh_config_recursive(
    path: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<SshHostEntry>,
    seen_aliases: &mut HashSet<String>,
) {
    if depth > MAX_INCLUDE_DEPTH {
        return;
    }
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical) {
        return;
    }
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };

    let base_dir = path.parent().unwrap_or_else(|| Path::new("."));

    // Collect top-level entries from this file, merging into `out` while
    // expanding `Include` directives in document order.
    let mut chunk = String::new();
    let flush_chunk =
        |chunk: &mut String, out: &mut Vec<SshHostEntry>, seen_aliases: &mut HashSet<String>| {
            if chunk.is_empty() {
                return;
            }
            for entry in parse_ssh_config_str(chunk) {
                let key = entry.alias.to_ascii_lowercase();
                if seen_aliases.insert(key) {
                    out.push(entry);
                } else if let Some(existing) = out
                    .iter_mut()
                    .find(|e| e.alias.eq_ignore_ascii_case(&entry.alias))
                {
                    if existing.hostname.is_none() {
                        existing.hostname = entry.hostname;
                    }
                    if existing.user.is_none() {
                        existing.user = entry.user;
                    }
                    if existing.port.is_none() {
                        existing.port = entry.port;
                    }
                }
            }
            chunk.clear();
        };

    let mut active_host_header: Option<String> = None;
    for raw_line in content.lines() {
        if let Some((key, value)) = split_ssh_directive(raw_line) {
            match key.as_str() {
                "host" | "match" => {
                    active_host_header = Some(raw_line.to_string());
                }
                "include" => {
                    flush_chunk(&mut chunk, out, seen_aliases);
                    for included in resolve_include_patterns(value, base_dir) {
                        parse_ssh_config_recursive(
                            &included,
                            depth + 1,
                            visited,
                            out,
                            seen_aliases,
                        );
                    }
                    // Preserve any enclosing `Host` / `Match` stanza so directives
                    // appearing after `Include` inside that stanza stay attached.
                    if let Some(ref header) = active_host_header {
                        chunk.push_str(header);
                        chunk.push('\n');
                    }
                    continue;
                }
                _ => {}
            }
        }
        chunk.push_str(raw_line);
        chunk.push('\n');
    }
    flush_chunk(&mut chunk, out, seen_aliases);
}

/// Merge recently used SSH hosts (ranked first) with parsed `~/.ssh/config`
/// entries, deduplicating case-insensitively while preserving metadata from
/// config entries when a recent host matches a configured alias.
pub fn merge_ssh_hosts(
    recent_hosts: &[String],
    config_entries: Vec<SshHostEntry>,
) -> Vec<SshHostEntry> {
    let mut merged: Vec<SshHostEntry> =
        Vec::with_capacity(recent_hosts.len() + config_entries.len());
    let mut seen: HashSet<String> = HashSet::new();

    for raw in recent_hosts {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if !seen.insert(lower) {
            continue;
        }
        if let Some(cfg) = config_entries
            .iter()
            .find(|e| e.alias.eq_ignore_ascii_case(trimmed))
        {
            let mut enriched = cfg.clone();
            enriched.recent = true;
            merged.push(enriched);
        } else {
            merged.push(SshHostEntry {
                alias: trimmed.to_string(),
                hostname: None,
                user: None,
                port: None,
                recent: true,
            });
        }
    }

    for entry in config_entries {
        let lower = entry.alias.to_ascii_lowercase();
        if seen.insert(lower) {
            merged.push(entry);
        }
    }

    merged
}

/// Discover SSH hosts by combining `recent_hosts` with `~/.ssh/config`.
///
/// Never fails if `~/.ssh/config` is missing or unreadable.
pub fn discover_ssh_hosts(recent_hosts: &[String]) -> Vec<SshHostEntry> {
    let config_entries = dirs::home_dir()
        .map(|home| parse_ssh_config_file(&home.join(".ssh").join("config")))
        .unwrap_or_default();
    merge_ssh_hosts(recent_hosts, config_entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ssh_config_str_extracts_hosts_and_skips_wildcards() {
        let content = r#"
# Global defaults
Host *
    ServerAliveInterval 60
    User ignored

Host gpu-box gpu-backup !gpu-bad *.corp.internal
    HostName 10.0.0.42
    User ubuntu
    Port 2222

Host = dev-laptop
    HostName=dev.local # inline comment
    User=alice

Match host *.prod
    User prod-user

Host bastion
    HostName 203.0.113.10
"#;
        let entries = parse_ssh_config_str(content);
        let aliases: Vec<&str> = entries.iter().map(|e| e.alias.as_str()).collect();
        assert_eq!(
            aliases,
            vec!["gpu-box", "gpu-backup", "dev-laptop", "bastion"]
        );

        assert_eq!(entries[0].hostname.as_deref(), Some("10.0.0.42"));
        assert_eq!(entries[0].user.as_deref(), Some("ubuntu"));
        assert_eq!(entries[0].port, Some(2222));
        assert_eq!(
            entries[0].picker_label(),
            "gpu-box  (ubuntu@10.0.0.42:2222)"
        );

        assert_eq!(entries[2].hostname.as_deref(), Some("dev.local"));
        assert_eq!(entries[2].user.as_deref(), Some("alice"));
        assert_eq!(entries[2].port, None);
        assert_eq!(entries[2].picker_label(), "dev-laptop  (alice@dev.local)");

        assert_eq!(entries[3].hostname.as_deref(), Some("203.0.113.10"));
        assert_eq!(entries[3].user, None);
    }

    #[test]
    fn parse_ssh_config_file_follows_includes_and_guards_cycles() {
        let dir = tempfile::TempDir::new().unwrap();
        let conf_d = dir.path().join("config.d");
        std::fs::create_dir_all(&conf_d).unwrap();

        // Cyclic include back to main config must not loop forever.
        std::fs::write(
            conf_d.join("01-work.conf"),
            format!(
                "Include {}\nHost work-gpu\n  HostName 192.168.1.50\n  User jixing\n",
                dir.path().join("config").display()
            ),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("config"),
            "Include config.d/*.conf\nHost home-nas\n  HostName nas.lan\n",
        )
        .unwrap();

        let entries = parse_ssh_config_file(&dir.path().join("config"));
        let aliases: Vec<&str> = entries.iter().map(|e| e.alias.as_str()).collect();
        assert_eq!(aliases, vec!["work-gpu", "home-nas"]);
        assert_eq!(entries[0].user.as_deref(), Some("jixing"));
    }

    #[test]
    fn parse_ssh_config_file_missing_returns_empty() {
        let dir = tempfile::TempDir::new().unwrap();
        let entries = parse_ssh_config_file(&dir.path().join("does-not-exist"));
        assert!(entries.is_empty());
    }

    #[test]
    fn merge_ssh_hosts_ranks_recents_first_and_enriches_from_config() {
        let config = parse_ssh_config_str(
            "Host alpha\n  HostName 10.0.0.1\n  User ops\nHost beta\n  HostName 10.0.0.2\n",
        );
        let recents = vec![
            "ubuntu@custom.example.com".to_string(),
            "ALPHA".to_string(),
            "alpha".to_string(),
        ];
        let merged = merge_ssh_hosts(&recents, config);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].alias, "ubuntu@custom.example.com");
        assert!(merged[0].recent);
        assert_eq!(merged[1].alias, "alpha");
        assert!(merged[1].recent);
        assert_eq!(merged[1].hostname.as_deref(), Some("10.0.0.1"));
        assert_eq!(merged[2].alias, "beta");
        assert!(!merged[2].recent);
    }

    #[test]
    fn parse_ssh_config_file_preserves_host_stanza_after_include() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("extra.conf"),
            "Host sidecar\n  HostName 10.0.0.99\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("config"),
            "Host prod\n  Include extra.conf\n  HostName 10.0.0.5\n  User deploy\n  Port 2222\n",
        )
        .unwrap();

        let entries = parse_ssh_config_file(&dir.path().join("config"));
        let prod = entries
            .iter()
            .find(|e| e.alias == "prod")
            .expect("prod host should be parsed");
        assert_eq!(prod.hostname.as_deref(), Some("10.0.0.5"));
        assert_eq!(prod.user.as_deref(), Some("deploy"));
        assert_eq!(prod.port, Some(2222));
        assert!(entries.iter().any(|e| e.alias == "sidecar"));
    }
}
