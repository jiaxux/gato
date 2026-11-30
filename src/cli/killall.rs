//! `aoe killall`: a panic button that stops then force-kills everything aoe is
//! running, in one command. Tears down the serve daemon, every ACP
//! worker, and every aoe tmux session (agent, terminal, container terminal,
//! tool). Each surface is attempted independently; one failing surface never
//! aborts the others, and the exit code is non-zero only if something failed.

use anyhow::Result;
use clap::Args;

#[derive(Args, Debug)]
pub struct KillallArgs {
    /// Grace period in seconds before force-killing agent workers. tmux
    /// sessions and the daemon use their own built-in grace.
    #[cfg(feature = "serve")]
    #[arg(long, default_value_t = 5)]
    pub timeout_secs: u64,

    /// Leave the `gato serve` daemon running; stop only workers and tmux
    /// sessions.
    #[cfg(feature = "serve")]
    #[arg(long)]
    pub keep_daemon: bool,
}

pub async fn run(args: KillallArgs) -> Result<()> {
    // Every surface is best-effort: each is attempted independently and its
    // failure is collected here rather than aborting the rest. In a TUI-only
    // build only the tmux sweep runs, so `args` carries no fields.
    #[cfg(not(feature = "serve"))]
    let _ = args;

    let mut errors: Vec<String> = Vec::new();

    // Daemon first. Removing the orchestrator means the worker sweep below
    // cannot race a daemon-driven respawn; any orphaned workers still die via
    // their recorded process group in that sweep.
    #[cfg(feature = "serve")]
    if !args.keep_daemon {
        if crate::cli::serve::daemon_pid().is_some() {
            match crate::cli::serve::stop_daemon().await {
                Ok(()) => println!("Stopped gato serve daemon."),
                Err(e) => errors.push(format!("daemon: {e}")),
            }
        } else {
            println!("No gato serve daemon running.");
        }
    }

    #[cfg(feature = "serve")]
    match crate::cli::acp::stop_all_workers(args.timeout_secs).await {
        Ok(n) => println!("Stopped {n} agent worker(s)."),
        Err(e) => errors.push(format!("workers: {e}")),
    }

    match crate::tmux::stop_all_sessions() {
        Ok(n) => println!("Stopped {n} tmux session(s)."),
        Err(e) => errors.push(format!("tmux: {e}")),
    }

    if !errors.is_empty() {
        for e in &errors {
            eprintln!("killall error: {e}");
        }
        anyhow::bail!("killall completed with {} error(s)", errors.len());
    }

    Ok(())
}

/// Hidden trap for `aoe stop [...]`. Users conditioned by `docker stop` /
/// `systemctl stop` reach for `aoe stop`, but stopping in aoe is always scoped
/// to a noun. Rather than clap's bare "unrecognized subcommand" error, point
/// them at the right verb and exit non-zero. Never triggers a teardown itself.
pub fn stop_trap() -> Result<()> {
    anyhow::bail!(
        "`gato stop` is not a command. Did you mean:\n  \
         gato session stop <id>   stop one session\n  \
         gato acp stop [--all]    stop agent workers\n  \
         gato serve --stop        stop the web daemon\n  \
         gato killall             force-stop everything"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Commands};
    use clap::Parser;

    #[test]
    fn stop_trap_returns_error_with_guidance() {
        let err = stop_trap().unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("gato session stop"), "got: {msg}");
        assert!(msg.contains("gato acp stop"), "got: {msg}");
        assert!(msg.contains("gato serve --stop"), "got: {msg}");
        assert!(msg.contains("gato killall"), "got: {msg}");
    }

    #[test]
    fn stop_subcommand_swallows_arbitrary_args_for_trap() {
        let parsed = Cli::try_parse_from(["gato", "stop", "--force", "my-session"]).unwrap();
        let Some(Commands::Stop { args }) = parsed.command else {
            panic!("expected Stop");
        };
        assert_eq!(args, vec!["--force", "my-session"]);
    }

    #[cfg(feature = "serve")]
    #[test]
    fn killall_clap_parses_timeout_and_keep_daemon() {
        let default_parsed = Cli::try_parse_from(["gato", "killall"]).unwrap();
        let Some(Commands::Killall(args)) = default_parsed.command else {
            panic!("expected Killall");
        };
        assert_eq!(args.timeout_secs, 5);
        assert!(!args.keep_daemon);

        let custom =
            Cli::try_parse_from(["gato", "killall", "--timeout-secs", "12", "--keep-daemon"])
                .unwrap();
        let Some(Commands::Killall(args)) = custom.command else {
            panic!("expected Killall");
        };
        assert_eq!(args.timeout_secs, 12);
        assert!(args.keep_daemon);
    }
}
