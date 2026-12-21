//! CLI command implementations

#[cfg(feature = "serve")]
pub mod acp;
pub mod add;
pub mod agents;
pub mod chat;
pub mod cityhall;
pub mod connect;
pub mod definition;
pub mod extract_session_id;
pub mod fleet;
pub mod forward;
pub mod graft;
pub mod group;
pub mod init;
pub mod killall;
pub mod list;
#[cfg(feature = "serve")]
pub mod log_level;
pub mod logs;
pub mod machine;
pub mod mcp;
pub mod mux;
pub mod output;
pub mod plugin;
pub mod profile;
pub mod project;
pub mod ps;
pub mod remove;
pub mod send;
#[cfg(feature = "serve")]
pub mod serve;
pub mod session;
pub mod settings;
pub mod skill;
pub mod sounds;
pub mod ssh;
pub mod status;
pub mod telemetry;
pub mod theme;
pub mod tmux;
pub mod uninstall;
pub mod update;
#[cfg(feature = "serve")]
pub mod url;
pub mod worktree;

pub use definition::{command_name, Cli, Commands, CLI_COMMAND_NAMES};

use crate::session::Instance;
use anyhow::{bail, Result};

pub fn resolve_session<'a>(identifier: &str, instances: &'a [Instance]) -> Result<&'a Instance> {
    if identifier.is_empty() {
        bail!("Session not found: {}", identifier);
    }

    // Try exact ID match. Exact matches always win over prefix matches and
    // can never be ambiguous (IDs are unique).
    if let Some(inst) = instances.iter().find(|i| i.id == identifier) {
        return Ok(inst);
    }

    // Try ID prefix match. If more than one session has an ID starting with
    // `identifier`, fail loudly instead of silently mutating the first one.
    // Mutating commands (archive, kill, snooze) could otherwise act on the
    // wrong session when the user provides a too-short prefix.
    let prefix_matches: Vec<&Instance> = instances
        .iter()
        .filter(|i| i.id.starts_with(identifier))
        .collect();
    match prefix_matches.len() {
        0 => {}
        1 => return Ok(prefix_matches[0]),
        _ => {
            let mut candidates: Vec<String> = prefix_matches
                .iter()
                .map(|i| format!("  {} ({})", i.id, i.title))
                .collect();
            candidates.sort();
            bail!(
                "Ambiguous session identifier {:?} matches {} sessions:\n{}\nUse a longer prefix or the full ID.",
                identifier,
                prefix_matches.len(),
                candidates.join("\n")
            );
        }
    }

    // Try exact title match
    if let Some(inst) = instances.iter().find(|i| i.title == identifier) {
        return Ok(inst);
    }

    // Try path match
    if let Some(inst) = instances.iter().find(|i| i.project_path == identifier) {
        return Ok(inst);
    }

    bail!("Session not found: {}", identifier)
}

/// Best-effort deletion of a structured-view session's durable transcript
/// (the ACP event-store rows under `<app_dir>/acp_events.db`) during a CLI
/// permanent purge (`aoe rm --purge`, `aoe session empty-trash`). The serve
/// daemon does this through its supervisor; the CLI has no live worker, so it
/// opens the event store directly. It cannot send the adapter `session/delete`
/// RPC the daemon sends (that needs a running worker), but deleting the local
/// UI transcript stops purged rows from orphaning. No-op when the store does
/// not exist; a failure to open or write it returns `Err` so callers keep the
/// session row rather than orphan its transcript. See #2489, #2524.
///
/// The delete is idempotent and feature-independent: `rusqlite` is a
/// non-optional dependency, so a default (non-`serve`) build can reach the
/// store too. It deliberately does NOT gate on `Instance::is_structured()`,
/// which always returns `false` in a non-`serve` build (the `view` field is
/// serve-gated), so the old guard left the non-serve bail unreachable and
/// orphaned transcripts. Deleting zero rows for a terminal session is harmless.
pub(crate) fn purge_acp_transcript(inst: &Instance) -> Result<()> {
    let app_dir = crate::session::get_app_dir()
        .map_err(|e| anyhow::anyhow!("acp transcript purge: resolve app dir: {e}"))?;
    let db_path = app_dir.join("acp_events.db");
    if !db_path.exists() {
        return Ok(());
    }
    purge_acp_transcript_rows(&db_path, &inst.id)
}

/// Delete a session's rows from the ACP event store at `db_path`, removing both
/// the event rows and their attachment blobs (mirrors
/// `crate::events::delete_topic`'s cascade so no orphaned bytes are left).
/// A missing table means the store predates it: nothing to purge. Kept
/// feature-independent so non-`serve` CLI builds can clean transcripts too.
fn purge_acp_transcript_rows(db_path: &std::path::Path, session_id: &str) -> Result<()> {
    let mut conn = rusqlite::Connection::open(db_path)
        .map_err(|e| anyhow::anyhow!("acp transcript purge: open event store: {e}"))?;
    // A running daemon may hold the store open; wait briefly rather than fail.
    conn.busy_timeout(std::time::Duration::from_secs(5))
        .map_err(|e| anyhow::anyhow!("acp transcript purge: set busy_timeout: {e}"))?;
    // Both deletes run in one transaction so the purge is all-or-nothing: if the
    // attachments delete fails after the events delete, the dropped `tx` rolls
    // both back and the caller keeps the session row for retry rather than
    // leaving the transcript half removed.
    let tx = conn
        .transaction()
        .map_err(|e| anyhow::anyhow!("acp transcript purge: begin transaction: {e}"))?;
    // The source of truth for these names is `crate::events::Schema` (prefix
    // "acp"), which is serve-gated and so cannot be referenced from here. They
    // are fixed literals, not user input, and `session_id` is bound, so the
    // `format!` only interpolates a constant.
    for table in ["acp_events", "acp_attachments"] {
        match tx.execute(
            &format!("DELETE FROM {table} WHERE session_id = ?1"),
            rusqlite::params![session_id],
        ) {
            Ok(_) => {}
            Err(rusqlite::Error::SqliteFailure(_, Some(msg))) if msg.contains("no such table") => {}
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "acp transcript purge: delete from {table}: {e}"
                ))
            }
        }
    }
    tx.commit()
        .map_err(|e| anyhow::anyhow!("acp transcript purge: commit: {e}"))?;
    Ok(())
}

pub fn truncate(s: &str, max: usize) -> String {
    let char_count = s.chars().count();
    if char_count <= max {
        s.to_string()
    } else if max <= 3 {
        s.chars().take(max).collect()
    } else {
        let truncated: String = s.chars().take(max - 3).collect();
        format!("{}...", truncated)
    }
}

pub fn truncate_id(id: &str, max_len: usize) -> &str {
    match id.char_indices().nth(max_len) {
        Some((byte_pos, _)) => &id[..byte_pos],
        None => id,
    }
}

/// Replace a leading `home` directory prefix with `~` on a path-separator
/// boundary (so `/Users/alice2/x` is never mangled into `~2/x` when `home` is
/// `/Users/alice`). Callers formatting many rows should resolve
/// `dirs::home_dir()` once outside their loop and pass it here.
pub(crate) fn shorten_path_with_home(path: &str, home: Option<&std::path::Path>) -> String {
    if let Some(home_str) = home.and_then(|h| h.to_str()) {
        let home_trimmed = home_str.trim_end_matches(['/', '\\']);
        if !home_trimmed.is_empty() {
            if let Some(rest) = path.strip_prefix(home_trimmed) {
                if rest.is_empty() {
                    return "~".to_string();
                }
                if rest.starts_with('/') || rest.starts_with('\\') {
                    return format!("~{rest}");
                }
            }
        }
    }
    path.to_string()
}

/// Convenience wrapper around [`shorten_path_with_home`] for single-path callers.
#[allow(dead_code)]
pub(crate) fn shorten_path(path: &str) -> String {
    let home = dirs::home_dir();
    shorten_path_with_home(path, home.as_deref())
}

/// Resolve `identifier` and run `f` on the matching instance. Designed for
/// use inside `Storage::update`'s closure: find + mutate is atomic under
/// both lock layers. Delegates to `resolve_session`, so ambiguous prefixes
/// error rather than silently picking the first match.
pub(crate) fn patch_instance<F, R>(instances: &mut [Instance], identifier: &str, f: F) -> Result<R>
where
    F: FnOnce(&mut Instance) -> Result<R>,
{
    let id = resolve_session(identifier, instances)?.id.clone();
    let inst = instances
        .iter_mut()
        .find(|i| i.id == id)
        .expect("resolve_session returned an id that is no longer in instances");
    f(inst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::claim::purge_restored_row_must_be_kept;

    #[test]
    fn truncate_id_shorter_than_max_returns_input() {
        assert_eq!(truncate_id("abc", 8), "abc");
    }

    #[test]
    fn truncate_id_equal_to_max_returns_input() {
        assert_eq!(truncate_id("abcdefgh", 8), "abcdefgh");
    }

    #[test]
    fn truncate_id_ascii_truncates_to_max_chars() {
        assert_eq!(truncate_id("abcdefghij", 8), "abcdefgh");
    }

    #[test]
    fn truncate_id_multibyte_does_not_panic_and_respects_char_boundary() {
        // "café" is 4 chars / 5 bytes. The naive byte-slice version would have
        // panicked on max_len=4 mid-codepoint.
        assert_eq!(truncate_id("café", 3), "caf");
        assert_eq!(truncate_id("café", 4), "café");
        assert_eq!(truncate_id("café", 10), "café");
    }

    #[test]
    fn truncate_id_zero_max_returns_empty() {
        assert_eq!(truncate_id("abc", 0), "");
        assert_eq!(truncate_id("café", 0), "");
    }

    #[test]
    fn patch_instance_exact_id_resolves_unambiguously() {
        let mut v = vec![
            Instance::new("first", "/tmp/a"),
            Instance::new("second", "/tmp/b"),
        ];
        let target_id = v[1].id.clone();
        patch_instance(&mut v, &target_id, |i| {
            i.title = "hit".to_string();
            Ok(())
        })
        .unwrap();
        assert_eq!(v[1].title, "hit");
        assert_eq!(v[0].title, "first");
    }

    #[test]
    fn patch_instance_rejects_ambiguous_prefix() {
        let mut v = vec![
            Instance::new("first", "/tmp/a"),
            Instance::new("second", "/tmp/b"),
        ];
        v[0].id = "abcdef-1".to_string();
        v[1].id = "abcdef-2".to_string();
        let err = patch_instance(&mut v, "abcdef", |_| Ok(())).unwrap_err();
        assert!(
            err.to_string().contains("Ambiguous"),
            "expected ambiguity error, got: {err}"
        );
    }

    #[test]
    fn patch_instance_resolves_by_title() {
        let mut v = vec![
            Instance::new("alpha", "/tmp/a"),
            Instance::new("beta", "/tmp/b"),
        ];
        patch_instance(&mut v, "beta", |i| {
            i.title = "renamed".to_string();
            Ok(())
        })
        .unwrap();
        assert_eq!(v[1].title, "renamed");
    }

    // #2534: a purge keeps a targeted row only when it was trashed at snapshot
    // time but is no longer trashed (restored mid-purge); every other case
    // drops it (still trashed, or a direct live purge with no restore to lose).
    #[test]
    fn purge_keeps_only_rows_restored_after_a_trashed_snapshot() {
        assert!(purge_restored_row_must_be_kept(true, false));
        assert!(!purge_restored_row_must_be_kept(true, true));
        assert!(!purge_restored_row_must_be_kept(false, false));
        assert!(!purge_restored_row_must_be_kept(false, true));
    }

    // #2524: the non-serve purge path used to be unreachable, orphaning
    // transcripts. The feature-independent row delete must drop both the
    // event rows and their attachment blobs for the target session only.
    #[test]
    fn purge_acp_transcript_rows_deletes_only_target_session() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("acp_events.db");
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE acp_events (session_id TEXT, seq INTEGER, event_json TEXT);
             CREATE TABLE acp_attachments (session_id TEXT, attachment_id TEXT, data BLOB);
             INSERT INTO acp_events VALUES ('keep', 0, '{}'), ('drop', 0, '{}'), ('drop', 1, '{}');
             INSERT INTO acp_attachments VALUES ('keep', 'a0', x'00'), ('drop', 'a1', x'01');",
        )
        .unwrap();
        drop(conn);

        purge_acp_transcript_rows(&db_path, "drop").unwrap();

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let events: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM acp_events WHERE session_id = 'drop'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let attachments: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM acp_attachments WHERE session_id = 'drop'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let kept_events: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM acp_events WHERE session_id = 'keep'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(events, 0, "target event rows should be deleted");
        assert_eq!(attachments, 0, "target attachment blobs should be deleted");
        assert_eq!(kept_events, 1, "other session must be untouched");
    }

    // A store that predates a table (or any expected table missing) is not an
    // error: there is simply nothing to purge.
    #[test]
    fn purge_acp_transcript_rows_tolerates_missing_table() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("acp_events.db");
        // Open creates an empty db with neither acp_events nor acp_attachments.
        rusqlite::Connection::open(&db_path).unwrap();
        purge_acp_transcript_rows(&db_path, "whatever").unwrap();
    }

    #[test]
    fn resolve_session_rejects_empty_identifier_even_with_sole_instance() {
        let mut sole = Instance::new("only-session", "/tmp/only");
        sole.id = "deadbeef-1234".to_string();
        let err = resolve_session("", &[sole]).unwrap_err();
        assert!(
            err.to_string().contains("Session not found"),
            "empty identifier must not match sole session, got: {err}"
        );
    }

    #[test]
    fn resolve_session_full_resolution_matrix() {
        let mut a = Instance::new("alpha", "/tmp/proj-a");
        a.id = "abc11111".to_string();
        let mut b = Instance::new("beta", "/tmp/proj-b");
        b.id = "abc22222".to_string();
        let mut c = Instance::new("gamma", "/tmp/proj-c");
        c.id = "def33333".to_string();
        let instances = [a, b, c];

        // Exact ID wins
        assert_eq!(
            resolve_session("abc11111", &instances).unwrap().title,
            "alpha"
        );
        // Unique prefix match
        assert_eq!(resolve_session("def3", &instances).unwrap().title, "gamma");
        // Ambiguous prefix errors
        let err = resolve_session("abc", &instances).unwrap_err();
        assert!(err.to_string().contains("Ambiguous"), "got: {err}");
        // Exact title match
        assert_eq!(resolve_session("beta", &instances).unwrap().id, "abc22222");
        // Exact project_path match
        assert_eq!(
            resolve_session("/tmp/proj-a", &instances).unwrap().id,
            "abc11111"
        );
        // Unknown identifier
        let err = resolve_session("nope", &instances).unwrap_err();
        assert!(err.to_string().contains("Session not found"), "got: {err}");
        // Empty against multiple instances
        assert!(resolve_session("", &instances).is_err());
    }

    #[test]
    fn truncate_handles_ascii_utf8_and_small_limits() {
        assert_eq!(truncate("hello", 5), "hello");
        assert_eq!(truncate("hello world", 8), "hello...");
        assert_eq!(truncate("hello", 3), "hel");
        assert_eq!(truncate("hello", 0), "");
        assert_eq!(truncate("café-bar", 6), "caf...");
        assert_eq!(truncate("日本語テスト", 5), "日本...");
        assert_eq!(truncate("日本語", 3), "日本語");
    }

    #[test]
    fn shorten_path_respects_home_directory_boundary() {
        let home = Some(std::path::Path::new("/Users/alice"));
        assert_eq!(shorten_path_with_home("/Users/alice", home), "~");
        assert_eq!(shorten_path_with_home("/Users/alice/", home), "~/");
        assert_eq!(
            shorten_path_with_home("/Users/alice/code/gato", home),
            "~/code/gato"
        );
        // Sibling directory sharing the prefix must NOT become `~2/code`.
        assert_eq!(
            shorten_path_with_home("/Users/alice2/code", home),
            "/Users/alice2/code"
        );
        assert_eq!(shorten_path_with_home("/tmp/repo", home), "/tmp/repo");
        assert_eq!(
            shorten_path_with_home("/Users/alice/code", None),
            "/Users/alice/code"
        );
        // Trailing slash on home is normalized.
        assert_eq!(
            shorten_path_with_home(
                "/Users/alice/code",
                Some(std::path::Path::new("/Users/alice/"))
            ),
            "~/code"
        );
        // Root home never corrupts absolute paths.
        assert_eq!(
            shorten_path_with_home("/tmp/foo", Some(std::path::Path::new("/"))),
            "/tmp/foo"
        );
    }
}
