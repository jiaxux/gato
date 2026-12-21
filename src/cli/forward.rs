//! `gato forward` command — forward one or more `<local>:<remote>` loopback
//! TCP ports from a remote machine over either the shared private SSH
//! `ControlMaster` or a `--via <cmd>` framed stdio bridge (`GATO_STDIO_V1`).

use std::io::Write as _;
use std::process::Stdio;

use anyhow::{anyhow, bail, Context, Result};
use clap::Args;
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use crate::session::remote_machines::{find_remote_machine, resolve_shared_app_dir};
use crate::session::ssh::{
    classify_ssh_auth_failure, parse_ssh_destination, recover_stale_control_master,
    verified_ssh_control_path, SshAuthFailureKind, SSH_CONTROL_PERSIST_SECS,
    SSH_SERVER_ALIVE_COUNT_MAX, SSH_SERVER_ALIVE_INTERVAL,
};
use crate::session::stdio_transport::{
    run_stdio_bridge_client, PortForwardSpec, StdioTransportSpec,
};

#[derive(Args, Debug, Clone)]
pub struct ForwardArgs {
    /// SSH host alias, `user@host[:port]`, or configured machine label
    pub host: String,

    /// Port specifications: `<local>:<remote>` (use `0:<remote>` for ephemeral) or `<port>`
    #[arg(required = true)]
    pub specs: Vec<String>,

    /// Optional SSH port override
    #[arg(long, alias = "port")]
    pub ssh_port: Option<u16>,

    /// Forward over a custom stdio transport command instead of `ssh -L`
    /// (e.g. `"docker exec -i dev"`, `"kubectl exec -i pod/dev --"`)
    #[arg(long)]
    pub via: Option<String>,

    /// Remote `gato` binary path (used with `--via`)
    #[arg(long)]
    pub remote_bin: Option<String>,

    /// Emit JSON readiness payload on stdout
    #[arg(long)]
    pub json: bool,
}

/// Parse `<local>:<remote>` or `<port>` into `(local_port, remote_port)`.
/// `local_port == 0` requests an ephemeral loopback port; `remote_port` must be `>= 1`.
pub fn parse_port_forward_spec(raw: &str) -> Result<(u16, u16)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Port forward spec cannot be empty");
    }
    if let Some((l_str, r_str)) = trimmed.split_once(':') {
        let local: u16 = l_str
            .trim()
            .parse()
            .map_err(|_| anyhow!("Invalid local port '{l_str}' in '{trimmed}'"))?;
        let remote: u16 = r_str
            .trim()
            .parse()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| {
                anyhow!("Invalid remote port '{r_str}' in '{trimmed}' (must be 1..=65535)")
            })?;
        Ok((local, remote))
    } else {
        let port: u16 = trimmed
            .parse()
            .ok()
            .filter(|&p| p > 0)
            .ok_or_else(|| anyhow!("Invalid port '{trimmed}' (must be 1..=65535)"))?;
        Ok((port, port))
    }
}

fn resolve_ephemeral_port_if_zero(port: u16) -> Result<u16> {
    if port != 0 {
        return Ok(port);
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .context("failed to reserve ephemeral local loopback port")?;
    Ok(listener.local_addr()?.port())
}

pub async fn run(args: ForwardArgs) -> Result<()> {
    let parsed_specs: Vec<(u16, u16)> = args
        .specs
        .iter()
        .map(|s| parse_port_forward_spec(s))
        .collect::<Result<Vec<_>>>()?;

    let configured = resolve_shared_app_dir()
        .ok()
        .and_then(|dir| find_remote_machine(&dir, &args.host));
    let effective_host = configured
        .as_ref()
        .map(|c| c.host.clone())
        .unwrap_or_else(|| args.host.trim().to_string());
    let effective_via = args
        .via
        .clone()
        .or_else(|| configured.as_ref().and_then(|c| c.via.clone()));
    let effective_bin = args
        .remote_bin
        .clone()
        .or_else(|| configured.as_ref().and_then(|c| c.remote_bin.clone()));

    let shutdown = CancellationToken::new();
    let sig_shutdown = shutdown.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        sig_shutdown.cancel();
    });

    if let Some(via_cmd) = effective_via {
        let forwards: Vec<PortForwardSpec> = parsed_specs
            .into_iter()
            .map(|(local_port, remote_port)| PortForwardSpec {
                local_port,
                remote_port: Some(remote_port),
            })
            .collect();
        let json_mode = args.json;
        let host_label = effective_host.clone();
        return run_stdio_bridge_client(
            StdioTransportSpec::Via {
                command: via_cmd,
                remote_bin: effective_bin,
            },
            forwards,
            shutdown,
            move |info| {
                if json_mode {
                    if let Ok(line) = serde_json::to_string(&info) {
                        println!("{line}");
                        let _ = std::io::stdout().flush();
                    }
                } else {
                    for b in &info.bindings {
                        println!(
                            "Forwarding ({host_label} via stdio): http://127.0.0.1:{} -> 127.0.0.1:{}",
                            b.local_port, b.remote_port
                        );
                    }
                    println!("Press Ctrl-C to stop.");
                    let _ = std::io::stdout().flush();
                }
            },
        )
        .await;
    }

    let (user, parsed_host, parsed_port) = parse_ssh_destination(&effective_host)?;
    let dest = match user {
        Some(u) => format!("{u}@{parsed_host}"),
        None => parsed_host,
    };
    let ssh_port = args.ssh_port.or(parsed_port);

    let _ = recover_stale_control_master(&dest, ssh_port).await;

    let mut bound_pairs = Vec::with_capacity(parsed_specs.len());
    for (local, remote) in parsed_specs {
        bound_pairs.push((resolve_ephemeral_port_if_zero(local)?, remote));
    }

    let mut ssh_args: Vec<String> = vec![
        "-N".into(),
        "-T".into(),
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ExitOnForwardFailure=yes".into(),
        "-o".into(),
        "ConnectTimeout=10".into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        "-o".into(),
        format!("ServerAliveInterval={SSH_SERVER_ALIVE_INTERVAL}"),
        "-o".into(),
        format!("ServerAliveCountMax={SSH_SERVER_ALIVE_COUNT_MAX}"),
        "-o".into(),
        "TCPKeepAlive=no".into(),
    ];
    if let Some(cp) = verified_ssh_control_path() {
        ssh_args.extend([
            "-o".into(),
            "ControlMaster=auto".into(),
            "-o".into(),
            format!("ControlPath={cp}"),
            "-o".into(),
            format!("ControlPersist={SSH_CONTROL_PERSIST_SECS}"),
        ]);
    }
    if let Some(p) = ssh_port {
        ssh_args.push("-p".into());
        ssh_args.push(p.to_string());
    }
    for (local, remote) in &bound_pairs {
        ssh_args.push("-L".into());
        ssh_args.push(format!("127.0.0.1:{local}:127.0.0.1:{remote}"));
    }
    ssh_args.push("--".into());
    ssh_args.push(dest.clone());

    let mut child = tokio::process::Command::new("ssh")
        .args(&ssh_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("failed to spawn ssh port forward to '{dest}'"))?;

    let stderr_pipe = child.stderr.take();
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(err) = stderr_pipe {
            let mut limited = err.take(32 * 1024);
            let _ = limited.read_to_end(&mut buf).await;
        }
        String::from_utf8_lossy(&buf).trim().to_string()
    });

    // Wait briefly for the first forwarded port to accept loopback connections
    // (or detect fast auth/forward failure).
    let first_local = bound_pairs[0].0;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait()? {
            let stderr = stderr_task.await.unwrap_or_default();
            if classify_ssh_auth_failure(&stderr) == SshAuthFailureKind::NeedsLogin {
                bail!("Interactive SSH login/MFA required — run: gato ssh login {effective_host}");
            }
            bail!(
                "SSH port forward to '{effective_host}' exited ({status}){}",
                if stderr.is_empty() {
                    String::new()
                } else {
                    format!(": {stderr}")
                }
            );
        }
        if tokio::time::timeout(
            std::time::Duration::from_millis(200),
            tokio::net::TcpStream::connect(("127.0.0.1", first_local)),
        )
        .await
        .is_ok_and(|r| r.is_ok())
        {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let stderr = stderr_task.await.unwrap_or_default();
            if classify_ssh_auth_failure(&stderr) == SshAuthFailureKind::NeedsLogin {
                bail!("Interactive SSH login/MFA required — run: gato ssh login {effective_host}");
            }
            bail!(
                "Timed out waiting for SSH port forward on 127.0.0.1:{first_local}{}",
                if stderr.is_empty() {
                    String::new()
                } else {
                    format!(": {stderr}")
                }
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    if args.json {
        let bindings: Vec<serde_json::Value> = bound_pairs
            .iter()
            .map(|(l, r)| {
                serde_json::json!({
                    "local_port": l,
                    "remote_port": r,
                    "url": format!("http://127.0.0.1:{l}"),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::json!({ "host": effective_host, "bindings": bindings })
        );
        let _ = std::io::stdout().flush();
    } else {
        for (l, r) in &bound_pairs {
            println!("Forwarding ({effective_host}): http://127.0.0.1:{l} -> 127.0.0.1:{r}");
        }
        println!("Press Ctrl-C to stop.");
        let _ = std::io::stdout().flush();
    }

    tokio::select! {
        _ = shutdown.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Ok(())
        }
        status = child.wait() => {
            let status = status?;
            let stderr = stderr_task.await.unwrap_or_default();
            if status.success() {
                Ok(())
            } else {
                bail!(
                    "SSH port forward terminated ({status}){}",
                    if stderr.is_empty() {
                        String::new()
                    } else {
                        format!(": {stderr}")
                    }
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_port_forward_spec_accepts_pairs_ephemeral_and_bare_ports() {
        assert_eq!(parse_port_forward_spec("8080:3000").unwrap(), (8080, 3000));
        assert_eq!(parse_port_forward_spec("0:5173").unwrap(), (0, 5173));
        assert_eq!(parse_port_forward_spec("3000").unwrap(), (3000, 3000));
        assert!(parse_port_forward_spec("").is_err());
        assert!(parse_port_forward_spec("8080:0").is_err());
        assert!(parse_port_forward_spec("0").is_err());
        assert!(parse_port_forward_spec("abc:3000").is_err());
    }
}
