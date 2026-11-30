//! `aoe logs` - view the configured AoE log file with a pretty viewer.
//!
//! Resolves the path from `[logging].file_path`, picks the best available
//! viewer (lnav > bat > less > plain stdout), and prints a one-line tip when
//! `lnav` is missing so users know there's a better experience available.

use anyhow::Result;
use clap::Args;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Args)]
pub struct LogsArgs {
    /// Live-tail the log.
    #[arg(short = 'f', long)]
    pub follow: bool,

    /// Show only the last N lines (fallback viewers; lnav handles its own).
    #[arg(short = 'n', long, value_name = "N")]
    pub lines: Option<usize>,

    /// Skip viewer detection; write plain log to stdout.
    #[arg(long)]
    pub no_pager: bool,

    /// Print the resolved log file path and exit (no viewing).
    #[arg(long)]
    pub path: bool,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Viewer {
    Lnav,
    Bat,
    Less,
    PlainStdout,
}

pub(crate) fn resolved_log_path() -> Result<PathBuf> {
    let dir = crate::session::get_app_dir()?;
    let cfg = crate::session::load_config()
        .ok()
        .flatten()
        .map(|c| c.logging)
        .unwrap_or_default();
    Ok(crate::logging::resolve_log_path(&cfg, &dir))
}

pub fn detect_viewer(no_pager: bool) -> Viewer {
    if no_pager {
        return Viewer::PlainStdout;
    }
    if which::which("lnav").is_ok() {
        return Viewer::Lnav;
    }
    if which::which("bat").is_ok() {
        return Viewer::Bat;
    }
    if which::which("less").is_ok() {
        return Viewer::Less;
    }
    Viewer::PlainStdout
}

fn viewer_name(v: Viewer) -> &'static str {
    match v {
        Viewer::Lnav => "lnav",
        Viewer::Bat => "bat",
        Viewer::Less => "less",
        Viewer::PlainStdout => "plain stdout",
    }
}

#[tracing::instrument(target = "cli.logs", skip_all)]
pub fn run(args: LogsArgs) -> Result<()> {
    let target_path = resolved_log_path()?;

    if args.path {
        println!("{}", target_path.display());
        return Ok(());
    }

    if !target_path.exists() {
        eprintln!("{} does not exist (yet).", target_path.display());
        eprintln!("Tip: start `gato` (TUI) or `gato serve`, or run with AOE_LOG_LEVEL=debug.");
        return Ok(());
    }

    let viewer = detect_viewer(args.no_pager);
    if !args.no_pager && viewer != Viewer::Lnav && std::env::var_os("AOE_NO_LNAV_TIP").is_none() {
        eprintln!(
            "Tip: install `lnav` for color, level filters, and search (https://lnav.org). \
             Set AOE_NO_LNAV_TIP=1 to silence. Falling back to {}.",
            viewer_name(viewer)
        );
    }

    run_viewer(viewer, &target_path, &args)
}

fn run_viewer(viewer: Viewer, path: &Path, args: &LogsArgs) -> Result<()> {
    match viewer {
        Viewer::Lnav => {
            // lnav handles --follow natively and ignores --lines.
            Command::new("lnav").arg(path).status()?;
            Ok(())
        }
        Viewer::Bat => {
            // bat has no follow mode; downgrade to less +F or plain tail.
            if args.follow {
                let fallback = if which::which("less").is_ok() {
                    Viewer::Less
                } else {
                    Viewer::PlainStdout
                };
                return run_viewer(fallback, path, args);
            }
            if let Some(n) = args.lines {
                let content = read_last_n_lines(path, n)?;
                return pipe_through(
                    Command::new("bat").args(["--paging=always", "-l", "log"]),
                    &content,
                );
            }
            Command::new("bat")
                .args(["--paging=always", "-l", "log"])
                .arg(path)
                .status()?;
            Ok(())
        }
        Viewer::Less => {
            if args.follow {
                // `less +F` on a file can't seek to "last N"; route through
                // tail when --lines is set so the user only sees the recent
                // window plus live appends.
                if let Some(n) = args.lines {
                    return tail_pipe_into(path, n, Command::new("less").args(["-R", "+F"]));
                }
                Command::new("less")
                    .arg("-R")
                    .arg("+F")
                    .arg(path)
                    .status()?;
                return Ok(());
            }
            if let Some(n) = args.lines {
                let content = read_last_n_lines(path, n)?;
                return pipe_through(Command::new("less").arg("-R"), &content);
            }
            Command::new("less").arg("-R").arg(path).status()?;
            Ok(())
        }
        Viewer::PlainStdout => {
            if args.follow {
                let mut cmd = Command::new("tail");
                if let Some(n) = args.lines {
                    cmd.args(["-n", &n.to_string()]);
                }
                cmd.arg("-F").arg(path).status()?;
                return Ok(());
            }
            if let Some(n) = args.lines {
                let content = read_last_n_lines(path, n)?;
                print!("{}", content);
                return Ok(());
            }
            let mut file = std::fs::File::open(path)?;
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            std::io::copy(&mut file, &mut out)?;
            Ok(())
        }
    }
}

/// Read only the last `n` lines of `path` by scanning backwards in fixed-size
/// chunks from EOF, avoiding loading multi-megabyte logs into memory.
fn read_last_n_lines(path: &Path, n: usize) -> Result<String> {
    use std::io::{Read, Seek, SeekFrom};

    if n == 0 {
        return Ok(String::new());
    }

    let mut file = std::fs::File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len == 0 {
        return Ok(String::new());
    }

    const CHUNK_SIZE: usize = 8192;
    let mut buf = vec![0u8; CHUNK_SIZE];
    // Ignore a single final '\n' when counting line separators so a file ending
    // in '\n' counts N complete lines rather than N-1 plus a trailing empty.
    let mut scan_end = file_len;
    file.seek(SeekFrom::Start(file_len - 1))?;
    let mut last_byte = [0u8; 1];
    file.read_exact(&mut last_byte)?;
    if last_byte[0] == b'\n' {
        scan_end -= 1;
    }

    let mut remaining = scan_end;
    let mut newlines_found = 0usize;
    let mut start_offset = 0u64;

    'outer: while remaining > 0 {
        let to_read = (remaining as usize).min(CHUNK_SIZE);
        remaining -= to_read as u64;
        file.seek(SeekFrom::Start(remaining))?;
        file.read_exact(&mut buf[..to_read])?;

        for i in (0..to_read).rev() {
            if buf[i] == b'\n' {
                newlines_found += 1;
                if newlines_found == n {
                    start_offset = remaining + i as u64 + 1;
                    break 'outer;
                }
            }
        }
    }

    file.seek(SeekFrom::Start(start_offset))?;
    let mut tail = Vec::with_capacity((file_len - start_offset) as usize);
    file.read_to_end(&mut tail)?;
    Ok(String::from_utf8_lossy(&tail).into_owned())
}

pub fn last_n_lines(text: &str, n: usize) -> String {
    if n == 0 || text.is_empty() {
        return String::new();
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    if body.is_empty() {
        return String::new();
    }
    match body.rmatch_indices('\n').nth(n - 1) {
        Some((idx, _)) => text[idx + 1..].to_string(),
        None => text.to_string(),
    }
}

fn pipe_through(cmd: &mut Command, content: &str) -> Result<()> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = cmd.stdin(Stdio::piped()).spawn()?;
    if let Some(stdin) = child.stdin.as_mut() {
        let _ = stdin.write_all(content.as_bytes());
    }
    let _ = child.wait()?;
    Ok(())
}

/// Spawn `tail -n N -F path` and feed its stdout into `viewer`'s stdin so the
/// viewer keeps following live appends while only showing the last N lines.
/// Kills tail when the viewer exits so we don't leak a background tail.
fn tail_pipe_into(path: &Path, lines: usize, viewer: &mut Command) -> Result<()> {
    use std::process::Stdio;
    let mut tail = Command::new("tail")
        .args(["-n", &lines.to_string(), "-F"])
        .arg(path)
        .stdout(Stdio::piped())
        .spawn()?;
    let tail_out = tail.stdout.take().expect("piped stdout");
    let status = viewer.stdin(Stdio::from(tail_out)).status();
    let _ = tail.kill();
    let _ = tail.wait();
    status?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_viewer_no_pager_returns_plain_stdout() {
        assert_eq!(detect_viewer(true), Viewer::PlainStdout);
    }

    #[test]
    fn last_n_lines_returns_tail_and_preserves_trailing_newline() {
        let input = "a\nb\nc\nd\ne\n";
        assert_eq!(last_n_lines(input, 2), "d\ne\n");
    }

    #[test]
    fn last_n_lines_no_trailing_newline_in_input() {
        let input = "a\nb\nc";
        assert_eq!(last_n_lines(input, 2), "b\nc");
    }

    #[test]
    fn last_n_lines_zero_returns_empty() {
        assert_eq!(last_n_lines("a\nb\n", 0), "");
    }

    #[test]
    fn last_n_lines_n_larger_than_input_returns_full_input() {
        let input = "a\nb\n";
        assert_eq!(last_n_lines(input, 100), "a\nb\n");
    }

    #[test]
    fn last_n_lines_empty_input() {
        assert_eq!(last_n_lines("", 5), "");
    }

    #[test]
    fn read_last_n_lines_streams_tail_across_chunk_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.log");
        // Write > 20 KiB so the 8 KiB backward scanner spans multiple chunks.
        let mut content = String::new();
        for i in 0..500 {
            content.push_str(&format!("line-{i:04}: {}\n", "x".repeat(40)));
        }
        std::fs::write(&path, &content).unwrap();

        let tail = read_last_n_lines(&path, 3).unwrap();
        assert_eq!(tail, last_n_lines(&content, 3));
        assert_eq!(tail.lines().count(), 3);
        assert!(tail.contains("line-0499:"));
        assert!(tail.contains("line-0497:"));
        assert!(!tail.contains("line-0496:"));

        assert_eq!(read_last_n_lines(&path, 0).unwrap(), "");
    }

    #[test]
    fn read_last_n_lines_handles_empty_and_no_trailing_newline() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty.log");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(read_last_n_lines(&empty, 5).unwrap(), "");

        let no_nl = dir.path().join("no_nl.log");
        std::fs::write(&no_nl, "a\nb\nc").unwrap();
        assert_eq!(read_last_n_lines(&no_nl, 2).unwrap(), "b\nc");
        assert_eq!(read_last_n_lines(&no_nl, 10).unwrap(), "a\nb\nc");
    }
}
