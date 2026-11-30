//! Clipboard write for preview drag-select.
//!
//! Two paths fire on every copy:
//!
//! 1. **Platform subprocess** — `pbcopy` on macOS, `wl-copy` on Wayland,
//!    `xclip`/`xsel` on X11. This is the load-bearing path when AoE
//!    runs locally: it's how every other terminal app copies, it
//!    doesn't care whether the process owns a GUI handle, and it
//!    survives the TUI dropping back into raw mode mid-write.
//! 2. **OSC 52** — `\x1b]52;c;<base64>\x07` written to stdout, wrapped
//!    in tmux's DCS passthrough when `$TMUX` is set. This is what
//!    carries the bytes back through SSH and Mosh, and through tmux
//!    when `allow-passthrough on` is configured (default on tmux 3.3+).
//!
//! Both are best-effort: OSC 52 gives us no acknowledgement, and the
//! subprocess binaries may not exist on a stripped-down system. Each
//! path's outcome is logged at `tracing::info` so a future "clipboard
//! didn't update" bug report can be diagnosed with
//! `AGENT_OF_EMPIRES_DEBUG=1`.
use std::io::Write;
use std::process::{Command, Stdio};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;

/// Maximum OSC 52 payload (raw bytes before base64). Many terminals
/// cap the sequence around 100 KiB; we pick 1 MiB so single-screen
/// selections always fit and oversized selections truncate cleanly
/// instead of corrupting the terminal stream.
const MAX_BYTES: usize = 1024 * 1024;

/// Truncate `text` to at most `max_bytes` bytes without splitting a UTF-8
/// scalar value.
fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let slice = &text.as_bytes()[..max_bytes];
    match std::str::from_utf8(slice) {
        Ok(s) => s,
        Err(e) => std::str::from_utf8(&slice[..e.valid_up_to()]).unwrap_or(""),
    }
}

/// Push `text` to the user's clipboard via every mechanism this
/// platform supports. Returns the number of bytes (post-truncation)
/// emitted.
pub fn copy_to_clipboard(text: &str) -> usize {
    let truncated_str = truncate_utf8(text, MAX_BYTES);
    let valid_bytes = truncated_str.as_bytes();

    // Offload the clipboard subprocess so the UI thread never blocks on pipe
    // writes (>64 KiB) or exit polling (up to 500ms-1.5s across fallbacks).
    let subprocess_spawned = spawn_subprocess_copy(truncated_str.to_string());
    let osc52 = write_osc52(valid_bytes);

    tracing::info!(
        target: "tui.clipboard",
        bytes = valid_bytes.len(),
        subprocess_spawned,
        osc52_ok = osc52.is_ok(),
        "preview drag-select copy"
    );

    valid_bytes.len()
}

fn spawn_subprocess_copy(text: String) -> bool {
    std::thread::Builder::new()
        .name("gato-clipboard".to_string())
        .spawn(move || {
            let result = try_subprocess(&text);
            tracing::debug!(
                target: "tui.clipboard",
                bytes = text.len(),
                subprocess = ?result,
                "background clipboard subprocess finished"
            );
        })
        .is_ok()
}

/// Run a platform-specific clipboard subprocess. `Ok(cmd_name)` on
/// success so the caller can show which one landed; `Err(reason)`
/// otherwise.
#[cfg(target_os = "macos")]
fn try_subprocess(text: &str) -> Result<&'static str, String> {
    run_subprocess("pbcopy", &[], text)
}

#[cfg(target_os = "linux")]
fn try_subprocess(text: &str) -> Result<&'static str, String> {
    let mut last_err: Option<String> = None;
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        match run_subprocess("wl-copy", &[], text) {
            Ok(name) => return Ok(name),
            Err(reason) => last_err = Some(reason),
        }
    }
    match run_subprocess("xclip", &["-selection", "clipboard"], text) {
        Ok(name) => Ok(name),
        Err(xclip_err) => match run_subprocess("xsel", &["--clipboard", "--input"], text) {
            Ok(name) => Ok(name),
            Err(xsel_err) => Err(last_err
                .map(|e| format!("{e}; {xclip_err}; {xsel_err}"))
                .unwrap_or_else(|| format!("{xclip_err}; {xsel_err}"))),
        },
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn try_subprocess(_text: &str) -> Result<&'static str, String> {
    Err("no subprocess clipboard for this platform".to_string())
}

/// Upper bound on how long we wait for a clipboard subprocess to
/// finish. `pbcopy` / `wl-copy` / `xclip` normally exit in low
/// milliseconds; anything slower is a sign that the helper is hung
/// (no display server, X selection contention, etc.), and the
/// drag-select UX is much better off killing the helper and falling
/// through to OSC 52 than freezing the TUI on `child.wait()`.
const SUBPROCESS_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

fn write_all_with_deadline(
    mut stdin: std::process::ChildStdin,
    bytes: &[u8],
    deadline: std::time::Instant,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = stdin.as_raw_fd();
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags >= 0 {
            let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) };
        }
        let mut written = 0usize;
        while written < bytes.len() {
            match stdin.write(&bytes[written..]) {
                Ok(0) => return Err("stdin closed early".to_string()),
                Ok(n) => written += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let Some(remaining) =
                        deadline.checked_duration_since(std::time::Instant::now())
                    else {
                        return Err(format!("stdin write timed out after {:?}", SUBPROCESS_WAIT));
                    };
                    let mut pfd = libc::pollfd {
                        fd,
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    let timeout_ms = remaining.as_millis().min(i32::MAX as u128) as libc::c_int;
                    let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms.max(1)) };
                    if rc < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(format!("stdin poll: {err}"));
                    }
                    if rc == 0 {
                        return Err(format!("stdin write timed out after {:?}", SUBPROCESS_WAIT));
                    }
                    if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
                        return Err("stdin pipe closed".to_string());
                    }
                }
                Err(e) => return Err(format!("stdin write: {e}")),
            }
        }
        drop(stdin);
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let _ = deadline;
        stdin
            .write_all(bytes)
            .map_err(|e| format!("stdin write: {e}"))?;
        drop(stdin);
        Ok(())
    }
}

fn run_subprocess(cmd: &'static str, args: &[&str], text: &str) -> Result<&'static str, String> {
    let mut child = match Command::new(cmd)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return Err(format!("{cmd} spawn: {e}")),
    };
    let deadline = std::time::Instant::now() + SUBPROCESS_WAIT;
    if let Some(stdin) = child.stdin.take() {
        if let Err(e) = write_all_with_deadline(stdin, text.as_bytes(), deadline) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{cmd} {e}"));
        }
        // Drop closed stdin, signalling EOF to the helper so it exits its
        // read loop instead of waiting for more bytes.
    }
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return if status.success() {
                    Ok(cmd)
                } else {
                    Err(format!("{cmd} exit {status}"))
                };
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("{cmd} timed out after {:?}", SUBPROCESS_WAIT));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(format!("{cmd} wait: {e}")),
        }
    }
}

fn format_osc52(bytes: &[u8], in_tmux: bool) -> String {
    let encoded = STANDARD.encode(bytes);
    if in_tmux {
        // Tmux DCS passthrough: \x1bPtmux;<escaped inner>\x1b\\
        // where each ESC inside the inner sequence is doubled.
        // OSC 52 contains exactly one ESC (the opening), so we
        // emit it as `\x1b\x1b]52;c;...;\x07`.
        format!("\x1bPtmux;\x1b\x1b]52;c;{encoded}\x07\x1b\\\x1b]52;c;{encoded}\x07")
    } else {
        format!("\x1b]52;c;{encoded}\x07")
    }
}

/// Write OSC 52 to stdout, wrapping in tmux's DCS passthrough when
/// `$TMUX` is set. Without the passthrough wrapper, tmux either
/// swallows the escape (default `set-clipboard off`) or buffers it
/// internally without forwarding to the parent terminal — neither
/// of which puts bytes on the user's local clipboard. The wrapper
/// (`\x1bPtmux;\x1b<inner>\x1b\\`) tells tmux to pass the inner
/// sequence through verbatim, provided `set -g allow-passthrough on`
/// is in the user's tmux.conf (default on tmux 3.3+).
///
/// We emit BOTH the plain and the wrapped form: the wrapped form
/// reaches the parent terminal through tmux passthrough; the plain
/// form covers the case where the user isn't in tmux despite
/// `$TMUX` being set (e.g. forwarded env var from a previous shell)
/// and any terminal that ignores tmux DCS sequences will just drop
/// the wrapped one as garbage.
fn write_osc52(bytes: &[u8]) -> std::io::Result<()> {
    let in_tmux = std::env::var_os("TMUX").is_some();
    let payload = format_osc52(bytes, in_tmux);
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(payload.as_bytes())?;
    stdout.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_utf8_preserves_multibyte_boundary_at_limit() {
        // 'é' is 2 bytes, '😀' is 4 bytes.
        let s = "abc😀";
        assert_eq!(s.len(), 7);
        assert_eq!(truncate_utf8(s, 7), "abc😀");
        assert_eq!(truncate_utf8(s, 6), "abc");
        assert_eq!(truncate_utf8(s, 4), "abc");
        assert_eq!(truncate_utf8(s, 3), "abc");

        // Verify at MAX_BYTES with a 4-byte emoji straddling the boundary.
        let prefix = "a".repeat(MAX_BYTES - 2);
        let input = format!("{prefix}😀tail");
        let truncated = truncate_utf8(&input, MAX_BYTES);
        assert_eq!(truncated.len(), MAX_BYTES - 2);
        assert_eq!(truncated, prefix);
        assert!(std::str::from_utf8(truncated.as_bytes()).is_ok());
    }

    #[test]
    fn format_osc52_emits_plain_and_tmux_dcs_framing() {
        let plain = format_osc52(b"hello", false);
        assert_eq!(plain, "\x1b]52;c;aGVsbG8=\x07");

        let tmux = format_osc52(b"hello", true);
        assert_eq!(
            tmux,
            "\x1bPtmux;\x1b\x1b]52;c;aGVsbG8=\x07\x1b\\\x1b]52;c;aGVsbG8=\x07"
        );
    }
}
