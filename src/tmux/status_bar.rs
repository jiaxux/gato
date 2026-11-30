//! tmux status bar configuration for aoe sessions

use anyhow::Result;
use ratatui::style::Color;

use crate::tui::styles::Theme;

/// Information about a sandboxed session for status bar display.
pub struct SandboxDisplay {
    pub container_name: String,
}

/// Convert a ratatui Color to a tmux-compatible hex color string (e.g. "#0f172a").
fn color_to_tmux(color: Color) -> String {
    match color {
        Color::Rgb(r, g, b) => format!("#{:02x}{:02x}{:02x}", r, g, b),
        _ => "default".to_string(),
    }
}

/// Apply aoe-styled status bar configuration to a tmux session.
///
/// Sets tmux user options (@aoe_title, @aoe_branch, @aoe_sandbox) and configures
/// the status-right to display session information using theme colors.
fn store_native_session_metadata(
    session_name: &str,
    title: &str,
    branch: Option<&str>,
    sandbox: Option<&SandboxDisplay>,
) {
    let _ = crate::tmux::with_native_existing(|client| {
        let _ = client.set_option(session_name, "@aoe_title", Some(title.to_string()));
        let _ = client.set_option(session_name, "@aoe_branch", branch.map(str::to_string));
        let _ = client.set_option(
            session_name,
            "@aoe_sandbox",
            sandbox.map(|s| s.container_name.clone()),
        );
        Ok(())
    });
}

pub fn apply_status_bar(
    session_name: &str,
    title: &str,
    branch: Option<&str>,
    sandbox: Option<&SandboxDisplay>,
    theme: &Theme,
) -> Result<()> {
    if crate::mux::is_native() {
        store_native_session_metadata(session_name, title, branch, sandbox);
        return Ok(());
    }

    let accent = color_to_tmux(theme.accent);
    let fg = color_to_tmux(theme.text);
    let bg = color_to_tmux(theme.background);
    let branch_color = color_to_tmux(theme.branch);
    let sandbox_color = color_to_tmux(theme.sandbox);
    let hint = color_to_tmux(theme.dimmed);

    // Format: "aoe: Title | branch | [container] | 14:30"
    let status_format = format!(
        " #[fg={accent},bold]aoe#[fg={fg},nobold]: \
         #{{@aoe_title}}\
         #{{?#{{@aoe_branch}}, #[fg={branch_color}]| #{{@aoe_branch}}#[fg={fg}],}}\
         #{{?#{{@aoe_sandbox}}, #[fg={sandbox_color}]\u{2b21} #{{@aoe_sandbox}}#[fg={fg}],}}\
          | %H:%M ",
    );
    let status_style = format!("bg={bg},fg={fg}");
    let prefix = crate::tmux::utils::tmux_prefix_display();
    let status_left = format!(
        " #[fg={accent},bold]#S#[fg={fg},nobold] \u{2502} #[fg={hint}]{prefix} d#[fg={hint}] to detach ",
    );

    // Chain all status-bar options into one tmux command instead of 8-10
    // sequential forks. Re-enables `status on` explicitly: a web attach turns
    // it off for that session, and TUI/CLI attach wants the themed bar back.
    let mut pairs: Vec<(&str, &str)> = Vec::with_capacity(10);
    pairs.push(("status", "on"));
    pairs.push(("@aoe_title", title));
    if let Some(branch_name) = branch {
        pairs.push(("@aoe_branch", branch_name));
    }
    if let Some(sandbox_info) = sandbox {
        pairs.push(("@aoe_sandbox", &sandbox_info.container_name));
    }
    pairs.push(("status-right", &status_format));
    pairs.push(("status-right-length", "80"));
    pairs.push(("status-style", &status_style));
    pairs.push(("status-left", &status_left));
    pairs.push(("status-left-length", "50"));

    set_session_options_batch(session_name, &pairs)
}

/// Apply multiple session-scoped options in a single chained tmux invocation.
fn set_session_options_batch(session_name: &str, options: &[(&str, &str)]) -> Result<()> {
    if options.is_empty() {
        return Ok(());
    }
    let Some(target) = crate::tmux::utils::exact_session_target(session_name) else {
        return Ok(());
    };
    let mut args: Vec<&str> = Vec::with_capacity(options.len() * 6);
    for (idx, &(option, value)) in options.iter().enumerate() {
        if idx > 0 {
            args.push(";");
        }
        args.extend(["set-option", "-q", "-t", &target, option, value]);
    }
    let output = crate::tmux::tmux_command().args(&args).output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        tracing::debug!(target: "tmux.status", "Failed to set tmux status options: {}", stderr);
    }
    Ok(())
}

/// Remove multiple session-scoped option overrides in a single chained tmux invocation.
fn unset_session_options_batch(session_name: &str, options: &[&str]) -> Result<()> {
    if options.is_empty() {
        return Ok(());
    }
    let Some(target) = crate::tmux::utils::exact_session_target(session_name) else {
        return Ok(());
    };
    let mut args: Vec<&str> = Vec::with_capacity(options.len() * 7);
    for (idx, &option) in options.iter().enumerate() {
        if idx > 0 {
            args.push(";");
        }
        args.extend(["set-option", "-q", "-u", "-t", &target, option]);
    }
    let output = crate::tmux::tmux_command().args(&args).output()?;
    if !output.status.success() {
        anyhow::bail!(
            "tmux set-option -u batch failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

/// Remove a session-scoped option override so the global value applies.
fn set_session_option_unset(session_name: &str, option: &str) -> Result<()> {
    unset_session_options_batch(session_name, &[option])
}

fn set_session_option(session_name: &str, option: &str, value: &str) -> Result<()> {
    let Some(target) = crate::tmux::utils::exact_session_target(session_name) else {
        return Ok(());
    };
    let output = crate::tmux::tmux_command()
        .args(["set-option", "-t", &target, option, value])
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Don't fail on option errors - status bar is non-critical
        tracing::debug!(target: "tmux.status", "Failed to set tmux option {}: {}", option, stderr);
    }

    Ok(())
}

/// Apply mouse support option to a tmux session.
/// When enabled, scrolling with the mouse wheel enters copy mode.
pub fn apply_mouse_option(session_name: &str, enabled: bool) -> Result<()> {
    if crate::mux::is_native() {
        return Ok(());
    }
    let value = if enabled { "on" } else { "off" };
    set_session_option(session_name, "mouse", value)
}

/// Apply all configured tmux options to a session.
/// This is a unified entry point that applies status bar styling and mouse settings.
///
/// `profile` selects the config layer the `[tmux]` decisions resolve against
/// (see `crate::tmux::tmux_option_config`); pass the session's own profile so
/// its `[tmux]` overrides are honored.
pub fn apply_all_tmux_options(
    session_name: &str,
    title: &str,
    branch: Option<&str>,
    sandbox: Option<&SandboxDisplay>,
    profile: &str,
) {
    if crate::mux::is_native() {
        store_native_session_metadata(session_name, title, branch, sandbox);
        return;
    }

    use crate::session::config::{resolve_tmux_setting, TmuxSetting, TmuxSettingAction};
    use crate::tui::styles::load_theme;

    let config = crate::tmux::tmux_option_config(profile);

    if resolve_tmux_setting(TmuxSetting::StatusBar, &config) == TmuxSettingAction::Apply {
        // Theme is a global preference; match the TUI's empty-name fallback
        // (`default`) so the status bar can't paint a different theme.
        let theme_name = crate::session::config::resolve_theme_name();
        // Always use truecolor here: tmux receives hex color values (#rrggbb)
        // and manages its own escape-sequence rendering via TERM/terminfo.
        // Palette mode only affects the TUI's direct terminal output.
        let theme = load_theme(&theme_name);

        if let Err(e) = apply_status_bar(session_name, title, branch, sandbox, &theme) {
            tracing::debug!(target: "tmux.status", "Failed to apply tmux status bar: {}", e);
        }
    } else {
        // aoe's bar is not ours to paint, whether by `disabled` or by `auto`
        // deferring to the user's own tmux config. Both land here because a
        // status bar has no "off" aoe could write that would not also override
        // their config; see `TmuxSettingAction`. A web attach may have set the
        // session-scoped `status off`, and a previously enabled aoe bar leaves
        // its session-scoped visual overrides behind; unset them all so the
        // user's own global config governs again in real terminals.
        let _ = unset_session_options_batch(
            session_name,
            &[
                "status",
                "status-left",
                "status-left-length",
                "status-right",
                "status-right-length",
                "status-style",
            ],
        );
    }

    match resolve_tmux_setting(TmuxSetting::Mouse, &config) {
        action @ (TmuxSettingAction::Apply | TmuxSettingAction::ForceOff) => {
            let enabled = action == TmuxSettingAction::Apply;
            if let Err(e) = apply_mouse_option(session_name, enabled) {
                tracing::debug!(target: "tmux.status", "Failed to apply tmux mouse option: {}", e);
            }
        }
        // "Leave the user's own `mouse` in charge" has to mean actively
        // clearing a session-scoped value aoe set earlier, not just declining
        // to write one: sessions created before #3207 carry `mouse on`, and a
        // session option outranks the global one forever. Same reasoning as the
        // status-bar unset above. A no-op on a session that has none.
        TmuxSettingAction::LeaveToUser => {
            let _ = set_session_option_unset(session_name, "mouse");
        }
    }
}

/// Session info retrieved from tmux user options.
pub struct SessionInfo {
    pub title: String,
    pub branch: Option<String>,
    pub sandbox: Option<String>,
}

/// Field separator for `tmux display-message` session-info queries (ASCII Unit
/// Separator, 0x1F) so titles or branch names containing `|` are never split.
const STATUS_INFO_SEP: char = '\x1f';

/// Get session info for the current tmux session (used by `aoe tmux-status` command).
/// Returns structured session info for use in user's custom tmux status bar.
pub fn get_session_info_for_current() -> Option<SessionInfo> {
    if crate::mux::is_native() {
        let session_name = crate::tmux::get_current_session_name()?;
        let (title, branch, sandbox) = crate::tmux::with_native_existing(|client| {
            let title = client
                .get_option(&session_name, "@aoe_title")
                .ok()
                .flatten()
                .unwrap_or_default();
            let branch = client
                .get_option(&session_name, "@aoe_branch")
                .ok()
                .flatten()
                .unwrap_or_default();
            let sandbox = client
                .get_option(&session_name, "@aoe_sandbox")
                .ok()
                .flatten()
                .unwrap_or_default();
            Ok((title, branch, sandbox))
        })
        .ok()??;
        return build_session_info(&session_name, &title, &branch, &sandbox);
    }

    // Query session name and all three user options in one `display-message`
    // fork instead of 4 sequential tmux subprocesses. Uses ASCII US (0x1F) as
    // delimiter so titles/branches containing `|` stay intact.
    let output = crate::tmux::tmux_command()
        .args([
            "display-message",
            "-p",
            "#{session_name}\x1f#{@aoe_title}\x1f#{@aoe_branch}\x1f#{@aoe_sandbox}",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_current_session_info(&String::from_utf8_lossy(&output.stdout))
}

fn build_session_info(
    session_name: &str,
    raw_title: &str,
    raw_branch: &str,
    raw_sandbox: &str,
) -> Option<SessionInfo> {
    let session_name = session_name.trim();
    if session_name.is_empty() || !session_name.starts_with(crate::tmux::SESSION_PREFIX) {
        return None;
    }
    let raw_title = raw_title.trim();
    let raw_branch = raw_branch.trim();
    let raw_sandbox = raw_sandbox.trim();

    let title = if !raw_title.is_empty() {
        raw_title.to_string()
    } else {
        // Fallback: extract title from session name (`aoe_<title>_<id>`)
        let name_without_prefix = session_name
            .strip_prefix(crate::tmux::SESSION_PREFIX)
            .unwrap_or(session_name);
        if let Some(last_underscore) = name_without_prefix.rfind('_') {
            name_without_prefix[..last_underscore].to_string()
        } else {
            name_without_prefix.to_string()
        }
    };

    let branch = (!raw_branch.is_empty()).then(|| raw_branch.to_string());
    let sandbox = (!raw_sandbox.is_empty()).then(|| raw_sandbox.to_string());

    Some(SessionInfo {
        title,
        branch,
        sandbox,
    })
}

fn parse_current_session_info(raw: &str) -> Option<SessionInfo> {
    let line = raw.trim_end_matches(['\r', '\n']);
    let sep = if line.contains(STATUS_INFO_SEP) {
        STATUS_INFO_SEP
    } else {
        '|'
    };
    let mut parts = line.splitn(4, sep);
    let session_name = parts.next()?;
    let raw_title = parts.next().unwrap_or("");
    let raw_branch = parts.next().unwrap_or("");
    let raw_sandbox = parts.next().unwrap_or("");
    build_session_info(session_name, raw_title, raw_branch, raw_sandbox)
}

/// Get formatted status string for the current tmux session.
/// Returns a plain text string like `aoe: Title | branch | [container]`
pub fn get_status_for_current_session() -> Option<String> {
    let info = get_session_info_for_current()?;

    let mut result = format!("aoe: {}", info.title);

    if let Some(b) = &info.branch {
        result.push_str(" | ");
        result.push_str(b);
    }

    if let Some(s) = &info.sandbox {
        result.push_str(" [");
        result.push_str(s);
        result.push(']');
    }

    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::styles::{builtin_theme_names, load_theme};

    #[test]
    fn test_get_status_returns_none_for_non_tmux() {
        // When not in tmux, get_current_session_name returns None
        // so get_status_for_current_session should also return None
        // This test just verifies the function doesn't panic
        let _ = get_status_for_current_session();
    }

    #[test]
    fn test_parse_current_session_info_single_query() {
        let name = format!("{}demo_12345678", crate::tmux::SESSION_PREFIX);
        let parsed = parse_current_session_info(&format!("{name}|My Title|feat/x|ctr-1\n"))
            .expect("aoe session should parse");
        assert_eq!(parsed.title, "My Title");
        assert_eq!(parsed.branch.as_deref(), Some("feat/x"));
        assert_eq!(parsed.sandbox.as_deref(), Some("ctr-1"));

        // Empty @aoe_title falls back to session-name title extraction; empty optionals are None.
        let fallback = parse_current_session_info(&format!("{name}|||\n"))
            .expect("fallback title should parse");
        assert_eq!(fallback.title, "demo");
        assert!(fallback.branch.is_none());
        assert!(fallback.sandbox.is_none());

        // Non-aoe sessions are ignored.
        assert!(parse_current_session_info("other_session|T|B|S\n").is_none());
    }

    #[test]
    fn test_session_info_preserves_pipe_characters_in_title_and_branch() {
        let name = format!("{}pipe_12345678", crate::tmux::SESSION_PREFIX);

        // Native mode builds SessionInfo directly without delimiter join/split.
        let native_info = build_session_info(&name, "Fix A | B", "feat/a|b", "ctr|1")
            .expect("native session info with pipes");
        assert_eq!(native_info.title, "Fix A | B");
        assert_eq!(native_info.branch.as_deref(), Some("feat/a|b"));
        assert_eq!(native_info.sandbox.as_deref(), Some("ctr|1"));

        // Tmux display-message uses ASCII Unit Separator (0x1F) so `|` is preserved.
        let tmux_raw = format!("{name}\x1fFix A | B\x1ffeat/a|b\x1fctr|1\n");
        let tmux_info = parse_current_session_info(&tmux_raw)
            .expect("tmux session info with US delimiter and pipes");
        assert_eq!(tmux_info.title, "Fix A | B");
        assert_eq!(tmux_info.branch.as_deref(), Some("feat/a|b"));
        assert_eq!(tmux_info.sandbox.as_deref(), Some("ctr|1"));
    }

    #[test]
    fn test_color_to_tmux_rgb() {
        assert_eq!(color_to_tmux(Color::Rgb(15, 23, 42)), "#0f172a");
        assert_eq!(color_to_tmux(Color::Rgb(255, 255, 255)), "#ffffff");
        assert_eq!(color_to_tmux(Color::Rgb(0, 0, 0)), "#000000");
    }

    #[test]
    fn test_color_to_tmux_non_rgb_fallback() {
        assert_eq!(color_to_tmux(Color::Red), "default");
    }

    #[test]
    fn test_all_themes_produce_valid_status_bar_colors() {
        for theme_name in builtin_theme_names() {
            let theme = load_theme(theme_name);
            let colors = [
                ("background", color_to_tmux(theme.background)),
                ("text", color_to_tmux(theme.text)),
                ("accent", color_to_tmux(theme.accent)),
                ("branch", color_to_tmux(theme.branch)),
                ("sandbox", color_to_tmux(theme.sandbox)),
                ("dimmed", color_to_tmux(theme.dimmed)),
            ];
            for (field, hex) in &colors {
                assert!(
                    hex.starts_with('#'),
                    "{theme_name}: {field} should be hex, got {hex}"
                );
            }
        }
    }
}
