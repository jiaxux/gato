//! `aoe skill` CLI for discovering and managing agent skills.

use std::io::Read;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};

use crate::session::skills_model::{self, SkillError, SkillProvenance};

#[derive(Subcommand, Debug)]
pub enum SkillCommands {
    /// List discovered skills and their source roots.
    List(SkillListArgs),
    /// Print one skill's SKILL.md.
    View(SkillViewArgs),
    /// Print a binary-embedded Gato skill or CLI usage guide by topic.
    Get(SkillGetArgs),
    /// Create a new Gato-managed skill.
    Add(SkillAddArgs),
    /// Edit a Gato-managed skill.
    Edit(SkillEditArgs),
    /// Copy an external skill into Gato's managed store.
    Adopt(SkillAdoptArgs),
    /// Delete a Gato-managed skill.
    Remove(SkillRemoveArgs),
    /// Copy Gato-managed skills into the agents' own skills directories.
    Sync(SkillSyncArgs),
}

#[derive(Args, Debug)]
pub struct SkillListArgs {
    /// Output machine-readable JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct SkillViewArgs {
    /// Skill directory name.
    directory: String,
    /// Source root id, or aoe-managed.
    #[arg(long, default_value = "aoe-managed")]
    source: String,
    /// Output metadata and content as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct SkillGetArgs {
    /// Embedded topic name (e.g. gato-chat, gato-media, worktree, cli). Omit or pass --list to list topics.
    pub topic: Option<String>,
    /// List all available binary-embedded skill topics.
    #[arg(long)]
    pub list: bool,
    /// Output topic metadata and markdown content as JSON.
    #[arg(long)]
    pub json: bool,
}

/// A version-matched skill or CLI guide embedded directly in the `gato` binary.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct EmbeddedSkill {
    pub topic: &'static str,
    pub aliases: &'static [&'static str],
    pub summary: &'static str,
    pub content: &'static str,
}

const EMBEDDED_SKILLS: &[EmbeddedSkill] = &[
    EmbeddedSkill {
        topic: "gato-chat",
        aliases: &["chat"],
        summary: "Agent-to-agent messaging across sibling Gato sessions",
        content: include_str!("../../skills/gato-chat/SKILL.md"),
    },
    EmbeddedSkill {
        topic: "gato-media",
        aliases: &["media"],
        summary: "Clickable Kitty Graphics image/PDF/video output formatting",
        content: include_str!("../../skills/gato-media/SKILL.md"),
    },
    EmbeddedSkill {
        topic: "gato-worktree",
        aliases: &["worktree", "checkpoints", "checkpoint"],
        summary:
            "Git worktrees, copy_files/symlink_files, .worktreeinclude, orca.yaml & checkpoints",
        content: include_str!("../../skills/gato-worktree/SKILL.md"),
    },
    EmbeddedSkill {
        topic: "gato-cli",
        aliases: &["cli", "overview", "usage", "sessions", "git"],
        summary: "Version-matched Gato CLI quick reference",
        content: include_str!("../../skills/gato-cli/SKILL.md"),
    },
];

/// Return all binary-embedded skills and CLI usage topics.
pub fn list_embedded_skills() -> &'static [EmbeddedSkill] {
    EMBEDDED_SKILLS
}

/// Look up a binary-embedded skill by canonical topic name or alias (case-insensitive).
pub fn get_embedded_skill(topic: &str) -> Option<&'static EmbeddedSkill> {
    let needle = topic.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return None;
    }
    EMBEDDED_SKILLS.iter().find(|entry| {
        entry.topic.eq_ignore_ascii_case(&needle)
            || entry
                .aliases
                .iter()
                .any(|alias| alias.eq_ignore_ascii_case(&needle))
    })
}

#[derive(Args, Debug)]
pub struct SkillAddArgs {
    /// Skill directory name.
    directory: String,
    /// Short description used in the generated SKILL.md.
    #[arg(long)]
    description: Option<String>,
}

#[derive(Args, Debug)]
pub struct SkillEditArgs {
    /// Managed skill directory name.
    directory: String,
    /// Read replacement SKILL.md from this file. Use - for stdin.
    #[arg(long, value_name = "PATH")]
    file: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub struct SkillAdoptArgs {
    /// External source root id, such as claude-user or agents-standard.
    source: String,
    /// Source skill directory name.
    directory: String,
    /// Destination directory name in Gato's managed store.
    #[arg(long = "as")]
    destination: Option<String>,
}

#[derive(Args, Debug)]
pub struct SkillRemoveArgs {
    /// Managed skill directory name.
    directory: String,
}

#[derive(Args, Debug)]
pub struct SkillSyncArgs {
    /// Limit the sync to these source roots. Repeatable. Defaults to all of them.
    #[arg(long = "root", value_name = "ID")]
    roots: Vec<String>,
    /// Take over this skill in the agents' directories, overwriting a skill Gato
    /// does not manage or a propagated copy that was edited there. Repeatable.
    /// Without it a sync never overwrites anything it did not itself write.
    #[arg(long = "replace", value_name = "DIRECTORY")]
    replace: Vec<String>,
    /// Reconcile only this skill. Repeatable. Defaults to every managed skill.
    #[arg(long = "only", value_name = "DIRECTORY")]
    only: Vec<String>,
    /// Output the per-skill outcomes as JSON.
    #[arg(long)]
    json: bool,
}

pub fn run(command: SkillCommands) -> Result<()> {
    match command {
        SkillCommands::List(args) => list(args),
        SkillCommands::View(args) => view(args),
        SkillCommands::Get(args) => get_embedded(args),
        SkillCommands::Add(args) => add(args),
        SkillCommands::Edit(args) => edit(args),
        SkillCommands::Adopt(args) => adopt(args),
        SkillCommands::Remove(args) => remove(args),
        SkillCommands::Sync(args) => sync(args),
    }
}

fn get_embedded(args: SkillGetArgs) -> Result<()> {
    if args.list || args.topic.as_deref().is_none_or(|t| t.trim().is_empty()) {
        if args.json {
            let entries: Vec<_> = EMBEDDED_SKILLS
                .iter()
                .map(|s| {
                    serde_json::json!({
                        "topic": s.topic,
                        "aliases": s.aliases,
                        "summary": s.summary,
                    })
                })
                .collect();
            super::output::print_json(&serde_json::json!({ "topics": entries }))?;
            return Ok(());
        }
        println!("{:<18} {:<26} SUMMARY", "TOPIC", "ALIASES");
        for skill in EMBEDDED_SKILLS {
            println!(
                "{:<18} {:<26} {}",
                skill.topic,
                skill.aliases.join(", "),
                skill.summary
            );
        }
        return Ok(());
    }

    let topic = args.topic.as_deref().unwrap_or_default();
    let Some(skill) = get_embedded_skill(topic) else {
        let available: Vec<&str> = EMBEDDED_SKILLS.iter().map(|s| s.topic).collect();
        bail!(
            "unknown embedded skill topic {:?}; available topics: {}",
            topic,
            available.join(", ")
        );
    };

    if args.json {
        super::output::print_json(skill)?;
    } else {
        print!("{}", skill.content);
    }
    Ok(())
}

fn list(args: SkillListArgs) -> Result<()> {
    let skills = skills_model::discover_all()?;
    if args.json {
        super::output::print_json(&serde_json::json!({
            "skills": skills,
            "roots": skills_model::skill_roots(),
        }))?;
        return Ok(());
    }
    if skills.is_empty() {
        println!("No skills found.");
        return Ok(());
    }
    println!("{:<24} {:<20} NAME", "DIRECTORY", "SOURCE");
    for skill in skills {
        println!(
            "{:<24} {:<20} {}",
            skill.directory,
            skill.provenance.label(),
            skill.name
        );
    }
    Ok(())
}

fn view(args: SkillViewArgs) -> Result<()> {
    let (home, app_dir) = skills_dirs()?;
    let provenance = parse_source(&args.source)?;
    let skill = skills_model::read_skill(&home, &app_dir, &provenance, &args.directory)
        .map_err(skill_error)?;
    if args.json {
        super::output::print_json(&skill)?;
    } else {
        print!("{}", skill.content);
    }
    Ok(())
}

fn add(args: SkillAddArgs) -> Result<()> {
    let (_, app_dir) = skills_dirs()?;
    skills_model::create_skill(&app_dir, &args.directory, args.description.as_deref())
        .map_err(skill_error)?;
    println!("Created managed skill {}.", args.directory);
    Ok(())
}

fn edit(args: SkillEditArgs) -> Result<()> {
    let (home, app_dir) = skills_dirs()?;
    // Every input path is bounded before it becomes a String. edit_skill
    // enforces the same limit, but only after the whole input is already in
    // memory, so an oversized file or an endless stdin stream would be read in
    // full just to be rejected.
    let content = match args.file {
        Some(path) if path.as_os_str() == "-" => read_stdin_capped()?,
        Some(path) => skills_model::read_file_capped(&path, skills_model::MAX_SKILL_MD_BYTES)
            .with_context(|| format!("failed to read {}", path.display()))?,
        None => edit_with_editor(&home, &app_dir, &args.directory)?,
    };
    skills_model::edit_skill(&home, &app_dir, &args.directory, &content).map_err(skill_error)?;
    println!("Updated managed skill {}.", args.directory);
    Ok(())
}

fn edit_with_editor(
    home: &std::path::Path,
    app_dir: &std::path::Path,
    directory: &str,
) -> Result<String> {
    let skill = skills_model::read_skill(home, app_dir, &SkillProvenance::AoeManaged, directory)
        .map_err(skill_error)?;
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("SKILL.md");
    std::fs::write(&path, skill.content)?;
    let editor = resolve_editor(
        std::env::var("VISUAL").ok().as_deref(),
        std::env::var("EDITOR").ok().as_deref(),
    );
    let mut parts = shell_words::split(&editor).context("failed to parse editor command")?;
    if parts.is_empty() {
        bail!("editor command is empty");
    }
    let program = parts.remove(0);
    let status = Command::new(program)
        .args(parts)
        .arg(&path)
        .status()
        .context("failed to launch editor")?;
    if !status.success() {
        bail!("editor exited with status {status}");
    }
    skills_model::read_file_capped(&path, skills_model::MAX_SKILL_MD_BYTES)
        .context("failed to read edited SKILL.md")
}

/// Read stdin, refusing more than the `SKILL.md` limit. Reads through one
/// handle and rejects an overflow byte, so a stream that never ends cannot
/// exhaust memory before validation runs.
fn read_stdin_capped() -> Result<String> {
    let mut buf = Vec::new();
    std::io::stdin()
        .take(skills_model::MAX_SKILL_MD_BYTES + 1)
        .read_to_end(&mut buf)?;
    if buf.len() as u64 > skills_model::MAX_SKILL_MD_BYTES {
        bail!(
            "SKILL.md is too large: the limit is {} bytes",
            skills_model::MAX_SKILL_MD_BYTES
        );
    }
    String::from_utf8(buf).context("stdin is not valid UTF-8")
}

fn adopt(args: SkillAdoptArgs) -> Result<()> {
    let (home, app_dir) = skills_dirs()?;
    let provenance = parse_external_source(&args.source)?;
    let destination = skills_model::adopt_skill(
        &home,
        &app_dir,
        &provenance,
        &args.directory,
        args.destination.as_deref(),
    )
    .map_err(skill_error)?;
    println!(
        "Adopted {} as managed skill {}.",
        args.directory, destination
    );
    Ok(())
}

fn remove(args: SkillRemoveArgs) -> Result<()> {
    let (home, app_dir) = skills_dirs()?;
    skills_model::delete_skill(&home, &app_dir, &args.directory).map_err(skill_error)?;
    println!("Removed managed skill {}.", args.directory);
    Ok(())
}

fn sync(args: SkillSyncArgs) -> Result<()> {
    let (home, app_dir) = skills_dirs()?;
    let options = skills_model::SyncOptions {
        replace: args.replace.into_iter().collect(),
        only: args.only.into_iter().collect(),
    };
    let outcomes = if args.roots.is_empty() {
        skills_model::sync_all_roots(&home, &app_dir, &options)
    } else {
        let mut out = Vec::new();
        for root in &args.roots {
            out.extend(
                skills_model::sync_root(&home, &app_dir, root, &options).map_err(skill_error)?,
            );
        }
        out
    };

    if args.json {
        super::output::print_json(&outcomes)?;
    } else if outcomes.is_empty() {
        println!("No Gato-managed skills to share.");
    } else {
        println!("{:<24} {:<20} {:<10} DETAIL", "DIRECTORY", "ROOT", "STATUS");
        for outcome in &outcomes {
            println!(
                "{:<24} {:<20} {:<10} {}",
                outcome.directory,
                outcome.root,
                format!("{:?}", outcome.status).to_lowercase(),
                outcome.message.as_deref().unwrap_or("")
            );
        }
    }

    // A conflict is a normal, reportable result: the user's own file is intact.
    // Only a genuine failure to write is worth a non-zero exit.
    let failed = outcomes
        .iter()
        .filter(|o| o.status == skills_model::SyncStatus::Error)
        .count();
    if failed > 0 {
        bail!("{failed} skill(s) could not be shared");
    }
    Ok(())
}

fn skills_dirs() -> Result<(PathBuf, PathBuf)> {
    let home = dirs::home_dir().context("could not resolve home dir for skills")?;
    Ok((home, crate::session::get_app_dir()?))
}

fn parse_source(source: &str) -> Result<SkillProvenance> {
    if source == "aoe-managed" {
        Ok(SkillProvenance::AoeManaged)
    } else {
        parse_external_source(source)
    }
}

fn parse_external_source(source: &str) -> Result<SkillProvenance> {
    if skills_model::skill_root(source).is_none() {
        let roots = skills_model::skill_roots()
            .iter()
            .map(|root| root.id)
            .collect::<Vec<_>>()
            .join(", ");
        bail!("unknown skill source {source:?}; expected one of: {roots}");
    }
    Ok(SkillProvenance::External {
        root: source.to_string(),
    })
}

fn skill_error(error: SkillError) -> anyhow::Error {
    match error {
        SkillError::InvalidInput(message)
        | SkillError::NotFound(message)
        | SkillError::Collision(message)
        | SkillError::ReadOnly(message) => anyhow::anyhow!("{message}"),
        SkillError::Io(error) => error,
    }
}

fn resolve_editor(visual: Option<&str>, editor: Option<&str>) -> String {
    visual
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .or_else(|| editor.map(str::trim).filter(|v| !v.is_empty()))
        .unwrap_or("vi")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_parser_accepts_managed_and_known_roots() {
        assert_eq!(
            parse_source("aoe-managed").unwrap(),
            SkillProvenance::AoeManaged
        );
        assert_eq!(
            parse_source("agents-standard").unwrap(),
            SkillProvenance::External {
                root: "agents-standard".to_string()
            }
        );
        assert!(parse_source("unknown").is_err());
    }

    #[test]
    fn resolve_editor_falls_back_when_visual_or_editor_is_empty() {
        assert_eq!(resolve_editor(Some("code -w"), Some("nano")), "code -w");
        assert_eq!(resolve_editor(Some(""), Some("nano")), "nano");
        assert_eq!(resolve_editor(Some("   "), Some("vim")), "vim");
        assert_eq!(resolve_editor(Some(""), Some("")), "vi");
        assert_eq!(resolve_editor(Some("  "), Some(" \t ")), "vi");
        assert_eq!(resolve_editor(None, None), "vi");
    }

    #[test]
    fn embedded_skill_get_resolves_canonical_topics_and_aliases() {
        let all = list_embedded_skills();
        assert!(all.len() >= 4);

        let chat = get_embedded_skill("gato-chat").expect("gato-chat embedded");
        assert!(chat.content.contains("gato chat"));
        assert_eq!(get_embedded_skill("CHAT").unwrap().topic, "gato-chat");

        let media = get_embedded_skill("media").expect("gato-media alias");
        assert_eq!(media.topic, "gato-media");
        assert!(media.content.contains("Kitty Graphics"));

        let wt = get_embedded_skill("worktree").expect("gato-worktree alias");
        assert_eq!(wt.topic, "gato-worktree");
        assert!(wt.content.contains(".worktreeinclude"));

        let cli = get_embedded_skill("cli").expect("gato-cli alias");
        assert_eq!(cli.topic, "gato-cli");
        assert!(cli.content.contains("gato skill get"));

        assert!(get_embedded_skill("nonexistent-topic").is_none());
        assert!(get_embedded_skill("   ").is_none());
    }
}
