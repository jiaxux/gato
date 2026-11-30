//! `agent-of-empires group` subcommands implementation

use anyhow::{bail, Result};
use clap::{Args, Subcommand};
use serde::Serialize;
use std::collections::HashMap;

use crate::session::{GroupTree, Storage};

#[derive(Subcommand)]
pub enum GroupCommands {
    /// List all groups
    #[command(alias = "ls")]
    List(GroupListArgs),

    /// Create a new group
    Create(GroupCreateArgs),

    /// Delete a group
    Delete(GroupDeleteArgs),

    /// Move session to group
    Move(GroupMoveArgs),
}

#[derive(Args)]
pub struct GroupListArgs {
    /// Output as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Args)]
pub struct GroupCreateArgs {
    /// Group name
    name: String,

    /// Parent group for creating subgroups
    #[arg(long)]
    parent: Option<String>,
}

#[derive(Args)]
pub struct GroupDeleteArgs {
    /// Group name
    name: String,

    /// Force delete by moving sessions to default group
    #[arg(long)]
    force: bool,
}

#[derive(Args)]
pub struct GroupMoveArgs {
    /// Session ID or title
    identifier: String,

    /// Target group
    group: String,
}

#[derive(Serialize)]
struct GroupInfo {
    name: String,
    path: String,
    session_count: usize,
    children: Vec<String>,
}

#[tracing::instrument(target = "cli.session", skip_all, fields(profile = %profile))]
pub fn run(profile: &str, command: GroupCommands) -> Result<()> {
    match command {
        GroupCommands::List(args) => list_groups(profile, args),
        GroupCommands::Create(args) => create_group(profile, args),
        GroupCommands::Delete(args) => delete_group(profile, args),
        GroupCommands::Move(args) => move_session(profile, args),
    }
}

fn list_groups(profile: &str, args: GroupListArgs) -> Result<()> {
    let storage = Storage::open_unwatched(profile)?;
    let (instances, groups) = storage.load_with_groups()?;

    let group_tree = GroupTree::new_with_groups(&instances, &groups);
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for inst in &instances {
        *counts.entry(inst.group_path.as_str()).or_insert(0) += 1;
    }
    let session_count = |path: &str| counts.get(path).copied().unwrap_or(0);

    if args.json {
        let group_list: Vec<GroupInfo> = group_tree
            .get_all_groups()
            .iter()
            .map(|g| GroupInfo {
                name: g.name.clone(),
                path: g.path.clone(),
                session_count: session_count(&g.path),
                children: g.children.iter().map(|c| c.name.clone()).collect(),
            })
            .collect();
        super::output::print_json(&group_list)?;
    } else {
        let all_groups = group_tree.get_all_groups();
        if all_groups.is_empty() {
            println!("No groups found.");
            println!("Create one with: gato group create <name>");
            return Ok(());
        }

        println!("Groups:\n");
        for group in &all_groups {
            let session_count = session_count(&group.path);
            let indent = group.path.matches('/').count();
            println!(
                "{}• {} ({} sessions)",
                "  ".repeat(indent),
                group.name,
                session_count
            );
        }
        println!("\nTotal: {} groups", all_groups.len());
    }

    Ok(())
}

fn create_group(profile: &str, args: GroupCreateArgs) -> Result<()> {
    let name = args.name.trim().to_string();
    if name.is_empty() {
        bail!("Group name cannot be empty");
    }
    let group_path = if let Some(parent) = &args.parent {
        let parent = parent.trim();
        if parent.is_empty() {
            bail!("Parent group name cannot be empty");
        }
        format!("{parent}/{name}")
    } else {
        name
    };

    let storage = Storage::open_unwatched(profile)?;

    storage.update(|instances, groups| {
        let mut group_tree = GroupTree::new_with_groups(instances, groups);
        if group_tree.group_exists(&group_path) {
            bail!("Group already exists: {}", group_path);
        }
        group_tree.create_group(&group_path);
        *groups = group_tree.get_all_groups();
        Ok(())
    })?;

    println!("✓ Created group: {}", group_path);
    Ok(())
}

fn delete_group(profile: &str, args: GroupDeleteArgs) -> Result<()> {
    let storage = Storage::open_unwatched(profile)?;
    let name = args.name.trim().to_string();
    let prefix = format!("{name}/");
    let force = args.force;

    let session_count = storage.update(|instances, groups| {
        let mut group_tree = GroupTree::new_with_groups(instances, groups);
        if !group_tree.group_exists(&name) {
            bail!("Group not found: {}", name);
        }

        let session_count = instances
            .iter()
            .filter(|i| i.group_path == name || i.group_path.starts_with(&prefix))
            .count();

        if session_count > 0 {
            if !force {
                bail!(
                    "Group '{}' contains {} sessions. Use --force to move them to default group.",
                    name,
                    session_count
                );
            }

            for inst in instances.iter_mut() {
                if inst.group_path == name || inst.group_path.starts_with(&prefix) {
                    inst.group_path = String::new();
                }
            }
        }

        group_tree.delete_group(&name);
        *groups = group_tree.get_all_groups();
        Ok(session_count)
    })?;

    println!("✓ Deleted group: {}", name);
    if force && session_count > 0 {
        println!("  Moved {} sessions to default group", session_count);
    }

    Ok(())
}

fn move_session(profile: &str, args: GroupMoveArgs) -> Result<()> {
    let storage = Storage::open_unwatched(profile)?;
    let identifier = args.identifier.trim().to_string();
    let group = args.group.trim().to_string();

    let old_group = storage.update(|instances, groups| {
        let old = super::patch_instance(instances, &identifier, |inst| {
            let old = inst.group_path.clone();
            inst.group_path = group.clone();
            Ok(old)
        })?;

        if !group.is_empty() {
            let mut group_tree = GroupTree::new_with_groups(instances, groups);
            group_tree.create_group(&group);
            *groups = group_tree.get_all_groups();
        }
        Ok(old)
    })?;

    if old_group.is_empty() {
        println!("✓ Moved session to group: {}", group);
    } else {
        println!("✓ Moved session from '{}' to '{}'", old_group, group);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::Instance;

    #[test]
    #[serial_test::serial]
    fn create_group_rejects_empty_and_whitespace_names() {
        let _guard = crate::session::test_support::isolate_app_dir();
        let storage = Storage::new_unwatched("grp-test").unwrap();

        for bad in ["", "   ", "\t\n"] {
            let err = create_group(
                "grp-test",
                GroupCreateArgs {
                    name: bad.to_string(),
                    parent: None,
                },
            )
            .unwrap_err();
            assert!(
                err.to_string().contains("cannot be empty"),
                "expected empty-name error for {bad:?}, got: {err}"
            );
        }

        let err = create_group(
            "grp-test",
            GroupCreateArgs {
                name: "sub".to_string(),
                parent: Some("   ".to_string()),
            },
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("Parent group name cannot be empty"));

        let (_, groups) = storage.load_with_groups().unwrap();
        assert!(groups.is_empty(), "no empty group should be persisted");
    }

    #[test]
    #[serial_test::serial]
    fn delete_group_force_clears_subgroups_without_touching_siblings() {
        let _guard = crate::session::test_support::isolate_app_dir();
        let storage = Storage::new_unwatched("grp-del").unwrap();

        create_group(
            "grp-del",
            GroupCreateArgs {
                name: "work".to_string(),
                parent: None,
            },
        )
        .unwrap();
        create_group(
            "grp-del",
            GroupCreateArgs {
                name: "sub".to_string(),
                parent: Some("work".to_string()),
            },
        )
        .unwrap();
        create_group(
            "grp-del",
            GroupCreateArgs {
                name: "workspace".to_string(),
                parent: None,
            },
        )
        .unwrap();

        storage
            .update(|instances, _| {
                let mut a = Instance::new("a", "/tmp/a");
                a.group_path = "work".to_string();
                let mut b = Instance::new("b", "/tmp/b");
                b.group_path = "work/sub".to_string();
                let mut c = Instance::new("c", "/tmp/c");
                c.group_path = "workspace".to_string();
                instances.extend([a, b, c]);
                Ok(())
            })
            .unwrap();

        delete_group(
            "grp-del",
            GroupDeleteArgs {
                name: "work".to_string(),
                force: true,
            },
        )
        .unwrap();

        let (instances, _) = storage.load_with_groups().unwrap();
        let by_title = |t: &str| {
            instances
                .iter()
                .find(|i| i.title == t)
                .unwrap()
                .group_path
                .clone()
        };
        assert_eq!(by_title("a"), "");
        assert_eq!(by_title("b"), "");
        assert_eq!(
            by_title("c"),
            "workspace",
            "sibling prefix group must stay intact"
        );
    }
}
