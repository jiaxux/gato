//! `agent-of-empires uninstall` command implementation

use anyhow::Result;
use clap::Args;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::Command;

#[derive(Args)]
pub struct UninstallArgs {
    /// Keep data directory (sessions, config, logs)
    #[arg(long)]
    keep_data: bool,

    /// Keep tmux configuration
    #[arg(long)]
    keep_tmux_config: bool,

    /// Show what would be removed without removing
    #[arg(long)]
    dry_run: bool,

    /// Skip confirmation prompts
    #[arg(short = 'y')]
    yes: bool,
}

struct FoundItem {
    item_type: String,
    path: PathBuf,
}

#[tracing::instrument(target = "cli.session", skip_all)]
pub fn run(args: UninstallArgs) -> Result<()> {
    println!("╔════════════════════════════════════════╗");
    println!("║            Gato Uninstaller            ║");
    println!("╚════════════════════════════════════════╝");
    println!();

    if args.dry_run {
        println!("DRY RUN MODE - Nothing will be removed");
        println!();
    }

    let home_dir = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("Cannot find home directory"))?;

    // Collect all possible data directory locations. The home-dotfile path is
    // always included (it is the macOS default and the pre-XDG Linux location),
    // alongside the XDG path, so either layout is cleaned up.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let data_dirs = {
        let mut dirs = vec![home_dir.join(".gato")];
        if let Ok(base) = crate::session::xdg_config_base() {
            dirs.push(base.join("gato"));
        }
        dirs
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let data_dirs = vec![home_dir.join(".gato")];

    let mut found_items: Vec<FoundItem> = Vec::new();

    // Check common binary locations for "gato"
    let mut binary_locations = vec![
        home_dir.join(".local/bin/gato"),
        PathBuf::from("/usr/local/bin/gato"),
        home_dir.join("bin/gato"),
    ];

    // Also check the currently running binary's location
    if let Ok(current_exe) = std::env::current_exe() {
        if let Ok(canonical) = current_exe.canonicalize() {
            if !binary_locations.contains(&canonical) {
                binary_locations.push(canonical);
            }
        }
    }

    for loc in &binary_locations {
        if loc.exists() && !found_items.iter().any(|i| i.path == *loc) {
            found_items.push(FoundItem {
                item_type: "binary".to_string(),
                path: loc.clone(),
            });
            println!("Found: Binary at {}", loc.display());
        }
    }

    // Check for data directories
    for data_dir in &data_dirs {
        if data_dir.is_dir() {
            let mut session_count = 0;
            let mut profile_count = 0;
            let profiles_dir = data_dir.join("profiles");
            if profiles_dir.is_dir() {
                if let Ok(entries) = fs::read_dir(&profiles_dir) {
                    for entry in entries.flatten() {
                        if entry.path().is_dir() {
                            profile_count += 1;
                            let sessions_file = entry.path().join("sessions.json");
                            if let Ok(content) = fs::read_to_string(&sessions_file) {
                                session_count += content.matches("\"id\"").count();
                            }
                        }
                    }
                }
            }

            found_items.push(FoundItem {
                item_type: "data".to_string(),
                path: data_dir.clone(),
            });
            println!("Found: Data directory at {}", data_dir.display());
            println!(
                "       {} profiles, {} sessions",
                profile_count, session_count
            );
        }
    }

    // Check for tmux config
    let tmux_conf = home_dir.join(".tmux.conf");
    if let Ok(content) = fs::read_to_string(&tmux_conf) {
        if content.contains("# agent-of-empires configuration") {
            found_items.push(FoundItem {
                item_type: "tmux".to_string(),
                path: tmux_conf.clone(),
            });
            println!("Found: tmux configuration in ~/.tmux.conf");
        }
    }

    println!();

    if found_items.is_empty() {
        println!("Gato does not appear to be installed.");
        return Ok(());
    }

    // Summary
    println!("The following will be removed:");
    println!();

    for item in &found_items {
        match item.item_type.as_str() {
            "binary" => println!("  • Binary: {}", item.path.display()),
            "data" => {
                if args.keep_data {
                    println!("  ○ Data directory: {} (keeping)", item.path.display());
                } else {
                    println!("  • Data directory: {}", item.path.display());
                    println!("    Including: sessions, logs, config");
                }
            }
            "tmux" => {
                if args.keep_tmux_config {
                    println!("  ○ tmux config: ~/.tmux.conf (keeping)");
                } else {
                    println!("  • tmux config block in ~/.tmux.conf");
                }
            }
            _ => {}
        }
    }

    println!();

    // Confirm
    if !args.yes && !args.dry_run {
        print!("Proceed with uninstall? [y/N] ");
        io::stdout().flush()?;

        let mut response = String::new();
        io::stdin().read_line(&mut response)?;

        if response.trim().to_lowercase() != "y" {
            println!("Uninstall cancelled.");
            return Ok(());
        }
        println!();
    }

    if args.dry_run {
        println!("Dry run complete. No changes made.");
        return Ok(());
    }

    println!("Uninstalling...");
    println!();

    // Remove AoE hooks from agent settings files (e.g. ~/.claude/settings.json)
    crate::hooks::uninstall_all_hooks();

    // Perform uninstall
    let mut had_errors = false;
    for item in &found_items {
        match item.item_type.as_str() {
            "binary" => {
                println!("Removing binary at {}...", item.path.display());
                match fs::remove_file(&item.path) {
                    Ok(()) => println!("✓ Binary removed: {}", item.path.display()),
                    Err(err) => {
                        // Try with sudo
                        match Command::new("sudo")
                            .args(["rm", "-f", &item.path.to_string_lossy()])
                            .status()
                        {
                            Ok(status) if status.success() => {
                                println!("✓ Binary removed: {}", item.path.display());
                            }
                            Ok(status) => {
                                had_errors = true;
                                eprintln!(
                                    "Warning: failed to remove binary {} ({err}; sudo rm exited with {status})",
                                    item.path.display()
                                );
                            }
                            Err(sudo_err) => {
                                had_errors = true;
                                eprintln!(
                                    "Warning: failed to remove binary {} ({err}; sudo failed: {sudo_err})",
                                    item.path.display()
                                );
                            }
                        }
                    }
                }
            }
            "data" if !args.keep_data => {
                println!("Removing data directory...");
                match fs::remove_dir_all(&item.path) {
                    Ok(()) => println!("✓ Data directory removed: {}", item.path.display()),
                    Err(err) => {
                        had_errors = true;
                        eprintln!(
                            "Warning: failed to remove data directory {}: {err}",
                            item.path.display()
                        );
                    }
                }
            }
            "tmux" if !args.keep_tmux_config => {
                println!("Removing tmux configuration...");
                match fs::read_to_string(&item.path) {
                    Ok(content) => {
                        let backup_path = format!("{}.bak.aoe-uninstall", item.path.display());
                        if let Err(err) = fs::write(&backup_path, &content) {
                            had_errors = true;
                            eprintln!(
                                "Warning: failed to write tmux config backup {backup_path}: {err}"
                            );
                            continue;
                        }

                        match strip_tmux_config_block(&content) {
                            Some(new_content) => match fs::write(&item.path, new_content) {
                                Ok(()) => println!(
                                    "✓ tmux configuration removed (backup: {})",
                                    backup_path
                                ),
                                Err(err) => {
                                    had_errors = true;
                                    eprintln!(
                                        "Warning: failed to update {}: {err}",
                                        item.path.display()
                                    );
                                }
                            },
                            None => {
                                had_errors = true;
                                eprintln!(
                                    "Warning: could not locate a well-formed agent-of-empires \
                                     config block in {}; leaving it untouched (backup: {})",
                                    item.path.display(),
                                    backup_path
                                );
                            }
                        }
                    }
                    Err(err) => {
                        had_errors = true;
                        eprintln!("Warning: failed to read {}: {err}", item.path.display());
                    }
                }
            }
            _ => {}
        }
    }

    println!();
    if had_errors {
        println!("Uninstall finished with warnings; see messages above.");
    } else {
        println!("╔════════════════════════════════════════╗");
        println!("║     Uninstall complete!                ║");
        println!("╚════════════════════════════════════════╝");
    }
    println!();

    if args.keep_data {
        let preserved: Vec<_> = found_items
            .iter()
            .filter(|i| i.item_type == "data")
            .collect();
        for item in preserved {
            println!("Note: Data directory preserved at {}", item.path.display());
        }
    }

    if args.keep_tmux_config {
        println!("Note: tmux config preserved in ~/.tmux.conf");
    }

    println!();
    println!("Thank you for using Gato!");
    println!("Feedback: https://github.com/jiaxux/gato/issues");

    Ok(())
}

/// Remove the Gato/agent-of-empires configuration block from `~/.tmux.conf`.
/// Searches for the end marker strictly *after* the start marker so inverted
/// or malformed markers never slice backwards and duplicate user config.
fn strip_tmux_config_block(content: &str) -> Option<String> {
    const START_MARKER: &str = "# agent-of-empires configuration";
    const END_MARKER: &str = "# End agent-of-empires configuration";

    let start = content.find(START_MARKER)?;
    let after_start = start + START_MARKER.len();
    let rel_end = content[after_start..].find(END_MARKER)?;
    let end = after_start + rel_end + END_MARKER.len();

    let mut new_content = format!("{}{}", &content[..start], &content[end..]);
    while new_content.contains("\n\n\n") {
        new_content = new_content.replace("\n\n\n", "\n\n");
    }
    Some(new_content.trim_end().to_string() + "\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_tmux_config_block_removes_well_formed_block() {
        let input = "\
set -g mouse on

# agent-of-empires configuration
set -g status on
# End agent-of-empires configuration

set -g history-limit 10000
";
        let out = strip_tmux_config_block(input).expect("block should be stripped");
        assert!(!out.contains("agent-of-empires"));
        assert!(out.contains("set -g mouse on"));
        assert!(out.contains("set -g history-limit 10000"));
        assert!(!out.contains("\n\n\n"));
    }

    #[test]
    fn strip_tmux_config_block_rejects_inverted_markers() {
        let input = "\
# End agent-of-empires configuration
set -g mouse on
# agent-of-empires configuration
set -g status on
";
        assert_eq!(
            strip_tmux_config_block(input),
            None,
            "inverted markers must return None instead of duplicating content"
        );
    }

    #[test]
    fn strip_tmux_config_block_rejects_missing_start_or_end() {
        assert_eq!(strip_tmux_config_block("set -g mouse on\n"), None);
        assert_eq!(
            strip_tmux_config_block("# agent-of-empires configuration\nset -g status on\n"),
            None
        );
        assert_eq!(
            strip_tmux_config_block("# End agent-of-empires configuration\n"),
            None
        );
    }

    #[test]
    fn strip_tmux_config_block_ignores_stray_end_before_start() {
        let input = "\
# End agent-of-empires configuration
keep-before
# agent-of-empires configuration
drop-me
# End agent-of-empires configuration
keep-after
";
        let out = strip_tmux_config_block(input).expect("valid block after stray end");
        assert!(out.contains("keep-before"));
        assert!(out.contains("keep-after"));
        assert!(!out.contains("drop-me"));
    }
}
