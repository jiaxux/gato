//! End-to-end integration tests proving the native PTY multiplexer (`gato __muxd`)
//! operates end-to-end with **zero `tmux` binary on `PATH`**.
//!
//! Every test runs with:
//! - Isolated short `GATO_MUX_SOCKET` (`/tmp/gm-<pid>-<n>.sock`, < 96 bytes for macOS `sun_path`)
//! - Isolated `HOME` and `XDG_CONFIG_HOME`
//! - `GATO_MUX=native` (except the explicit `GATO_MUX=tmux` compatibility check)
//! - `GATO_MUXD_BIN=env!("CARGO_BIN_EXE_gato")`
//! - `PATH=/usr/bin:/bin` (explicitly verified to contain no `tmux` binary)
//! - RAII `Drop` cleanup that sends `Shutdown`, force-kills any lingering daemon PID,
//!   and removes all socket/lock/pid sidecar files so zero stray daemons ever leak.

#![cfg(unix)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use agent_of_empires::agents::KeyToken;
use agent_of_empires::mux::client::{ensure_daemon_running, probe_daemon, MuxClient};
use agent_of_empires::mux::protocol::{
    read_control_sync, write_control_sync, CaptureFormat, ClientReq, ClientRole, DaemonResp,
    SpawnRequest,
};
use agent_of_empires::mux::{lock_path_for, pid_path_for, GATO_MUX_ENV, GATO_MUX_SESSION_ENV};
use agent_of_empires::session::{Instance, Storage};
use agent_of_empires::tmux::status_bar;
use agent_of_empires::tmux::test_support::{
    get_env_uncached, get_hidden_env, probe_pane, remove_hidden_env, set_hidden_env,
    try_send_input, Osc52Channel, PaneProbe, VtChannel, AOE_INSTANCE_ID_KEY,
};
use agent_of_empires::tmux::Session;
use serial_test::serial;
use tempfile::TempDir;

const STRIPPED_PATH: &str = "/usr/bin:/bin";
const GATO_BIN: &str = env!("CARGO_BIN_EXE_gato");
static SOCKET_SEQ: AtomicU64 = AtomicU64::new(1);

fn assert_no_tmux_in_stripped_path() {
    assert!(
        !Path::new("/usr/bin/tmux").exists() && !Path::new("/bin/tmux").exists(),
        "expected /usr/bin and /bin to contain no tmux binary"
    );
    let out = Command::new("/bin/sh")
        .args(["-c", "command -v tmux"])
        .env("PATH", STRIPPED_PATH)
        .output()
        .expect("run sh -c 'command -v tmux'");
    assert!(
        !out.status.success(),
        "tmux must be absent from PATH={STRIPPED_PATH}, but found: {}",
        String::from_utf8_lossy(&out.stdout).trim()
    );
}

/// Restores mutated process environment variables on drop.
struct EnvRestore {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvRestore {
    fn new(keys: &[&'static str]) -> Self {
        let saved = keys
            .iter()
            .map(|&k| (k, std::env::var_os(k)))
            .collect::<Vec<_>>();
        Self { saved }
    }

    fn set(&self, key: &str, val: impl AsRef<std::ffi::OsStr>) {
        // SAFETY: all tests in this integration binary use `#[serial]`.
        unsafe {
            std::env::set_var(key, val);
        }
    }

    fn remove(&self, key: &str) {
        // SAFETY: all tests in this integration binary use `#[serial]`.
        unsafe {
            std::env::remove_var(key);
        }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (key, prev) in self.saved.drain(..) {
            // SAFETY: all tests in this integration binary use `#[serial]`.
            unsafe {
                match prev {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}

/// Isolated native mux test harness with strict zero-`tmux` `PATH` and
/// guaranteed daemon shutdown + PID reap in `Drop`.
struct MuxHarness {
    _home_dir: TempDir,
    home: PathBuf,
    xdg: PathBuf,
    socket: PathBuf,
    env: EnvRestore,
}

impl MuxHarness {
    fn new() -> Self {
        assert_no_tmux_in_stripped_path();

        let home_dir = tempfile::tempdir().expect("create temp home");
        let home = home_dir.path().join("home");
        let xdg = home_dir.path().join("xdg");
        std::fs::create_dir_all(&home).expect("mkdir temp home");
        std::fs::create_dir_all(&xdg).expect("mkdir temp xdg");

        let seq = SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
        let socket = PathBuf::from(format!("/tmp/gm-{}-{seq}.sock", std::process::id()));
        assert!(
            socket.as_os_str().len() < 96,
            "socket path {} must stay under 96 bytes for macOS sun_path",
            socket.display()
        );
        cleanup_socket_files(&socket);

        let env = EnvRestore::new(&[
            "PATH",
            "HOME",
            "XDG_CONFIG_HOME",
            GATO_MUX_ENV,
            "GATO_MUX_SOCKET",
            "GATO_MUXD_BIN",
            GATO_MUX_SESSION_ENV,
            "AOE_INSTANCE_ID",
            "AOE_PROFILE",
            "TMUX",
            "TMUX_PANE",
        ]);
        env.set("PATH", STRIPPED_PATH);
        env.set("HOME", &home);
        env.set("XDG_CONFIG_HOME", &xdg);
        env.set(GATO_MUX_ENV, "native");
        env.set("GATO_MUX_SOCKET", &socket);
        env.set("GATO_MUXD_BIN", GATO_BIN);
        env.remove(GATO_MUX_SESSION_ENV);
        env.remove("AOE_INSTANCE_ID");
        env.remove("AOE_PROFILE");
        env.remove("TMUX");
        env.remove("TMUX_PANE");

        Self {
            _home_dir: home_dir,
            home,
            xdg,
            socket,
            env,
        }
    }

    fn gato_cmd(&self) -> Command {
        let mut cmd = Command::new(GATO_BIN);
        cmd.env("PATH", STRIPPED_PATH)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.xdg)
            .env(GATO_MUX_ENV, "native")
            .env("GATO_MUX_SOCKET", &self.socket)
            .env("GATO_MUXD_BIN", GATO_BIN)
            .env_remove(GATO_MUX_SESSION_ENV)
            .env_remove("AOE_INSTANCE_ID")
            .env_remove("AOE_PROFILE")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE");
        cmd
    }

    fn run_gato_json(&self, args: &[&str]) -> serde_json::Value {
        let out = self
            .gato_cmd()
            .args(args)
            .output()
            .unwrap_or_else(|e| panic!("failed to run gato {args:?}: {e}"));
        assert!(
            out.status.success(),
            "gato {args:?} failed (status {:?}):\nstdout: {}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "invalid JSON from gato {args:?}: {e}\nraw stdout: {}",
                String::from_utf8_lossy(&out.stdout)
            )
        })
    }

    fn start_daemon(&self) {
        ensure_daemon_running(&self.socket).expect("start native mux daemon");
    }

    fn client(&self) -> MuxClient {
        MuxClient::connect_existing(&self.socket).expect("connect to running native mux daemon")
    }
}

impl Drop for MuxHarness {
    fn drop(&mut self) {
        let pid_from_probe = probe_daemon(&self.socket).ok().map(|p| p.pid);
        let pid_from_file = std::fs::read_to_string(pid_path_for(&self.socket))
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok());
        let daemon_pid = pid_from_probe.or(pid_from_file);

        if let Ok(mut client) = MuxClient::connect_existing(&self.socket) {
            let _ = client.shutdown();
        }

        // Wait briefly for clean daemon exit; escalate to SIGKILL if it lingers.
        if let Some(pid) = daemon_pid {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if !pid_alive(pid) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if pid_alive(pid) {
                // SAFETY: sending SIGKILL only to the isolated test daemon PID we observed.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
                let kill_deadline = Instant::now() + Duration::from_secs(1);
                while Instant::now() < kill_deadline && pid_alive(pid) {
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }

        cleanup_socket_files(&self.socket);
    }
}

fn pid_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    // SAFETY: kill(pid, 0) checks process existence without delivering a signal.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        true
    } else {
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

fn cleanup_socket_files(sock: &Path) {
    let _ = std::fs::remove_file(sock);
    let _ = std::fs::remove_file(lock_path_for(sock));
    let _ = std::fs::remove_file(pid_path_for(sock));
    let mut start_lock = sock.as_os_str().to_os_string();
    start_lock.push(".lock.start");
    let _ = std::fs::remove_file(PathBuf::from(start_lock));
}

fn strip_ansi_csi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() && !bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

fn has_exact_line(haystack: &str, expected: &str) -> bool {
    haystack.lines().any(|line| line.trim() == expected)
}

fn wait_until<F>(timeout: Duration, desc: &str, mut cond: F)
where
    F: FnMut() -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(cond(), "timed out after {timeout:?} waiting for: {desc}");
}

// ============================================================================
// 1. CLI lifecycle: `gato mux status/start/ls/stop` + persistence across CLI exit
// ============================================================================

#[test]
#[serial]
fn cli_mux_status_start_persist_ls_and_stop_zero_tmux() {
    let harness = MuxHarness::new();

    // Stopped initial state
    let status0 = harness.run_gato_json(&["mux", "status", "--json"]);
    assert_eq!(status0["backend"], "native");
    assert_eq!(status0["available"], true);
    assert_eq!(status0["daemon_running"], false);
    assert_eq!(status0["pane_count"], 0);
    assert_eq!(
        status0["socket"].as_str(),
        Some(harness.socket.to_string_lossy().as_ref())
    );

    // Start daemon via CLI
    let started = harness.run_gato_json(&["mux", "start", "--json"]);
    assert_eq!(started["started"], true);
    assert_eq!(started["already_running"], false);
    let daemon_pid = started["pid"].as_u64().expect("daemon pid") as u32;
    assert!(daemon_pid > 1);
    assert!(pid_alive(daemon_pid));

    // Daemon persists after CLI process exits; second status sees same PID
    std::thread::sleep(Duration::from_millis(60));
    let status1 = harness.run_gato_json(&["mux", "status", "--json"]);
    assert_eq!(status1["daemon_running"], true);
    assert_eq!(status1["daemon_pid"], daemon_pid);
    assert_eq!(status1["pane_count"], 0);

    // Idempotent start reports already_running with same PID
    let started_again = harness.run_gato_json(&["mux", "start", "--json"]);
    assert_eq!(started_again["started"], false);
    assert_eq!(started_again["already_running"], true);
    assert_eq!(started_again["pid"], daemon_pid);

    // Spawn a real pane and inspect via `gato mux ls --json` and human `gato mux ls`
    let mut client = harness.client();
    let pane_name = "aoe_dev_cli_ls_11111111";
    client
        .spawn(SpawnRequest {
            name: pane_name.to_string(),
            working_dir: harness.home.to_string_lossy().into_owned(),
            command: Some("sh -c 'sleep 30'".to_string()),
            env: HashMap::new(),
            unset_env: Vec::new(),
            exclude_desktop_env: false,
            cols: 90,
            rows: 28,
            scrollback_lines: None,
        })
        .expect("spawn pane for mux ls");

    let listed = harness.run_gato_json(&["mux", "ls", "--json"]);
    let arr = listed.as_array().expect("mux ls JSON array");
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], pane_name);
    assert_eq!(arr[0]["dead"], false);
    assert_eq!(arr[0]["cols"], 90);
    assert_eq!(arr[0]["rows"], 28);

    let ls_text = harness
        .gato_cmd()
        .args(["mux", "ls"])
        .output()
        .expect("gato mux ls");
    assert!(ls_text.status.success());
    let stdout = String::from_utf8_lossy(&ls_text.stdout);
    assert!(
        stdout.contains(pane_name) && stdout.contains("90x28"),
        "expected pane in `gato mux ls` output:\n{stdout}"
    );

    // Stop daemon via CLI and confirm clean shutdown
    let stopped = harness.run_gato_json(&["mux", "stop", "--json"]);
    assert_eq!(stopped["stopped"], true);

    wait_until(
        Duration::from_secs(3),
        "daemon stops after `gato mux stop`",
        || probe_daemon(&harness.socket).is_err() && !pid_alive(daemon_pid),
    );

    let status2 = harness.run_gato_json(&["mux", "status", "--json"]);
    assert_eq!(status2["daemon_running"], false);
}

// ============================================================================
// 2. Real PTY session lifecycle: env injection/scrubbing, capture, input
// ============================================================================

#[test]
#[serial]
fn session_env_injection_scrub_capture_and_input_zero_tmux() {
    let harness = MuxHarness::new();

    // Inject fake enclosing TMUX env vars BEFORE starting the daemon to prove
    // `gato __muxd` scrubs $TMUX and $TMUX_PANE from spawned panes.
    harness.env.set("TMUX", "/tmp/outer-fake-tmux,99999,0");
    harness.env.set("TMUX_PANE", "%77");
    harness.start_daemon();

    let wd = harness.home.to_string_lossy().into_owned();

    // 2a. Verify $GATO_MUX_SESSION injected and $TMUX / $TMUX_PANE scrubbed
    let env_sess_name = "aoe_dev_envcheck_22222222";
    let env_sess = Session::from_name(env_sess_name);
    env_sess
        .create_with_size(
            &wd,
            Some(
                r#"sh -c 'printf "GMS=%s|TMUX=%s|TP=%s|ENV_DONE\n" "${GATO_MUX_SESSION:-MISSING}" "${TMUX:-SCRUBBED}" "${TMUX_PANE:-SCRUBBED}"; sleep 30'"#,
            ),
            Some((110, 30)),
            "default",
        )
        .expect("create env check session");

    let expected_line = format!("GMS={env_sess_name}|TMUX=SCRUBBED|TP=SCRUBBED|ENV_DONE");
    let mut captured_env = String::new();
    wait_until(Duration::from_secs(5), "env output appears", || {
        captured_env = env_sess.capture_pane_full().unwrap_or_default();
        captured_env.contains(&expected_line)
    });
    assert!(
        captured_env.contains(&expected_line),
        "expected `{expected_line}` in:\n{captured_env}"
    );
    let tty = env_sess.pane_tty().expect("native pane_tty");
    assert!(
        tty.starts_with("/dev/"),
        "expected real PTY slave device path, got: {tty}"
    );
    env_sess.kill().expect("kill env session");

    // 2b. Verify capture_pane (ANSI), capture_pane_full (plain), capture_pane_with_cursor,
    //     plus direct MuxClient::capture (Plain & Ansi) and all 4 input paths.
    let io_name = "aoe_dev_io_33333333";
    let io_sess = Session::from_name(io_name);
    io_sess
        .create_with_size(
            &wd,
            Some(r#"sh -c 'printf "\033[31mANSI_COLOR_BANNER\033[0m\n"; exec /bin/sh'"#),
            Some((100, 30)),
            "default",
        )
        .expect("create interactive sh session");

    wait_until(Duration::from_secs(5), "ANSI banner renders", || {
        io_sess
            .capture_pane_full()
            .map(|s| s.contains("ANSI_COLOR_BANNER"))
            .unwrap_or(false)
    });

    let ansi_cap = io_sess.capture_pane(50).expect("capture_pane ANSI");
    assert!(
        ansi_cap.contains("ANSI_COLOR_BANNER") && ansi_cap.contains("\x1b["),
        "expected ANSI escape sequences in capture_pane:\n{ansi_cap:?}"
    );

    let plain_cap = io_sess
        .capture_pane_full()
        .expect("capture_pane_full plain");
    assert!(
        plain_cap.contains("ANSI_COLOR_BANNER") && !plain_cap.contains("\x1b["),
        "expected plain text without escapes in capture_pane_full:\n{plain_cap:?}"
    );

    let (with_cur_text, cur_opt) = io_sess
        .capture_pane_with_cursor(50)
        .expect("capture_pane_with_cursor");
    assert!(with_cur_text.contains("ANSI_COLOR_BANNER"));
    let cur = cur_opt.expect("native cursor metadata");
    assert_eq!(cur.pane_width, 100);
    assert_eq!(cur.pane_height, 30);
    assert!(cur.position_reliable);

    let mut client = harness.client();
    let plain_rpc = client
        .capture(io_name, Some(50), CaptureFormat::Plain, true)
        .expect("MuxClient plain capture");
    assert!(plain_rpc.text.contains("ANSI_COLOR_BANNER") && !plain_rpc.text.contains("\x1b["));
    let ansi_rpc = client
        .capture(io_name, Some(50), CaptureFormat::Ansi, true)
        .expect("MuxClient ansi capture");
    assert!(ansi_rpc.text.contains("ANSI_COLOR_BANNER") && ansi_rpc.text.contains("\x1b["));

    // Input 1: send_raw_bytes
    io_sess
        .send_raw_bytes(b"echo RAW_BYTES_MARKER_1\r")
        .expect("send_raw_bytes");
    wait_until(Duration::from_secs(5), "RAW_BYTES_MARKER_1 output", || {
        io_sess
            .capture_pane_full()
            .map(|s| has_exact_line(&s, "RAW_BYTES_MARKER_1"))
            .unwrap_or(false)
    });

    // Input 2: paste_text
    io_sess
        .paste_text("echo PASTE_TEXT_MARKER_2\n")
        .expect("paste_text");
    wait_until(Duration::from_secs(5), "PASTE_TEXT_MARKER_2 output", || {
        io_sess
            .capture_pane_full()
            .map(|s| has_exact_line(&s, "PASTE_TEXT_MARKER_2"))
            .unwrap_or(false)
    });

    // Input 3: send_keys_with_delay (both short <16B literal path and >=16B paste path)
    io_sess
        .send_keys_with_delay("echo SK_SHORT", 10)
        .expect("send_keys_with_delay short");
    wait_until(Duration::from_secs(5), "SK_SHORT output", || {
        io_sess
            .capture_pane_full()
            .map(|s| has_exact_line(&s, "SK_SHORT"))
            .unwrap_or(false)
    });

    io_sess
        .send_keys_with_delay("echo SEND_KEYS_DELAY_LONG_MARKER_3", 25)
        .expect("send_keys_with_delay long");
    wait_until(
        Duration::from_secs(5),
        "SEND_KEYS_DELAY_LONG_MARKER_3 output",
        || {
            io_sess
                .capture_pane_full()
                .map(|s| has_exact_line(&s, "SEND_KEYS_DELAY_LONG_MARKER_3"))
                .unwrap_or(false)
        },
    );

    // Input 4: send_key_tokens
    io_sess
        .send_key_tokens(&[
            KeyToken::Literal("echo KEY_TOKENS_MARKER_4"),
            KeyToken::Named("Enter"),
        ])
        .expect("send_key_tokens");
    wait_until(Duration::from_secs(5), "KEY_TOKENS_MARKER_4 output", || {
        io_sess
            .capture_pane_full()
            .map(|s| has_exact_line(&s, "KEY_TOKENS_MARKER_4"))
            .unwrap_or(false)
    });

    io_sess.kill().expect("kill io session");
}

// ============================================================================
// 3. Resize arbitration: Fullscreen beats Preview (and Web)
// ============================================================================

#[test]
#[serial]
fn resize_arbitration_fullscreen_beats_preview() {
    let harness = MuxHarness::new();
    harness.start_daemon();

    let wd = harness.home.to_string_lossy().into_owned();
    let name = "aoe_dev_resize_44444444";
    let sess = Session::from_name(name);
    sess.create_with_size(&wd, Some("sh -c 'sleep 30'"), Some((100, 30)), "default")
        .expect("create resize session");

    // Attach a Fullscreen client at 140x45
    let mut fs_stream = UnixStream::connect(&harness.socket).expect("connect fullscreen stream");
    fs_stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    fs_stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .expect("set write timeout");
    write_control_sync(
        &mut fs_stream,
        &ClientReq::Attach {
            name: name.to_string(),
            role: ClientRole::Fullscreen,
            cols: 140,
            rows: 45,
            want_snapshot: true,
        },
    )
    .expect("send Attach(Fullscreen)");

    match read_control_sync::<_, DaemonResp>(&mut fs_stream).expect("read Snapshot") {
        DaemonResp::Snapshot { cols, rows, .. } => {
            assert_eq!((cols, rows), (140, 45));
        }
        other => panic!("expected Snapshot, got {other:?}"),
    }

    let mut client = harness.client();
    let meta = client
        .metadata(Some(vec![name.to_string()]))
        .expect("metadata while attached");
    assert_eq!(meta.len(), 1);
    assert_eq!((meta[0].cols, meta[0].rows), (140, 45));
    assert_eq!(meta[0].attached_clients, 1);
    assert!(sess.is_attached());

    // Lower-priority Preview and Web resizes must NOT shrink Fullscreen geometry
    client
        .resize(name, 60, 20, ClientRole::Preview, None)
        .expect("preview resize RPC");
    sess.resize_window(55, 18);
    client
        .resize(name, 75, 22, ClientRole::Web, None)
        .expect("web resize RPC");

    let meta_after_preview = client
        .metadata(Some(vec![name.to_string()]))
        .expect("metadata after preview resize");
    assert_eq!(
        (meta_after_preview[0].cols, meta_after_preview[0].rows),
        (140, 45),
        "preview/web resize must never shrink active fullscreen pane"
    );

    // Fullscreen resize itself succeeds
    client
        .resize(name, 128, 42, ClientRole::Fullscreen, None)
        .expect("fullscreen resize RPC");
    let meta_after_fs = client
        .metadata(Some(vec![name.to_string()]))
        .expect("metadata after fullscreen resize");
    assert_eq!((meta_after_fs[0].cols, meta_after_fs[0].rows), (128, 42));

    // Detach fullscreen client -> Preview resize is now allowed
    write_control_sync(&mut fs_stream, &ClientReq::Detach).expect("send Detach");
    drop(fs_stream);

    wait_until(Duration::from_secs(3), "fullscreen client detaches", || {
        client
            .metadata(Some(vec![name.to_string()]))
            .ok()
            .and_then(|v| v.into_iter().next())
            .is_some_and(|m| m.attached_clients == 0)
    });
    assert!(!sess.is_attached());

    client
        .resize(name, 84, 26, ClientRole::Preview, None)
        .expect("preview resize after detach");
    let meta_detached = client
        .metadata(Some(vec![name.to_string()]))
        .expect("metadata after detached preview resize");
    assert_eq!((meta_detached[0].cols, meta_detached[0].rows), (84, 26));

    sess.kill().expect("kill resize session");
}

// ============================================================================
// 4. VtChannel live preview stream + try_send_input + Osc52Channel (no pipe-pane)
// ============================================================================

#[test]
#[serial]
fn vt_channel_live_preview_input_and_osc52_zero_pipe_pane() {
    let harness = MuxHarness::new();
    harness.start_daemon();

    let wd = harness.home.to_string_lossy().into_owned();
    let name = "aoe_dev_vtosc_55555555";
    let sess = Session::from_name(name);
    sess.create_with_size(&wd, Some("/bin/sh"), Some((96, 28)), "default")
        .expect("create vt/osc52 session");

    // Acquire BOTH VtChannel and Osc52Channel concurrently (multi-viewer fan-out,
    // zero pipe-pane exclusivity, zero tmux).
    let vt = VtChannel::acquire(name).expect("VtChannel::acquire under native mux");
    let osc52 = Osc52Channel::acquire(name).expect("Osc52Channel::acquire under native mux");
    assert!(vt.is_alive());
    assert!(osc52.is_alive());

    let mut seen_clip_seq = osc52.clipboard_sequence();

    // Send input through VtChannel via try_send_input (zero forks)
    assert!(
        try_send_input(name, b"echo VT_LIVE_PREVIEW_OK\r"),
        "try_send_input should write directly down native MuxPreviewStream"
    );

    let mut sampled_text = String::new();
    let mut sampled_cursor = None;
    wait_until(Duration::from_secs(5), "VtChannel sees live output", || {
        if let Some((text, cur)) = vt.sample(100) {
            if text.contains("VT_LIVE_PREVIEW_OK") {
                sampled_text = text;
                sampled_cursor = cur;
                return sampled_text
                    .lines()
                    .any(|l| strip_ansi_csi(l).trim() == "VT_LIVE_PREVIEW_OK");
            }
        }
        false
    });
    let cur = sampled_cursor.expect("VtChannel cursor");
    assert_eq!(cur.pane_width, 96);
    assert_eq!(cur.pane_height, 28);

    // Emit OSC 52 clipboard sequence from inside the pane:
    // base64("hello-native-mux-clip") = "aGVsbG8tbmF0aXZlLW11eC1jbGlw"
    assert!(try_send_input(
        name,
        b"printf '\\033]52;c;aGVsbG8tbmF0aXZlLW11eC1jbGlw\\007'\r"
    ));

    let mut vt_clip = None;
    let mut osc_clip = None;
    wait_until(
        Duration::from_secs(5),
        "both VtChannel and Osc52Channel capture OSC 52 clipboard",
        || {
            if vt_clip.is_none() {
                vt_clip = vt.take_clipboard();
            }
            if osc_clip.is_none() {
                osc_clip = osc52.clipboard_after(&mut seen_clip_seq);
            }
            vt_clip.is_some() && osc_clip.is_some()
        },
    );
    assert_eq!(vt_clip.as_deref(), Some("hello-native-mux-clip"));
    assert_eq!(osc_clip.as_deref(), Some("hello-native-mux-clip"));

    drop(osc52);
    drop(vt);
    sess.kill().expect("kill vt/osc52 session");
}

// ============================================================================
// 5. remain-on-exit (exit 42 -> PaneProbe::Dead -> capture -> respawn -> kill)
// ============================================================================

#[test]
#[serial]
fn remain_on_exit_dead_pane_respawn_and_kill() {
    let harness = MuxHarness::new();
    harness.start_daemon();

    let wd = harness.home.to_string_lossy().into_owned();
    let name = "aoe_dev_dead_66666666";
    let sess = Session::from_name(name);
    sess.create_with_size(
        &wd,
        Some("sh -c 'echo CRASH_TAIL_EXIT_42; exit 42'"),
        Some((90, 24)),
        "default",
    )
    .expect("create exiting session");

    wait_until(Duration::from_secs(5), "pane transitions to Dead", || {
        probe_pane(name) == PaneProbe::Dead
    });

    assert!(sess.exists(), "dead pane must remain registered");
    assert!(sess.is_pane_dead());

    let mut client = harness.client();
    let meta = client
        .metadata(Some(vec![name.to_string()]))
        .expect("dead pane metadata");
    assert_eq!(meta.len(), 1);
    assert!(meta[0].dead);
    assert_eq!(meta[0].exit_code, Some(42));

    // Final output remains capturable after child exit
    let final_plain = sess.capture_pane_full().expect("capture dead pane");
    assert!(
        final_plain.contains("CRASH_TAIL_EXIT_42"),
        "expected crash tail preserved on dead pane:\n{final_plain}"
    );
    let cap_rpc = client
        .capture(name, Some(50), CaptureFormat::Plain, true)
        .expect("MuxClient capture dead pane");
    assert!(cap_rpc.dead);
    assert_eq!(cap_rpc.exit_code, Some(42));
    assert!(cap_rpc.text.contains("CRASH_TAIL_EXIT_42"));

    // Respawn dead pane cleanly
    let respawned = sess
        .respawn_dead_pane(&wd, Some("sh -c 'echo RESPAWNED_ALIVE_MARKER; sleep 30'"))
        .expect("respawn_dead_pane");
    assert!(
        respawned,
        "respawn_dead_pane should return true for dead pane"
    );

    assert_eq!(probe_pane(name), PaneProbe::Alive);
    assert!(!sess.is_pane_dead());

    wait_until(
        Duration::from_secs(5),
        "respawned pane produces fresh output",
        || {
            sess.capture_pane_full()
                .map(|s| s.contains("RESPAWNED_ALIVE_MARKER"))
                .unwrap_or(false)
        },
    );

    let meta_alive = client
        .metadata(Some(vec![name.to_string()]))
        .expect("metadata after respawn");
    assert_eq!(meta_alive.len(), 1);
    assert!(!meta_alive[0].dead);
    assert_eq!(meta_alive[0].exit_code, None);

    // Kill terminates and removes session completely
    sess.kill().expect("kill respawned session");
    assert_eq!(probe_pane(name), PaneProbe::Missing);
    assert!(!sess.exists());
    let remaining = client.list_sessions().expect("list_sessions after kill");
    assert!(!remaining.iter().any(|s| s == name));
}

// ============================================================================
// 6. Hidden env + user options (`@aoe_title`, etc.)
// ============================================================================

#[test]
#[serial]
fn hidden_env_and_user_options() {
    let harness = MuxHarness::new();
    harness.start_daemon();

    let wd = harness.home.to_string_lossy().into_owned();
    let name = "aoe_dev_meta_77777777";
    let sess = Session::from_name(name);
    sess.create_with_size(&wd, Some("sh -c 'sleep 30'"), Some((80, 24)), "default")
        .expect("create metadata session");

    // Hidden env: set -> get_env_uncached & get_hidden_env -> overwrite -> remove
    set_hidden_env(name, AOE_INSTANCE_ID_KEY, "inst-native-alpha").expect("set_hidden_env");
    assert_eq!(
        get_env_uncached(name, AOE_INSTANCE_ID_KEY).as_deref(),
        Some("inst-native-alpha")
    );
    assert_eq!(
        get_hidden_env(name, AOE_INSTANCE_ID_KEY).as_deref(),
        Some("inst-native-alpha")
    );

    set_hidden_env(name, AOE_INSTANCE_ID_KEY, "inst-native-beta").expect("overwrite hidden env");
    assert_eq!(
        get_env_uncached(name, AOE_INSTANCE_ID_KEY).as_deref(),
        Some("inst-native-beta")
    );
    assert_eq!(
        get_hidden_env(name, AOE_INSTANCE_ID_KEY).as_deref(),
        Some("inst-native-beta")
    );

    remove_hidden_env(name, AOE_INSTANCE_ID_KEY).expect("remove_hidden_env");
    assert_eq!(get_env_uncached(name, AOE_INSTANCE_ID_KEY), None);
    assert_eq!(get_hidden_env(name, AOE_INSTANCE_ID_KEY), None);

    // User options via status_bar::apply_all_tmux_options + MuxClient::get_option/set_option
    status_bar::apply_all_tmux_options(
        name,
        "Native Mux Demo",
        Some("feat/ghostty-mux"),
        None,
        "default",
    );

    let mut client = harness.client();
    assert_eq!(
        client
            .get_option(name, "@aoe_title")
            .expect("get @aoe_title")
            .as_deref(),
        Some("Native Mux Demo")
    );
    assert_eq!(
        client
            .get_option(name, "@aoe_branch")
            .expect("get @aoe_branch")
            .as_deref(),
        Some("feat/ghostty-mux")
    );

    // get_session_info_for_current reads from native mux using GATO_MUX_SESSION
    harness.env.set(GATO_MUX_SESSION_ENV, name);
    let info =
        status_bar::get_session_info_for_current().expect("session info via GATO_MUX_SESSION");
    assert_eq!(info.title, "Native Mux Demo");
    assert_eq!(info.branch.as_deref(), Some("feat/ghostty-mux"));
    harness.env.remove(GATO_MUX_SESSION_ENV);

    client
        .set_option(name, "@aoe_title", None)
        .expect("unset @aoe_title");
    assert_eq!(
        client
            .get_option(name, "@aoe_title")
            .expect("get unset @aoe_title"),
        None
    );

    sess.kill().expect("kill metadata session");
}

// ============================================================================
// 7. `gato chat` E2E delivery between two native mux sessions (zero tmux)
// ============================================================================

#[test]
#[serial]
fn gato_chat_e2e_delivery_between_two_native_sessions_zero_tmux() {
    let harness = MuxHarness::new();
    harness.start_daemon();

    let alice_dir = harness.home.join("proj-alice");
    let bob_dir = harness.home.join("proj-bob");
    std::fs::create_dir_all(&alice_dir).expect("mkdir proj-alice");
    std::fs::create_dir_all(&bob_dir).expect("mkdir proj-bob");

    let mut alice = Instance::new("alice", &alice_dir.to_string_lossy());
    alice.source_profile = "default".to_string();
    let mut bob = Instance::new("bob", &bob_dir.to_string_lossy());
    bob.source_profile = "default".to_string();

    let alice_id = alice.id.clone();
    let bob_id = bob.id.clone();

    let storage = Storage::new_unwatched("default").expect("open default profile storage");
    storage
        .update(|instances, _groups| {
            instances.push(alice);
            instances.push(bob);
            Ok(())
        })
        .expect("persist alice and bob instances");

    let alice_sess = Session::new(&alice_id, "alice").expect("alice session handle");
    let bob_sess = Session::new(&bob_id, "bob").expect("bob session handle");

    // Start Bob's native PTY echoing every line delivered to its stdin
    bob_sess
        .create_with_size(
            &bob_dir.to_string_lossy(),
            Some(
                r#"stty -echo; echo BOB_READY; while IFS= read -r line; do printf "BOB_RECV:%s\n" "$line"; done"#,
            ),
            Some((120, 30)),
            "default",
        )
        .expect("spawn bob native pane");

    wait_until(Duration::from_secs(5), "bob pane ready for input", || {
        bob_sess
            .capture_pane_full()
            .map(|s| has_exact_line(&s, "BOB_READY"))
            .unwrap_or(false)
    });

    // Start Alice's native PTY running `gato chat send bob ...` INSIDE the pane
    // with PATH=/usr/bin:/bin (zero tmux) and NO AOE_INSTANCE_ID/TMUX_PANE,
    // proving daemon-injected $GATO_MUX_SESSION identifies Alice end-to-end!
    let chat_msg = "hello from alice over native mux";
    let alice_cmd = format!(
        r#"PATH="{STRIPPED_PATH}" HOME="{home}" XDG_CONFIG_HOME="{xdg}" GATO_MUX=native GATO_MUX_SOCKET="{sock}" "{gato}" chat send bob "{msg}" --no-revive --json && echo ALICE_CHAT_SENT_OK; sleep 30"#,
        home = harness.home.display(),
        xdg = harness.xdg.display(),
        sock = harness.socket.display(),
        gato = GATO_BIN,
        msg = chat_msg,
    );
    alice_sess
        .create_with_size(
            &alice_dir.to_string_lossy(),
            Some(&alice_cmd),
            Some((120, 30)),
            "default",
        )
        .expect("spawn alice native pane");

    wait_until(
        Duration::from_secs(10),
        "alice finishes `gato chat send` cleanly",
        || {
            alice_sess
                .capture_pane_full()
                .map(|s| has_exact_line(&s, "ALICE_CHAT_SENT_OK"))
                .unwrap_or(false)
        },
    );

    // Verify Bob's live PTY received the attributed chat delivery
    let mut bob_capture = String::new();
    wait_until(
        Duration::from_secs(10),
        "bob PTY receives chat message from alice",
        || {
            bob_capture = bob_sess.capture_pane_full().unwrap_or_default();
            bob_capture.contains("BOB_RECV:") && bob_capture.contains(chat_msg)
        },
    );
    assert!(
        bob_capture.contains("alice") && bob_capture.contains(chat_msg),
        "expected attributed chat message from alice in bob's pane:\n{bob_capture}"
    );

    // Verify persisted chat inbox records sender as `alice` (auto-detected via $GATO_MUX_SESSION)
    let inbox = harness.run_gato_json(&["chat", "inbox", "--for", "bob", "--peek", "--json"]);
    let messages = inbox.as_array().expect("inbox JSON array");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0]["from_id"], alice_id);
    assert_eq!(messages[0]["from_title"], "alice");
    assert_eq!(messages[0]["to_id"], bob_id);
    assert_eq!(messages[0]["body"], chat_msg);
    assert_eq!(messages[0]["delivered"], true);

    alice_sess.kill().expect("kill alice session");
    bob_sess.kill().expect("kill bob session");
}

// ============================================================================
// 8. Backward compatibility: `GATO_MUX=tmux` reports `backend: "tmux"`
// ============================================================================

#[test]
#[serial]
fn gato_mux_tmux_backward_compat_status_json() {
    let harness = MuxHarness::new();

    let out = harness
        .gato_cmd()
        .env(GATO_MUX_ENV, "tmux")
        .args(["mux", "status", "--json"])
        .output()
        .expect("run gato mux status --json with GATO_MUX=tmux");
    assert!(
        out.status.success(),
        "gato mux status --json failed under GATO_MUX=tmux: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("parse tmux status JSON");
    assert_eq!(json["backend"], "tmux");
    assert_eq!(json["backend_env_override"], "tmux");
    // With PATH=/usr/bin:/bin (no tmux binary), tmux backend correctly reports available=false
    assert_eq!(json["available"], false);
}
