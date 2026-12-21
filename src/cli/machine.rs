//! `gato machine` command — manage remote machines in the shared
//! `<app_dir>/desktop-state/remote-machines.json` registry (100% compatible
//! with Gato Desktop), inspect status/linger/MFA, warm login, and zero-config
//! auto-install or live-upgrade remote `gato` binaries.

use anyhow::{bail, Result};
use clap::{Args, Subcommand};

use crate::session::remote_machines::{
    default_machine_group_label, find_remote_machine, install_or_upgrade_remote_gato,
    load_remote_machines, now_iso8601, probe_remote_machine, remove_remote_machine,
    resolve_shared_app_dir, run_interactive_ssh_login, upsert_remote_machine, RemoteInstallOptions,
    RemoteMachineConfig, RemoteProbeResult, RemoteTarget,
};
use crate::session::ssh::{
    check_control_master_alive, close_control_master, parse_ssh_destination,
    SSH_CONTROL_PERSIST_SECS,
};

#[derive(Subcommand, Debug, Clone)]
pub enum MachineCommands {
    /// Register a remote machine (shared with Gato Desktop) and optionally install `gato`
    Add(MachineAddArgs),

    /// List configured remote machines from `remote-machines.json`
    #[command(alias = "ls")]
    List(MachineListArgs),

    /// Probe reachability, remote `gato` version, daemon status, MFA, and Linux `loginctl linger`
    Status(MachineStatusArgs),

    /// Interactively authenticate to a remote machine (warms shared ControlMaster for MFA hosts)
    Login(MachineLoginArgs),

    /// Auto-install or live-upgrade `~/.local/bin/gato` on a remote machine without dropping `__muxd` panes
    Update(MachineUpdateArgs),

    /// Remove a remote machine from `remote-machines.json` and close its ControlMaster
    #[command(alias = "rm")]
    Remove(MachineRemoveArgs),
}

#[derive(Args, Debug, Clone)]
pub struct MachineAddArgs {
    /// SSH host alias or `user@host[:port]` (or logical name when paired with `--via`)
    pub host: String,

    /// Optional display/group label (defaults to short hostname)
    #[arg(short = 'l', long)]
    pub label: Option<String>,

    /// Disable automatic reconnect on Gato Desktop startup
    #[arg(long)]
    pub no_auto_connect: bool,

    /// Custom stdio transport command (e.g. `"docker exec -i dev"`, `"kubectl exec -i pod/dev --"`)
    #[arg(long)]
    pub via: Option<String>,

    /// Immediately auto-install or upgrade `gato` on the remote machine after adding
    #[arg(long)]
    pub install: bool,

    /// Force GitHub release download instead of local same-arch binary upload (with `--install`)
    #[arg(long, requires = "install")]
    pub from_release: bool,

    /// Specific release version to install from `jiaxux/gato` (with `--install`)
    #[arg(long, requires = "install")]
    pub version: Option<String>,
}

#[derive(Args, Debug, Clone)]
pub struct MachineListArgs {
    /// Output as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct MachineStatusArgs {
    /// Optional machine host or label (probes all configured machines when omitted)
    pub host: Option<String>,

    /// Output as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct MachineLoginArgs {
    /// Machine host or label
    pub host: String,

    /// Optional SSH port override
    #[arg(long)]
    pub port: Option<u16>,

    /// Idle ControlPersist lifetime in seconds (default: 600)
    #[arg(long, default_value_t = SSH_CONTROL_PERSIST_SECS)]
    pub persist: u64,
}

#[derive(Args, Debug, Clone)]
pub struct MachineUpdateArgs {
    /// Machine host or label
    pub host: String,

    /// Custom stdio transport override
    #[arg(long)]
    pub via: Option<String>,

    /// Specific `jiaxux/gato` release version (e.g. `0.5.0`)
    #[arg(long)]
    pub version: Option<String>,

    /// Download from `jiaxux/gato` GitHub releases even when local OS/arch matches remote
    #[arg(long)]
    pub from_release: bool,

    /// Skip restarting `gato serve` after atomic binary swap
    #[arg(long)]
    pub no_restart: bool,

    /// Output as JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone)]
pub struct MachineRemoveArgs {
    /// Machine host or label to remove
    pub host: String,
}

fn resolve_target(
    app_dir: &std::path::Path,
    raw: &str,
    via_override: Option<String>,
) -> Result<RemoteTarget> {
    if let Some(cfg) = find_remote_machine(app_dir, raw) {
        return RemoteTarget::from_host_and_via(&cfg.host, None, via_override.or(cfg.via));
    }
    RemoteTarget::from_host_and_via(raw, None, via_override)
}

fn print_probe_row(probe: &RemoteProbeResult) {
    if !probe.reachable {
        let state = if probe.needs_login {
            "needs_login"
        } else {
            "unreachable"
        };
        let detail = probe.error.as_deref().unwrap_or("connection failed");
        println!("{:<28} {:<12} {}", probe.host, state, detail);
        return;
    }

    let cm = if probe.control_master_alive {
        "cm:warm"
    } else {
        "cm:cold"
    };
    let bin = if probe.gato_missing {
        "gato:missing".to_string()
    } else {
        probe
            .remote_version
            .clone()
            .or_else(|| probe.remote_bin.clone())
            .unwrap_or_else(|| "gato:ok".to_string())
    };
    let daemon = match probe.daemon_port {
        Some(p) if probe.daemon_running => format!("serve:{p}"),
        _ => "serve:stopped".to_string(),
    };
    let linger = probe
        .linger_status
        .as_deref()
        .map(|s| format!("linger:{s}"))
        .unwrap_or_default();
    let plat = probe.remote_platform.as_deref().unwrap_or("?");
    println!(
        "{:<28} {:<12} {:<13} {:<8} {:<14} {:<14} {}",
        probe.host, "reachable", plat, cm, daemon, linger, bin
    );
    if let Some(ref warn) = probe.linger_warning {
        eprintln!("  warning: {warn}");
    }
}

pub async fn run(command: MachineCommands) -> Result<()> {
    let app_dir = resolve_shared_app_dir()?;

    match command {
        MachineCommands::Add(args) => {
            let target = RemoteTarget::from_host_and_via(&args.host, None, args.via.clone())?;
            let existing = find_remote_machine(&app_dir, &target.host);
            let mut cfg = RemoteMachineConfig {
                host: target.host.clone(),
                label: default_machine_group_label(
                    &target.host,
                    args.label
                        .as_deref()
                        .or_else(|| existing.as_ref().map(|e| e.label.as_str())),
                ),
                auto_connect: !args.no_auto_connect,
                remote_bin: existing.as_ref().and_then(|e| e.remote_bin.clone()),
                last_connected_at: existing.as_ref().and_then(|e| e.last_connected_at.clone()),
                via: target.via.clone(),
            };
            upsert_remote_machine(&app_dir, cfg.clone())?;
            println!(
                "✓ Saved remote machine '{}' (label: {}, auto_connect: {})",
                cfg.host, cfg.label, cfg.auto_connect
            );

            if args.install {
                let res = install_or_upgrade_remote_gato(
                    &target,
                    &RemoteInstallOptions {
                        version: args.version,
                        from_release: args.from_release,
                        no_restart: false,
                    },
                )
                .await?;
                cfg.remote_bin = Some(res.remote_bin.clone());
                cfg.last_connected_at = Some(now_iso8601());
                upsert_remote_machine(&app_dir, cfg)?;
                println!(
                    "✓ Installed {} ({}, via {}) at {} (serve: {})",
                    res.remote_version, res.platform, res.method, res.remote_bin, res.serve_restart
                );
                if let Some(ref warn) = res.linger_warning {
                    eprintln!("  warning: {warn}");
                }
            }
            Ok(())
        }
        MachineCommands::List(args) => {
            let machines = load_remote_machines(&app_dir);
            if args.json {
                println!("{}", serde_json::to_string_pretty(&machines)?);
                return Ok(());
            }
            if machines.is_empty() {
                println!("No remote machines configured. Add one with: gato machine add <host>");
                return Ok(());
            }
            for m in &machines {
                let cm = if m.via.is_some() {
                    "via"
                } else if let Ok((user, parsed_host, port)) = parse_ssh_destination(&m.host) {
                    let dest = match user {
                        Some(u) => format!("{u}@{parsed_host}"),
                        None => parsed_host,
                    };
                    if check_control_master_alive(&dest, port).await {
                        "warm"
                    } else {
                        "cold"
                    }
                } else {
                    "cold"
                };
                let auto = if m.auto_connect { "auto" } else { "manual" };
                let extra = m
                    .via
                    .as_deref()
                    .map(|v| format!("via=\"{v}\""))
                    .or_else(|| m.remote_bin.clone())
                    .unwrap_or_default();
                println!(
                    "{:<28} {:<16} {:<7} {:<6} {}",
                    m.host, m.label, auto, cm, extra
                );
            }
            Ok(())
        }
        MachineCommands::Status(args) => {
            let targets: Vec<RemoteTarget> = if let Some(ref query) = args.host {
                vec![resolve_target(&app_dir, query, None)?]
            } else {
                let machines = load_remote_machines(&app_dir);
                if machines.is_empty() {
                    if args.json {
                        println!("[]");
                    } else {
                        println!(
                            "No remote machines configured. Add one with: gato machine add <host>"
                        );
                    }
                    return Ok(());
                }
                machines
                    .into_iter()
                    .filter_map(|m| RemoteTarget::from_host_and_via(&m.host, None, m.via).ok())
                    .collect()
            };

            let mut handles = Vec::with_capacity(targets.len());
            for target in targets {
                handles.push(tokio::spawn(
                    async move { probe_remote_machine(&target).await },
                ));
            }
            let mut results = Vec::with_capacity(handles.len());
            for h in handles {
                if let Ok(r) = h.await {
                    results.push(r);
                }
            }

            if args.json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else {
                for probe in &results {
                    print_probe_row(probe);
                }
            }
            Ok(())
        }
        MachineCommands::Login(args) => {
            let cfg = find_remote_machine(&app_dir, &args.host);
            if let Some(ref c) = cfg {
                if c.via.is_some() {
                    bail!(
                        "Machine '{}' uses a custom --via transport; interactive SSH login is not applicable",
                        c.host
                    );
                }
            }
            let host = cfg.map(|c| c.host).unwrap_or(args.host);
            run_interactive_ssh_login(&host, args.port, args.persist).await?;
            println!(
                "✓ Authenticated & warmed shared ControlMaster for {} (ControlPersist={}s)",
                host, args.persist
            );
            Ok(())
        }
        MachineCommands::Update(args) => {
            let target = resolve_target(&app_dir, &args.host, args.via)?;
            let res = install_or_upgrade_remote_gato(
                &target,
                &RemoteInstallOptions {
                    version: args.version,
                    from_release: args.from_release,
                    no_restart: args.no_restart,
                },
            )
            .await?;

            // Keep persisted remote_bin & last_connected_at in sync if registered.
            if let Some(mut cfg) = find_remote_machine(&app_dir, &target.host) {
                cfg.remote_bin = Some(res.remote_bin.clone());
                cfg.last_connected_at = Some(now_iso8601());
                let _ = upsert_remote_machine(&app_dir, cfg);
            }

            if args.json {
                println!("{}", serde_json::to_string_pretty(&res)?);
            } else {
                println!(
                    "✓ Updated {} to {} ({}, via {}) at {} (serve: {})",
                    res.host,
                    res.remote_version,
                    res.platform,
                    res.method,
                    res.remote_bin,
                    res.serve_restart
                );
                if let Some(ref warn) = res.linger_warning {
                    eprintln!("  warning: {warn}");
                }
            }
            Ok(())
        }
        MachineCommands::Remove(args) => {
            let target_host = find_remote_machine(&app_dir, &args.host)
                .map(|c| c.host)
                .unwrap_or_else(|| args.host.trim().to_string());
            let (removed, _) = remove_remote_machine(&app_dir, &target_host)?;
            if let Ok((user, parsed_host, port)) = parse_ssh_destination(&target_host) {
                let dest = match user {
                    Some(u) => format!("{u}@{parsed_host}"),
                    None => parsed_host,
                };
                let _ = close_control_master(&dest, port).await;
            }
            if removed {
                println!("✓ Removed remote machine '{target_host}'");
            } else {
                bail!("Remote machine '{}' not found", args.host);
            }
            Ok(())
        }
    }
}
