//! `gato connect` command — framed multiplexed stdio transport (`GATO_STDIO_V1`)
//! bridging HTTP/WebSocket/TCP streams cleanly over `ssh -T`, `docker exec -i`,
//! `kubectl exec -i`, `ProxyJump`, `wsl.exe`, etc. without needing `sshd` TCP
//! forwarding or exposed remote ports.

use std::io::Write as _;

use anyhow::{bail, Result};
use clap::Args;
use tokio_util::sync::CancellationToken;

use crate::session::remote_machines::{find_remote_machine, resolve_shared_app_dir};
use crate::session::stdio_transport::{
    run_stdio_bridge_client, run_stdio_bridge_server, PortForwardSpec, StdioTransportSpec,
};

#[derive(Args, Debug, Clone)]
pub struct ConnectArgs {
    /// SSH host alias, `user@host[:port]`, or configured machine label
    /// (optional when `--via` or `--bridge` is specified)
    pub host: Option<String>,

    /// Custom stdio transport command that launches the remote side
    /// (e.g. `"docker exec -i dev"`, `"kubectl exec -i pod/dev --"`, `"ssh -T -J bastion target"`)
    #[arg(long)]
    pub via: Option<String>,

    /// Optional SSH port override (when connecting via SSH without `--via`)
    #[arg(long)]
    pub ssh_port: Option<u16>,

    /// Local loopback port to bind (`0` = automatic ephemeral port)
    #[arg(long, default_value_t = 0)]
    pub local_port: u16,

    /// Explicit remote loopback port to bridge (defaults to remote `gato serve` daemon)
    #[arg(long)]
    pub remote_port: Option<u16>,

    /// Remote `gato` binary path override
    #[arg(long)]
    pub remote_bin: Option<String>,

    /// Print single-line JSON readiness metadata on stdout
    #[arg(long)]
    pub json: bool,

    /// Remote server-side bridge mode (speaks `GATO_STDIO_V1` over stdin/stdout)
    #[arg(long, hide = true)]
    pub bridge: bool,

    /// Explicit loopback target port when running in `--bridge` mode
    #[arg(long, hide = true)]
    pub target_port: Option<u16>,
}

pub async fn run(args: ConnectArgs) -> Result<()> {
    if args.bridge {
        return run_stdio_bridge_server(args.target_port).await;
    }

    let configured = args.host.as_deref().and_then(|h| {
        resolve_shared_app_dir()
            .ok()
            .and_then(|dir| find_remote_machine(&dir, h))
    });

    let effective_via = args
        .via
        .clone()
        .or_else(|| configured.as_ref().and_then(|c| c.via.clone()));
    let effective_bin = args
        .remote_bin
        .clone()
        .or_else(|| configured.as_ref().and_then(|c| c.remote_bin.clone()));

    let spec = if let Some(via_cmd) = effective_via {
        StdioTransportSpec::Via {
            command: via_cmd,
            remote_bin: effective_bin,
        }
    } else if let Some(host) = configured
        .as_ref()
        .map(|c| c.host.clone())
        .or_else(|| args.host.clone())
    {
        StdioTransportSpec::Ssh {
            host,
            port: args.ssh_port,
            remote_bin: effective_bin,
        }
    } else {
        bail!("Provide a remote <host> or `--via <command>` (e.g. `gato connect gpu-box` or `gato connect --via \"docker exec -i dev\"`)");
    };

    let shutdown = CancellationToken::new();
    let sig_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        sig_shutdown.cancel();
    });

    let json_mode = args.json;
    run_stdio_bridge_client(
        spec,
        vec![PortForwardSpec {
            local_port: args.local_port,
            remote_port: args.remote_port,
        }],
        shutdown,
        move |info| {
            if json_mode {
                if let Ok(line) = serde_json::to_string(&info) {
                    println!("{line}");
                    let _ = std::io::stdout().flush();
                }
            } else {
                let target_desc = info.hostname.as_deref().unwrap_or("remote");
                if let Some(ref url) = info.url {
                    println!("Connected to {target_desc} over framed stdio bridge:");
                    println!("  URL: {url}");
                }
                for b in &info.bindings {
                    println!(
                        "  Tunnel: 127.0.0.1:{} -> 127.0.0.1:{}",
                        b.local_port, b.remote_port
                    );
                }
                println!("Press Ctrl-C to disconnect.");
                let _ = std::io::stdout().flush();
            }
        },
    )
    .await
}
