//! `gato mux` command implementation for inspecting and controlling the native
//! Ghostty/PTY multiplexer daemon (`gato __muxd`).

use anyhow::Result;
use clap::{Args, Subcommand};

use crate::mux::client::{ensure_daemon_running, probe_daemon, MuxClient};
use crate::mux::ghostty_vt::probe_ghostty_vt_library;
use crate::mux::vt_backend::active_vt_backend_name;

#[derive(Subcommand)]
pub enum MuxCommands {
    /// Show active multiplexer backend, daemon status, VT engine, and socket path
    Status(MuxJsonArgs),

    /// Start the native mux daemon (`gato __muxd`) if it is not already running
    Start(MuxJsonArgs),

    /// Gracefully stop the running native mux daemon (`gato __muxd`)
    Stop(MuxJsonArgs),

    /// List live panes hosted by the native mux daemon
    #[command(visible_alias = "list")]
    Ls(MuxJsonArgs),
}

#[derive(Args, Debug, Default, Clone)]
pub struct MuxJsonArgs {
    /// Output machine-readable JSON
    #[arg(long)]
    pub json: bool,
}

#[tracing::instrument(target = "mux.cli", skip_all)]
pub fn run(command: MuxCommands) -> Result<()> {
    match command {
        MuxCommands::Status(args) => run_status(args),
        MuxCommands::Start(args) => run_start(args),
        MuxCommands::Stop(args) => run_stop(args),
        MuxCommands::Ls(args) => run_ls(args),
    }
}

fn run_status(args: MuxJsonArgs) -> Result<()> {
    let backend = crate::mux::active_backend();
    let backend_env_override = std::env::var(crate::mux::GATO_MUX_ENV).ok();
    let sock = crate::mux::socket_path();
    let configured_vt = crate::mux::active_vt_engine();
    let local_vt_engine = active_vt_backend_name(configured_vt);
    let local_ghostty_lib = probe_ghostty_vt_library();
    let detach_key = crate::mux::detach_key_display();

    let probe = probe_daemon(&sock).ok();
    let daemon_running = probe.is_some();
    let daemon_pid = probe.as_ref().map(|p| p.pid);
    let pane_count = probe.as_ref().map(|p| p.pane_count);
    let effective_vt = probe
        .as_ref()
        .map(|p| p.vt_backend.clone())
        .unwrap_or_else(|| local_vt_engine.to_string());
    let effective_ghostty_lib = probe
        .as_ref()
        .and_then(|p| p.ghostty_lib.clone())
        .or(local_ghostty_lib);

    if args.json {
        let payload = serde_json::json!({
            "backend": backend.as_str(),
            "backend_env_override": backend_env_override,
            "available": crate::mux::is_available(),
            "socket": sock.to_string_lossy(),
            "daemon_running": daemon_running,
            "daemon_pid": daemon_pid,
            "pane_count": pane_count.unwrap_or(0),
            "vt_engine_mode": configured_vt.as_str(),
            "vt_engine": effective_vt,
            "ghostty_vt_library": effective_ghostty_lib,
            "detach_key": detach_key,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }

    println!("Backend:     {}", backend.as_str());
    if let Some(env_val) = backend_env_override {
        println!("Env override: {}={}", crate::mux::GATO_MUX_ENV, env_val);
    }
    println!("Socket:      {}", sock.display());
    if let Some(info) = probe {
        println!(
            "Daemon:      running (pid {}, {} pane{})",
            info.pid,
            info.pane_count,
            if info.pane_count == 1 { "" } else { "s" }
        );
    } else {
        println!("Daemon:      stopped");
    }
    println!(
        "VT engine:   {} (mode: {})",
        effective_vt,
        configured_vt.as_str()
    );
    match effective_ghostty_lib {
        Some(path) => println!("libghostty:  {path}"),
        None => println!(
            "libghostty:  not installed (using vt100 fallback; see scripts/install-libghostty-vt.sh)"
        ),
    }
    println!("Detach key:  {detach_key}");
    Ok(())
}

fn run_start(args: MuxJsonArgs) -> Result<()> {
    let sock = crate::mux::socket_path();
    let already_running = probe_daemon(&sock).is_ok();
    ensure_daemon_running(&sock)?;
    let info = probe_daemon(&sock)?;

    if args.json {
        let payload = serde_json::json!({
            "started": !already_running,
            "already_running": already_running,
            "socket": sock.to_string_lossy(),
            "pid": info.pid,
            "vt_engine": info.vt_backend,
            "ghostty_vt_library": info.ghostty_lib,
            "pane_count": info.pane_count,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else if already_running {
        println!(
            "Mux daemon already running (pid {}, vt: {}, socket: {})",
            info.pid,
            info.vt_backend,
            sock.display()
        );
    } else {
        println!(
            "Started mux daemon (pid {}, vt: {}, socket: {})",
            info.pid,
            info.vt_backend,
            sock.display()
        );
    }
    Ok(())
}

fn run_stop(args: MuxJsonArgs) -> Result<()> {
    let sock = crate::mux::socket_path();
    let stopped = match MuxClient::connect_existing(&sock) {
        Ok(mut client) => {
            client.shutdown()?;
            true
        }
        Err(_) => false,
    };

    if args.json {
        let payload = serde_json::json!({
            "stopped": stopped,
            "socket": sock.to_string_lossy(),
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else if stopped {
        println!("Stopped mux daemon ({})", sock.display());
    } else {
        println!("Mux daemon is not running ({})", sock.display());
    }
    Ok(())
}

fn run_ls(args: MuxJsonArgs) -> Result<()> {
    let sock = crate::mux::socket_path();
    let panes = match MuxClient::connect_existing(&sock) {
        Ok(mut client) => client.metadata(None)?,
        Err(_) => Vec::new(),
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&panes)?);
        return Ok(());
    }

    if panes.is_empty() {
        println!("No native mux panes.");
        return Ok(());
    }

    println!(
        "{:<28} {:<10} {:<14} {:<8} {:<9} {:<4} {}",
        "NAME", "STATE", "COMMAND", "PID", "SIZE", "ATT", "TITLE"
    );
    for pane in panes {
        let state = if pane.dead {
            match pane.exit_code {
                Some(code) => format!("dead({code})"),
                None => "dead".to_string(),
            }
        } else {
            "alive".to_string()
        };
        let pid = pane
            .pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "-".to_string());
        let size = format!("{}x{}", pane.cols, pane.rows);
        println!(
            "{:<28} {:<10} {:<14} {:<8} {:<9} {:<4} {}",
            pane.name, state, pane.current_command, pid, size, pane.attached_clients, pane.title
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::cli::{Cli, Commands};
    use clap::Parser;

    #[test]
    fn parses_mux_subcommands() {
        let cli = Cli::try_parse_from(["gato", "mux", "status", "--json"]).expect("mux status");
        assert!(matches!(
            cli.command,
            Some(Commands::Mux {
                command: super::MuxCommands::Status(ref a)
            }) if a.json
        ));

        let cli = Cli::try_parse_from(["gato", "mux", "start"]).expect("mux start");
        assert!(matches!(
            cli.command,
            Some(Commands::Mux {
                command: super::MuxCommands::Start(_)
            })
        ));

        let cli = Cli::try_parse_from(["gato", "mux", "stop", "--json"]).expect("mux stop");
        assert!(matches!(
            cli.command,
            Some(Commands::Mux {
                command: super::MuxCommands::Stop(ref a)
            }) if a.json
        ));

        for verb in ["ls", "list"] {
            let cli = Cli::try_parse_from(["gato", "mux", verb]).expect("mux ls");
            assert!(matches!(
                cli.command,
                Some(Commands::Mux {
                    command: super::MuxCommands::Ls(_)
                })
            ));
        }
    }
}
