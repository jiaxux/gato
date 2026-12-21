// Gato - Terminal command center for parallel AI coding agents

use agent_of_empires::cli::{self, Cli, Commands};
use agent_of_empires::logging::{self, LogConfig, ProcessContext, SubscriberTarget};
use agent_of_empires::migrations;
use agent_of_empires::tui;
use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser};
use clap_complete::generate;

/// Hidden pre-clap internal subcommands handled before clap parsing so they
/// never appear on the CLI/docs surface and can avoid booting a Tokio runtime
/// when synchronous (`__vt-pipe`).
#[derive(Debug, PartialEq, Eq)]
enum PreClapCommand {
    Muxd {
        socket_override: Option<std::path::PathBuf>,
    },
    VtPipe {
        sock: String,
    },
    SmartRename {
        force: bool,
        profile: String,
        session_id: String,
    },
}

/// Single-pass parse of argv for pre-clap internal commands.
fn parse_pre_clap_args<I, S>(args: I) -> Option<PreClapCommand>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut iter = args.into_iter().map(Into::into);
    let _argv0 = iter.next();
    match iter.next().as_deref() {
        Some("__muxd") => {
            let mut socket_override = None;
            while let Some(arg) = iter.next() {
                if arg == "--socket" {
                    if let Some(val) = iter.next() {
                        socket_override = Some(std::path::PathBuf::from(val));
                    }
                } else if let Some(val) = arg.strip_prefix("--socket=") {
                    socket_override = Some(std::path::PathBuf::from(val));
                }
            }
            Some(PreClapCommand::Muxd { socket_override })
        }
        Some("__vt-pipe") => Some(PreClapCommand::VtPipe {
            sock: iter.next().unwrap_or_default(),
        }),
        Some("__smart-rename") => {
            let mut next = iter.next();
            let force = next.as_deref() == Some("--force");
            if force {
                next = iter.next();
            }
            let profile = next.unwrap_or_default();
            let session_id = iter.next().unwrap_or_default();
            Some(PreClapCommand::SmartRename {
                force,
                profile,
                session_id,
            })
        }
        _ => None,
    }
}

/// Did the user invoke `aoe serve`? Feature-gated because `Commands::Serve`
/// only exists when the `serve` feature is on; in TUI-only builds we
/// always return false so the tracing-init branch below compiles.
#[cfg(feature = "serve")]
fn is_serve_command(cli: &Cli) -> bool {
    matches!(cli.command, Some(Commands::Serve(_)))
}

#[cfg(not(feature = "serve"))]
fn is_serve_command(_cli: &Cli) -> bool {
    false
}

/// Collect the process environment variables that top-level CLI flags bridge
/// into the env-driven layers (`AOE_DAEMON_URL`, `AOE_CITYHALL_MODE`). Applied
/// while `main` is strictly single-threaded (before any Tokio runtime exists).
fn env_vars_to_seed(cli: &Cli) -> Vec<(&'static str, String)> {
    let mut vars = Vec::new();
    if let Some(url) = &cli.daemon_url {
        vars.push(("AOE_DAEMON_URL", url.clone()));
    }
    #[cfg(feature = "serve")]
    if let Some(Commands::Serve(args)) = &cli.command {
        if args.cityhall {
            vars.push(("AOE_CITYHALL_MODE", "1".to_string()));
        }
    }
    vars
}

/// Did the parent `aoe serve --daemon` spawn this process as the detached
/// child? Set by `start_daemon()` via the hidden `--daemon-child` flag.
/// Drives sink resolution: child's stdout/stderr are redirected to the
/// configured log file, so tracing must also write there (a Stdout sink
/// would land bytes in the same file via the OS redirect, but mixing two
/// writers on the same fd hurts ordering, and the configured-sink path
/// is what the TUI dialog and `aoe logs` tail).
#[cfg(feature = "serve")]
fn is_serve_daemon_child(cli: &Cli) -> bool {
    matches!(cli.command, Some(Commands::Serve(ref args)) if args.daemon_child)
}

#[cfg(not(feature = "serve"))]
fn is_serve_daemon_child(_cli: &Cli) -> bool {
    false
}

/// Only `--help` and unknown subcommands need plugin grafting (which loads the
/// plugin registry and hashes plugin trees). `--version` and argument/flag
/// errors on core subcommands should exit immediately without loading plugins.
fn should_try_plugin_graft(err: &clap::Error) -> bool {
    matches!(
        err.kind(),
        clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::InvalidSubcommand
    )
}

/// When the `aoe.web` plugin is disabled, a fresh `aoe serve` start behaves as
/// an unrecognized subcommand rather than starting the dashboard (the dashboard
/// surface is a plugin, so a disabled plugin means the command is not available).
/// The daemon lifecycle verbs (`--stop` / `--status` / `--restart`) stay usable
/// so a running daemon can always be inspected and brought down.
///
/// Short-circuits non-serve commands and lifecycle verbs BEFORE calling
/// `is_web_disabled`, so normal CLI invocations never touch `plugin::registry()`
/// or materialize `<app_dir>` before `debug_namespace_drift()`.
#[cfg(feature = "serve")]
fn serve_unavailable_error_with(
    cli: &Cli,
    is_web_disabled: impl FnOnce() -> bool,
) -> Option<clap::Error> {
    if !cli::graft::serve_start_blocked(cli, true) {
        return None;
    }
    is_web_disabled().then(|| {
        Cli::command().error(
            clap::error::ErrorKind::InvalidSubcommand,
            "unrecognized subcommand 'serve'",
        )
    })
}

#[cfg(feature = "serve")]
fn serve_unavailable_error(cli: &Cli) -> Option<clap::Error> {
    serve_unavailable_error_with(cli, cli::graft::web_disabled)
}

/// Resolve the active profile name and whether a profile was explicitly
/// selected (via `-p`/`--profile`, `AGENT_OF_EMPIRES_PROFILE`, or
/// `AOE_PROFILE`). Both env vars trim and ignore empty/whitespace values
/// uniformly so `AGENT_OF_EMPIRES_PROFILE=""` and `AOE_PROFILE=work` behave
/// consistently across `ps`, `project`, `mcp`, and all other commands.
fn resolve_profile(cli_profile: Option<&str>, aoe_profile_env: Option<&str>) -> (String, bool) {
    let explicit = cli_profile
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| aoe_profile_env.map(str::trim).filter(|v| !v.is_empty()));
    match explicit {
        Some(p) => (p.to_string(), true),
        None => (String::new(), false),
    }
}

/// Apply persisted `[mux]` settings (`backend`, `vt_engine`, `detach_key`) to
/// the process-global multiplexer selectors. Environment variables (`GATO_MUX`,
/// `GATO_VT_BACKEND`, `GATO_MUX_DETACH_KEY`) still take precedence over these.
fn apply_mux_config(cfg: &agent_of_empires::session::Config) {
    agent_of_empires::mux::set_configured_backend(cfg.mux.backend);
    agent_of_empires::mux::set_configured_vt_engine(cfg.mux.vt_engine);
    agent_of_empires::mux::set_configured_detach_key(cfg.mux.detach_key.clone());
    agent_of_empires::mux::set_configured_scrollback_lines(cfg.mux.scrollback_lines);
}

/// Best-effort load of persisted `[mux]` settings without creating app dirs if
/// no config file exists yet.
fn apply_mux_config_from_disk() {
    if let Ok(Some(cfg)) = agent_of_empires::session::load_config() {
        apply_mux_config(&cfg);
    }
}

/// Whether dispatching `command` requires a Tokio async runtime.
fn command_needs_async(command: &Option<Commands>) -> bool {
    match command {
        None => true, // TUI
        Some(Commands::List(_))
        | Some(Commands::Status(_))
        | Some(Commands::Send(_))
        | Some(Commands::Chat { .. })
        | Some(Commands::Killall(_))
        | Some(Commands::Plugin { .. })
        | Some(Commands::Sounds { .. })
        | Some(Commands::Machine { .. })
        | Some(Commands::Ssh { .. })
        | Some(Commands::Forward(_))
        | Some(Commands::Connect(_))
        | Some(Commands::Update(_)) => true,
        Some(Commands::Session { command }) => cli::session::command_needs_async(command),
        #[cfg(feature = "serve")]
        Some(Commands::LogLevel(_))
        | Some(Commands::Serve(_))
        | Some(Commands::Acp { .. })
        | Some(Commands::AcpRunner(_)) => true,
        _ => false,
    }
}

fn build_multi_thread_runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(Into::into)
}

fn track_cli_command_sync_if_opted_in(name: &str) {
    if !agent_of_empires::session::app_dir_exists() || !agent_of_empires::telemetry::is_opted_in() {
        return;
    }
    if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        rt.block_on(agent_of_empires::telemetry::track_cli_command(name));
    }
}

fn main() -> Result<()> {
    // Hidden internal helpers handled in a single argv scan before clap so
    // they never appear on the CLI/docs surface, and `__vt-pipe` never boots
    // a Tokio runtime.
    if let Some(pre_clap) = parse_pre_clap_args(std::env::args()) {
        match pre_clap {
            PreClapCommand::Muxd { socket_override } => {
                // Initialize compact stderr logging so `<app_dir>/muxd.log` captures
                // daemon diagnostics when spawned detached by `ensure_daemon_running`.
                let default_filter = std::env::var("AOE_LOG_LEVEL")
                    .ok()
                    .filter(|v| !v.trim().is_empty())
                    .map(|lvl| format!("mux={lvl},agent_of_empires::mux={lvl}"))
                    .unwrap_or_else(|| "mux=info,agent_of_empires::mux=info".to_string());
                let env_filter = tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter));
                let _ = tracing_subscriber::fmt()
                    .with_env_filter(env_filter)
                    .with_writer(std::io::stderr)
                    .with_ansi(false)
                    .try_init();

                apply_mux_config_from_disk();
                return build_multi_thread_runtime()?.block_on(
                    agent_of_empires::mux::daemon::run_daemon_async(socket_override),
                );
            }
            PreClapCommand::VtPipe { sock } => {
                return agent_of_empires::tui::run_vt_pipe(&sock).map_err(Into::into);
            }
            PreClapCommand::SmartRename {
                force,
                profile,
                session_id,
            } => {
                let _ = build_multi_thread_runtime()?.block_on(
                    agent_of_empires::session::smart_rename::run_smart_rename_now(
                        &profile,
                        &session_id,
                        force,
                    ),
                );
                return Ok(());
            }
        }
    }

    // Parse the core clap tree first. On success (every valid core command,
    // including the app-data-free ones like completion/init/agents) this never
    // touches the plugin registry. `--version` and flag errors exit immediately;
    // only `--help` or an unknown subcommand falls through to the augmented
    // tree, which grafts active plugins' commands (loading the registry).
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            if !should_try_plugin_graft(&e) {
                e.exit();
            }
            let matches = cli::graft::augmented_command().get_matches();
            match Cli::from_arg_matches(&matches) {
                Ok(cli) => cli,
                Err(_) => return cli::graft::dispatch_plugin_command(&matches),
            }
        }
    };

    // With the `aoe.web` plugin disabled, a fresh `aoe serve` start is treated
    // as an unrecognized subcommand. Done here, before any logging/app-dir side
    // effects, so a rejected start creates no serve log or ProcessContext.
    #[cfg(feature = "serve")]
    if let Some(err) = serve_unavailable_error(&cli) {
        err.exit();
    }

    // Mirror `--daemon-url` and `serve --cityhall` into process env vars here
    // while the process is strictly single-threaded (no Tokio runtime or worker
    // threads exist yet), avoiding POSIX `environ` data races.
    for (key, val) in env_vars_to_seed(&cli) {
        // SAFETY: `main` is synchronous and no background threads have been
        // spawned yet.
        unsafe {
            std::env::set_var(key, val);
        }
    }

    // Detect drift between release-build state and dev-build state BEFORE
    // anything below calls `get_app_dir()` (which would auto-create the dev
    // dir and silently flip the trigger condition for the rest of this
    // process). Compiled away in release builds.
    let debug_namespace_drift = agent_of_empires::session::debug_namespace_drift();

    let mut debug_log_warning: Option<String> = None;
    let env_cfg = LogConfig::from_env();
    let env_filter = env_cfg.filter_string();
    let is_serve = is_serve_command(&cli);
    let is_daemon_child = is_serve_daemon_child(&cli);
    let is_tui = cli.command.is_none();

    let ctx = if is_daemon_child {
        ProcessContext::ServeDaemonChild
    } else if is_serve {
        ProcessContext::ServeForeground
    } else if is_tui {
        ProcessContext::Tui
    } else {
        ProcessContext::OneShotCli
    };

    // One-shot CLI without an env override gets no subscriber: short-lived,
    // not worth the overhead. Opt in via `AOE_LOG_LEVEL=...`.
    let should_init = matches!(
        ctx,
        ProcessContext::Tui | ProcessContext::ServeForeground | ProcessContext::ServeDaemonChild
    ) || env_filter.is_some();

    let mut mux_config_applied = false;
    let (init, log_path_for_msg) = if should_init {
        let filter = env_filter
            .clone()
            .or_else(logging::load_persisted_filter)
            .unwrap_or_else(logging::serve_default_filter);

        match agent_of_empires::session::get_app_dir() {
            Ok(app_dir) => {
                let loaded_config = match agent_of_empires::session::load_config() {
                    Ok(opt) => {
                        mux_config_applied = true;
                        opt
                    }
                    Err(e) => {
                        eprintln!("warning: could not load config, using built-in defaults: {e}");
                        None
                    }
                };
                if let Some(ref cfg) = loaded_config {
                    apply_mux_config(cfg);
                }
                let log_cfg = loaded_config
                    .as_ref()
                    .map(|c| c.logging.clone())
                    .unwrap_or_default();
                let resolution = logging::resolve_sink(&log_cfg, &app_dir, ctx);
                let path_for_msg = match &resolution.target {
                    SubscriberTarget::File(p, _) => Some(p.clone()),
                    SubscriberTarget::Stdout => None,
                };
                #[cfg(feature = "serve")]
                let session_tee = if matches!(
                    ctx,
                    ProcessContext::ServeForeground | ProcessContext::ServeDaemonChild
                ) {
                    Some(agent_of_empires::acp::session_tee::SessionTeeLayer::new())
                } else {
                    None
                };
                #[cfg(not(feature = "serve"))]
                let session_tee: Option<logging::TeeLayer> = None;
                let res = logging::init_subscriber_with_options(
                    resolution.target,
                    filter,
                    log_cfg.show_spans,
                    session_tee,
                );
                if let Some(w) = resolution.warning {
                    tracing::warn!(target: "log.runtime", "{}", w);
                }
                (res, path_for_msg)
            }
            Err(_) => (
                logging::InitResult {
                    controller: None,
                    warning: if env_filter.is_some() {
                        Some(
                            "Log level requested but app dir unavailable; file logging disabled."
                                .to_string(),
                        )
                    } else {
                        None
                    },
                },
                None,
            ),
        }
    } else {
        (
            logging::InitResult {
                controller: None,
                warning: None,
            },
            None,
        )
    };

    if let Some(c) = init.controller.clone() {
        logging::install_controller(c);
    }
    if let Some(msg) = init.warning {
        debug_log_warning = Some(msg);
    }
    if let (Some(_), Some(path), Some(lvl)) = (
        init.controller.as_ref(),
        log_path_for_msg.as_ref(),
        env_cfg.level,
    ) {
        tracing::info!(target: "log.runtime", "Debug logging at {} to {}", lvl.as_str(), path.display());
    }

    let result = if command_needs_async(&cli.command) {
        build_multi_thread_runtime()?.block_on(run_async(
            cli,
            is_daemon_child,
            should_init,
            mux_config_applied,
            debug_namespace_drift,
            debug_log_warning,
        ))
    } else {
        run_sync(
            cli,
            is_daemon_child,
            should_init,
            mux_config_applied,
            debug_namespace_drift,
        )
    };

    if let Err(e) = result {
        tracing::error!(target: "log.runtime", "fatal: {e:#}");
        if !is_daemon_child {
            eprintln!("Error: {e:#}");
        }
        std::process::exit(1);
    }

    Ok(())
}

/// Shared post-init setup for commands that access persisted app data
/// (migrations, `[mux]` config, and startup config diagnostics).
fn prepare_app_data_command(
    cli: &Cli,
    profile: &str,
    should_init: bool,
    mux_config_applied: bool,
) -> Result<()> {
    // TUI mode handles migrations with a spinner; CLI runs them silently
    if cli.command.is_some() {
        migrations::run_migrations()?;
    }

    // Ensure one-shot CLI commands (which skip logging init and therefore did
    // not load `config.toml` above) still apply `[mux]` settings before hitting
    // `crate::mux::*` or `crate::tmux::*`. `Config::load()` caches the parsed
    // global config in-process, so the startup warning probe below reuses it.
    if !mux_config_applied {
        apply_mux_config_from_disk();
    }

    if cli.command.as_ref().and_then(cli::command_name).is_some() {
        let warning = if should_init {
            agent_of_empires::session::collect_startup_ignored_key_warnings(profile)
        } else {
            agent_of_empires::session::collect_startup_config_warnings(profile)
        };
        if let Some(w) = warning {
            eprintln!("{w}");
        }
    }
    Ok(())
}

fn emit_cli_drift_warning(
    cli: &Cli,
    debug_namespace_drift: Option<&(std::path::PathBuf, std::path::PathBuf)>,
) {
    if cli.command.is_some() {
        if let Some((release, dev)) = debug_namespace_drift {
            eprintln!(
                "\n{}\n",
                agent_of_empires::session::format_debug_namespace_warning(release, dev),
            );
        }
    }
}

/// Dispatch all synchronous CLI commands without booting a Tokio runtime.
fn run_sync(
    cli: Cli,
    is_daemon_child: bool,
    should_init: bool,
    mux_config_applied: bool,
    debug_namespace_drift: Option<(std::path::PathBuf, std::path::PathBuf)>,
) -> Result<()> {
    emit_cli_drift_warning(&cli, debug_namespace_drift.as_ref());

    if !is_daemon_child {
        if let Some(name) = cli.command.as_ref().and_then(cli::command_name) {
            track_cli_command_sync_if_opted_in(name);
        }
    }

    let aoe_profile_env = std::env::var("AOE_PROFILE").ok();
    let (profile, profile_explicit) =
        resolve_profile(cli.profile.as_deref(), aoe_profile_env.as_deref());

    // Handle commands that don't need app data or migrations.
    match cli.command {
        Some(Commands::Completion { shell }) => {
            generate(shell, &mut Cli::command(), "gato", &mut std::io::stdout());
            return Ok(());
        }
        Some(Commands::Init(args)) => return cli::init::run(args),
        Some(Commands::ExtractSessionId(args)) => return cli::extract_session_id::run(args),
        Some(Commands::Mux { command }) => {
            if !mux_config_applied {
                apply_mux_config_from_disk();
            }
            return cli::mux::run(command);
        }
        Some(Commands::Tmux { command }) => {
            use cli::tmux::TmuxCommands;
            return match command {
                TmuxCommands::Status(args) => cli::tmux::run_status(args),
            };
        }
        Some(Commands::Agents) => return cli::agents::run(),
        Some(Commands::Logs(args)) => return cli::logs::run(args),
        Some(Commands::Theme { command }) => {
            use cli::theme::ThemeCommands;
            return match command {
                ThemeCommands::List => {
                    cli::theme::run_list();
                    Ok(())
                }
                ThemeCommands::Export { name, output } => {
                    cli::theme::run_export(&name, output.as_deref())
                }
                ThemeCommands::Dir => cli::theme::run_dir(),
            };
        }
        Some(Commands::Settings { command }) => return cli::settings::run(command),
        Some(Commands::Telemetry { command }) => return cli::telemetry::run(command),
        Some(Commands::Mcp { command }) => return cli::mcp::run(&profile, command),
        Some(Commands::Skill { command }) => return cli::skill::run(command),
        Some(Commands::Uninstall(args)) => return cli::uninstall::run(args),
        Some(Commands::Stop { .. }) => return cli::killall::stop_trap(),
        _ => {}
    }

    prepare_app_data_command(&cli, &profile, should_init, mux_config_applied)?;

    match cli.command {
        Some(Commands::Add(args)) => cli::add::run(&profile, *args),
        Some(Commands::Ps(args)) => cli::ps::run(&profile, profile_explicit, args),
        Some(Commands::Remove(args)) => cli::remove::run(&profile, args),
        Some(Commands::Fleet(args)) => cli::fleet::run(&profile, args),
        Some(Commands::Session { command }) => cli::session::run_sync(&profile, command),
        Some(Commands::Group { command }) => cli::group::run(&profile, command),
        Some(Commands::Profile { command }) => cli::profile::run(&profile, command),
        Some(Commands::Project { command }) => {
            cli::project::run(&profile, profile_explicit, command)
        }
        Some(Commands::Worktree { command }) => cli::worktree::run(&profile, command),
        Some(Commands::Cityhall { command }) => cli::cityhall::run(command),
        #[cfg(feature = "serve")]
        Some(Commands::Url(args)) => cli::url::run(args),
        _ => unreachable!("async command routed to run_sync"),
    }
}

/// Dispatch async CLI commands and the TUI inside the Tokio runtime.
async fn run_async(
    cli: Cli,
    is_daemon_child: bool,
    should_init: bool,
    mux_config_applied: bool,
    debug_namespace_drift: Option<(std::path::PathBuf, std::path::PathBuf)>,
    debug_log_warning: Option<String>,
) -> Result<()> {
    emit_cli_drift_warning(&cli, debug_namespace_drift.as_ref());

    if !is_daemon_child {
        if let Some(name) = cli.command.as_ref().and_then(cli::command_name) {
            agent_of_empires::telemetry::track_cli_command(name).await;
        }
    }

    let aoe_profile_env = std::env::var("AOE_PROFILE").ok();
    let (profile, _profile_explicit) =
        resolve_profile(cli.profile.as_deref(), aoe_profile_env.as_deref());

    // Early app-data-free async commands
    match cli.command {
        #[cfg(feature = "serve")]
        Some(Commands::LogLevel(args)) => return cli::log_level::run(args).await,
        Some(Commands::Sounds { command }) => return cli::sounds::run(command).await,
        Some(Commands::Machine { command }) => return cli::machine::run(command).await,
        Some(Commands::Ssh { command }) => return cli::ssh::run(command).await,
        Some(Commands::Forward(args)) => return cli::forward::run(args).await,
        Some(Commands::Connect(args)) => return cli::connect::run(args).await,
        Some(Commands::Update(args)) => return cli::update::run(args).await,
        _ => {}
    }

    prepare_app_data_command(&cli, &profile, should_init, mux_config_applied)?;

    match cli.command {
        Some(Commands::List(args)) => cli::list::run(&profile, args).await,
        Some(Commands::Send(args)) => cli::send::run(&profile, args).await,
        Some(Commands::Chat { command }) => {
            let explicit = (!profile.is_empty()).then_some(profile.as_str());
            cli::chat::run(explicit, command).await
        }
        Some(Commands::Status(args)) => cli::status::run(&profile, args).await,
        Some(Commands::Killall(args)) => cli::killall::run(args).await,
        Some(Commands::Session { command }) => cli::session::run(&profile, command).await,
        Some(Commands::Plugin { command }) => cli::plugin::run(command).await,
        #[cfg(feature = "serve")]
        Some(Commands::Serve(args)) => cli::serve::run(&profile, args).await,
        #[cfg(feature = "serve")]
        Some(Commands::Acp { command }) => cli::acp::run(command).await,
        #[cfg(feature = "serve")]
        Some(Commands::AcpRunner(args)) => agent_of_empires::process::runner::run(*args).await,
        None => {
            let drift_msg = debug_namespace_drift.as_ref().map(|(release, dev)| {
                agent_of_empires::session::format_debug_namespace_warning(release, dev)
            });
            let combined = match (debug_log_warning, drift_msg) {
                (Some(a), Some(b)) => Some(format!("{a}\n\n{b}")),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            tui::run(&profile, combined).await
        }
        _ => unreachable!("sync command routed to run_async"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pre_clap_args_handles_internal_and_normal_commands() {
        assert_eq!(
            parse_pre_clap_args(["gato", "__muxd"]),
            Some(PreClapCommand::Muxd {
                socket_override: None,
            })
        );
        assert_eq!(
            parse_pre_clap_args(["gato", "__muxd", "--socket", "/tmp/m.sock"]),
            Some(PreClapCommand::Muxd {
                socket_override: Some(std::path::PathBuf::from("/tmp/m.sock")),
            })
        );
        assert_eq!(
            parse_pre_clap_args(["gato", "__muxd", "--socket=/tmp/eq.sock"]),
            Some(PreClapCommand::Muxd {
                socket_override: Some(std::path::PathBuf::from("/tmp/eq.sock")),
            })
        );
        assert_eq!(
            parse_pre_clap_args(["gato", "__vt-pipe", "/tmp/vt.sock"]),
            Some(PreClapCommand::VtPipe {
                sock: "/tmp/vt.sock".to_string(),
            })
        );
        assert_eq!(
            parse_pre_clap_args(["gato", "__smart-rename", "work", "sess-1"]),
            Some(PreClapCommand::SmartRename {
                force: false,
                profile: "work".to_string(),
                session_id: "sess-1".to_string(),
            })
        );
        assert_eq!(
            parse_pre_clap_args(["gato", "__smart-rename", "--force", "work", "sess-2"]),
            Some(PreClapCommand::SmartRename {
                force: true,
                profile: "work".to_string(),
                session_id: "sess-2".to_string(),
            })
        );
        assert_eq!(parse_pre_clap_args(["gato", "list"]), None);
        assert_eq!(parse_pre_clap_args(["gato"]), None);
    }

    #[test]
    fn resolve_profile_handles_flags_both_envs_and_empty_strings() {
        // Explicit -p / AGENT_OF_EMPIRES_PROFILE wins over AOE_PROFILE
        assert_eq!(
            resolve_profile(Some("work"), Some("fallback")),
            ("work".to_string(), true)
        );
        // Trimmed non-empty CLI / AGENT_OF_EMPIRES_PROFILE
        assert_eq!(
            resolve_profile(Some("  work  "), None),
            ("work".to_string(), true)
        );
        // Empty/whitespace AGENT_OF_EMPIRES_PROFILE falls back to AOE_PROFILE
        assert_eq!(
            resolve_profile(Some("   "), Some("from-aoe")),
            ("from-aoe".to_string(), true)
        );
        // AOE_PROFILE alone marks profile_explicit = true (parity with AGENT_OF_EMPIRES_PROFILE)
        assert_eq!(
            resolve_profile(None, Some("dev")),
            ("dev".to_string(), true)
        );
        // Both empty/unset -> default profile with profile_explicit = false
        assert_eq!(
            resolve_profile(Some(""), Some("  ")),
            (String::new(), false)
        );
        assert_eq!(resolve_profile(None, None), (String::new(), false));
    }

    #[test]
    fn should_try_plugin_graft_skips_version_and_flag_errors() {
        let ver_err = Cli::try_parse_from(["gato", "--version"]).err().unwrap();
        assert!(!should_try_plugin_graft(&ver_err));

        let short_ver_err = Cli::try_parse_from(["gato", "-V"]).err().unwrap();
        assert!(!should_try_plugin_graft(&short_ver_err));

        let bad_flag_err = Cli::try_parse_from(["gato", "add", "--nonexistent-flag"])
            .err()
            .unwrap();
        assert!(!should_try_plugin_graft(&bad_flag_err));

        let help_err = Cli::try_parse_from(["gato", "--help"]).err().unwrap();
        assert!(should_try_plugin_graft(&help_err));

        let plugin_cmd_err = Cli::try_parse_from(["gato", "my-plugin-cmd"])
            .err()
            .unwrap();
        assert!(should_try_plugin_graft(&plugin_cmd_err));
    }

    #[test]
    fn env_vars_to_seed_extracts_daemon_url_and_cityhall() {
        let cli = Cli::try_parse_from(["gato", "--daemon-url", "http://127.0.0.1:8080", "agents"])
            .unwrap();
        assert_eq!(
            env_vars_to_seed(&cli),
            vec![("AOE_DAEMON_URL", "http://127.0.0.1:8080".to_string())]
        );

        #[cfg(feature = "serve")]
        {
            let cli = Cli::try_parse_from(["gato", "serve", "--cityhall"]).unwrap();
            assert_eq!(
                env_vars_to_seed(&cli),
                vec![("AOE_CITYHALL_MODE", "1".to_string())]
            );
        }
    }

    #[cfg(feature = "serve")]
    #[test]
    fn serve_unavailable_error_short_circuits_non_serve_and_lifecycle_verbs() {
        // Non-serve commands and serve lifecycle verbs must NEVER invoke the
        // `web_disabled` probe (which loads `plugin::registry()` and creates
        // `<app_dir>`).
        for argv in [
            &["gato", "agents"][..],
            &["gato", "tmux", "status"][..],
            &["gato", "stop"][..],
            &["gato", "serve", "--stop"][..],
            &["gato", "serve", "--status"][..],
            &["gato", "serve", "--restart"][..],
        ] {
            let cli = Cli::try_parse_from(argv).unwrap();
            let err = serve_unavailable_error_with(&cli, || {
                panic!("web_disabled() must not be called for {argv:?}")
            });
            assert!(err.is_none(), "expected None for {argv:?}");
        }

        // Fresh `gato serve` DOES consult `web_disabled` and rejects when disabled.
        let fresh_serve = Cli::try_parse_from(["gato", "serve"]).unwrap();
        assert!(serve_unavailable_error_with(&fresh_serve, || false).is_none());
        let err = serve_unavailable_error_with(&fresh_serve, || true)
            .expect("fresh serve must error when web plugin is disabled");
        assert_eq!(err.kind(), clap::error::ErrorKind::InvalidSubcommand);
    }

    #[test]
    fn command_needs_async_distinguishes_sync_and_async_commands() {
        for sync_argv in [
            &["gato", "agents"][..],
            &["gato", "tmux", "status"][..],
            &["gato", "mux", "status"][..],
            &["gato", "completion", "bash"][..],
            &["gato", "ps"][..],
            &["gato", "group", "ls"][..],
            &["gato", "session", "show", "abc"][..],
            &["gato", "session", "stop", "abc"][..],
            &["gato", "stop"][..],
        ] {
            let cli = Cli::try_parse_from(sync_argv).unwrap();
            assert!(
                !command_needs_async(&cli.command),
                "{sync_argv:?} should run synchronously without Tokio"
            );
        }

        for async_argv in [
            &["gato"][..],
            &["gato", "list"][..],
            &["gato", "status"][..],
            &["gato", "session", "restart", "--all"][..],
            &["gato", "killall"][..],
        ] {
            let cli = Cli::try_parse_from(async_argv).unwrap();
            assert!(
                command_needs_async(&cli.command),
                "{async_argv:?} should run on async path"
            );
        }
    }
}
