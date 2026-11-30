use super::*;
use crate::session::{merge_configs, Config, ProfileConfig};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::fs;

const TEST_PATH: &str = ".";

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl_key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::CONTROL)
}

fn alt_key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::ALT)
}

fn shift_key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::SHIFT)
}

fn single_tool_dialog() -> NewSessionDialog {
    NewSessionDialog::new_with_tools(vec!["claude"], TEST_PATH.to_string())
}

fn multi_tool_dialog() -> NewSessionDialog {
    NewSessionDialog::new_with_tools(vec!["claude", "opencode"], TEST_PATH.to_string())
}

#[test]
fn test_initial_state() {
    let dialog = single_tool_dialog();
    assert_eq!(dialog.title.value(), "");
    assert_eq!(dialog.path.value(), TEST_PATH);
    assert_eq!(dialog.group.value(), "");
    assert_eq!(dialog.focused_field, dialog.form_fields().path);
    assert_eq!(dialog.tool_index, 0);
    assert_eq!(dialog.profile_index, 0);
    assert_eq!(dialog.selected_profile(), "default");
    assert!(!dialog.is_remote_ssh());
}

#[test]
fn test_esc_cancels() {
    let mut dialog = single_tool_dialog();
    let result = dialog.handle_key(key(KeyCode::Esc));
    assert!(matches!(result, DialogResult::Cancel));
}

#[test]
fn test_enter_submits_with_empty_title_for_builder() {
    let mut dialog = single_tool_dialog();
    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert_eq!(data.title, "", "Empty title should pass through to builder");
            assert_eq!(data.path, TEST_PATH);
            assert_eq!(data.group, "");
            assert_eq!(data.tool, "claude");
            assert_eq!(data.profile, "default");
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_enter_preserves_custom_title() {
    let mut dialog = single_tool_dialog();
    dialog.title = Input::new("My Custom Title".to_string());
    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert_eq!(data.title, "My Custom Title");
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_tab_cycles_fields_single_tool() {
    let mut dialog = single_tool_dialog();
    let f = dialog.form_fields();
    assert_eq!(dialog.focused_field, f.path); // path (mode=0, single profile)

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.title);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.yolo);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.worktree);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.group);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.mode); // wrap to mode (0)

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.path);
}

#[test]
fn test_tab_cycles_fields_single_tool_with_worktree() {
    // Even with worktree enabled, name, new_branch, and extra_repos are in a Ctrl+P overlay,
    // so the main form has the same tab stops as without worktree.
    let mut dialog = single_tool_dialog();
    let f = dialog.form_fields();
    dialog.worktree_enabled = true;
    assert_eq!(dialog.focused_field, f.path);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.title);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.yolo);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.worktree);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.group);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.mode); // wrap to start
}

#[test]
fn test_tab_cycles_fields_multi_tool() {
    let mut dialog = multi_tool_dialog();
    let f = dialog.form_fields();
    assert_eq!(dialog.focused_field, f.path);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.title);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.tool);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.yolo);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.worktree);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.group);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.mode); // wrap to start
}

#[test]
fn test_backtab_cycles_fields_reverse() {
    let mut dialog = single_tool_dialog();
    let f = dialog.form_fields();
    assert_eq!(dialog.focused_field, f.path);

    dialog.handle_key(shift_key(KeyCode::BackTab));
    assert_eq!(dialog.focused_field, f.mode);

    dialog.handle_key(shift_key(KeyCode::BackTab));
    assert_eq!(dialog.focused_field, f.group); // last field without docker

    dialog.handle_key(shift_key(KeyCode::BackTab));
    assert_eq!(dialog.focused_field, f.worktree);

    dialog.handle_key(shift_key(KeyCode::BackTab));
    assert_eq!(dialog.focused_field, f.yolo);

    dialog.handle_key(shift_key(KeyCode::BackTab));
    assert_eq!(dialog.focused_field, f.title);

    dialog.handle_key(shift_key(KeyCode::BackTab));
    assert_eq!(dialog.focused_field, f.path);
}

#[test]
fn test_char_input_to_title() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().title;
    dialog.handle_key(key(KeyCode::Char('H')));
    dialog.handle_key(key(KeyCode::Char('i')));
    assert_eq!(dialog.title.value(), "Hi");
}

#[test]
fn test_char_input_to_path() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.handle_key(key(KeyCode::Char('/')));
    dialog.handle_key(key(KeyCode::Char('a')));
    assert_eq!(dialog.path.value(), format!("{TEST_PATH}/a"));
}

#[test]
fn test_ghost_text_appears_for_single_match() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    fs::create_dir(tmp.path().join("project-alpha")).expect("failed to create directory");
    fs::write(tmp.path().join("project-file"), "not a directory").expect("failed to write file");

    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new(format!("{}/pro", tmp.path().display()));
    dialog.recompute_path_ghost();

    assert_eq!(dialog.ghost_text(), Some("ject-alpha/"));
}

#[test]
fn test_ghost_text_shows_common_prefix_for_multiple_matches() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    fs::create_dir(tmp.path().join("client-api")).expect("failed to create directory");
    fs::create_dir(tmp.path().join("client-web")).expect("failed to create directory");

    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new(format!("{}/cl", tmp.path().display()));
    dialog.recompute_path_ghost();

    assert_eq!(dialog.ghost_text(), Some("ient-"));
}

#[test]
fn test_ghost_text_none_when_no_matches() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");

    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new(format!("{}/zzz_nonexistent", tmp.path().display()));
    dialog.recompute_path_ghost();

    assert_eq!(dialog.ghost_text(), None);
}

#[test]
fn test_ghost_shows_slash_for_exact_directory_match() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    fs::create_dir(tmp.path().join("alpha")).expect("failed to create directory");

    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new(format!("{}/alpha", tmp.path().display()));
    dialog.recompute_path_ghost();

    assert_eq!(dialog.ghost_text(), Some("/"));
}

#[test]
fn test_right_arrow_accepts_ghost_text() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    fs::create_dir(tmp.path().join("project-alpha")).expect("failed to create directory");

    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new(format!("{}/pro", tmp.path().display()));
    dialog.recompute_path_ghost();
    assert!(dialog.ghost_text().is_some());

    dialog.handle_key(key(KeyCode::Right));

    assert_eq!(
        dialog.path.value(),
        format!("{}/project-alpha/", tmp.path().display())
    );
}

#[test]
fn test_end_key_accepts_ghost_text() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    fs::create_dir(tmp.path().join("project-alpha")).expect("failed to create directory");

    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new(format!("{}/pro", tmp.path().display()));
    dialog.recompute_path_ghost();
    assert!(dialog.ghost_text().is_some());

    dialog.handle_key(key(KeyCode::End));

    assert_eq!(
        dialog.path.value(),
        format!("{}/project-alpha/", tmp.path().display())
    );
}

#[test]
fn test_right_arrow_at_mid_input_moves_cursor_normally() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new("/tmp/alpha/beta".to_string());
    // Move cursor to start
    dialog.handle_key(ctrl_key(KeyCode::Char('a')));
    let cursor_before = dialog.path.visual_cursor();

    dialog.handle_key(key(KeyCode::Right));
    let cursor_after = dialog.path.visual_cursor();

    // Cursor should have moved right by 1 (normal behavior)
    assert_eq!(cursor_after, cursor_before + 1);
}

#[test]
fn test_ghost_recomputes_after_accepting() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    fs::create_dir(tmp.path().join("alpha")).expect("failed to create directory");
    fs::create_dir(tmp.path().join("alpha").join("inner")).expect("failed to create directory");

    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new(format!("{}/alp", tmp.path().display()));
    dialog.recompute_path_ghost();
    assert_eq!(dialog.ghost_text(), Some("ha/"));

    dialog.handle_key(key(KeyCode::Right)); // accept ghost

    assert_eq!(
        dialog.path.value(),
        format!("{}/alpha/", tmp.path().display())
    );
    // Ghost should have been recomputed for the next level
    assert_eq!(dialog.ghost_text(), Some("inner/"));
}

#[test]
fn test_tab_always_navigates_from_path_field() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    fs::create_dir(tmp.path().join("project-alpha")).expect("failed to create directory");

    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new(format!("{}/pro", tmp.path().display()));
    dialog.recompute_path_ghost();
    assert!(dialog.ghost_text().is_some());

    dialog.handle_key(key(KeyCode::Tab));

    // Tab should navigate to next field, not accept ghost
    assert_eq!(dialog.focused_field, dialog.form_fields().title);
}

#[test]
fn test_ghost_cleared_when_leaving_path_field() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    fs::create_dir(tmp.path().join("project-alpha")).expect("failed to create directory");

    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new(format!("{}/pro", tmp.path().display()));
    dialog.recompute_path_ghost();
    assert!(dialog.ghost_text().is_some());

    dialog.handle_key(key(KeyCode::Tab));

    assert_eq!(dialog.ghost_text(), None);
}

#[test]
fn test_ghost_not_shown_when_cursor_not_at_end() {
    let tmp = tempfile::tempdir().expect("failed to create temp dir");
    fs::create_dir(tmp.path().join("alpha")).expect("failed to create directory");

    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new(format!("{}/alp", tmp.path().display()));
    // Move cursor to start
    dialog.handle_key(ctrl_key(KeyCode::Char('a')));
    dialog.recompute_path_ghost();

    assert_eq!(dialog.ghost_text(), None);
}

#[test]
fn test_invalid_path_flash_expires_after_tick() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path_invalid_flash_until =
        Some(std::time::Instant::now() - std::time::Duration::from_millis(1));
    assert!(dialog.tick());
    assert!(!dialog.is_path_invalid_flash_active());
}

#[test]
fn test_ctrl_left_jumps_to_previous_path_segment() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new("/tmp/alpha/beta".to_string());

    dialog.handle_key(ctrl_key(KeyCode::Left));
    dialog.handle_key(key(KeyCode::Char('X')));

    assert_eq!(dialog.path.value(), "/tmp/alpha/Xbeta");
}

#[test]
fn test_alt_b_jumps_to_previous_path_segment() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new("/tmp/alpha/beta".to_string());

    dialog.handle_key(alt_key(KeyCode::Char('b')));
    dialog.handle_key(key(KeyCode::Char('X')));

    assert_eq!(dialog.path.value(), "/tmp/alpha/Xbeta");
}

#[test]
fn test_ctrl_a_jumps_to_start_of_path() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().path;
    dialog.path = Input::new("/tmp/alpha/beta".to_string());

    dialog.handle_key(ctrl_key(KeyCode::Char('a')));
    dialog.handle_key(key(KeyCode::Char('X')));

    assert_eq!(dialog.path.value(), "X/tmp/alpha/beta");
}

#[test]
fn test_char_input_to_group() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().group;
    dialog.handle_key(key(KeyCode::Char('w')));
    dialog.handle_key(key(KeyCode::Char('o')));
    dialog.handle_key(key(KeyCode::Char('r')));
    dialog.handle_key(key(KeyCode::Char('k')));
    assert_eq!(dialog.group.value(), "work");
}

#[test]
fn test_backspace_removes_char() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().title;
    dialog.title = Input::new("Hello".to_string());
    dialog.handle_key(key(KeyCode::Backspace));
    assert_eq!(dialog.title.value(), "Hell");
}

#[test]
fn test_backspace_on_empty_field() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().title;
    dialog.handle_key(key(KeyCode::Backspace));
    assert_eq!(dialog.title.value(), "");
}

#[test]
fn test_tool_selection_left_right() {
    let mut dialog = multi_tool_dialog();
    dialog.focused_field = dialog.form_fields().tool;
    assert_eq!(dialog.tool_index, 0);

    dialog.handle_key(key(KeyCode::Right));
    assert_eq!(dialog.tool_index, 1);

    dialog.handle_key(key(KeyCode::Right));
    assert_eq!(dialog.tool_index, 0);

    dialog.handle_key(key(KeyCode::Left));
    assert_eq!(dialog.tool_index, 1);
}

#[test]
fn test_tool_selection_left_right_three_tools() {
    let mut dialog = NewSessionDialog::new_with_tools(
        vec!["claude", "opencode", "codex"],
        TEST_PATH.to_string(),
    );
    dialog.focused_field = dialog.form_fields().tool;
    assert_eq!(dialog.tool_index, 0);

    dialog.handle_key(key(KeyCode::Right));
    assert_eq!(dialog.tool_index, 1);
    dialog.handle_key(key(KeyCode::Right));
    assert_eq!(dialog.tool_index, 2);
    dialog.handle_key(key(KeyCode::Right));
    assert_eq!(dialog.tool_index, 0, "right wraps from last to first");

    dialog.handle_key(key(KeyCode::Left));
    assert_eq!(dialog.tool_index, 2, "left wraps from first to last");
    dialog.handle_key(key(KeyCode::Left));
    assert_eq!(dialog.tool_index, 1);
    dialog.handle_key(key(KeyCode::Left));
    assert_eq!(dialog.tool_index, 0);
}

#[test]
fn test_tool_selection_space() {
    let mut dialog = multi_tool_dialog();
    dialog.focused_field = dialog.form_fields().tool;
    assert_eq!(dialog.tool_index, 0);

    dialog.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(dialog.tool_index, 1);

    dialog.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(dialog.tool_index, 0);
}

#[test]
fn test_tool_selection_ignored_on_text_field() {
    let mut dialog = multi_tool_dialog();
    dialog.focused_field = dialog.form_fields().title;
    dialog.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(dialog.title.value(), " ");
    assert_eq!(dialog.tool_index, 0);
}

#[test]
fn test_tool_selection_ignored_single_tool() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().yolo;
    dialog.handle_key(key(KeyCode::Left));
    assert_eq!(dialog.tool_index, 0);
}

#[test]
fn test_submit_with_selected_tool() {
    let mut dialog = multi_tool_dialog();
    dialog.focused_field = dialog.form_fields().tool;
    dialog.handle_key(key(KeyCode::Right));
    dialog.title = Input::new("Test".to_string());

    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert_eq!(data.tool, "opencode");
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_unknown_key_continues() {
    let mut dialog = single_tool_dialog();
    let result = dialog.handle_key(key(KeyCode::F(1)));
    assert!(matches!(result, DialogResult::Continue));
}

#[test]
fn test_error_clears_on_input() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().title;
    dialog.error_message = Some("Some error".to_string());

    dialog.handle_key(key(KeyCode::Char('a')));
    assert_eq!(dialog.error_message, None);
}

#[test]
fn test_esc_clears_error() {
    let mut dialog = single_tool_dialog();
    dialog.error_message = Some("Some error".to_string());

    let result = dialog.handle_key(key(KeyCode::Esc));
    assert!(matches!(result, DialogResult::Cancel));
    assert_eq!(dialog.error_message, None);
}

#[test]
fn test_new_branch_checkbox_default_true() {
    let dialog = single_tool_dialog();
    assert!(dialog.create_new_branch);
}

#[test]
fn test_new_branch_checkbox_toggle() {
    let mut dialog = single_tool_dialog();
    // New branch is now in the worktree config overlay (Ctrl+P on worktree field)
    dialog.focused_field = dialog.form_fields().worktree;
    dialog.handle_key(ctrl_key(KeyCode::Char('p'))); // Open config overlay
    assert!(dialog.worktree_config_mode);
    assert_eq!(dialog.worktree_config_focused_field, 0); // name
    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.worktree_config_focused_field, 1); // new_branch
    assert!(dialog.create_new_branch);

    dialog.handle_key(key(KeyCode::Char(' ')));
    assert!(!dialog.create_new_branch);

    dialog.handle_key(key(KeyCode::Char(' ')));
    assert!(dialog.create_new_branch);
}

#[test]
fn test_submit_respects_create_new_branch() {
    let mut dialog = single_tool_dialog();
    dialog.worktree_enabled = true;
    dialog.worktree_branch = Input::new("feature-branch".to_string());
    // Toggle new_branch off via config overlay
    dialog.focused_field = dialog.form_fields().worktree;
    dialog.handle_key(ctrl_key(KeyCode::Char('p')));
    dialog.handle_key(key(KeyCode::Tab)); // Focus new_branch
    dialog.handle_key(key(KeyCode::Char(' '))); // Toggle off
    dialog.handle_key(key(KeyCode::Esc)); // Exit overlay

    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert!(!data.create_new_branch);
            assert!(data.worktree_enabled);
            assert_eq!(data.worktree_branch.as_deref(), Some("feature-branch"));
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_new_branch_field_hidden_without_worktree() {
    let mut dialog = single_tool_dialog();
    let f = dialog.form_fields();
    assert_eq!(dialog.focused_field, f.path);

    // Tab through (single profile): path -> title -> yolo -> worktree -> group -> wrap to mode
    dialog.handle_key(key(KeyCode::Tab)); // title
    dialog.handle_key(key(KeyCode::Tab)); // yolo
    dialog.handle_key(key(KeyCode::Tab)); // worktree
    dialog.handle_key(key(KeyCode::Tab)); // group
    assert_eq!(dialog.focused_field, f.group);
    dialog.handle_key(key(KeyCode::Tab)); // Should wrap to mode (0)
    assert_eq!(dialog.focused_field, f.mode);
}

#[test]
fn test_sandbox_disabled_by_default() {
    let dialog = multi_tool_dialog();
    assert!(!dialog.sandbox_enabled);
}

#[test]
fn test_worktree_disabled_by_default() {
    let dialog = multi_tool_dialog();
    assert!(!dialog.worktree_enabled);
}

#[test]
fn test_worktree_enabled_from_config() {
    let mut config = Config::default();
    config.worktree.enabled = true;

    let dialog =
        NewSessionDialog::new_with_config(vec!["claude"], "/tmp/project".to_string(), config);

    assert!(dialog.worktree_enabled);
}

#[test]
fn test_sandbox_image_from_config() {
    let mut config = Config::default();
    config.sandbox.default_image = "my-custom-sandbox:local".to_string();

    let dialog =
        NewSessionDialog::new_with_config(vec!["claude"], "/tmp/project".to_string(), config);

    assert_eq!(dialog.sandbox_image.value(), "my-custom-sandbox:local");
}

#[test]
fn test_worktree_toggle_submit_without_name() {
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().worktree;

    dialog.handle_key(key(KeyCode::Char(' ')));
    assert!(dialog.worktree_enabled);

    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert!(data.worktree_enabled);
            assert!(data.worktree_branch.is_none());
            assert!(data.extra_repo_paths.is_empty());
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_worktree_config_name_field_sets_branch_override() {
    let mut dialog = single_tool_dialog();
    dialog.worktree_enabled = true;
    dialog.focused_field = dialog.form_fields().worktree;

    dialog.handle_key(ctrl_key(KeyCode::Char('p')));
    assert!(dialog.worktree_config_mode);
    assert_eq!(dialog.worktree_config_focused_field, 0); // name

    for ch in "feature-name".chars() {
        dialog.handle_key(key(KeyCode::Char(ch)));
    }
    dialog.handle_key(key(KeyCode::Enter));

    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert!(data.worktree_enabled);
            assert_eq!(data.worktree_branch.as_deref(), Some("feature-name"));
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_sandbox_image_initialized_with_effective_default() {
    use crate::containers;
    let dialog = multi_tool_dialog();
    assert_eq!(
        dialog.sandbox_image.value(),
        containers::get_container_runtime().effective_default_image()
    );
}

#[test]
fn test_tab_skips_sandbox_options_in_main_form() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    let f = dialog.form_fields();

    // With sandbox enabled, sandbox sub-options are in separate mode now.
    // Main form (single profile): mode(0), path(1), title(2), tool(3), yolo(4), worktree(5), sandbox(6), group(7)
    for _ in 0..5 {
        dialog.handle_key(key(KeyCode::Tab));
    }
    assert_eq!(dialog.focused_field, f.sandbox);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.group);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.mode); // wrap to start
}

#[test]
fn test_tab_skips_sandbox_when_disabled() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = false;
    let f = dialog.form_fields();

    for _ in 0..5 {
        dialog.handle_key(key(KeyCode::Tab));
    }
    assert_eq!(dialog.focused_field, f.sandbox);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.group);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.focused_field, f.mode); // wrap to start
}

#[test]
fn test_submit_with_custom_sandbox_image() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    dialog.sandbox_image = Input::new("custom/image:tag".to_string());
    dialog.title = Input::new("Test".to_string());

    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert!(data.sandbox);
            assert_eq!(data.sandbox_image, "custom/image:tag");
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_submit_with_default_image_passes_through() {
    use crate::containers;
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    dialog.title = Input::new("Test".to_string());

    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert!(data.sandbox);
            assert_eq!(
                data.sandbox_image,
                containers::get_container_runtime().effective_default_image()
            );
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_submit_with_empty_image() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    dialog.sandbox_image = Input::new("".to_string());
    dialog.title = Input::new("Test".to_string());

    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert!(data.sandbox);
            assert_eq!(data.sandbox_image, "");
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_submit_sandbox_image_always_included() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = false;
    dialog.sandbox_image = Input::new("custom/image:tag".to_string());
    dialog.title = Input::new("Test".to_string());

    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert!(!data.sandbox);
            assert_eq!(data.sandbox_image, "custom/image:tag");
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_sandbox_image_input_in_config_mode() {
    use crate::containers;
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    dialog.sandbox_config_mode = true;
    dialog.sandbox_focused_field = 0; // image field

    dialog.handle_key(key(KeyCode::Char('a')));
    dialog.handle_key(key(KeyCode::Char('b')));
    dialog.handle_key(key(KeyCode::Char('c')));

    let expected = format!(
        "{}abc",
        containers::get_container_runtime().effective_default_image()
    );
    assert_eq!(dialog.sandbox_image.value(), expected);
}

#[test]
fn test_yolo_mode_disabled_by_default() {
    let dialog = multi_tool_dialog();
    assert!(!dialog.yolo_mode);
}

#[test]
fn test_yolo_mode_toggle() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    dialog.focused_field = dialog.form_fields().yolo;
    assert!(!dialog.yolo_mode);

    dialog.handle_key(key(KeyCode::Char(' ')));
    assert!(dialog.yolo_mode);

    dialog.handle_key(key(KeyCode::Char(' ')));
    assert!(!dialog.yolo_mode);
}

#[test]
fn test_submit_with_yolo_mode_enabled() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    dialog.yolo_mode = true;
    dialog.title = Input::new("Test".to_string());

    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert!(data.sandbox);
            assert!(data.yolo_mode);
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_yolo_independent_of_sandbox() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = false;
    dialog.yolo_mode = true;
    dialog.title = Input::new("Test".to_string());

    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert!(!data.sandbox);
            assert!(data.yolo_mode);
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_disabling_sandbox_does_not_reset_yolo_mode() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    dialog.yolo_mode = true;
    dialog.focused_field = dialog.form_fields().sandbox;

    dialog.handle_key(key(KeyCode::Char(' ')));
    assert!(!dialog.sandbox_enabled);
    assert!(dialog.yolo_mode);
}

#[test]
fn help_content_fits_in_dialog() {
    const BORDER_WIDTH: u16 = 2;
    const INDENT: usize = 2;
    let available_width = (HELP_DIALOG_WIDTH - BORDER_WIDTH) as usize;

    for help in FIELD_HELP {
        let line_width = INDENT + help.description.len();
        assert!(
            line_width <= available_width,
            "Help for '{}': description '{}' exceeds dialog width ({} > {})",
            help.name,
            help.description,
            line_width,
            available_width
        );
    }
}

#[test]
fn test_profile_override_sets_default_tool() {
    let global = Config::default();
    let profile_config: ProfileConfig =
        serde_json::from_value(serde_json::json!({"session": {"default_tool": "opencode"}}))
            .unwrap();

    let resolved = merge_configs(global, &profile_config);
    let dialog = NewSessionDialog::new_with_config(
        vec!["claude", "opencode"],
        "/tmp/project".to_string(),
        resolved,
    );

    assert_eq!(
        dialog.tool_index, 1,
        "Profile override should select opencode (index 1)"
    );
    assert_eq!(dialog.available_tools[dialog.tool_index], "opencode");
}

#[test]
fn test_profile_override_beats_global_default_tool() {
    let mut global = Config::default();
    global.session.default_tool = Some("claude".to_string());

    let profile_config: ProfileConfig =
        serde_json::from_value(serde_json::json!({"session": {"default_tool": "opencode"}}))
            .unwrap();

    let resolved = merge_configs(global, &profile_config);
    assert_eq!(
        resolved.session.default_tool.as_deref(),
        Some("opencode"),
        "Profile override should take precedence over global default"
    );

    let dialog = NewSessionDialog::new_with_config(
        vec!["claude", "opencode"],
        "/tmp/project".to_string(),
        resolved,
    );

    assert_eq!(
        dialog.tool_index, 1,
        "Profile override should select opencode over global claude"
    );
    assert_eq!(dialog.available_tools[dialog.tool_index], "opencode");
}

// --- confirm_create_dir tests ---

fn nonexistent_dialog() -> NewSessionDialog {
    NewSessionDialog::new_with_tools(vec!["claude"], "/__aoe_nonexistent__/project".to_string())
}

#[test]
fn test_enter_with_nonexistent_path_enters_confirm() {
    let mut dialog = nonexistent_dialog();
    let result = dialog.handle_key(key(KeyCode::Enter));
    assert!(matches!(result, DialogResult::Continue));
    assert_eq!(dialog.confirm_create_dir, Some(false));
}

#[test]
fn test_enter_with_existing_path_submits_directly() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let mut dialog =
        NewSessionDialog::new_with_tools(vec!["claude"], tmp.path().to_string_lossy().to_string());
    let result = dialog.handle_key(key(KeyCode::Enter));
    assert!(matches!(result, DialogResult::Submit(_)));
    assert!(dialog.confirm_create_dir.is_none());
}

#[test]
fn test_confirm_esc_cancels() {
    let mut dialog = nonexistent_dialog();
    dialog.confirm_create_dir = Some(false);
    let result = dialog.handle_key(key(KeyCode::Esc));
    assert!(matches!(result, DialogResult::Continue));
    assert!(dialog.confirm_create_dir.is_none());
    assert_eq!(dialog.focused_field, dialog.path_field());
}

#[test]
fn test_confirm_n_cancels() {
    let mut dialog = nonexistent_dialog();
    dialog.confirm_create_dir = Some(true);
    dialog.handle_key(key(KeyCode::Char('n')));
    assert!(dialog.confirm_create_dir.is_none());
    assert_eq!(dialog.focused_field, dialog.path_field());
}

#[test]
fn test_confirm_h_selects_yes() {
    let mut dialog = nonexistent_dialog();
    dialog.confirm_create_dir = Some(false);
    dialog.handle_key(key(KeyCode::Char('h')));
    assert_eq!(dialog.confirm_create_dir, Some(true));
}

#[test]
fn test_confirm_l_selects_no() {
    let mut dialog = nonexistent_dialog();
    dialog.confirm_create_dir = Some(true);
    dialog.handle_key(key(KeyCode::Char('l')));
    assert_eq!(dialog.confirm_create_dir, Some(false));
}

#[test]
fn test_confirm_tab_toggles() {
    let mut dialog = nonexistent_dialog();
    dialog.confirm_create_dir = Some(false);
    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.confirm_create_dir, Some(true));
    dialog.confirm_create_dir = Some(true);
    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.confirm_create_dir, Some(false));
}

#[test]
fn test_confirm_y_creates_dir_and_submits() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let new_path = tmp.path().join("new_project");
    assert!(!new_path.exists());

    let mut dialog =
        NewSessionDialog::new_with_tools(vec!["claude"], new_path.to_string_lossy().to_string());
    dialog.confirm_create_dir = Some(false);
    let result = dialog.handle_key(key(KeyCode::Char('y')));
    assert!(matches!(result, DialogResult::Submit(_)));
    assert!(new_path.exists());
}

#[test]
fn test_confirm_enter_yes_creates_dir_and_submits() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let new_path = tmp.path().join("another_dir");

    let mut dialog =
        NewSessionDialog::new_with_tools(vec!["claude"], new_path.to_string_lossy().to_string());
    dialog.confirm_create_dir = Some(true);
    let result = dialog.handle_key(key(KeyCode::Enter));
    assert!(matches!(result, DialogResult::Submit(_)));
    assert!(new_path.exists());
}

#[test]
fn test_confirm_enter_no_cancels() {
    let mut dialog = nonexistent_dialog();
    dialog.confirm_create_dir = Some(false);
    let result = dialog.handle_key(key(KeyCode::Enter));
    assert!(matches!(result, DialogResult::Continue));
    assert!(dialog.confirm_create_dir.is_none());
    assert_eq!(dialog.focused_field, dialog.path_field());
}

#[test]
fn test_confirm_create_failure_shows_error() {
    let mut dialog = NewSessionDialog::new_with_tools(
        vec!["claude"],
        "/proc/aoe_test_cannot_create".to_string(),
    );
    dialog.confirm_create_dir = Some(true);
    let result = dialog.handle_key(key(KeyCode::Char('y')));
    assert!(matches!(result, DialogResult::Continue));
    assert!(dialog.error_message.is_some());
    assert!(dialog.confirm_create_dir.is_none());
}

// --- Profile picker tests ---

#[test]
fn test_profile_cycling() {
    let mut dialog = single_tool_dialog();
    dialog.available_profiles = vec![
        "default".to_string(),
        "work".to_string(),
        "personal".to_string(),
    ];
    dialog.profile_descriptions = vec![None, None, None];
    dialog.profile_index = 0;
    dialog.focused_field = dialog.form_fields().profile;

    // Right cycles forward
    dialog.handle_key(key(KeyCode::Right));
    assert_eq!(dialog.selected_profile(), "work");

    dialog.handle_key(key(KeyCode::Right));
    assert_eq!(dialog.selected_profile(), "personal");

    // Wraps around
    dialog.handle_key(key(KeyCode::Right));
    assert_eq!(dialog.selected_profile(), "default");

    // Left cycles backward
    dialog.handle_key(key(KeyCode::Left));
    assert_eq!(dialog.selected_profile(), "personal");
}

#[test]
fn test_profile_single_profile_no_cycle() {
    let mut dialog = single_tool_dialog();
    dialog.available_profiles = vec!["default".to_string()];
    dialog.profile_descriptions = vec![None];
    dialog.profile_index = 0;
    dialog.focused_field = dialog.form_fields().path;

    dialog.handle_key(key(KeyCode::Right));
    assert_eq!(dialog.selected_profile(), "default");
    assert_eq!(dialog.profile_index, 0);
}

#[test]
fn test_profile_included_in_submit() {
    let mut dialog = single_tool_dialog();
    dialog.available_profiles = vec!["default".to_string(), "work".to_string()];
    dialog.profile_descriptions = vec![None, None];
    dialog.focused_field = dialog.form_fields().profile;

    dialog.handle_key(key(KeyCode::Right)); // switch to "work"
    let result = dialog.handle_key(key(KeyCode::Enter));

    match result {
        DialogResult::Submit(data) => {
            assert_eq!(data.profile, "work");
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
#[serial_test::serial]
fn test_profile_switch_reloads_sandbox_env_without_session_override() {
    let temp_home = tempfile::tempdir().expect("temp home");
    // Both guards route through the shared env lock (`isolate_home` owns it;
    // the second is a same-thread re-entrant acquisition) and restore their
    // keys on Drop, so nothing leaks into sibling tests.
    let _home = crate::session::test_support::isolate_home(temp_home.path());
    let _extra_env =
        crate::session::test_support::EnvGuard::set(&[("OLD_THING", "1"), ("NEW_THING", "2")]);

    let app_dir = crate::session::get_app_dir().expect("app dir");
    let profiles_dir = app_dir.join("profiles");
    fs::create_dir_all(profiles_dir.join("default")).expect("default profile");
    fs::create_dir_all(profiles_dir.join("aoe")).expect("aoe profile");
    fs::write(
        app_dir.join("config.toml"),
        r#"
default_profile = "default"

[sandbox]
enabled_by_default = true
environment = ["THING=$OLD_THING"]
"#,
    )
    .expect("global config");
    fs::write(
        profiles_dir.join("aoe").join("config.toml"),
        r#"
[sandbox]
environment = ["THING=$NEW_THING"]
"#,
    )
    .expect("profile config");

    let mut dialog = single_tool_dialog();
    dialog.available_profiles = vec!["default".to_string(), "aoe".to_string()];
    dialog.profile_descriptions = vec![None, None];
    dialog.profile_index = 0;
    dialog.docker_available = true;
    dialog.reload_config_defaults();
    assert_eq!(dialog.extra_env, vec!["THING=$OLD_THING".to_string()]);

    dialog.focused_field = dialog.form_fields().profile;
    dialog.handle_key(key(KeyCode::Right));

    assert_eq!(dialog.selected_profile(), "aoe");
    assert!(dialog.sandbox_enabled);
    assert_eq!(dialog.extra_env, vec!["THING=$NEW_THING".to_string()]);
    assert!(!dialog.extra_env_overridden);

    match dialog.build_submit_result() {
        DialogResult::Submit(data) => {
            assert_eq!(data.profile, "aoe");
            assert!(
                data.extra_env.is_empty(),
                "inherited sandbox env must not become a session override"
            );
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
#[serial_test::serial]
fn test_set_path_reloads_repo_sandbox_env_without_session_override() {
    let temp_home = tempfile::tempdir().expect("temp home");
    // `isolate_home` restores HOME/XDG on Drop and holds the shared env lock
    // for the test body.
    let _home = crate::session::test_support::isolate_home(temp_home.path());

    let app_dir = crate::session::get_app_dir().expect("app dir");
    let profiles_dir = app_dir.join("profiles");
    fs::create_dir_all(profiles_dir.join("default")).expect("default profile");
    fs::write(
        app_dir.join("config.toml"),
        r#"
default_profile = "default"

[sandbox]
enabled_by_default = true
environment = ["THING=$OLD_THING"]
"#,
    )
    .expect("global config");

    let repo = tempfile::tempdir().expect("repo dir");
    fs::create_dir_all(repo.path().join(".agent-of-empires")).expect("repo config dir");
    fs::write(
        repo.path().join(".agent-of-empires/config.toml"),
        r#"
[sandbox]
environment = ["THING=$REPO_THING"]
"#,
    )
    .expect("repo config");

    let mut dialog = single_tool_dialog();
    dialog.docker_available = true;
    dialog.reload_config_defaults();
    assert_eq!(dialog.extra_env, vec!["THING=$OLD_THING".to_string()]);

    dialog.set_path(repo.path().to_string_lossy().to_string());

    assert_eq!(dialog.extra_env, vec!["THING=$REPO_THING".to_string()]);
    assert!(!dialog.extra_env_overridden);
    match dialog.build_submit_result() {
        DialogResult::Submit(data) => {
            assert!(
                data.extra_env.is_empty(),
                "repo-inherited sandbox env must not become a session override"
            );
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
#[serial_test::serial]
fn test_sandbox_config_refreshes_typed_path_repo_env_without_session_override() {
    let temp_home = tempfile::tempdir().expect("temp home");
    // `isolate_home` restores HOME/XDG on Drop and holds the shared env lock
    // for the test body.
    let _home = crate::session::test_support::isolate_home(temp_home.path());

    let app_dir = crate::session::get_app_dir().expect("app dir");
    let profiles_dir = app_dir.join("profiles");
    fs::create_dir_all(profiles_dir.join("default")).expect("default profile");
    fs::write(
        app_dir.join("config.toml"),
        r#"
default_profile = "default"

[sandbox]
enabled_by_default = true
environment = ["THING=$OLD_THING"]
"#,
    )
    .expect("global config");

    let repo = tempfile::tempdir().expect("repo dir");
    fs::create_dir_all(repo.path().join(".agent-of-empires")).expect("repo config dir");
    fs::write(
        repo.path().join(".agent-of-empires/config.toml"),
        r#"
[sandbox]
environment = ["THING=$REPO_THING"]
"#,
    )
    .expect("repo config");

    let mut dialog = single_tool_dialog();
    dialog.docker_available = true;
    dialog.reload_config_defaults();
    assert_eq!(dialog.extra_env, vec!["THING=$OLD_THING".to_string()]);

    dialog.path = Input::new(repo.path().to_string_lossy().to_string());
    dialog.focused_field = dialog.form_fields().sandbox;
    let result = dialog.handle_key(ctrl_key(KeyCode::Char('p')));

    assert!(matches!(result, DialogResult::Continue));
    assert!(dialog.sandbox_config_mode);
    assert_eq!(dialog.extra_env, vec!["THING=$REPO_THING".to_string()]);
    assert!(!dialog.extra_env_overridden);
    match dialog.build_submit_result() {
        DialogResult::Submit(data) => {
            assert!(
                data.extra_env.is_empty(),
                "repo-inherited sandbox env must not become a session override"
            );
        }
        _ => panic!("Expected Submit"),
    }
}

#[test]
fn test_env_list_edit_submits_session_override() {
    let mut dialog = single_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    dialog.extra_env = vec!["THING=$NEW_THING".to_string()];
    dialog.env_list_expanded = true;
    dialog.sandbox_config_mode = true;
    dialog.sandbox_focused_field = 1;

    dialog.handle_env_list_key(key(KeyCode::Char('a')));
    for ch in "EXTRA=1".chars() {
        dialog.handle_env_list_key(key(KeyCode::Char(ch)));
    }
    dialog.handle_env_list_key(key(KeyCode::Enter));

    assert!(dialog.extra_env_overridden);
    match dialog.build_submit_result() {
        DialogResult::Submit(data) => {
            assert_eq!(
                data.extra_env,
                vec!["THING=$NEW_THING".to_string(), "EXTRA=1".to_string()]
            );
        }
        _ => panic!("Expected Submit"),
    }
}

// --- Sandbox config mode tests ---

#[test]
fn test_ctrl_p_on_sandbox_enters_config_mode() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    dialog.focused_field = dialog.form_fields().sandbox;

    let result = dialog.handle_key(ctrl_key(KeyCode::Char('p')));
    assert!(matches!(result, DialogResult::Continue));
    assert!(dialog.sandbox_config_mode);
    assert_eq!(dialog.sandbox_focused_field, 0);
}

#[test]
fn test_enter_on_sandbox_submits() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = true;
    dialog.focused_field = dialog.form_fields().sandbox;

    let result = dialog.handle_key(key(KeyCode::Enter));
    // Enter should submit, not enter config mode
    assert!(!dialog.sandbox_config_mode);
    assert!(matches!(result, DialogResult::Submit(_)));
}

#[test]
fn test_ctrl_p_on_disabled_sandbox_does_not_open_config() {
    let mut dialog = multi_tool_dialog();
    dialog.docker_available = true;
    dialog.sandbox_enabled = false;
    dialog.focused_field = dialog.form_fields().sandbox;

    dialog.handle_key(ctrl_key(KeyCode::Char('p')));
    assert!(!dialog.sandbox_config_mode);
}

#[test]
fn test_sandbox_config_mode_esc_returns_to_main() {
    let mut dialog = multi_tool_dialog();
    dialog.sandbox_config_mode = true;
    dialog.sandbox_focused_field = 1;

    let result = dialog.handle_key(key(KeyCode::Esc));
    assert!(matches!(result, DialogResult::Continue));
    assert!(!dialog.sandbox_config_mode);
}

#[test]
fn test_sandbox_config_mode_tab_cycles() {
    let mut dialog = multi_tool_dialog();
    dialog.sandbox_config_mode = true;
    dialog.sandbox_focused_field = 0;

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.sandbox_focused_field, 1);

    dialog.handle_key(key(KeyCode::Tab));
    assert_eq!(dialog.sandbox_focused_field, 0); // wrap
}

#[test]
fn test_sandbox_config_mode_enter_on_image_returns_to_main() {
    let mut dialog = multi_tool_dialog();
    dialog.sandbox_config_mode = true;
    dialog.sandbox_focused_field = 0; // image

    let result = dialog.handle_key(key(KeyCode::Enter));
    assert!(matches!(result, DialogResult::Continue));
    assert!(!dialog.sandbox_config_mode);
}

#[test]
fn test_scratch_toggle_with_ctrl_t() {
    let mut dialog = single_tool_dialog();
    assert!(!dialog.scratch);

    dialog.handle_key(ctrl_key(KeyCode::Char('t')));
    assert!(dialog.scratch, "Ctrl+T must turn scratch on");

    dialog.handle_key(ctrl_key(KeyCode::Char('t')));
    assert!(!dialog.scratch, "Ctrl+T again must turn it off");
}

#[test]
fn test_scratch_toggle_clears_worktree() {
    let mut dialog = single_tool_dialog();
    dialog.worktree_enabled = true;

    dialog.handle_key(ctrl_key(KeyCode::Char('t')));
    assert!(dialog.scratch);
    assert!(
        !dialog.worktree_enabled,
        "enabling scratch must clear the worktree toggle"
    );
}

#[test]
fn test_scratch_submit_sends_empty_path_and_no_worktree() {
    let mut dialog = single_tool_dialog();
    dialog.worktree_enabled = true;
    dialog.handle_key(ctrl_key(KeyCode::Char('t')));
    let result = dialog.handle_key(key(KeyCode::Enter));
    match result {
        DialogResult::Submit(data) => {
            assert!(data.scratch, "data.scratch must be true");
            assert_eq!(data.path, "", "scratch submit must send an empty path");
            assert!(
                !data.worktree_enabled,
                "scratch submit must force worktree_enabled off"
            );
            assert!(
                data.worktree_branch.is_none(),
                "scratch submit must not carry a worktree branch"
            );
        }
        other => panic!("Expected Submit, got {:?}", std::mem::discriminant(&other)),
    }
}

#[test]
fn test_scratch_skips_path_existence_confirmation() {
    let mut dialog = single_tool_dialog();
    // Use a nonexistent path; without scratch, Enter would open the
    // "Create dir?" confirmation.
    dialog.path = Input::new("/does/not/exist/scratch-test".to_string());
    dialog.handle_key(ctrl_key(KeyCode::Char('t')));
    let result = dialog.handle_key(key(KeyCode::Enter));
    assert!(
        matches!(result, DialogResult::Submit(_)),
        "scratch must skip the path-exists check on Enter"
    );
    assert!(
        dialog.confirm_create_dir.is_none(),
        "create-dir confirmation must not activate for scratch sessions"
    );
}

#[test]
fn test_worktree_toggle_blocked_when_scratch_on() {
    // Defense against the UI path that would otherwise let the user submit
    // scratch + worktree_branch and trip the server-side 400. With scratch
    // on, Space on the worktree row must be a no-op (with a user-facing
    // error_message) rather than silently re-enabling worktree.
    let mut dialog = single_tool_dialog();
    dialog.handle_key(ctrl_key(KeyCode::Char('t')));
    assert!(dialog.scratch);
    assert!(!dialog.worktree_enabled);

    dialog.focused_field = dialog.form_fields().worktree;
    dialog.handle_key(key(KeyCode::Char(' ')));
    assert!(
        !dialog.worktree_enabled,
        "worktree toggle must be blocked while scratch is on"
    );
    assert!(
        dialog.error_message.is_some(),
        "user must see an explanation, not a silent no-op"
    );
}

/// Stage a focusable rect at a known position so click / hover routing
/// can be tested without going through a full render pass.
fn stage_focusable(dialog: &mut NewSessionDialog, field: usize, rect: ratatui::layout::Rect) {
    dialog.focusable_rects.push((field, rect));
}

#[test]
fn click_on_unstaged_dialog_returns_none() {
    let mut dialog = single_tool_dialog();
    assert!(dialog.handle_click(5, 5).is_none());
}

#[test]
fn click_on_yolo_row_toggles_yolo() {
    let mut dialog = single_tool_dialog();
    let yolo = dialog.form_fields().yolo;
    stage_focusable(&mut dialog, yolo, ratatui::layout::Rect::new(0, 5, 30, 1));
    let before = dialog.yolo_mode;
    let result = dialog.handle_click(10, 5).expect("click should hit yolo");
    assert!(matches!(result, DialogResult::Continue));
    assert_eq!(dialog.focused_field, yolo);
    assert_eq!(dialog.yolo_mode, !before);
}

#[test]
fn click_on_path_field_just_moves_focus() {
    let mut dialog = single_tool_dialog();
    let f = dialog.form_fields();
    stage_focusable(&mut dialog, f.path, ratatui::layout::Rect::new(0, 3, 30, 1));
    dialog.focused_field = f.title; // start elsewhere
    let path_before = dialog.path.value().to_string();
    let result = dialog.handle_click(10, 3).expect("click should hit path");
    assert!(matches!(result, DialogResult::Continue));
    assert_eq!(dialog.focused_field, f.path);
    assert_eq!(
        dialog.path.value(),
        path_before,
        "clicking the path row must not edit the path"
    );
}

#[test]
fn click_on_tool_cycles_when_multi_tool() {
    let mut dialog = multi_tool_dialog();
    let tool = dialog.form_fields().tool;
    stage_focusable(&mut dialog, tool, ratatui::layout::Rect::new(0, 5, 30, 1));
    let before = dialog.tool_index;
    dialog.handle_click(10, 5).expect("click should hit tool");
    assert_eq!(
        dialog.tool_index,
        (before + 1) % dialog.available_tools.len(),
        "clicking the tool row should cycle to the next tool"
    );
    assert_eq!(dialog.focused_field, tool);
}

#[test]
fn hover_over_field_does_not_move_focus() {
    // Hover must never steal focus from the field the user is editing.
    // Otherwise a stray mouse drift while typing the title moves focus
    // to whatever row the cursor crossed, and the next keystroke goes
    // somewhere unexpected.
    let mut dialog = single_tool_dialog();
    let yolo = dialog.form_fields().yolo;
    stage_focusable(&mut dialog, yolo, ratatui::layout::Rect::new(0, 5, 30, 1));
    let yolo_before = dialog.yolo_mode;
    let focus_before = dialog.focused_field;
    assert_ne!(focus_before, yolo);
    let changed = dialog.handle_hover(10, 5);
    assert!(!changed, "hover must not report a focus change");
    assert_eq!(
        dialog.focused_field, focus_before,
        "hover must leave focus alone"
    );
    assert_eq!(
        dialog.yolo_mode, yolo_before,
        "hover must not toggle anything either"
    );
}

#[test]
fn hover_off_focusables_does_not_change_focus() {
    let mut dialog = single_tool_dialog();
    let f = dialog.form_fields();
    stage_focusable(&mut dialog, f.path, ratatui::layout::Rect::new(0, 3, 30, 1));
    dialog.focused_field = f.title;
    assert!(!dialog.handle_hover(80, 80));
    assert_eq!(dialog.focused_field, f.title);
}

#[test]
fn click_on_worktree_while_scratch_on_surfaces_error_not_toggle() {
    let mut dialog = single_tool_dialog();
    // Turn scratch on; mirror the keyboard behavior; worktree click
    // while scratch is on must NOT silently re-enable worktree.
    dialog.handle_key(ctrl_key(KeyCode::Char('t')));
    assert!(dialog.scratch);
    assert!(!dialog.worktree_enabled);
    let worktree = dialog.form_fields().worktree;
    stage_focusable(
        &mut dialog,
        worktree,
        ratatui::layout::Rect::new(0, 7, 30, 1),
    );
    dialog.error_message = None;
    dialog.handle_click(10, 7);
    assert!(
        !dialog.worktree_enabled,
        "worktree toggle must be blocked while scratch is on"
    );
    assert!(dialog.error_message.is_some());
}

#[test]
fn structured_field_hidden_without_capability() {
    let mut dialog = single_tool_dialog();
    assert!(!dialog.structured_capable);
    dialog.focused_field = dialog.form_fields().yolo;
    dialog.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert!(dialog.yolo_mode);
    assert!(!dialog.structured_enabled);
}

#[test]
fn structured_field_toggles_and_submits_when_capable() {
    let mut dialog = single_tool_dialog();
    dialog.set_structured_capable(true);
    dialog.focused_field = dialog.form_fields().structured;
    dialog.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
    assert!(dialog.structured_enabled);
    assert!(!dialog.yolo_mode, "space on structured must not hit yolo");
    match dialog.build_submit_result() {
        DialogResult::Submit(data) => assert!(data.structured),
        _ => panic!("expected submit"),
    }
}

#[test]
fn structured_submits_false_when_toggled_then_capability_lost() {
    let mut dialog = single_tool_dialog();
    dialog.set_structured_capable(true);
    dialog.structured_enabled = true;
    // Capability loss (e.g. tool cycled to a non-ACP agent) clears the
    // toggle so a stale true can never submit.
    dialog.set_structured_capable(false);
    assert!(!dialog.structured_enabled);
    match dialog.build_submit_result() {
        DialogResult::Submit(data) => assert!(!data.structured),
        _ => panic!("expected submit"),
    }
}

/// Init a repo with one commit so it has a branch to list.
fn branch_picker_repo_in(parent: &std::path::Path) -> std::path::PathBuf {
    let dir = parent.join("repo");
    fs::create_dir_all(&dir).expect("create repo dir");
    let repo = git2::Repository::init(&dir).expect("git init");
    let sig = git2::Signature::now("Test", "test@example.com").unwrap();
    fs::write(dir.join("README.md"), "hi\n").unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(std::path::Path::new("README.md")).unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    repo.commit(Some("HEAD"), &sig, &sig, "init", &tree, &[])
        .unwrap();
    drop(tree);
    dir
}

fn worktree_config_dialog(path: String) -> NewSessionDialog {
    let mut dialog = NewSessionDialog::new_with_tools(vec!["claude"], path);
    dialog.worktree_enabled = true;
    dialog.focused_field = dialog.form_fields().worktree;
    dialog.handle_key(ctrl_key(KeyCode::Char('p')));
    assert!(dialog.worktree_config_mode);
    dialog
}

/// Ctrl+P must reach the picker from every field whose hint row advertises it,
/// and for a path spelled with a leading `~` (the submit path expands it, so
/// the picker has to as well). See #3166.
#[test]
#[serial_test::serial]
fn branch_picker_opens_for_reachable_repo_paths() {
    // `isolate_home` holds the shared env lock and restores HOME/XDG on Drop,
    // so the `~` case resolves against a temp home no sibling test can pull
    // out from under it.
    let temp_home = tempfile::tempdir().expect("temp home");
    let _home = crate::session::test_support::isolate_home(temp_home.path());
    let repo = branch_picker_repo_in(temp_home.path());
    let absolute = repo.to_string_lossy().to_string();

    let cases = [
        (absolute.clone(), 0),            // name field
        (absolute.clone(), 1),            // new-branch checkbox row
        (absolute, WT_BASE_BRANCH_FIELD), // base-branch field
        ("~/repo".to_string(), 0),        // tilde path, name field
    ];

    for (path, field) in cases {
        let mut dialog = worktree_config_dialog(path.clone());
        dialog.worktree_config_focused_field = field;

        dialog.handle_key(ctrl_key(KeyCode::Char('p')));

        assert!(
            dialog.branch_picker.is_active(),
            "{path} field {field} should open the picker, got {:?}",
            dialog.error_message
        );
        assert!(dialog.error_message.is_none());
    }
}

/// Rows joined into one whitespace-normalized string, so an assertion does not
/// have to know where `Wrap` broke the line.
fn screen_text(buffer: &ratatui::buffer::Buffer) -> String {
    let rows: Vec<String> = (0..buffer.area.height)
        .map(|row| {
            (0..buffer.area.width)
                .map(|col| buffer[(col, row)].symbol())
                .collect()
        })
        .collect();
    rows.join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A path the picker cannot use has to say so; silently doing nothing is
/// what #3166 reported. The error also has to be drawn: the overlay used to
/// render hints unconditionally, so a set `error_message` stayed invisible.
#[test]
fn branch_picker_surfaces_failures_and_clears_them() {
    use ratatui::{backend::TestBackend, Terminal};

    let not_a_repo = tempfile::tempdir().expect("failed to create temp dir");
    let cases = [
        (
            not_a_repo.path().to_string_lossy().to_string(),
            "Cannot list branches",
        ),
        (String::new(), "Set the project path"),
    ];

    for (path, expected) in cases {
        let mut dialog = worktree_config_dialog(path.clone());

        dialog.handle_key(ctrl_key(KeyCode::Char('p')));

        assert!(!dialog.branch_picker.is_active(), "path {path:?}");
        let error = dialog
            .error_message
            .clone()
            .unwrap_or_else(|| panic!("expected an inline error for {path:?}"));
        assert!(error.contains(expected), "unexpected error: {error}");

        let mut terminal = Terminal::new(TestBackend::new(100, 40)).expect("terminal");
        let theme = crate::tui::styles::Theme::default();
        terminal
            .draw(|frame| dialog.render(frame, frame.area(), &theme))
            .expect("render");
        let screen = screen_text(terminal.backend().buffer());
        assert!(
            screen.contains(&format!("✗ Error: {expected}")),
            "error not rendered for {path:?}: {screen}"
        );
        assert!(
            !screen.contains("Ctrl+P branches"),
            "the error must replace the hints, not hide behind them: {screen}"
        );

        // Leaving the overlay must not strand the error in the main dialog.
        dialog.handle_key(key(KeyCode::Esc));
        assert!(!dialog.worktree_config_mode);
        assert!(dialog.error_message.is_none());
    }
}

/// A branch picked with the mouse has to land in the same field a keyboard
/// pick would, so opening the picker from Base and clicking a row must not
/// overwrite Name. Needs a real render pass because the picker learns its
/// clickable area while drawing.
#[test]
#[serial_test::serial]
fn branch_picker_mouse_selection_routes_to_the_focused_field() {
    use ratatui::{backend::TestBackend, Terminal};

    let temp_home = tempfile::tempdir().expect("temp home");
    let _home = crate::session::test_support::isolate_home(temp_home.path());
    let repo = branch_picker_repo_in(temp_home.path());

    let mut dialog = worktree_config_dialog(repo.to_string_lossy().to_string());
    dialog.worktree_config_focused_field = WT_BASE_BRANCH_FIELD;
    dialog.handle_key(ctrl_key(KeyCode::Char('p')));
    assert!(dialog.branch_picker.is_active());

    let mut terminal = Terminal::new(TestBackend::new(100, 40)).expect("terminal");
    let theme = crate::tui::styles::Theme::default();
    terminal
        .draw(|frame| dialog.render(frame, frame.area(), &theme))
        .expect("render");

    // Walk the rendered rows for the branch the repo actually has, then click it.
    let branch = dialog
        .branch_picker
        .filtered_items()
        .first()
        .map(|s| (*s).clone())
        .expect("repo should expose a branch");
    let buffer = terminal.backend().buffer().clone();
    let (col, row) = (0..buffer.area.height)
        .find_map(|row| {
            let line: String = (0..buffer.area.width)
                .map(|col| buffer[(col, row)].symbol())
                .collect();
            line.find(&branch).map(|idx| (idx as u16, row))
        })
        .expect("branch row should be rendered");

    dialog.handle_click(col, row);

    assert_eq!(dialog.base_branch.value(), branch);
    assert!(
        dialog.worktree_branch.value().is_empty(),
        "Name must stay untouched, got {:?}",
        dialog.worktree_branch.value()
    );
}

// --- Remote (SSH) mode tests ---

fn sample_ssh_entries() -> Vec<SshHostEntry> {
    vec![
        SshHostEntry {
            alias: "gpu-box".to_string(),
            hostname: Some("10.0.0.42".to_string()),
            user: Some("ubuntu".to_string()),
            port: None,
            recent: true,
        },
        SshHostEntry {
            alias: "gpu-dev".to_string(),
            hostname: Some("10.0.0.43".to_string()),
            user: Some("alice".to_string()),
            port: Some(2222),
            recent: false,
        },
        SshHostEntry {
            alias: "prod-web".to_string(),
            hostname: None,
            user: None,
            port: None,
            recent: false,
        },
    ]
}

#[test]
fn ssh_mode_toggle_via_mode_row_and_ctrl_r() {
    let mut dialog = single_tool_dialog();
    assert!(!dialog.is_remote_ssh());

    // Navigate up from Path to Mode (field 0) and cycle with Right / Space / Left.
    dialog.handle_key(key(KeyCode::Up));
    assert_eq!(dialog.focused_field, dialog.form_fields().mode);

    dialog.handle_key(key(KeyCode::Right));
    assert!(dialog.is_remote_ssh());
    assert_eq!(
        dialog.focused_field,
        dialog.form_fields().mode,
        "cycling Mode with Right keeps focus on Mode"
    );

    dialog.handle_key(key(KeyCode::Char(' ')));
    assert!(!dialog.is_remote_ssh());

    dialog.handle_key(key(KeyCode::Left));
    assert!(dialog.is_remote_ssh());

    // Ctrl+R toggles from any field and jumps straight to Path / Host.
    dialog.focused_field = dialog.form_fields().group;
    dialog.handle_key(ctrl_key(KeyCode::Char('r')));
    assert!(!dialog.is_remote_ssh());
    assert_eq!(dialog.focused_field, dialog.form_fields().path);

    dialog.focused_field = dialog.form_fields().title;
    dialog.handle_key(ctrl_key(KeyCode::Char('r')));
    assert!(dialog.is_remote_ssh());
    assert_eq!(dialog.focused_field, dialog.form_fields().ssh_host);
    assert_eq!(dialog.remote_path_value(), DEFAULT_REMOTE_PATH);
}

#[test]
fn ssh_host_ghost_autocomplete_accepts_with_right_and_end() {
    let mut dialog = single_tool_dialog();
    dialog.set_ssh_host_entries(sample_ssh_entries());
    dialog.handle_key(ctrl_key(KeyCode::Char('r')));
    assert_eq!(dialog.focused_field, dialog.form_fields().ssh_host);

    // Typing "gp" suggests the recent host "gpu-box" first (ahead of "gpu-dev").
    dialog.handle_key(key(KeyCode::Char('g')));
    dialog.handle_key(key(KeyCode::Char('p')));
    assert_eq!(dialog.ssh_host_ghost_text(), Some("u-box"));

    // Right arrow accepts ghost completion.
    dialog.handle_key(key(KeyCode::Right));
    assert_eq!(dialog.ssh_host_value(), "gpu-box");
    assert_eq!(dialog.ssh_host_ghost_text(), None);

    // Case-insensitive prefix match + End key acceptance.
    dialog.ssh_host = Input::new("PROD".to_string());
    dialog.recompute_ssh_host_ghost();
    assert_eq!(dialog.ssh_host_ghost_text(), Some("-web"));
    dialog.handle_key(key(KeyCode::End));
    assert_eq!(dialog.ssh_host_value(), "prod-web");

    // Cursor not at end suppresses ghost text.
    dialog.ssh_host = Input::new("gp".to_string());
    dialog.handle_key(key(KeyCode::Left));
    dialog.recompute_ssh_host_ghost();
    assert_eq!(dialog.ssh_host_ghost_text(), None);
}

#[test]
fn ssh_host_ctrl_p_picker_shows_labels_and_selects_alias() {
    let mut dialog = single_tool_dialog();
    let entries = sample_ssh_entries();
    dialog.set_ssh_host_entries(entries.clone());
    dialog.handle_key(ctrl_key(KeyCode::Char('r')));
    assert_eq!(dialog.focused_field, dialog.form_fields().ssh_host);

    dialog.handle_key(ctrl_key(KeyCode::Char('p')));
    assert!(dialog.ssh_host_picker.is_active());
    let items: Vec<String> = dialog
        .ssh_host_picker
        .filtered_items()
        .into_iter()
        .cloned()
        .collect();
    assert_eq!(
        items,
        entries
            .iter()
            .map(SshHostEntry::picker_label)
            .collect::<Vec<_>>()
    );
    assert!(
        items[0].contains("ubuntu@10.0.0.42"),
        "picker label should include user@hostname hint: {:?}",
        items[0]
    );

    // Move down to second entry ("gpu-dev  (alice@10.0.0.43:2222)") and press Enter.
    dialog.handle_key(key(KeyCode::Down));
    dialog.handle_key(key(KeyCode::Enter));
    assert!(!dialog.ssh_host_picker.is_active());
    assert_eq!(dialog.ssh_host_value(), "gpu-dev");
}

#[test]
fn ssh_remote_path_defaults_to_tilde_and_skips_local_fs_check() {
    let mut dialog = single_tool_dialog();
    dialog.handle_key(ctrl_key(KeyCode::Char('r')));
    assert_eq!(dialog.remote_path_value(), "~");

    // Type a host and submit with default "~".
    dialog.ssh_host = Input::new("ubuntu@gpu-box:2222".to_string());
    match dialog.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(data) => {
            assert_eq!(data.path, "~");
            let ssh = data.ssh.expect("expected Some(SshInfo)");
            assert_eq!(ssh.host, "gpu-box");
            assert_eq!(ssh.user.as_deref(), Some("ubuntu"));
            assert_eq!(ssh.port, Some(2222));
            assert!(!ssh.remote_tmux);
            assert!(!data.worktree_enabled);
            assert!(!data.sandbox);
            assert!(!data.scratch);
            assert!(!data.structured);
        }
        other => panic!("Expected Submit, got {:?}", std::mem::discriminant(&other)),
    }

    // Nonexistent remote path must submit directly without `confirm_create_dir`.
    dialog.remote_path = Input::new("/srv/does/not/exist/remotely".to_string());
    match dialog.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(data) => {
            assert_eq!(data.path, "/srv/does/not/exist/remotely");
            assert!(dialog.confirm_create_dir.is_none());
        }
        other => panic!("Expected Submit, got {:?}", std::mem::discriminant(&other)),
    }

    // Blank remote path normalizes to "~".
    dialog.remote_path = Input::new("   ".to_string());
    match dialog.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(data) => assert_eq!(data.path, "~"),
        other => panic!("Expected Submit, got {:?}", std::mem::discriminant(&other)),
    }
}

#[test]
fn ssh_shell_tool_hides_yolo_and_remote_tmux_toggles() {
    let mut dialog = single_tool_dialog();
    dialog.handle_key(ctrl_key(KeyCode::Char('r')));
    dialog.ssh_host = Input::new("devbox".to_string());

    // Tool roster in Remote mode matches REMOTE_SSH_TOOLS regardless of local tools.
    assert_eq!(
        dialog.active_tools(),
        REMOTE_SSH_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect::<Vec<_>>()
    );
    assert_ne!(
        dialog.form_fields().yolo,
        usize::MAX,
        "claude should show YOLO checkbox"
    );
    dialog.yolo_mode = true;

    // Select `shell` tool: YOLO row disappears and yolo_mode resets to false.
    dialog.set_tool(SSH_SHELL_TOOL);
    assert_eq!(dialog.selected_tool(), SSH_SHELL_TOOL);
    assert_eq!(
        dialog.form_fields().yolo,
        usize::MAX,
        "YOLO row must be hidden when tool == shell"
    );
    assert!(!dialog.yolo_mode);

    // Toggle Remote tmux checkbox on.
    assert!(!dialog.remote_tmux_enabled());
    dialog.focused_field = dialog.form_fields().remote_tmux;
    dialog.handle_key(key(KeyCode::Char(' ')));
    assert!(dialog.remote_tmux_enabled());

    match dialog.handle_key(key(KeyCode::Enter)) {
        DialogResult::Submit(data) => {
            assert_eq!(data.tool, SSH_SHELL_TOOL);
            assert!(!data.yolo_mode);
            let ssh = data.ssh.expect("expected Some(SshInfo)");
            assert!(ssh.remote_tmux);
        }
        other => panic!("Expected Submit, got {:?}", std::mem::discriminant(&other)),
    }
}

#[test]
fn ssh_invalid_host_validation_errors_surface_inline_and_focus_host() {
    let mut dialog = single_tool_dialog();
    dialog.handle_key(ctrl_key(KeyCode::Char('r')));

    for bad_host in [
        "",
        "   ",
        "-oProxyCommand=evil",
        "host;rm -rf /",
        "box:99999",
    ] {
        dialog.ssh_host = Input::new(bad_host.to_string());
        dialog.focused_field = dialog.form_fields().title;
        let result = dialog.handle_key(key(KeyCode::Enter));
        assert!(
            matches!(result, DialogResult::Continue),
            "invalid host {bad_host:?} must not submit"
        );
        assert!(
            dialog.error_message.is_some(),
            "invalid host {bad_host:?} must set inline error_message"
        );
        assert_eq!(
            dialog.focused_field,
            dialog.form_fields().ssh_host,
            "invalid host {bad_host:?} must refocus Host field"
        );
    }
}

#[test]
fn ssh_open_remote_prefocuses_host_and_works_without_local_agents() {
    let empty_tools = AvailableTools::with_tools(&[]);
    let mut dialog = NewSessionDialog::open_remote(
        empty_tools,
        vec!["infra".to_string()],
        "default",
        vec!["default".to_string(), "work".to_string()],
        vec!["gpu-box".to_string()],
    );

    assert!(dialog.is_remote_ssh());
    // Even with multiple profiles, open_remote lands straight on Host!
    assert_eq!(dialog.focused_field, dialog.form_fields().ssh_host);
    assert_eq!(dialog.remote_path_value(), "~");
    assert!(!dialog.remote_tmux_enabled());

    // Local-only fields are absent in Remote SSH mode.
    let f = dialog.form_fields();
    assert_eq!(f.path, usize::MAX);
    assert_eq!(f.worktree, usize::MAX);
    assert_eq!(f.sandbox, usize::MAX);
    assert_eq!(f.structured, usize::MAX);
    assert_ne!(f.remote_tmux, usize::MAX);

    // Ctrl+T (Scratch) is refused cleanly in Remote mode.
    dialog.handle_key(ctrl_key(KeyCode::Char('t')));
    assert!(!dialog.scratch);
    assert!(dialog.error_message.is_some());

    // Switching back to Local when no local agents are installed is refused safely.
    dialog.handle_key(ctrl_key(KeyCode::Char('r')));
    assert!(dialog.is_remote_ssh());
    assert!(dialog.error_message.is_some());

    // Prefill helper (used by `N` on an existing SSH session) populates fields and focuses Title.
    dialog.set_ssh_prefill("ubuntu@gpu-box:2222".into(), "/srv/app".into(), true);
    dialog.set_tool("codex");
    dialog.set_group("infra".into());
    dialog.focus_title();
    assert_eq!(dialog.focused_field, dialog.form_fields().title);
    assert_eq!(dialog.ssh_host_value(), "ubuntu@gpu-box:2222");
    assert_eq!(dialog.remote_path_value(), "/srv/app");
    assert!(dialog.remote_tmux_enabled());
    assert_eq!(dialog.selected_tool(), "codex");
    assert_eq!(dialog.group_value(), "infra");
}

#[test]
fn ssh_remote_dialog_renders_mode_host_remote_path_and_hides_local_fields() {
    use ratatui::{backend::TestBackend, Terminal};

    let mut dialog = single_tool_dialog();
    dialog.docker_available = true;
    dialog.set_ssh_host_entries(sample_ssh_entries());
    dialog.handle_key(ctrl_key(KeyCode::Char('r')));
    dialog.handle_key(key(KeyCode::Char('g')));

    let mut terminal = Terminal::new(TestBackend::new(100, 32)).expect("terminal");
    let theme = crate::tui::styles::Theme::default();
    terminal
        .draw(|frame| dialog.render(frame, frame.area(), &theme))
        .expect("render");
    let screen = screen_text(terminal.backend().buffer());

    assert!(
        screen.contains("New Remote SSH Session"),
        "screen: {screen}"
    );
    assert!(screen.contains("Mode:"), "screen: {screen}");
    assert!(screen.contains("Remote (SSH)"), "screen: {screen}");
    assert!(screen.contains("Host:"), "screen: {screen}");
    assert!(
        screen.contains("Host: g pu-box"),
        "ghost completion should render after cursor cell: {screen}"
    );
    assert!(screen.contains("Remote Path:"), "screen: {screen}");
    assert!(screen.contains("Remote tmux:"), "screen: {screen}");
    assert!(!screen.contains("Worktree:"), "screen: {screen}");
    assert!(!screen.contains("Sandbox:"), "screen: {screen}");
}

// --- Wave 2 regression tests ---

#[test]
fn empty_available_profiles_does_not_panic() {
    use ratatui::{backend::TestBackend, Terminal};

    let mut dialog = single_tool_dialog();
    dialog.available_profiles.clear();
    dialog.profile_descriptions.clear();
    dialog.profile_index = 0;

    assert_eq!(dialog.selected_profile(), "default");
    assert_eq!(dialog.selected_profile_description(), None);
    assert!(!dialog.has_profile_selection());

    // Cycling / clicking / rendering / submitting with empty profiles must not panic.
    let mut terminal = Terminal::new(TestBackend::new(100, 32)).expect("terminal");
    let theme = crate::tui::styles::Theme::default();
    terminal
        .draw(|frame| dialog.render(frame, frame.area(), &theme))
        .expect("render");

    let submit = dialog.build_submit_result();
    match submit {
        DialogResult::Submit(data) => assert_eq!(data.profile, "default"),
        DialogResult::Continue => panic!("expected Submit, got Continue"),
        DialogResult::Cancel => panic!("expected Submit, got Cancel"),
    }
}

#[test]
fn worktree_extra_repos_ctrl_p_routes_keys_to_dir_picker() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sub = tmp.path().join("child-repo");
    fs::create_dir(&sub).expect("mkdir child-repo");

    let mut dialog = worktree_config_dialog(tmp.path().to_string_lossy().to_string());
    // Focus Extra Repos (field 3), expand it, and start editing an entry seeded with tmp.
    dialog.worktree_config_focused_field = 3;
    dialog.handle_key(key(KeyCode::Enter));
    assert!(dialog.workspace_repos_expanded);
    dialog.workspace_repo_editing_input =
        Some(Input::new(tmp.path().to_string_lossy().to_string()));
    dialog.workspace_repo_adding_new = true;

    // Ctrl+P opens dir_picker while worktree_config_mode stays active.
    dialog.handle_key(ctrl_key(KeyCode::Char('p')));
    assert!(dialog.worktree_config_mode);
    assert!(dialog.dir_picker.is_active());
    assert!(dialog.workspace_repo_dir_picker_active);

    // Typing a character must go to dir_picker (filter), NOT leak into the edit input behind it.
    let before = dialog
        .workspace_repo_editing_input
        .as_ref()
        .unwrap()
        .value()
        .to_string();
    dialog.handle_key(key(KeyCode::Char('z')));
    assert_eq!(
        dialog
            .workspace_repo_editing_input
            .as_ref()
            .unwrap()
            .value(),
        before,
        "typing while dir_picker is open must not mutate workspace_repo_editing_input"
    );

    // Esc cancels only the dir_picker, leaving worktree_config_mode and the edit input intact.
    dialog.handle_key(key(KeyCode::Esc));
    assert!(!dialog.dir_picker.is_active());
    assert!(!dialog.workspace_repo_dir_picker_active);
    assert!(dialog.worktree_config_mode);
    assert!(dialog.workspace_repo_editing_input.is_some());

    // Re-open dir_picker and press Enter on the default `./` entry to select tmp.path().
    dialog.handle_key(ctrl_key(KeyCode::Char('p')));
    assert!(dialog.dir_picker.is_active());
    dialog.handle_key(key(KeyCode::Enter));
    assert!(!dialog.dir_picker.is_active());
    assert!(!dialog.workspace_repo_dir_picker_active);
    assert!(dialog.worktree_config_mode);
    let selected = dialog
        .workspace_repo_editing_input
        .as_ref()
        .expect("input should stay open with selected dir")
        .value()
        .to_string();
    assert_eq!(
        fs::canonicalize(&selected).expect("canon selected"),
        fs::canonicalize(tmp.path()).expect("canon tmp")
    );
}

#[test]
fn handle_click_swallows_clicks_under_blocking_overlays() {
    let rect = ratatui::layout::Rect::new(0, 5, 30, 1);

    // 1. show_help blocks clicks to main-form focusable_rects.
    let mut dialog = single_tool_dialog();
    let yolo = dialog.form_fields().yolo;
    stage_focusable(&mut dialog, yolo, rect);
    let yolo_before = dialog.yolo_mode;
    dialog.show_help = true;
    assert!(matches!(
        dialog.handle_click(10, 5),
        Some(DialogResult::Continue)
    ));
    assert_eq!(dialog.yolo_mode, yolo_before);

    // 2. confirm_create_dir blocks clicks to main-form focusable_rects.
    dialog.show_help = false;
    dialog.confirm_create_dir = Some(false);
    assert!(matches!(
        dialog.handle_click(10, 5),
        Some(DialogResult::Continue)
    ));
    assert_eq!(dialog.yolo_mode, yolo_before);

    // 3. loading blocks clicks to main-form focusable_rects.
    dialog.confirm_create_dir = None;
    dialog.loading = true;
    assert!(matches!(
        dialog.handle_click(10, 5),
        Some(DialogResult::Continue)
    ));
    assert_eq!(dialog.yolo_mode, yolo_before);

    // 4. dir_picker blocks clicks to both main form and worktree_config_rects.
    dialog.loading = false;
    dialog.worktree_config_mode = true;
    dialog.worktree_config_rects.push((1, rect));
    let new_branch_before = dialog.create_new_branch;
    let tmp = tempfile::tempdir().expect("tempdir");
    dialog.dir_picker.activate(&tmp.path().to_string_lossy());
    assert!(dialog.dir_picker.is_active());
    assert!(matches!(
        dialog.handle_click(10, 5),
        Some(DialogResult::Continue)
    ));
    assert_eq!(
        dialog.create_new_branch, new_branch_before,
        "click while dir_picker is open must not toggle worktree checkbox behind it"
    );
    assert!(
        !dialog.handle_hover(10, 5),
        "hover while dir_picker is open must return false"
    );
}

#[test]
fn projects_picker_click_select_matches_apply_picked_project() {
    use crate::session::projects::{Project, ProjectScope};
    use ratatui::{backend::TestBackend, Terminal};

    let mut dialog = worktree_config_dialog(TEST_PATH.to_string());
    dialog.worktree_config_focused_field = 3;
    let proj = Project::new("extra-one", "/tmp/extra-one", ProjectScope::Global);
    let label = project_picker_label(&proj);
    dialog.available_projects = vec![proj];
    dialog.projects_picker.activate(vec![label.clone()]);
    assert!(!dialog.workspace_repos_expanded);

    let mut terminal = Terminal::new(TestBackend::new(100, 32)).expect("terminal");
    let theme = crate::tui::styles::Theme::default();
    terminal
        .draw(|frame| dialog.render(frame, frame.area(), &theme))
        .expect("render");

    let buffer = terminal.backend().buffer().clone();
    let (col, row) = (0..buffer.area.height)
        .find_map(|r| {
            let line: String = (0..buffer.area.width)
                .map(|c| buffer[(c, r)].symbol())
                .collect();
            line.find("extra-one").map(|idx| (idx as u16, r))
        })
        .expect("project row should be rendered");

    dialog.handle_click(col, row);

    assert_eq!(dialog.workspace_repos, vec!["/tmp/extra-one".to_string()]);
    assert!(
        dialog.workspace_repos_expanded,
        "clicking a project should expand workspace_repos just like Enter does"
    );
    assert_eq!(dialog.workspace_repo_selected_index, 0);
}

#[test]
fn handle_paste_overlay_isolation_and_routing() {
    // Blocking overlays swallow paste without modifying any field.
    let mut dialog = single_tool_dialog();
    dialog.focused_field = dialog.form_fields().title;

    dialog.loading = true;
    dialog.handle_paste("loading-leak");
    assert_eq!(dialog.title.value(), "");
    dialog.loading = false;

    dialog.show_help = true;
    dialog.handle_paste("help-leak");
    assert_eq!(dialog.title.value(), "");
    dialog.show_help = false;

    dialog.confirm_create_dir = Some(false);
    dialog.handle_paste("confirm-leak");
    assert_eq!(dialog.title.value(), "");
    dialog.confirm_create_dir = None;

    dialog.group_picker.activate(vec!["work".into()]);
    dialog.handle_paste("picker-leak");
    assert_eq!(dialog.title.value(), "");
    dialog.handle_key(key(KeyCode::Esc));

    let tmp = tempfile::tempdir().expect("tempdir");
    dialog.dir_picker.activate(&tmp.path().to_string_lossy());
    dialog.handle_paste("dir-picker-leak");
    assert_eq!(dialog.title.value(), "");
    dialog.handle_key(key(KeyCode::Esc));

    // Non-text main-form fields (e.g. yolo, worktree, tool) must NOT fall through to title.
    dialog.focused_field = dialog.form_fields().yolo;
    dialog.handle_paste("yolo-leak");
    assert_eq!(dialog.title.value(), "");

    dialog.focused_field = dialog.form_fields().worktree;
    dialog.handle_paste("wt-leak");
    assert_eq!(dialog.title.value(), "");

    // Sandbox config: non-text env field (not editing) must not fall through to title/image.
    let initial_image = dialog.sandbox_image.value().to_string();
    dialog.sandbox_config_mode = true;
    dialog.sandbox_focused_field = 1;
    dialog.handle_paste("sandbox-leak");
    assert_eq!(dialog.title.value(), "");
    assert_eq!(dialog.sandbox_image.value(), initial_image);
    dialog.sandbox_config_mode = false;

    // Worktree config: field 2 (base_branch) receives paste; field 1 (checkbox) does not fall through.
    dialog.worktree_config_mode = true;
    dialog.worktree_config_focused_field = WT_BASE_BRANCH_FIELD;
    dialog.handle_paste("origin/main");
    assert_eq!(dialog.base_branch.value(), "origin/main");
    assert_eq!(dialog.title.value(), "");
    assert_eq!(dialog.worktree_branch.value(), "");

    dialog.worktree_config_focused_field = 1; // New Branch checkbox
    dialog.handle_paste("checkbox-leak");
    assert_eq!(dialog.title.value(), "");
    assert_eq!(dialog.worktree_branch.value(), "");
    assert_eq!(dialog.base_branch.value(), "origin/main");

    // Pickers open over worktree config swallow paste.
    dialog.worktree_config_focused_field = 0;
    dialog.branch_picker.activate(vec!["main".into()]);
    dialog.handle_paste("branch-picker-leak");
    assert_eq!(dialog.worktree_branch.value(), "");
    dialog.handle_key(key(KeyCode::Esc));

    // Pasting into workspace_repo_editing_input recomputes workspace_repo_ghost.
    fs::create_dir(tmp.path().join("workspace-alpha")).expect("mkdir workspace-alpha");
    dialog.worktree_config_focused_field = 3;
    dialog.workspace_repos_expanded = true;
    dialog.workspace_repo_editing_input = Some(Input::default());
    dialog.workspace_repo_adding_new = true;
    dialog.handle_paste(&format!("{}/work", tmp.path().display()));
    assert_eq!(
        dialog
            .workspace_repo_ghost
            .as_ref()
            .map(|g| g.ghost_text.as_str()),
        Some("space-alpha/"),
        "pasting a repo path prefix should refresh workspace_repo_ghost"
    );
}

#[test]
fn workspace_repos_dedup_expands_tilde_before_comparing() {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let expanded = home
        .join("gato-dedup-test-repo")
        .to_string_lossy()
        .to_string();

    let mut dialog = worktree_config_dialog(TEST_PATH.to_string());
    dialog.worktree_config_focused_field = 3;
    dialog.workspace_repos = vec![expanded.clone()];
    dialog.workspace_repos_expanded = true;
    dialog.workspace_repo_editing_input = Some(Input::new("~/gato-dedup-test-repo".into()));
    dialog.workspace_repo_adding_new = true;

    dialog.handle_key(key(KeyCode::Enter));

    assert_eq!(
        dialog.workspace_repos,
        vec![expanded],
        "`~/...` must deduplicate against the already-expanded path"
    );
}

#[test]
fn env_and_extra_repos_lists_scroll_viewport_to_keep_selection_and_new_input_visible() {
    use ratatui::{backend::TestBackend, Terminal};

    let theme = crate::tui::styles::Theme::default();
    let mut terminal = Terminal::new(TestBackend::new(100, 32)).expect("terminal");

    // 1. Environment list with 12 entries (> max expanded height of 8).
    let mut dialog = single_tool_dialog();
    dialog.sandbox_config_mode = true;
    dialog.sandbox_focused_field = 1;
    dialog.env_list_expanded = true;
    dialog.extra_env = (0..12).map(|i| format!("ENV_KEY_{i:02}=val")).collect();
    dialog.env_selected_index = 11;

    terminal
        .draw(|frame| dialog.render(frame, frame.area(), &theme))
        .expect("render env list");
    let screen = screen_text(terminal.backend().buffer());
    assert!(
        screen.contains("> ENV_KEY_11=val"),
        "selected env item past viewport cap must scroll into view:\n{screen}"
    );

    // Adding a new env item while 12 exist must keep the `+ input` row visible.
    dialog.env_adding_new = true;
    dialog.env_editing_input = Some(Input::new("NEW_ITEM_99".into()));
    terminal
        .draw(|frame| dialog.render(frame, frame.area(), &theme))
        .expect("render env add");
    let screen = screen_text(terminal.backend().buffer());
    assert!(
        screen.contains("+ NEW_ITEM_99"),
        "new env input row must scroll into view:\n{screen}"
    );

    // 2. Extra Repos list with 12 entries (> max expanded height of 8).
    let mut wt = worktree_config_dialog(TEST_PATH.to_string());
    wt.worktree_config_focused_field = 3;
    wt.workspace_repos_expanded = true;
    wt.workspace_repos = (0..12).map(|i| format!("/tmp/extra-repo-{i:02}")).collect();
    wt.workspace_repo_selected_index = 11;

    terminal
        .draw(|frame| wt.render(frame, frame.area(), &theme))
        .expect("render extra repos list");
    let screen = screen_text(terminal.backend().buffer());
    assert!(
        screen.contains("> /tmp/extra-repo-11"),
        "selected extra repo past viewport cap must scroll into view:\n{screen}"
    );

    // Adding a new repo while 12 exist must keep the `+ input` row visible.
    wt.workspace_repo_adding_new = true;
    wt.workspace_repo_editing_input = Some(Input::new("/tmp/brand-new-repo".into()));
    terminal
        .draw(|frame| wt.render(frame, frame.area(), &theme))
        .expect("render extra repos add");
    let screen = screen_text(terminal.backend().buffer());
    assert!(
        screen.contains("+ /tmp/brand-new-repo"),
        "new extra repo input row must scroll into view:\n{screen}"
    );
}
