//! Handlers for ACP `terminal/*` requests.
//!
//! ACP terminal methods let agents create a terminal session, read its
//! output, wait for exit, kill it, or release it. aoe runs the command in
//! the session's worktree (or sandbox container if applicable). This is
//! the place where the existing aoe sandbox/worktree security applies to
//! the agent's command execution.
//!
//! For the MVP we keep the surface narrow: spawn a one-shot command,
//! capture stdout+stderr to a string buffer, and return on exit. Long-
//! running terminals (e.g. live `tail -f`) are a follow-up.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Mutex;
use tracing::info;

use crate::containers::container_interface::{docker_env_args, EnvEntry};

/// Maximum bytes retained per stream (stdout / stderr) for a single terminal
/// command. Excess bytes are drained to `tokio::io::sink()` so the child
/// never deadlocks on a full pipe buffer or dies from SIGPIPE while finishing.
const MAX_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum completed terminal outputs retained per session in memory.
/// Least-recently-used entries are evicted once this cap is reached so a
/// long-lived session whose agent forgets `terminal/release` stays bounded.
const MAX_CACHED_OUTPUTS: usize = 32;

/// Routing target for a terminal command. Built once per session in
/// `SessionResources::sandbox` and consulted on every `terminal/create`.
#[derive(Debug, Clone)]
pub struct TerminalSandbox {
    pub container_name: String,
    /// Pre-resolved container runtime binary (`"docker"` / `"podman"`),
    /// resolved off the async executor in `SessionSandbox::from_info` or
    /// `handle_create_terminal`'s `spawn_blocking` preflight.
    pub runtime_binary: &'static str,
    /// Resolved env entries to forward into the container for this command.
    ///
    /// Without this, ACP `terminal/create` would silently rely on whatever
    /// env was baked into the container at `docker run` time (which is set
    /// once and never updated when host vars change or rotate). The tmux
    /// session path already re-resolves per exec; this brings the agent's
    /// shell-command path to parity.
    pub env_entries: Vec<EnvEntry>,
}

#[derive(Debug, Error)]
pub enum TerminalError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("terminal {0} does not exist")]
    UnknownTerminal(String),
}

/// Identifier returned to the agent on `terminal/create`.
pub type TerminalId = String;

/// One terminal's captured output and exit status.
///
/// `stdout` and `stderr` are decoded from raw child bytes via
/// `String::from_utf8_lossy`, so invalid UTF-8 from misbehaving tools is
/// replaced with U+FFFD rather than failing the whole capture (the agent
/// still gets partial output instead of an error).
#[derive(Debug, Clone)]
pub struct TerminalOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
}

/// Per-session terminal manager. Holds outputs of completed terminals so
/// the agent can fetch them via `terminal/output` even after exit.
#[derive(Debug, Clone, Default)]
pub struct TerminalManager {
    inner: Arc<Mutex<TerminalManagerInner>>,
}

#[derive(Debug, Default)]
struct TerminalManagerInner {
    outputs: std::collections::HashMap<TerminalId, CachedTerminalOutput>,
    tick: u64,
}

#[derive(Debug)]
struct CachedTerminalOutput {
    output: Arc<TerminalOutput>,
    last_used: u64,
}

/// Read up to `limit` bytes from `reader` using `AsyncReadExt::take`, then
/// drain any trailing bytes to `tokio::io::sink()` so the child process does
/// not block on a full OS pipe buffer or die from SIGPIPE.
async fn read_capped<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    let mut limited = (&mut reader).take((limit as u64).saturating_add(1));
    limited.read_to_end(&mut buf).await?;
    if buf.len() > limit {
        buf.truncate(limit);
        let _ = tokio::io::copy(&mut reader, &mut tokio::io::sink()).await;
    }
    Ok(buf)
}

/// Zero-copy UTF-8 conversion for valid UTF-8, falling back to lossy decoding
/// only when invalid byte sequences are present.
fn bytes_to_string_lossy(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

/// Build the `docker exec` argv and inherit-env pairs for a sandboxed
/// `terminal/create` request. Pulled out of `create_and_run` so the wiring
/// can be unit tested without spawning docker. The runtime binary is
/// intentionally not in the result, because the caller picks it based on
/// the active runtime.
pub(crate) fn build_sandbox_exec_args(
    sandbox: &TerminalSandbox,
    cwd: &std::path::Path,
    command: &str,
    args: &[String],
) -> (Vec<String>, Vec<(String, String)>) {
    let (env_argv, inherit_pairs) = docker_env_args(&sandbox.env_entries);
    let mut full_args: Vec<String> = vec![
        "exec".into(),
        "-w".into(),
        cwd.to_string_lossy().into_owned(),
    ];
    full_args.extend(env_argv);
    full_args.push(sandbox.container_name.clone());
    full_args.push(command.to_string());
    full_args.extend(args.iter().cloned());
    (full_args, inherit_pairs)
}

impl TerminalManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Spawn a one-shot terminal: run a command, wait for exit, capture
    /// stdout/stderr. The terminal id is generated from a counter. Returns
    /// the id immediately; the caller should `wait_for_exit` (or trust
    /// `output` after a brief delay) for results.
    ///
    /// `cwd` is the working directory; the caller is responsible for
    /// passing the session's worktree path. When `sandbox` is `Some`
    /// the command is routed through `docker exec` so it runs inside
    /// the session's sandbox container; `cwd` is interpreted as a
    /// container path in that case (the agent already speaks in
    /// container paths).
    pub async fn create_and_run(
        &self,
        session_id: &str,
        command: &str,
        args: Vec<String>,
        cwd: PathBuf,
        sandbox: Option<&TerminalSandbox>,
    ) -> Result<TerminalId, TerminalError> {
        let id = format!("term-{}", uuid::Uuid::new_v4().simple());
        info!(
            target: "acp.terminal",
            session = %session_id,
            terminal = %id,
            command = %command,
            cwd = %cwd.display(),
            sandboxed = sandbox.is_some(),
            "terminal/create"
        );

        let mut child = match sandbox {
            Some(s) => {
                let binary = s.runtime_binary;
                let (full_args, inherit_pairs) = build_sandbox_exec_args(s, &cwd, command, &args);
                let mut cmd = Command::new(binary);
                cmd.args(&full_args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    // If the prompt task is dropped (worker teardown on a
                    // force-stop / cancel-escalation restart), kill the child
                    // instead of leaking it. See #1727.
                    .kill_on_drop(true);
                for (k, v) in inherit_pairs {
                    cmd.env(k, v);
                }
                cmd.spawn()?
            }
            None => Command::new(command)
                .args(&args)
                .current_dir(&cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                // Kill the child if the prompt task is dropped on a
                // force-stop / cancel-escalation worker teardown. See #1727.
                .kill_on_drop(true)
                .spawn()?,
        };

        // Drain stdout, stderr, and wait() concurrently, capping retained
        // memory per stream at `MAX_OUTPUT_BYTES` while draining excess bytes
        // to sink so the child never deadlocks on a full pipe buffer. Reading
        // stdout to EOF before stderr deadlocks when the child fills its
        // stderr pipe buffer first (~64 KiB Linux, ~16 KiB macOS).
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let read_stdout = async move {
            match stdout {
                Some(r) => read_capped(r, MAX_OUTPUT_BYTES).await,
                None => Ok(Vec::new()),
            }
        };
        let read_stderr = async move {
            match stderr {
                Some(r) => read_capped(r, MAX_OUTPUT_BYTES).await,
                None => Ok(Vec::new()),
            }
        };
        let (stdout_bytes, stderr_bytes, status) =
            tokio::try_join!(read_stdout, read_stderr, child.wait())?;
        let output = Arc::new(TerminalOutput {
            stdout: bytes_to_string_lossy(stdout_bytes),
            stderr: bytes_to_string_lossy(stderr_bytes),
            exit_code: status.code(),
        });

        let mut inner = self.inner.lock().await;
        inner.tick = inner.tick.wrapping_add(1);
        let now = inner.tick;
        if inner.outputs.len() >= MAX_CACHED_OUTPUTS && !inner.outputs.contains_key(&id) {
            if let Some(evict_id) = inner
                .outputs
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(k, _)| k.clone())
            {
                inner.outputs.remove(&evict_id);
            }
        }
        inner.outputs.insert(
            id.clone(),
            CachedTerminalOutput {
                output,
                last_used: now,
            },
        );
        Ok(id)
    }

    /// Returns the captured output of a terminal. Implements ACP
    /// `terminal/output` and `terminal/wait_for_exit` for the one-shot
    /// case where the terminal has already finished.
    pub async fn output(&self, terminal_id: &str) -> Result<Arc<TerminalOutput>, TerminalError> {
        let mut inner = self.inner.lock().await;
        inner.tick = inner.tick.wrapping_add(1);
        let now = inner.tick;
        if let Some(entry) = inner.outputs.get_mut(terminal_id) {
            entry.last_used = now;
            Ok(Arc::clone(&entry.output))
        } else {
            Err(TerminalError::UnknownTerminal(terminal_id.into()))
        }
    }

    /// Implements ACP `terminal/release` by dropping the captured output.
    pub async fn release(&self, terminal_id: &str) -> Result<(), TerminalError> {
        let mut inner = self.inner.lock().await;
        if inner.outputs.remove(terminal_id).is_none() {
            return Err(TerminalError::UnknownTerminal(terminal_id.into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn create_runs_and_captures_output() {
        let mgr = TerminalManager::new();
        let cwd = std::env::temp_dir();
        let id = mgr
            .create_and_run("s-1", "echo", vec!["hello".into()], cwd, None)
            .await
            .unwrap();
        let out = mgr.output(&id).await.unwrap();
        assert!(out.stdout.contains("hello"));
        assert_eq!(out.exit_code, Some(0));
    }

    #[tokio::test]
    async fn release_removes_terminal() {
        let mgr = TerminalManager::new();
        let cwd = std::env::temp_dir();
        let id = mgr
            .create_and_run("s-1", "true", vec![], cwd, None)
            .await
            .unwrap();
        mgr.release(&id).await.unwrap();
        let result = mgr.output(&id).await;
        assert!(matches!(result, Err(TerminalError::UnknownTerminal(_))));
    }

    // Regression: pipe-buffer deadlock when stderr exceeds the
    // OS pipe buffer (~64 KiB Linux, ~16 KiB macOS) before stdout
    // closes. 200 KiB on stderr clears both thresholds. Pre-fix
    // this test hangs forever; the outer timeout makes a regression
    // surface as a fast failure instead of a stalled CI job.
    #[tokio::test]
    async fn large_stderr_does_not_deadlock() {
        let mgr = TerminalManager::new();
        let cwd = std::env::temp_dir();
        let script = "head -c 204800 /dev/zero | tr '\\0' 'x' >&2; echo done";
        let run = mgr.create_and_run(
            "s-large-stderr",
            "sh",
            vec!["-c".into(), script.into()],
            cwd,
            None,
        );
        let id = tokio::time::timeout(std::time::Duration::from_secs(5), run)
            .await
            .expect("create_and_run hung; pipe deadlock regressed")
            .expect("create_and_run failed");
        let out = mgr.output(&id).await.unwrap();
        assert_eq!(out.stderr.len(), 204_800);
        assert!(out.stdout.contains("done"));
        assert_eq!(out.exit_code, Some(0));
    }

    #[tokio::test]
    async fn large_stdout_and_stderr_drain_concurrently() {
        let mgr = TerminalManager::new();
        let cwd = std::env::temp_dir();
        let script = "head -c 204800 /dev/zero | tr '\\0' 'o' \
                      & head -c 204800 /dev/zero | tr '\\0' 'e' >&2 \
                      & wait";
        let run = mgr.create_and_run(
            "s-both-pipes",
            "sh",
            vec!["-c".into(), script.into()],
            cwd,
            None,
        );
        let id = tokio::time::timeout(std::time::Duration::from_secs(5), run)
            .await
            .expect("create_and_run hung; pipe deadlock regressed")
            .expect("create_and_run failed");
        let out = mgr.output(&id).await.unwrap();
        assert_eq!(out.stdout.len(), 204_800);
        assert_eq!(out.stderr.len(), 204_800);
        assert_eq!(out.exit_code, Some(0));
    }

    #[test]
    fn sandbox_exec_args_emit_e_flags_for_each_entry() {
        let sandbox = TerminalSandbox {
            container_name: "aoe-sandbox-test".into(),
            runtime_binary: "docker",
            env_entries: vec![
                EnvEntry::Inherit {
                    key: "GH_TOKEN".into(),
                    value: "ghp_secret".into(),
                },
                EnvEntry::Literal {
                    key: "TERM".into(),
                    value: "xterm".into(),
                },
            ],
        };
        let (argv, inherit) = build_sandbox_exec_args(
            &sandbox,
            std::path::Path::new("/workspace"),
            "gh",
            &["pr".into(), "list".into()],
        );

        // exec -w /workspace [-e flags...] container cmd [args...]
        assert_eq!(argv[0], "exec");
        assert_eq!(argv[1], "-w");
        assert_eq!(argv[2], "/workspace");
        // Both -e flags must appear before the container name.
        let container_idx = argv
            .iter()
            .position(|a| a == "aoe-sandbox-test")
            .expect("container name in argv");
        let e_positions: Vec<usize> = argv
            .iter()
            .enumerate()
            .filter_map(|(i, a)| (a == "-e").then_some(i))
            .collect();
        assert_eq!(e_positions.len(), 2, "one -e flag per env entry");
        for pos in &e_positions {
            assert!(
                *pos < container_idx,
                "-e flags must precede the container name"
            );
        }
        // Inherit value must NOT leak into argv.
        assert!(
            !argv.iter().any(|a| a.contains("ghp_secret")),
            "secret leaked into argv: {:?}",
            argv
        );
        // Inherit pairs carry the actual value for cmd.env(k, v).
        assert_eq!(
            inherit,
            vec![("GH_TOKEN".to_string(), "ghp_secret".to_string())]
        );
        // Command + args appear after the container name.
        assert_eq!(argv[container_idx + 1], "gh");
        assert_eq!(argv[container_idx + 2], "pr");
        assert_eq!(argv[container_idx + 3], "list");
    }

    #[test]
    fn sandbox_exec_args_no_env_entries() {
        let sandbox = TerminalSandbox {
            container_name: "aoe-sandbox-test".into(),
            runtime_binary: "docker",
            env_entries: vec![],
        };
        let (argv, inherit) = build_sandbox_exec_args(
            &sandbox,
            std::path::Path::new("/workspace"),
            "echo",
            &["hi".into()],
        );
        assert_eq!(
            argv,
            vec![
                "exec".to_string(),
                "-w".to_string(),
                "/workspace".to_string(),
                "aoe-sandbox-test".to_string(),
                "echo".to_string(),
                "hi".to_string(),
            ]
        );
        assert!(inherit.is_empty());
    }

    #[tokio::test]
    async fn read_capped_truncates_and_drains_excess_bytes() {
        let data = vec![b'a'; 1024];
        let out = read_capped(data.as_slice(), 256).await.unwrap();
        assert_eq!(out.len(), 256);
        assert!(out.iter().all(|&b| b == b'a'));
    }

    #[tokio::test]
    async fn outputs_lru_evicts_least_recently_used_past_cap() {
        let mgr = TerminalManager::new();
        let cwd = std::env::temp_dir();
        let mut ids = Vec::new();
        for _ in 0..MAX_CACHED_OUTPUTS {
            let id = mgr
                .create_and_run("s-lru", "true", vec![], cwd.clone(), None)
                .await
                .unwrap();
            ids.push(id);
        }
        // Touch the oldest entry so the second-oldest becomes the LRU victim.
        assert!(mgr.output(&ids[0]).await.is_ok());
        let newest = mgr
            .create_and_run("s-lru", "true", vec![], cwd, None)
            .await
            .unwrap();
        assert!(
            mgr.output(&ids[0]).await.is_ok(),
            "recently read entry must survive"
        );
        assert!(
            matches!(
                mgr.output(&ids[1]).await,
                Err(TerminalError::UnknownTerminal(_))
            ),
            "least-recently-used entry must be evicted"
        );
        assert!(mgr.output(&newest).await.is_ok());
    }
}
