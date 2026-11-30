//! `agent-of-empires status` command implementation

use anyhow::Result;
use clap::Args;
use serde::Serialize;

use crate::session::{Status, Storage};

#[derive(Args)]
pub struct StatusArgs {
    /// Show detailed session list
    #[arg(short = 'v', long)]
    verbose: bool,

    /// Only output waiting count (for scripts)
    #[arg(short = 'q', long)]
    quiet: bool,

    /// Output as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Default, Serialize)]
struct StatusCounts {
    waiting: usize,
    running: usize,
    idle: usize,
    stopped: usize,
    error: usize,
    total: usize,
}

#[tracing::instrument(target = "cli.session", skip_all, fields(profile = %profile))]
pub async fn run(profile: &str, args: StatusArgs) -> Result<()> {
    let storage = Storage::open_unwatched(profile)?;
    let (mut instances, _) = storage.load_with_groups()?;
    for inst in &mut instances {
        inst.source_profile = storage.profile().to_string();
    }

    if instances.is_empty() {
        if args.json {
            println!("{}", serde_json::to_string(&StatusCounts::default())?);
        } else if args.quiet {
            println!("0");
        } else {
            println!("No sessions in profile '{}'.", storage.profile());
        }
        return Ok(());
    }

    // Resolving the profile config installs the declarative status-rule
    // registry (`[[agents.<name>.status_rules]]`); the per-instance poll
    // below never loads config itself.
    crate::session::profile_config::resolve_config_or_warn(profile);

    // Refresh tmux session cache
    crate::tmux::refresh_session_cache();

    let contended = crate::session::Instance::contended_capture_cwds(&instances);
    for inst in &mut instances {
        inst.update_status();
        inst.self_heal_session_id(profile, &contended);
    }

    let counts = count_by_status(&instances);

    if args.json {
        println!("{}", serde_json::to_string(&counts)?);
    } else if args.quiet {
        println!("{}", counts.waiting);
    } else if args.verbose {
        let home = dirs::home_dir();
        print_status_group("WAITING", "⠃", Status::Waiting, &instances, home.as_deref());
        print_status_group("RUNNING", "⠋", Status::Running, &instances, home.as_deref());
        print_status_group("IDLE", "⠒", Status::Idle, &instances, home.as_deref());
        print_status_group("STOPPED", "⠒", Status::Stopped, &instances, home.as_deref());
        print_status_group("ERROR", "✕", Status::Error, &instances, home.as_deref());
        println!(
            "Total: {} sessions in profile '{}'",
            counts.total,
            storage.profile()
        );
    } else if counts.stopped > 0 {
        println!(
            "{} waiting • {} running • {} idle • {} stopped",
            counts.waiting, counts.running, counts.idle, counts.stopped
        );
    } else {
        println!(
            "{} waiting • {} running • {} idle",
            counts.waiting, counts.running, counts.idle
        );
    }

    // Show update notice if available (skip for JSON/quiet output)
    if !args.json && !args.quiet {
        crate::update::print_update_notice().await;
    }

    Ok(())
}

fn count_by_status(instances: &[crate::session::Instance]) -> StatusCounts {
    let mut counts = StatusCounts::default();
    for inst in instances {
        match inst.status {
            Status::Running => counts.running += 1,
            Status::Waiting => counts.waiting += 1,
            Status::Idle => counts.idle += 1,
            Status::Unknown => counts.idle += 1,
            Status::Stopped => counts.stopped += 1,
            Status::Error => counts.error += 1,
            Status::Starting => counts.idle += 1,
            Status::Deleting => {}
            Status::Creating => {}
        }
        counts.total += 1;
    }
    counts
}

fn print_status_group(
    label: &str,
    symbol: &str,
    status: Status,
    instances: &[crate::session::Instance],
    home: Option<&std::path::Path>,
) {
    let matching: Vec<_> = instances.iter().filter(|i| i.status == status).collect();
    if matching.is_empty() {
        return;
    }

    println!("{} ({}):", label, matching.len());
    for inst in matching {
        let path = super::shorten_path_with_home(&inst.project_path, home);
        println!("  {} {:<16} {:<10} {}", symbol, inst.title, inst.tool, path);
    }
    println!();
}
