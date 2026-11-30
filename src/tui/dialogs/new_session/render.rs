//! Rendering for NewSessionDialog

use ratatui::prelude::*;
use ratatui::widgets::*;
use tui_input::Input;

use rattles::presets::prelude as spinners;

use super::{NewSessionDialog, FIELD_HELP, HELP_DIALOG_WIDTH};
use crate::tui::components::{
    focused_input_spans, input_scroll, profile_cycler_spans, render_text_field,
    render_text_field_with_ghost, render_tool_config_overlay, set_prefixed_input_cursor_position,
    tool_config_suffix_spans, tool_cycler_spans, truncate_to_width, visible_slice,
};
use crate::tui::styles::Theme;

/// Compute the `[start..end)` slice of body rows that fits in `visible_rows`
/// while keeping `focused_row` inside the viewport.
fn list_viewport(total_rows: usize, focused_row: usize, visible_rows: usize) -> (usize, usize) {
    if visible_rows == 0 || total_rows == 0 {
        return (0, 0);
    }
    if total_rows <= visible_rows {
        return (0, total_rows);
    }
    let clamped_focus = focused_row.min(total_rows - 1);
    let start = if clamped_focus < visible_rows {
        0
    } else {
        (clamped_focus + 1)
            .saturating_sub(visible_rows)
            .min(total_rows - visible_rows)
    };
    (start, start + visible_rows)
}

impl NewSessionDialog {
    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        // Rebuilt every frame: layout changes (a profile gains/loses
        // its description row, scratch toggles off worktree, etc.) move
        // every subsequent field, so stale rects would point at the
        // wrong row. Clearing here also wipes rects when an overlay
        // mode replaces the main form, so a click during sandbox /
        // tool / worktree config mode doesn't snap focus to whatever
        // main-form field used to be under that cell.
        self.focusable_rects.clear();

        // If loading, render the loading overlay instead
        if self.loading {
            self.render_loading(frame, area, theme);
            return;
        }

        // If in sandbox config mode, render that overlay instead
        if self.sandbox_config_mode {
            self.render_sandbox_config(frame, area, theme);
            return;
        }

        // If in tool config mode, render that overlay instead
        if self.tool_config_mode {
            self.render_tool_config(frame, area, theme);
            return;
        }

        // If in worktree config mode, render that overlay instead
        if self.worktree_config_mode {
            self.render_worktree_config(frame, area, theme);
            return;
        }

        let fields = self.form_fields();
        let has_profile_selection = fields.profile != usize::MAX;
        let has_tool_selection = fields.tool != usize::MAX;
        let has_structured = fields.structured != usize::MAX;
        let has_yolo = fields.yolo != usize::MAX;
        let has_worktree = fields.worktree != usize::MAX;
        let has_sandbox = fields.sandbox != usize::MAX;
        let has_remote_tmux = fields.remote_tmux != usize::MAX;
        let dialog_width = 80;
        // Capture the full overlay area up front so the centered-pop
        // pickers at the bottom of this function don't accidentally
        // use a per-field `area` that the loop below shadows on every
        // row. Without this the dir / group / branch / projects / ssh
        // pickers anchor against whichever Layout chunk the local
        // `area` last pointed at (typically the Group row) and render
        // as a tiny strip inside the underlying dialog.
        let full_area = area;
        // When the selected profile has a description, the profile row needs
        // an extra line to render it beneath the name. We compute this once
        // here so the layout constraint and the renderer agree on height.
        let profile_field_height: u16 =
            if has_profile_selection && self.selected_profile_description().is_some() {
                3
            } else {
                2
            };

        // Build constraints dynamically based on visible fields only
        let mut constraints = Vec::new();
        constraints.push(Constraint::Length(2)); // Mode (Local / Remote SSH)
        if has_profile_selection {
            constraints.push(Constraint::Length(profile_field_height)); // Profile
        }
        if self.remote_ssh {
            constraints.extend([
                Constraint::Length(2), // Host
                Constraint::Length(2), // Remote Path
                Constraint::Length(2), // Title
                Constraint::Length(2), // Tool
            ]);
        } else {
            constraints.extend([
                Constraint::Length(2), // Path
                Constraint::Length(2), // Title
                Constraint::Length(2), // Tool (always shown, interactive or not)
            ]);
        }
        if has_structured {
            constraints.push(Constraint::Length(2)); // Structured view checkbox
        }
        if has_yolo {
            constraints.push(Constraint::Length(2)); // YOLO mode checkbox
        }
        if has_worktree {
            constraints.push(Constraint::Length(2)); // Worktree checkbox
        }
        if has_sandbox {
            constraints.push(Constraint::Length(2)); // Sandbox checkbox (summary only)
        }
        if has_remote_tmux {
            constraints.push(Constraint::Length(2)); // Remote tmux checkbox
        }
        constraints.push(Constraint::Length(2)); // Group (always, at the bottom)

        // For errors, calculate how many lines we need based on the text length.
        // Inner width = dialog_width - 2 (border) - 2 (margin) = 76.
        // The regular hint line reserves 2 rows so the per-field keybind
        // hints can wrap (e.g. when both path-shortcut hints and the global
        // Ctrl+T / Ctrl+R chips are present at once) instead of getting
        // truncated mid-word at the modal edge.
        let error_lines: u16 = if let Some(error) = &self.error_message {
            let inner_width = (dialog_width - 4) as usize;
            let error_text = format!("✗ Error: {}", error);
            let needed = (error_text.len() as u16).div_ceil(inner_width as u16);
            needed.clamp(2, 6)
        } else {
            2
        };
        constraints.push(Constraint::Min(error_lines)); // Hints/errors

        // Compute dialog height from actual constraints
        let fields_height: u16 = constraints
            .iter()
            .map(|c| match c {
                Constraint::Length(n) => *n,
                Constraint::Min(n) => *n,
                _ => 0,
            })
            .sum();
        let dialog_height = fields_height + 4; // +2 border, +2 margin

        let dialog_area = crate::tui::dialogs::centered_rect(area, dialog_width, dialog_height);

        frame.render_widget(Clear, dialog_area);

        let dialog_title = if self.remote_ssh {
            " New Remote SSH Session "
        } else {
            " New Session "
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .title(dialog_title)
            .title_style(Style::default().fg(theme.title).bold());

        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .margin(1)
            .constraints(constraints)
            .split(inner);

        // Render fields sequentially, tracking chunk index to match dynamic constraints
        let mut ci = 0; // chunk index

        // Mode toggle row (always at the top: field 0)
        {
            let area = chunks[ci];
            self.render_mode_field(frame, area, self.focused_field == fields.mode, theme);
            self.focusable_rects.push((fields.mode, area));
            ci += 1;
        }

        // Profile picker (only when multiple profiles)
        if has_profile_selection {
            let area = chunks[ci];
            self.render_profile_field(frame, area, self.focused_field == fields.profile, theme);
            self.focusable_rects.push((fields.profile, area));
            ci += 1;
        }

        if self.remote_ssh {
            // Host (Remote SSH target)
            let host_placeholder = if self.focused_field == fields.ssh_host {
                Some("(alias or user@host — Ctrl+P to browse)")
            } else {
                Some("(alias or user@host)")
            };
            let area = chunks[ci];
            render_text_field_with_ghost(
                frame,
                area,
                "Host:",
                &self.ssh_host,
                self.focused_field == fields.ssh_host,
                host_placeholder,
                self.ssh_host_ghost_text(),
                theme,
            );
            self.focusable_rects.push((fields.ssh_host, area));
            ci += 1;

            // Remote Path (defaults to ~)
            let area = chunks[ci];
            render_text_field(
                frame,
                area,
                "Remote Path:",
                &self.remote_path,
                self.focused_field == fields.remote_path,
                Some("~"),
                theme,
            );
            self.focusable_rects.push((fields.remote_path, area));
            ci += 1;
        } else {
            // Path (rendered first so the user picks the working directory
            // before naming the session).
            let path_placeholder = if self.focused_field == fields.path {
                Some("(Ctrl+P to browse directories)")
            } else {
                None
            };
            let area = chunks[ci];
            self.render_path_field(frame, area, path_placeholder, theme);
            self.focusable_rects.push((fields.path, area));
            ci += 1;
        }

        // Title
        let area = chunks[ci];
        render_text_field(
            frame,
            area,
            "Title:",
            &self.title,
            self.focused_field == fields.title,
            Some("(random civ)"),
            theme,
        );
        self.focusable_rects.push((fields.title, area));
        ci += 1;

        // Tool (always shown, interactive or read-only). The cycler itself is
        // shared with the Restart dialog via `tool_cycler_spans`; the New
        // dialog appends its own config summary and Ctrl+P hint afterwards.
        let is_tool_focused = has_tool_selection && self.focused_field == fields.tool;
        let active_tools = self.active_tools();
        let active_tool_idx = self.active_tool_index();
        let mut tool_spans = tool_cycler_spans(
            "Tool:",
            self.selected_tool_name(),
            active_tool_idx,
            active_tools.len().max(1),
            is_tool_focused,
            theme,
        );
        let has_config =
            !self.extra_args.value().is_empty() || !self.command_override.value().is_empty();
        tool_spans.extend(tool_config_suffix_spans(has_config, is_tool_focused, theme));
        let area = chunks[ci];
        frame.render_widget(Paragraph::new(Line::from(tool_spans)), area);
        // Push the tool rect only when interactive (multiple tools).
        // A read-only tool row shouldn't accept focus on click.
        if has_tool_selection {
            self.focusable_rects.push((fields.tool, area));
        }
        ci += 1;

        // Structured view checkbox (Local only, ACP-capable tools on serve builds)
        if has_structured {
            let is_focused = self.focused_field == fields.structured;
            let label_style = if is_focused {
                Style::default().fg(theme.accent).underlined()
            } else {
                Style::default().fg(theme.text)
            };
            let checkbox = if self.structured_enabled {
                "[x]"
            } else {
                "[ ]"
            };
            let checkbox_style = if self.structured_enabled {
                Style::default().fg(theme.accent).bold()
            } else {
                Style::default().fg(theme.dimmed)
            };
            let text_style = if self.structured_enabled {
                Style::default().fg(theme.accent)
            } else {
                Style::default().fg(theme.dimmed)
            };
            let mut spans = vec![
                Span::styled("Structured:", label_style),
                Span::raw(" "),
                Span::styled(checkbox, checkbox_style),
                Span::styled(" Structured view instead of terminal", text_style),
            ];
            if self.structured_enabled {
                spans.push(Span::styled(
                    "  (runs under gato serve)",
                    Style::default().fg(theme.dimmed),
                ));
            }
            let area = chunks[ci];
            frame.render_widget(Paragraph::new(Line::from(spans)), area);
            self.focusable_rects.push((fields.structured, area));
            ci += 1;
        }

        // YOLO Mode checkbox (hidden for AlwaysYolo agents and remote `shell`)
        if has_yolo {
            let is_yolo_focused = self.focused_field == fields.yolo;
            let yolo_label_style = if is_yolo_focused {
                Style::default().fg(theme.accent).underlined()
            } else {
                Style::default().fg(theme.text)
            };

            let yolo_checkbox = if self.yolo_mode { "[x]" } else { "[ ]" };
            let yolo_checkbox_style = if self.yolo_mode {
                Style::default().fg(theme.accent).bold()
            } else {
                Style::default().fg(theme.dimmed)
            };

            let yolo_line = Line::from(vec![
                Span::styled("YOLO Mode:", yolo_label_style),
                Span::raw(" "),
                Span::styled(yolo_checkbox, yolo_checkbox_style),
                Span::styled(
                    " Skip permission prompts",
                    if self.yolo_mode {
                        Style::default().fg(theme.accent)
                    } else {
                        Style::default().fg(theme.dimmed)
                    },
                ),
            ]);
            let area = chunks[ci];
            frame.render_widget(Paragraph::new(yolo_line), area);
            self.focusable_rects.push((fields.yolo, area));
            ci += 1;
        }

        // Worktree checkbox (Local only, hidden for host-only agents)
        if has_worktree {
            let is_wt_focused = self.focused_field == fields.worktree;
            let label_style = if is_wt_focused {
                Style::default().fg(theme.accent).underlined()
            } else {
                Style::default().fg(theme.text)
            };
            let checkbox = if self.worktree_enabled { "[x]" } else { "[ ]" };
            let checkbox_style = if self.worktree_enabled {
                Style::default().fg(theme.accent).bold()
            } else {
                Style::default().fg(theme.dimmed)
            };
            let text_style = if self.worktree_enabled {
                Style::default().fg(theme.accent)
            } else {
                Style::default().fg(theme.dimmed)
            };

            let mut spans = vec![
                Span::styled("Worktree:", label_style),
                Span::raw(" "),
                Span::styled(checkbox, checkbox_style),
                Span::styled(" Create worktree", text_style),
            ];

            if self.worktree_enabled {
                let name = self.worktree_branch.value().trim();
                let branch_mode = if self.create_new_branch {
                    "new"
                } else {
                    "existing"
                };
                let repos_count = self.workspace_repos.len();
                let summary = match (name.is_empty(), repos_count) {
                    (true, 0) => None,
                    (true, n) => Some(format!("  (auto, {}, {} repos)", branch_mode, n)),
                    (false, 0) => Some(format!("  ({}, {})", name, branch_mode)),
                    (false, n) => Some(format!("  ({}, {}, {} repos)", name, branch_mode, n)),
                };
                if let Some(summary) = summary {
                    spans.push(Span::styled(summary, Style::default().fg(theme.dimmed)));
                }
            }

            if self.worktree_enabled {
                spans.push(Span::styled(
                    "  (Ctrl+P to configure)",
                    Style::default().fg(theme.dimmed),
                ));
            }

            let area = chunks[ci];
            frame.render_widget(Paragraph::new(Line::from(spans)), area);
            self.focusable_rects.push((fields.worktree, area));
            ci += 1;
        }

        // Sandbox checkbox with summary (Local only, when container runtime available)
        if has_sandbox {
            let is_sandbox_focused = self.focused_field == fields.sandbox;
            let sandbox_label_style = if is_sandbox_focused {
                Style::default().fg(theme.accent).underlined()
            } else {
                Style::default().fg(theme.text)
            };

            let checkbox = if self.sandbox_enabled { "[x]" } else { "[ ]" };
            let checkbox_style = if self.sandbox_enabled {
                Style::default().fg(theme.accent).bold()
            } else {
                Style::default().fg(theme.dimmed)
            };

            let mut spans = vec![
                Span::styled("Sandbox:", sandbox_label_style),
                Span::raw(" "),
                Span::styled(checkbox, checkbox_style),
                Span::styled(
                    " Run in container",
                    if self.sandbox_enabled {
                        Style::default().fg(theme.accent)
                    } else {
                        Style::default().fg(theme.dimmed)
                    },
                ),
            ];

            if self.sandbox_enabled {
                spans.push(Span::styled(
                    "  (Ctrl+P to configure)",
                    Style::default().fg(theme.dimmed),
                ));
            }

            let area = chunks[ci];
            frame.render_widget(Paragraph::new(Line::from(spans)), area);
            self.focusable_rects.push((fields.sandbox, area));
            ci += 1;
        }

        // Remote tmux persistence checkbox (Remote SSH only, opt-in default false)
        if has_remote_tmux {
            let is_focused = self.focused_field == fields.remote_tmux;
            let label_style = if is_focused {
                Style::default().fg(theme.accent).underlined()
            } else {
                Style::default().fg(theme.text)
            };
            let checkbox = if self.remote_tmux { "[x]" } else { "[ ]" };
            let checkbox_style = if self.remote_tmux {
                Style::default().fg(theme.accent).bold()
            } else {
                Style::default().fg(theme.dimmed)
            };
            let text_style = if self.remote_tmux {
                Style::default().fg(theme.accent)
            } else {
                Style::default().fg(theme.dimmed)
            };
            let line = Line::from(vec![
                Span::styled("Remote tmux:", label_style),
                Span::raw(" "),
                Span::styled(checkbox, checkbox_style),
                Span::styled(" Persist session in remote tmux", text_style),
            ]);
            let area = chunks[ci];
            frame.render_widget(Paragraph::new(line), area);
            self.focusable_rects.push((fields.remote_tmux, area));
            ci += 1;
        }

        // Group (always visible, at the bottom before hints)
        let group_placeholder =
            if !self.existing_groups.is_empty() && self.focused_field == fields.group {
                Some("(Ctrl+P to browse groups)")
            } else {
                None
            };
        let area = chunks[ci];
        render_text_field_with_ghost(
            frame,
            area,
            "Group:",
            &self.group,
            self.focused_field == fields.group,
            group_placeholder,
            self.group_ghost_text(),
            theme,
        );
        self.focusable_rects.push((fields.group, area));
        ci += 1;

        // Hints/errors (last chunk)
        let hint_chunk = ci;
        if self.confirm_create_dir.is_some() {
            let selected = self.confirm_create_dir.unwrap_or(false);
            let yes_style = if selected {
                Style::default().fg(theme.accent).bold()
            } else {
                Style::default().fg(theme.dimmed)
            };
            let no_style = if !selected {
                Style::default().fg(theme.accent).bold()
            } else {
                Style::default().fg(theme.dimmed)
            };
            let line = Line::from(vec![
                Span::styled(
                    "⚠ Path does not exist. Create? ",
                    Style::default().fg(theme.error),
                ),
                Span::styled("[y]es", yes_style),
                Span::raw(" "),
                Span::styled("[N]o", no_style),
            ]);
            frame.render_widget(Paragraph::new(line), chunks[hint_chunk]);
        } else if let Some(error) = &self.error_message {
            let error_text = format!("✗ Error: {}", error);
            let error_paragraph = Paragraph::new(error_text)
                .style(Style::default().fg(theme.error))
                .wrap(Wrap { trim: true });
            frame.render_widget(error_paragraph, chunks[hint_chunk]);
        } else {
            let mut hint_spans = Vec::new();
            hint_spans.push(Span::styled("Tab", Style::default().fg(theme.hint)));
            hint_spans.push(Span::raw(" next  "));
            if self.focused_field == fields.mode {
                hint_spans.push(Span::styled("←/→", Style::default().fg(theme.hint)));
                hint_spans.push(Span::raw(" mode  "));
            } else if has_tool_selection && self.focused_field == fields.tool {
                hint_spans.push(Span::styled("←/→", Style::default().fg(theme.hint)));
                hint_spans.push(Span::raw(" tool  "));
            }
            if self.focused_field == fields.ssh_host {
                if self.ssh_host_ghost_text().is_some() {
                    hint_spans.push(Span::styled("→", Style::default().fg(theme.hint)));
                    hint_spans.push(Span::raw(" accept  "));
                }
                hint_spans.push(Span::styled("Ctrl+P", Style::default().fg(theme.hint)));
                hint_spans.push(Span::raw(" hosts  "));
            }
            if self.focused_field == fields.path {
                if self.ghost_text().is_some() {
                    hint_spans.push(Span::styled("→", Style::default().fg(theme.hint)));
                    hint_spans.push(Span::raw(" accept  "));
                }
                hint_spans.push(Span::styled("C-←/M-b", Style::default().fg(theme.hint)));
                hint_spans.push(Span::raw(" prev seg  "));
                hint_spans.push(Span::styled("Home/Ctrl+A", Style::default().fg(theme.hint)));
                hint_spans.push(Span::raw(" start  "));
                hint_spans.push(Span::styled("Ctrl+P", Style::default().fg(theme.hint)));
                hint_spans.push(Span::raw(" browse  "));
            }
            if self.focused_field == fields.group && !self.existing_groups.is_empty() {
                if self.group_ghost_text().is_some() {
                    hint_spans.push(Span::styled("→", Style::default().fg(theme.hint)));
                    hint_spans.push(Span::raw(" accept  "));
                }
                hint_spans.push(Span::styled("Ctrl+P", Style::default().fg(theme.hint)));
                hint_spans.push(Span::raw(" groups  "));
            }
            if self.focused_field == fields.tool {
                hint_spans.push(Span::styled("Ctrl+P", Style::default().fg(theme.hint)));
                hint_spans.push(Span::raw(" configure  "));
            }
            if self.focused_field == fields.worktree && self.worktree_enabled {
                hint_spans.push(Span::styled("Ctrl+P", Style::default().fg(theme.hint)));
                hint_spans.push(Span::raw(" configure  "));
            }

            // Ctrl+R mode toggle chip (always visible).
            let (remote_key_style, remote_label) = if self.remote_ssh {
                (Style::default().fg(theme.accent).bold(), " local  ")
            } else {
                (Style::default().fg(theme.hint), " remote SSH  ")
            };
            hint_spans.push(Span::styled("Ctrl+R", remote_key_style));
            hint_spans.push(Span::raw(remote_label));

            // Ctrl+T scratch chip (Local mode only).
            if !self.remote_ssh {
                let path_focused = self.focused_field == fields.path;
                let (scratch_key_style, scratch_label) = if self.scratch {
                    (
                        Style::default().fg(theme.accent).bold(),
                        " scratch on (undo)  ",
                    )
                } else if path_focused {
                    (Style::default().fg(theme.accent).bold(), " scratch  ")
                } else {
                    (Style::default().fg(theme.hint), " scratch  ")
                };
                hint_spans.push(Span::styled("Ctrl+T", scratch_key_style));
                hint_spans.push(Span::raw(scratch_label));
            }

            hint_spans.push(Span::styled("Enter", Style::default().fg(theme.hint)));
            hint_spans.push(Span::raw(" create  "));
            hint_spans.push(Span::styled("?", Style::default().fg(theme.hint)));
            hint_spans.push(Span::raw(" help  "));
            hint_spans.push(Span::styled("Esc", Style::default().fg(theme.hint)));
            hint_spans.push(Span::raw(" cancel"));
            frame.render_widget(
                Paragraph::new(Line::from(hint_spans)).wrap(Wrap { trim: true }),
                chunks[hint_chunk],
            );
        }

        if self.show_help {
            self.render_help_overlay(frame, full_area, theme);
        }

        if self.ssh_host_picker.is_active() {
            self.ssh_host_picker.render(frame, full_area, theme);
        }

        if self.group_picker.is_active() {
            self.group_picker.render(frame, full_area, theme);
        }

        if self.branch_picker.is_active() {
            self.branch_picker.render(frame, full_area, theme);
        }

        if self.projects_picker.is_active() {
            self.projects_picker.render(frame, full_area, theme);
        }

        if self.dir_picker.is_active() {
            self.dir_picker.render(frame, full_area, theme);
        }
    }

    fn render_mode_field(&self, frame: &mut Frame, area: Rect, is_focused: bool, theme: &Theme) {
        let label_style = if is_focused {
            Style::default().fg(theme.accent).underlined()
        } else {
            Style::default().fg(theme.text)
        };
        let active_style = if is_focused {
            Style::default().fg(theme.accent).bold()
        } else {
            Style::default().fg(theme.title).bold()
        };
        let inactive_style = Style::default().fg(theme.dimmed);
        let arrow_style = if is_focused {
            Style::default().fg(theme.accent)
        } else {
            Style::default().fg(theme.dimmed)
        };

        let mut spans = vec![Span::styled("Mode:", label_style), Span::raw(" ")];
        if !self.remote_ssh {
            spans.push(Span::styled("◀ ", arrow_style));
            spans.push(Span::styled("Local", active_style));
            spans.push(Span::styled(" ▶", arrow_style));
            spans.push(Span::styled("  /  Remote (SSH)", inactive_style));
        } else {
            spans.push(Span::styled("Local  /  ", inactive_style));
            spans.push(Span::styled("◀ ", arrow_style));
            spans.push(Span::styled("Remote (SSH)", active_style));
            spans.push(Span::styled(" ▶", arrow_style));
        }
        spans.push(Span::styled(
            "  (Ctrl+R)",
            Style::default().fg(theme.dimmed),
        ));

        frame.render_widget(Paragraph::new(Line::from(spans)), area);
    }

    fn render_profile_field(&self, frame: &mut Frame, area: Rect, is_focused: bool, theme: &Theme) {
        let spans = profile_cycler_spans(
            "Profile:",
            self.selected_profile(),
            self.available_profiles.len(),
            is_focused,
            theme,
        );

        let mut lines = vec![Line::from(spans)];
        // Show the selected profile's description on the line below when one
        // is set, so users can tell what each profile is for without leaving
        // the dialog. (#949)
        if let Some(desc) = self.selected_profile_description() {
            lines.push(Line::from(Span::styled(
                format!("  {}", desc),
                Style::default().fg(theme.dimmed),
            )));
        }

        frame.render_widget(Paragraph::new(lines), area);
    }

    fn render_path_field(
        &self,
        frame: &mut Frame,
        area: Rect,
        placeholder: Option<&str>,
        theme: &Theme,
    ) {
        let is_focused = self.focused_field == self.path_field();
        let flashing_invalid = self.is_path_invalid_flash_active();

        let label_color = if flashing_invalid {
            theme.error
        } else if is_focused {
            theme.accent
        } else {
            theme.text
        };
        let value_color = if flashing_invalid {
            theme.error
        } else if is_focused {
            theme.accent
        } else {
            theme.text
        };

        let label_style = if is_focused {
            Style::default().fg(label_color).underlined()
        } else {
            Style::default().fg(label_color)
        };
        let value_style = Style::default().fg(value_color);

        let value = self.path.value();
        let prefix_width = 6; // "Path: "
        let available_width = area.width.saturating_sub(prefix_width as u16) as usize;

        let mut spans = vec![Span::styled("Path:", label_style), Span::raw(" ")];

        // Scratch mode disables this field. The undo hint lives in the
        // bottom hint chip (`Ctrl+T scratch on (undo)`), so the marker
        // here can be terse.
        if self.scratch {
            spans.push(Span::styled(
                "(scratch directory)",
                Style::default().fg(theme.dimmed),
            ));
            frame.render_widget(Paragraph::new(Line::from(spans)), area);
            return;
        }

        if value.is_empty() && !is_focused {
            if let Some(placeholder_text) = placeholder {
                spans.push(Span::styled(placeholder_text, value_style));
            }
        } else if is_focused {
            let scroll = input_scroll(&self.path, available_width);
            let cursor_style = if flashing_invalid {
                Style::default().fg(theme.background).bg(theme.error)
            } else {
                Style::default().fg(theme.background).bg(theme.accent)
            };
            let (field_spans, end_visible) = focused_input_spans(
                value,
                self.path.cursor(),
                scroll,
                available_width,
                value_style,
                cursor_style,
            );
            spans.extend(field_spans);
            // Only show ghost when end of input is visible
            if end_visible {
                if let Some(ghost) = self.ghost_text() {
                    spans.push(Span::styled(ghost, Style::default().fg(theme.dimmed)));
                }
            }
        } else {
            let scroll = input_scroll(&self.path, available_width);
            let (visible, _) = visible_slice(value, scroll, available_width);
            spans.push(Span::styled(visible, value_style));
        }

        frame.render_widget(Paragraph::new(Line::from(spans)), area);

        if is_focused {
            set_prefixed_input_cursor_position(frame, area, "Path: ", &self.path);
        }
    }

    fn set_input_cursor_on_row(
        frame: &mut Frame,
        area: Rect,
        row: usize,
        prefix: &str,
        input: &Input,
    ) {
        if row >= area.height as usize {
            return;
        }
        let row_area = Rect {
            x: area.x,
            y: area.y.saturating_add(row as u16),
            width: area.width,
            height: 1,
        };
        set_prefixed_input_cursor_position(frame, row_area, prefix, input);
    }

    fn render_sandbox_config(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        self.sandbox_config_rects.clear();
        let dialog_width: u16 = 72;

        // Sandbox config fields: image, env, inherited
        let env_list_height: u16 = if self.env_list_expanded {
            (2 + self.extra_env.len() as u16).clamp(4, 8)
        } else {
            2
        };
        let inherited_height: u16 = 2 + self.inherited_settings.len().max(1) as u16;

        let constraints = vec![
            Constraint::Length(2),                // Image
            Constraint::Length(env_list_height),  // Environment
            Constraint::Length(inherited_height), // Inherited settings
            Constraint::Min(1),                   // Hints
        ];

        let fields_height: u16 = constraints
            .iter()
            .map(|c| match c {
                Constraint::Length(n) => *n,
                Constraint::Min(n) => *n,
                _ => 0,
            })
            .sum();
        let dialog_height = fields_height + 4;

        let dialog_area = crate::tui::dialogs::centered_rect(area, dialog_width, dialog_height);

        frame.render_widget(Clear, dialog_area);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .title(" Sandbox Configuration ")
            .title_style(Style::default().fg(theme.title).bold());

        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .margin(1)
            .constraints(constraints)
            .split(inner);

        let mut ci = 0;

        // Image field
        render_text_field(
            frame,
            chunks[ci],
            "Image:",
            &self.sandbox_image,
            self.sandbox_focused_field == 0,
            None,
            theme,
        );
        self.sandbox_config_rects.push((0, chunks[ci]));
        ci += 1;

        // Environment
        self.render_env_field(frame, chunks[ci], self.sandbox_focused_field == 1, theme);
        self.sandbox_config_rects.push((1, chunks[ci]));
        ci += 1;

        // Inherited settings (always visible, not focusable)
        self.render_inherited_field(frame, chunks[ci], theme);
        ci += 1;

        // Hints
        let hint_spans = vec![
            Span::styled("Tab", Style::default().fg(theme.hint)),
            Span::raw(" next  "),
            Span::styled("Enter", Style::default().fg(theme.hint)),
            Span::raw(" edit  "),
            Span::styled("Esc", Style::default().fg(theme.hint)),
            Span::raw(" back"),
        ];
        frame.render_widget(Paragraph::new(Line::from(hint_spans)), chunks[ci]);

        if self.show_help {
            self.render_help_overlay(frame, area, theme);
        }
    }

    fn render_tool_config(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let selected_tool = self.selected_tool_name();
        self.tool_config_rects = render_tool_config_overlay(
            frame,
            area,
            selected_tool,
            &self.command_override,
            &self.extra_args,
            self.tool_config_focused_field,
            theme,
        );

        if self.show_help {
            self.render_help_overlay(frame, area, theme);
        }
    }

    fn render_worktree_config(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        self.worktree_config_rects.clear();
        let dialog_width: u16 = 72;

        let repos_height: u16 = if self.workspace_repos_expanded {
            (2 + self.workspace_repos.len() as u16).clamp(4, 8)
        } else {
            2
        };

        // Errors share the hint row, so size it to the wrapped text the way the
        // main dialog does; a long git error would otherwise clip to one line.
        let hint_height: u16 = if let Some(error) = &self.error_message {
            let inner_width = dialog_width - 4;
            let error_text = format!("✗ Error: {}", error);
            (error_text.len() as u16).div_ceil(inner_width).clamp(1, 6)
        } else {
            1
        };

        let constraints = vec![
            Constraint::Length(2),            // Name
            Constraint::Length(2),            // New Branch checkbox
            Constraint::Length(2),            // Base Branch
            Constraint::Length(repos_height), // Extra Repos
            Constraint::Min(hint_height),     // Hints or error
        ];

        let fields_height: u16 = constraints
            .iter()
            .map(|c| match c {
                Constraint::Length(n) => *n,
                Constraint::Min(n) => *n,
                _ => 0,
            })
            .sum();
        let dialog_height = fields_height + 4;

        let title = " Worktree Configuration ";

        let dialog_area = crate::tui::dialogs::centered_rect(area, dialog_width, dialog_height);

        frame.render_widget(Clear, dialog_area);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .title(title)
            .title_style(Style::default().fg(theme.title).bold());

        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .margin(1)
            .constraints(constraints)
            .split(inner);

        // Name
        render_text_field(
            frame,
            chunks[0],
            "Name:",
            &self.worktree_branch,
            self.worktree_config_focused_field == 0,
            Some("(empty = title)"),
            theme,
        );
        self.worktree_config_rects.push((0, chunks[0]));

        // New Branch checkbox
        {
            let is_focused = self.worktree_config_focused_field == 1;
            let label_style = if is_focused {
                Style::default().fg(theme.accent).underlined()
            } else {
                Style::default().fg(theme.text)
            };
            let checkbox = if self.create_new_branch { "[x]" } else { "[ ]" };
            let checkbox_style = if self.create_new_branch {
                Style::default().fg(theme.accent).bold()
            } else {
                Style::default().fg(theme.dimmed)
            };
            let text = if self.create_new_branch {
                "Create new branch"
            } else {
                "Attach to existing branch"
            };
            let text_style = if self.create_new_branch {
                Style::default().fg(theme.accent)
            } else {
                Style::default().fg(theme.dimmed)
            };
            let line = Line::from(vec![
                Span::styled("New Branch:", label_style),
                Span::raw(" "),
                Span::styled(checkbox, checkbox_style),
                Span::styled(format!(" {}", text), text_style),
            ]);
            frame.render_widget(Paragraph::new(line), chunks[1]);
            self.worktree_config_rects.push((1, chunks[1]));
        }

        // Base Branch (only meaningful when "new branch" is checked; when
        // unchecked we render the field dimmed so the layout stays stable).
        {
            let placeholder = if self.create_new_branch {
                "(empty = repo default)"
            } else {
                "(ignored: attaching to existing)"
            };
            render_text_field(
                frame,
                chunks[2],
                "Base:",
                &self.base_branch,
                self.worktree_config_focused_field == 2,
                Some(placeholder),
                theme,
            );
            self.worktree_config_rects.push((2, chunks[2]));
        }

        // Extra Repos
        self.render_extra_repos_field(
            frame,
            chunks[3],
            self.worktree_config_focused_field == 3,
            theme,
        );
        self.worktree_config_rects.push((3, chunks[3]));

        // Hints, or the pending error (branch listing failures land here so
        // Ctrl+P always produces visible feedback). See #3166.
        if let Some(error) = &self.error_message {
            let error_paragraph = Paragraph::new(format!("✗ Error: {}", error))
                .style(Style::default().fg(theme.error))
                .wrap(Wrap { trim: true });
            frame.render_widget(error_paragraph, chunks[4]);
        } else {
            let mut hint_spans = vec![
                Span::styled("Tab", Style::default().fg(theme.hint)),
                Span::raw(" next  "),
                Span::styled("Space", Style::default().fg(theme.hint)),
                Span::raw(" toggle  "),
                Span::styled("Ctrl+P", Style::default().fg(theme.hint)),
                Span::raw(" branches  "),
                Span::styled("Enter", Style::default().fg(theme.hint)),
                Span::raw(" done  "),
                Span::styled("Esc", Style::default().fg(theme.hint)),
                Span::raw(" back"),
            ];
            if self.worktree_config_focused_field == 3 && !self.workspace_repos_expanded {
                hint_spans = vec![
                    Span::styled("Tab", Style::default().fg(theme.hint)),
                    Span::raw(" next  "),
                    Span::styled("Enter", Style::default().fg(theme.hint)),
                    Span::raw(" edit repos  "),
                    Span::styled("Ctrl+R", Style::default().fg(theme.hint)),
                    Span::raw(" pick project  "),
                    Span::styled("Esc", Style::default().fg(theme.hint)),
                    Span::raw(" back"),
                ];
            }
            frame.render_widget(Paragraph::new(Line::from(hint_spans)), chunks[4]);
        }

        if self.show_help {
            self.render_help_overlay(frame, area, theme);
        }

        if self.branch_picker.is_active() {
            self.branch_picker.render(frame, area, theme);
        }

        if self.projects_picker.is_active() {
            self.projects_picker.render(frame, area, theme);
        }

        if self.dir_picker.is_active() {
            self.dir_picker.render(frame, area, theme);
        }
    }

    fn render_env_field(&self, frame: &mut Frame, area: Rect, is_focused: bool, theme: &Theme) {
        let label_style = if is_focused {
            Style::default().fg(theme.accent).underlined()
        } else {
            Style::default().fg(theme.text)
        };

        if !self.env_list_expanded {
            // Collapsed view
            let count = self.extra_env.len();
            let summary = if count == 0 {
                "(empty - press Enter to add)".to_string()
            } else {
                format!("[{} items]", count)
            };
            let summary_style = if count > 0 {
                Style::default().fg(theme.accent)
            } else {
                Style::default().fg(theme.dimmed)
            };

            let line = Line::from(vec![
                Span::styled("Environment:", label_style),
                Span::raw(" "),
                Span::styled(summary, summary_style),
            ]);
            frame.render_widget(Paragraph::new(line), area);
        } else {
            // Expanded view with list
            let mut lines: Vec<Line> = Vec::new();
            let mut cursor_row: Option<(usize, &'static str, &Input)> = None;
            let visible_rows = (area.height as usize).saturating_sub(1);

            // Header with controls hint
            let header = Line::from(vec![
                Span::styled("Environment:", label_style),
                Span::styled(
                    " (a)dd (d)el (Enter)edit (Esc)close",
                    Style::default().fg(theme.dimmed),
                ),
            ]);
            lines.push(header);

            // Check if we're in editing/adding mode
            if let Some(ref input) = self.env_editing_input {
                let prefix_width = 4usize; // "  + " or "  > "
                let available_width = area.width.saturating_sub(prefix_width as u16) as usize;
                let make_input_line = |prefix: &'static str, inp: &Input| -> Line<'static> {
                    let scroll = input_scroll(inp, available_width);
                    let (visible_value, _) = visible_slice(inp.value(), scroll, available_width);
                    Line::from(vec![
                        Span::styled(prefix, Style::default().fg(theme.accent)),
                        Span::styled(visible_value, Style::default().fg(theme.accent).bold()),
                        Span::styled("_", Style::default().fg(theme.accent)),
                    ])
                };

                if self.env_adding_new {
                    let total_rows = self.extra_env.len() + 1;
                    let (start, end) =
                        list_viewport(total_rows, self.extra_env.len(), visible_rows);
                    // Show visible slice of existing items
                    for (i, entry) in self
                        .extra_env
                        .iter()
                        .enumerate()
                        .take(end.min(self.extra_env.len()))
                        .skip(start)
                    {
                        let prefix = if i == self.env_selected_index {
                            "  > "
                        } else {
                            "    "
                        };
                        lines.push(Line::from(Span::styled(
                            format!("{}{}", prefix, entry),
                            Style::default().fg(theme.text),
                        )));
                    }
                    // Show input for new item when in viewport
                    if self.extra_env.len() >= start && self.extra_env.len() < end {
                        lines.push(make_input_line("  + ", input));
                        cursor_row = Some((lines.len() - 1, "  + ", input));
                    }
                } else {
                    // Editing existing item
                    let (start, end) =
                        list_viewport(self.extra_env.len(), self.env_selected_index, visible_rows);
                    for (i, entry) in self.extra_env.iter().enumerate().take(end).skip(start) {
                        if i == self.env_selected_index {
                            lines.push(make_input_line("  > ", input));
                            cursor_row = Some((lines.len() - 1, "  > ", input));
                        } else {
                            lines.push(Line::from(Span::styled(
                                format!("    {}", entry),
                                Style::default().fg(theme.text),
                            )));
                        }
                    }
                }
            } else {
                // Normal list display
                if self.extra_env.is_empty() {
                    if visible_rows > 0 {
                        lines.push(Line::from(Span::styled(
                            "    (press 'a' to add KEY or KEY=VALUE)",
                            Style::default().fg(theme.dimmed),
                        )));
                    }
                } else {
                    let (start, end) =
                        list_viewport(self.extra_env.len(), self.env_selected_index, visible_rows);
                    for (i, entry) in self.extra_env.iter().enumerate().take(end).skip(start) {
                        let is_selected = i == self.env_selected_index;
                        let prefix = if is_selected { "  > " } else { "    " };
                        let style = if is_selected {
                            Style::default().fg(theme.accent).bold()
                        } else {
                            Style::default().fg(theme.text)
                        };
                        lines.push(Line::from(Span::styled(
                            format!("{}{}", prefix, entry),
                            style,
                        )));
                    }
                }
            }

            frame.render_widget(Paragraph::new(lines), area);
            if let Some((row, prefix, input)) = cursor_row {
                Self::set_input_cursor_on_row(frame, area, row, prefix, input);
            }
        }
    }

    fn render_extra_repos_field(
        &self,
        frame: &mut Frame,
        area: Rect,
        is_focused: bool,
        theme: &Theme,
    ) {
        let label_style = if is_focused {
            Style::default().fg(theme.accent).underlined()
        } else {
            Style::default().fg(theme.text)
        };

        if !self.workspace_repos_expanded {
            // Collapsed view
            let count = self.workspace_repos.len();
            let summary = if count == 0 {
                "(empty - press Enter to add)".to_string()
            } else {
                format!("[{} repos]", count)
            };
            let summary_style = if count > 0 {
                Style::default().fg(theme.accent)
            } else {
                Style::default().fg(theme.dimmed)
            };

            let line = Line::from(vec![
                Span::styled("Extra Repos:", label_style),
                Span::raw(" "),
                Span::styled(summary, summary_style),
            ]);
            frame.render_widget(Paragraph::new(line), area);
        } else {
            // Expanded view with list
            let mut lines: Vec<Line> = Vec::new();
            let mut cursor_row: Option<(usize, &'static str, &Input)> = None;
            let visible_rows = (area.height as usize).saturating_sub(1);

            let header = Line::from(vec![
                Span::styled("Extra Repos:", label_style),
                Span::styled(
                    " (a)dd (d)el (Enter)edit (Ctrl+P)browse (Esc)close",
                    Style::default().fg(theme.dimmed),
                ),
            ]);
            lines.push(header);

            if let Some(ref input) = self.workspace_repo_editing_input {
                let ghost_text = self
                    .workspace_repo_ghost
                    .as_ref()
                    .map(|g| g.ghost_text.clone());

                let prefix_width = 4; // "  + " or "  > "
                let available_width = area.width.saturating_sub(prefix_width as u16) as usize;

                let make_input_line = |prefix: &'static str,
                                       val: &str,
                                       ghost: &Option<String>,
                                       th: &Theme,
                                       inp: &Input|
                 -> Line<'static> {
                    let scroll = input_scroll(inp, available_width);
                    let (visible_value, end_visible) = visible_slice(val, scroll, available_width);

                    let mut spans = vec![
                        Span::styled(prefix, Style::default().fg(th.accent)),
                        Span::styled(visible_value, Style::default().fg(th.accent).bold()),
                    ];
                    if end_visible {
                        if let Some(ref g) = ghost {
                            spans.push(Span::styled(g.clone(), Style::default().fg(th.dimmed)));
                        }
                    }
                    spans.push(Span::styled("_", Style::default().fg(th.accent)));
                    Line::from(spans)
                };

                if self.workspace_repo_adding_new {
                    let total_rows = self.workspace_repos.len() + 1;
                    let (start, end) =
                        list_viewport(total_rows, self.workspace_repos.len(), visible_rows);
                    for (i, entry) in self
                        .workspace_repos
                        .iter()
                        .enumerate()
                        .take(end.min(self.workspace_repos.len()))
                        .skip(start)
                    {
                        let prefix = if i == self.workspace_repo_selected_index {
                            "  > "
                        } else {
                            "    "
                        };
                        lines.push(Line::from(Span::styled(
                            format!("{}{}", prefix, entry),
                            Style::default().fg(theme.text),
                        )));
                    }
                    if self.workspace_repos.len() >= start && self.workspace_repos.len() < end {
                        lines.push(make_input_line(
                            "  + ",
                            input.value(),
                            &ghost_text,
                            theme,
                            input,
                        ));
                        cursor_row = Some((lines.len() - 1, "  + ", input));
                    }
                } else {
                    let (start, end) = list_viewport(
                        self.workspace_repos.len(),
                        self.workspace_repo_selected_index,
                        visible_rows,
                    );
                    for (i, entry) in self
                        .workspace_repos
                        .iter()
                        .enumerate()
                        .take(end)
                        .skip(start)
                    {
                        if i == self.workspace_repo_selected_index {
                            lines.push(make_input_line(
                                "  > ",
                                input.value(),
                                &ghost_text,
                                theme,
                                input,
                            ));
                            cursor_row = Some((lines.len() - 1, "  > ", input));
                        } else {
                            lines.push(Line::from(Span::styled(
                                format!("    {}", entry),
                                Style::default().fg(theme.text),
                            )));
                        }
                    }
                }
            } else {
                // Normal list display
                if self.workspace_repos.is_empty() {
                    if visible_rows > 0 {
                        lines.push(Line::from(Span::styled(
                            "    (press 'a' to add repo path)",
                            Style::default().fg(theme.dimmed),
                        )));
                    }
                } else {
                    let (start, end) = list_viewport(
                        self.workspace_repos.len(),
                        self.workspace_repo_selected_index,
                        visible_rows,
                    );
                    for (i, entry) in self
                        .workspace_repos
                        .iter()
                        .enumerate()
                        .take(end)
                        .skip(start)
                    {
                        let is_selected = i == self.workspace_repo_selected_index;
                        let prefix = if is_selected { "  > " } else { "    " };
                        let style = if is_selected {
                            Style::default().fg(theme.accent).bold()
                        } else {
                            Style::default().fg(theme.text)
                        };
                        lines.push(Line::from(Span::styled(
                            format!("{}{}", prefix, entry),
                            style,
                        )));
                    }
                }
            }

            frame.render_widget(Paragraph::new(lines), area);
            if let Some((row, prefix, input)) = cursor_row {
                Self::set_input_cursor_on_row(frame, area, row, prefix, input);
            }
        }
    }

    fn render_inherited_field(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let label_style = Style::default().fg(theme.dimmed);
        let mut lines: Vec<Line> = Vec::new();

        lines.push(Line::from(Span::styled("Inherited Settings:", label_style)));

        if self.inherited_settings.is_empty() {
            lines.push(Line::from(Span::styled(
                "    (all defaults)",
                Style::default().fg(theme.dimmed),
            )));
        } else {
            for (label, value) in &self.inherited_settings {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!("    {}: ", label),
                        Style::default().fg(theme.dimmed),
                    ),
                    Span::styled(value.as_str(), Style::default().fg(theme.accent)),
                ]));
            }
        }

        frame.render_widget(Paragraph::new(lines), area);
    }

    fn render_help_overlay(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let has_tool_selection = self.active_tools().len() > 1;
        let has_sandbox = !self.remote_ssh && self.docker_available;
        let show_sandbox_options_help = has_sandbox && self.sandbox_enabled;
        let has_yolo = !self.selected_tool_is_shell() && !self.selected_tool_always_yolo();

        let dialog_width: u16 = HELP_DIALOG_WIDTH;
        let has_profile_selection = self.has_profile_selection();
        let shown_entries: Vec<&super::FieldHelp> = FIELD_HELP
            .iter()
            .filter(|help| match help.name {
                "Mode" | "Title" | "Group" => true,
                "Profile" => has_profile_selection,
                "Tool" => has_tool_selection,
                "YOLO Mode" => has_yolo,
                "Host" | "Remote Path" | "Remote tmux" => self.remote_ssh,
                "Scratch" | "Path" | "Worktree" => !self.remote_ssh,
                "Structured" => !self.remote_ssh && self.structured_capable,
                "Sandbox" => has_sandbox,
                "Image" | "Environment" => show_sandbox_options_help,
                _ => true,
            })
            .collect();

        let dialog_height: u16 = ((shown_entries.len() as u16) * 3 + 4).min(area.height);

        let dialog_area = crate::tui::dialogs::centered_rect(area, dialog_width, dialog_height);

        frame.render_widget(Clear, dialog_area);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.border))
            .title(" New Session Help ")
            .title_style(Style::default().fg(theme.title).bold());

        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        let mut lines: Vec<Line> = Vec::new();

        for help in shown_entries {
            lines.push(Line::from(Span::styled(
                help.name,
                Style::default().fg(theme.accent).bold(),
            )));
            lines.push(Line::from(Span::styled(
                format!("  {}", help.description),
                Style::default().fg(theme.text),
            )));
            lines.push(Line::from(""));
        }

        lines.push(Line::from(vec![
            Span::styled("Press ", Style::default().fg(theme.dimmed)),
            Span::styled("?", Style::default().fg(theme.hint)),
            Span::styled(" or ", Style::default().fg(theme.dimmed)),
            Span::styled("Esc", Style::default().fg(theme.hint)),
            Span::styled(" to close", Style::default().fg(theme.dimmed)),
        ]));

        frame.render_widget(Paragraph::new(lines), inner);
    }

    fn render_loading(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let needs_extra_line = self.sandbox_enabled;
        let show_hook_output = self.has_hooks;
        let max_output_lines: usize = 6;

        let dialog_width: u16 = if show_hook_output {
            70
        } else if needs_extra_line {
            55
        } else {
            50
        };
        let dialog_height: u16 = if show_hook_output {
            (6 + max_output_lines as u16).min(area.height)
        } else if needs_extra_line {
            9
        } else {
            7
        };

        let dialog_area = crate::tui::dialogs::centered_rect(area, dialog_width, dialog_height);

        frame.render_widget(Clear, dialog_area);

        let title = if show_hook_output {
            " Running Hooks "
        } else {
            " Creating Session "
        };

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .title(title)
            .title_style(Style::default().fg(theme.title).bold());

        let inner = block.inner(dialog_area);
        frame.render_widget(block, dialog_area);

        let spinner = spinners::orbit()
            .set_interval(std::time::Duration::from_millis(400))
            .current_frame();

        if show_hook_output {
            let mut lines = vec![];

            let status_text = if let Some(ref cmd) = self.current_hook {
                let max_cmd_len = (dialog_width as usize).saturating_sub(12);
                truncate_to_width(cmd, max_cmd_len)
            } else {
                "Preparing...".to_string()
            };

            lines.push(Line::from(vec![
                Span::styled(
                    format!(" {} ", spinner),
                    Style::default().fg(theme.accent).bold(),
                ),
                Span::styled(status_text, Style::default().fg(theme.text)),
            ]));

            let output_start = self.hook_output.len().saturating_sub(max_output_lines);
            let visible_lines = &self.hook_output[output_start..];
            let inner_width = (dialog_width as usize).saturating_sub(6);

            for line in visible_lines {
                let truncated = truncate_to_width(line, inner_width);
                lines.push(Line::from(Span::styled(
                    format!("  {}", truncated),
                    Style::default().fg(theme.dimmed),
                )));
            }

            let used = 1 + visible_lines.len();
            let available = dialog_height.saturating_sub(4) as usize;
            for _ in used..available {
                lines.push(Line::from(""));
            }

            lines.push(Line::from(vec![
                Span::styled(" Press ", Style::default().fg(theme.dimmed)),
                Span::styled("Esc", Style::default().fg(theme.hint)),
                Span::styled(" to cancel", Style::default().fg(theme.dimmed)),
            ]));

            frame.render_widget(Paragraph::new(lines), inner);
        } else {
            let loading_text = if self.sandbox_enabled {
                "Setting up sandbox..."
            } else {
                "Creating session..."
            };

            let mut lines = vec![
                Line::from(""),
                Line::from(vec![
                    Span::styled(
                        format!("  {} ", spinner),
                        Style::default().fg(theme.accent).bold(),
                    ),
                    Span::styled(loading_text, Style::default().fg(theme.text)),
                ]),
            ];

            if needs_extra_line {
                lines.push(Line::from(Span::styled(
                    "    (first time may take a few minutes)",
                    Style::default().fg(theme.dimmed),
                )));
            }

            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                Span::styled("  Press ", Style::default().fg(theme.dimmed)),
                Span::styled("Esc", Style::default().fg(theme.hint)),
                Span::styled(" to cancel", Style::default().fg(theme.dimmed)),
            ]));

            frame.render_widget(Paragraph::new(lines), inner);
        }
    }
}
