//! `gato ssh` command — interactive MFA-friendly SSH login warming the shared
//! private `ControlMaster` socket (`/tmp/gato-cm-<euid>/%C`), plus socket
//! liveness inspection and logout.

use anyhow::Result;
use clap::{Args, Subcommand};
use serde::Serialize;

use crate::session::remote_machines::{
    find_remote_machine, load_remote_machines, resolve_shared_app_dir,
};
use crate::session::ssh::{
    check_control_master_alive, close_control_master, parse_ssh_destination,
    recover_stale_control_master, ControlMasterState, SSH_CONTROL_PERSIST_SECS,
};

#[derive(Subcommand, Debug, Clone)]
pub enum SshCommands {
    /// Interactively authenticate over SSH (supporting password/MFA/Duo/YubiKey)
    /// and warm the shared private ControlMaster socket for background tunnels
    Login(SshLoginArgs),

    /// Check whether a shared ControlMaster socket is currently warm (no network I/O)
    Status(SshStatusArgs),

    /// Close a warm ControlMaster socket and clean up any stale socket file
    Logout(SshLogoutArgs),
}

#[derive(Args, Debug, Clone)]
pub struct SshLoginArgs {
    /// SSH host alias, user@host[:port], or configured machine label
    pub host: String,

    /// Optional SSH port override
    #[arg(long)]
    pub port: Option<u16>,

    /// Idle ControlPersist lifetime in seconds (default: 600)
    #[arg(long, default_value_t = SSH_CONTROL_PERSIST_SECS)]
    pub persist: u64,
}

#[derive(Args, Debug, Clone)]
pub struct SshStatusArgs {
    /// Optional SSH host (if omitted, checks all configured remote machines)
    pub host: Option<String>,

    /// Optional SSH port override
    #[arg(long)]
    pub port: Option<u16>,

    /// Output as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct SshLogoutArgs {
    /// SSH host alias, user@host[:port], or configured machine label
    pub host: String,

    /// Optional SSH port override
    #[arg(long)]
    pub port: Option<u16>,
}

#[derive(Debug, Serialize)]
struct SshSocketStatusRow {
    host: String,
    alive: bool,
    state: &'static str,
}

fn resolve_configured_host(raw: &str) -> String {
    if let Ok(app_dir) = resolve_shared_app_dir() {
        if let Some(cfg) = find_remote_machine(&app_dir, raw) {
            return cfg.host;
        }
    }
    raw.trim().to_string()
}

pub async fn run(command: SshCommands) -> Result<()> {
    match command {
        SshCommands::Login(args) => {
            let resolved = resolve_configured_host(&args.host);
            crate::session::remote_machines::run_interactive_ssh_login(
                &resolved,
                args.port,
                args.persist,
            )
            .await?;
            println!(
                "✓ Authenticated & warmed shared ControlMaster for {} (ControlPersist={}s)",
                resolved, args.persist
            );
            Ok(())
        }
        SshCommands::Status(args) => {
            let targets: Vec<(String, Option<u16>)> = if let Some(ref raw) = args.host {
                let resolved = resolve_configured_host(raw);
                vec![(resolved, args.port)]
            } else {
                let app_dir = resolve_shared_app_dir()?;
                load_remote_machines(&app_dir)
                    .into_iter()
                    .filter(|m| m.via.is_none())
                    .map(|m| (m.host, None))
                    .collect()
            };

            let mut rows = Vec::with_capacity(targets.len());
            for (host, port_override) in targets {
                let (user, parsed_host, parsed_port) = parse_ssh_destination(&host)?;
                let dest = match user {
                    Some(u) => format!("{u}@{parsed_host}"),
                    None => parsed_host,
                };
                let port = port_override.or(parsed_port);
                let state = recover_stale_control_master(&dest, port).await;
                let alive = state == ControlMasterState::Alive
                    || check_control_master_alive(&dest, port).await;
                let state_str = match state {
                    ControlMasterState::Alive => "warm",
                    ControlMasterState::CleanedStale => "cleaned_stale",
                    ControlMasterState::Absent => "cold",
                    ControlMasterState::Unavailable => "unavailable",
                };
                rows.push(SshSocketStatusRow {
                    host,
                    alive,
                    state: state_str,
                });
            }

            if args.json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if rows.is_empty() {
                println!("No SSH machines configured. Pass a host (`gato ssh status <host>`) or add one with `gato machine add <host>`.");
            } else {
                for row in &rows {
                    let badge = if row.alive { "warm" } else { row.state };
                    println!("{:<32} {}", row.host, badge);
                }
            }
            Ok(())
        }
        SshCommands::Logout(args) => {
            let resolved = resolve_configured_host(&args.host);
            let (user, parsed_host, parsed_port) = parse_ssh_destination(&resolved)?;
            let dest = match user {
                Some(u) => format!("{u}@{parsed_host}"),
                None => parsed_host,
            };
            close_control_master(&dest, args.port.or(parsed_port)).await?;
            println!("✓ Closed ControlMaster socket for {resolved}");
            Ok(())
        }
    }
}
