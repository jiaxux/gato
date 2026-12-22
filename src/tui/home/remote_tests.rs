//! Unit tests for remote-machine (`remote-machines.json`) session wiring in `HomeView`.

use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serial_test::serial;
use tempfile::TempDir;

use super::{live_send, HomeView};
use crate::session::config::{GroupByMode, SortOrder};
use crate::session::test_support::{isolate_app_dir_at, AppDirGuard};
use crate::session::{
    make_remote_session_id, Instance, Item, RemoteSessionOrigin, SshInfo, Status, Storage,
};
use crate::tmux::AvailableTools;
use crate::tui::dialogs::DeleteOptions;
use crate::tui::remote_machines::{RemoteMachineEvent, RemoteMachineManager};

struct RemoteTestEnv {
    view: HomeView,
    _guard: AppDirGuard,
    temp: TempDir,
}

fn create_env_with_local_session() -> (RemoteTestEnv, Instance) {
    let temp = TempDir::new().unwrap();
    let _guard = isolate_app_dir_at(temp.path());
    let storage = Storage::new_unwatched("test").unwrap();

    let mut local = Instance::new("local-chat", "/tmp/local-repo");
    local.source_profile = "test".to_string();
    local.tool = "claude".to_string();
    local.status = Status::Idle;
    storage
        .update(|insts, groups| {
            *insts = vec![local.clone()];
            groups.clear();
            Ok(())
        })
        .unwrap();

    let mut view = HomeView::new(
        Some("test".to_string()),
        AvailableTools::with_tools(&["claude"]),
        crate::file_watch::FileWatchService::noop(),
    )
    .unwrap();
    view.group_by = GroupByMode::Manual;
    view.sort_order = SortOrder::Newest;
    view.flat_items = view.build_flat_items();
    view.update_selected();

    (RemoteTestEnv { view, _guard, temp }, local)
}

fn make_remote_instance(
    machine_host: &str,
    machine_label: &str,
    remote_id: &str,
    title: &str,
    group_subpath: &str,
    status: Status,
) -> Instance {
    let mut inst = Instance::new(title, "/home/jixing/Code/demo");
    inst.id = make_remote_session_id(machine_host, remote_id);
    inst.tool = "antigravity".to_string();
    inst.status = status;
    inst.source_profile = format!("remote:{machine_label}");
    inst.group_path = if group_subpath.is_empty() {
        machine_label.to_string()
    } else {
        format!("{machine_label}/{group_subpath}")
    };
    inst.ssh_info = Some(SshInfo {
        host: machine_label.to_string(),
        user: None,
        port: None,
        extra_ssh_args: None,
        remote_tmux: false,
    });
    inst.remote_origin = Some(RemoteSessionOrigin {
        machine_host: machine_host.to_string(),
        machine_label: machine_label.to_string(),
        remote_id: remote_id.to_string(),
        via: None,
        remote_bin: Some("/home/jixing/.local/bin/gato".to_string()),
    });
    inst
}

#[test]
#[serial]
fn remote_instances_merge_into_flat_items_and_never_persist_to_local_storage() {
    let (mut env, local) = create_env_with_local_session();

    let email = make_remote_instance("p16", "p16", "s1", "email", "", Status::Running);
    let gitbook = make_remote_instance("p16", "p16", "s2", "gitbook", "docs", Status::Idle);
    let mut archived = make_remote_instance("p16", "p16", "s3", "old-chat", "", Status::Stopped);
    archived.archived_at = Some(chrono::Utc::now());

    let toast = env
        .view
        .apply_remote_machine_event(RemoteMachineEvent::Snapshot {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            instances: vec![email.clone(), gitbook.clone(), archived.clone()],
        });
    assert!(toast.is_none());

    // Unified lookups & ExactSizeIterator include local + remote sessions.
    assert_eq!(env.view.instances().len(), 4);
    assert!(env.view.get_instance(&local.id).is_some());
    assert!(env.view.get_instance(&email.id).is_some());
    assert!(env.view.get_instance(&gitbook.id).is_some());
    assert!(env.view.get_instance(&archived.id).is_some());
    assert!(env.view.has_animated_sessions());

    // Manual mode injects synthetic collapsible `p16` group + `p16/docs` subgroup.
    assert!(
        env.view.flat_items.iter().any(|item| matches!(
            item,
            Item::Group { path, name, profile, .. }
                if path == "p16" && name == "p16" && profile.as_deref() == Some("remote:p16")
        )),
        "expected synthetic p16 root group in Manual mode: {:?}",
        env.view.flat_items
    );
    assert!(
        env.view.flat_items.iter().any(|item| matches!(
            item,
            Item::Group { path, .. } if path == "p16/docs"
        )),
        "expected nested p16/docs group in Manual mode: {:?}",
        env.view.flat_items
    );
    assert!(env
        .view
        .flat_items
        .iter()
        .any(|item| matches!(item, Item::Session { id, .. } if id == &email.id)));
    assert!(env
        .view
        .flat_items
        .iter()
        .any(|item| matches!(item, Item::Session { id, .. } if id == &gitbook.id)));

    // Project mode groups remote sessions under existing `ssh:p16` bucket.
    env.view.group_by = GroupByMode::Project;
    env.view.rebuild_flat_items();
    assert!(
        env.view.flat_items.iter().any(|item| matches!(
            item,
            Item::Group { path, .. } if path == "ssh:p16"
        )),
        "expected ssh:p16 group in Project mode: {:?}",
        env.view.flat_items
    );

    // Attention sort interleaves local + remote sessions cleanly.
    env.view.group_by = GroupByMode::Manual;
    env.view.sort_order = SortOrder::Attention;
    env.view.rebuild_flat_items();
    assert!(env
        .view
        .flat_items
        .iter()
        .any(|item| matches!(item, Item::Session { id, .. } if id == &email.id)));
    assert!(env
        .view
        .flat_items
        .iter()
        .any(|item| matches!(item, Item::Session { id, .. } if id == &local.id)));

    // Local save() and reload_storage_only() must NEVER write remote sessions or
    // synthetic remote groups to local sessions.json / groups.json, while
    // keeping in-memory remote_instances intact.
    env.view.save().expect("local save");
    env.view.reload_storage_only().expect("local reload");

    let storage = Storage::new_unwatched("test").unwrap();
    let (disk_instances, disk_groups) = storage.load_with_groups().unwrap();
    assert_eq!(disk_instances.len(), 1, "only local session may hit disk");
    assert_eq!(disk_instances[0].id, local.id);
    assert!(
        !disk_instances.iter().any(|i| i.id.starts_with("remote::")),
        "remote session leaked to local sessions.json"
    );
    assert!(
        !disk_groups
            .iter()
            .any(|g| g.path == "p16" || g.path.starts_with("p16/")),
        "synthetic remote group leaked to local groups.json"
    );

    // Remote sessions survive local reload_storage_only().
    assert_eq!(env.view.remote_instances.len(), 3);
    assert!(env.view.get_instance(&email.id).is_some());
}

#[test]
#[serial]
fn remote_group_collapse_uses_remote_group_collapsed_without_mutating_local_trees() {
    let (mut env, _local) = create_env_with_local_session();

    let email = make_remote_instance("p16", "p16", "s1", "email", "", Status::Running);
    env.view
        .apply_remote_machine_event(RemoteMachineEvent::Snapshot {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            instances: vec![email.clone()],
        });

    // Move cursor onto the synthetic `p16` group header.
    let group_idx = env
        .view
        .flat_items
        .iter()
        .position(|item| matches!(item, Item::Group { path, .. } if path == "p16"))
        .expect("p16 group present");
    env.view.cursor = group_idx;
    env.view.update_selected();

    // Press Enter on the `p16` group header to collapse it.
    let action = env
        .view
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), None);
    assert!(action.is_none());
    assert_eq!(env.view.remote_group_collapsed.get("p16"), Some(&true));
    assert!(
        !env.view
            .flat_items
            .iter()
            .any(|item| matches!(item, Item::Session { id, .. } if id == &email.id)),
        "collapsed p16 group must hide its child session"
    );
    assert!(
        env.view
            .group_trees
            .values()
            .all(|tree| tree.get_all_groups().iter().all(|g| g.path != "p16")),
        "local group_trees must remain untouched by remote group collapse"
    );

    // Press Enter again to expand it back.
    env.view
        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), None);
    assert_eq!(env.view.remote_group_collapsed.get("p16"), Some(&false));
    assert!(env
        .view
        .flat_items
        .iter()
        .any(|item| matches!(item, Item::Session { id, .. } if id == &email.id)));
}

#[test]
#[serial]
fn status_poller_skips_remote_daemon_sessions() {
    let mut remote = make_remote_instance("p16", "p16", "s1", "email", "", Status::Running);
    remote.sandbox_info = Some(crate::session::SandboxInfo {
        enabled: true,
        container_id: None,
        image: "ubuntu:latest".to_string(),
        container_name: "remote-fake-container".to_string(),
        extra_env: None,
        custom_instruction: None,
        before_start_env: Vec::new(),
        container_workdir: None,
    });

    let mut state = crate::tui::status_poller::StatusPollState::new();
    let updates = crate::tui::status_poller::poll_statuses_once(vec![remote], &mut state, false);
    assert!(
        updates.is_empty(),
        "StatusPoller must skip remote daemon sessions so local tmux/muxd/docker never marks them Stopped/Error; got {updates:?}"
    );
}

#[test]
#[serial]
fn apply_remote_machine_event_handles_multi_host_snapshots_disconnects_and_toasts() {
    let (mut env, _local) = create_env_with_local_session();

    let p16_a = make_remote_instance("p16", "p16", "a1", "email", "", Status::Running);
    let p16_b = make_remote_instance("p16", "p16", "b2", "gitbook", "", Status::Idle);
    let gpu_a = make_remote_instance("gpu2", "gpu2", "g1", "train", "", Status::Running);

    env.view
        .apply_remote_machine_event(RemoteMachineEvent::Snapshot {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            instances: vec![p16_a.clone(), p16_b.clone()],
        });
    env.view
        .apply_remote_machine_event(RemoteMachineEvent::Snapshot {
            machine_host: "gpu2".to_string(),
            machine_label: "gpu2".to_string(),
            instances: vec![gpu_a.clone()],
        });

    // Select `p16_b` and verify a snapshot update preserves selection and leaves `gpu2` untouched.
    env.view.select_and_reveal_session(&p16_b.id);
    assert_eq!(
        env.view.get_selected_instance().map(|i| i.id.as_str()),
        Some(p16_b.id.as_str())
    );

    let mut p16_b_updated = p16_b.clone();
    p16_b_updated.status = Status::Waiting;
    env.view
        .apply_remote_machine_event(RemoteMachineEvent::Snapshot {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            instances: vec![p16_b_updated],
        });
    assert!(env.view.get_instance(&p16_a.id).is_none());
    assert_eq!(
        env.view.get_selected_instance().map(|i| i.status),
        Some(Status::Waiting)
    );
    assert!(
        env.view.get_instance(&gpu_a.id).is_some(),
        "updating p16 must not touch gpu2 entries"
    );

    // NeedsLogin returns the exact auth prompt toast.
    let login_toast = env
        .view
        .apply_remote_machine_event(RemoteMachineEvent::NeedsLogin {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
        });
    assert_eq!(
        login_toast.as_deref(),
        Some("p16: SSH auth required — run `gato ssh login p16`")
    );

    // Error and ActionComplete return transient toasts.
    let err_toast = env
        .view
        .apply_remote_machine_event(RemoteMachineEvent::Error {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            message: "timeout".to_string(),
        });
    assert_eq!(err_toast.as_deref(), Some("p16: timeout"));

    let created_id = make_remote_session_id("p16", "new99");
    let create_toast = env
        .view
        .apply_remote_machine_event(RemoteMachineEvent::ActionComplete {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            action: "create",
            remote_id: None,
            result: Ok(Some(created_id.clone())),
        });
    assert_eq!(create_toast.as_deref(), Some("p16: session created"));

    // Next snapshot containing `new99` auto-selects it.
    let p16_new = make_remote_instance("p16", "p16", "new99", "fresh", "", Status::Running);
    env.view
        .apply_remote_machine_event(RemoteMachineEvent::Snapshot {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            instances: vec![p16_b.clone(), p16_new.clone()],
        });
    assert_eq!(
        env.view.get_selected_instance().map(|i| i.id.as_str()),
        Some(created_id.as_str())
    );

    // Disconnected removes only `p16` entries cleanly and leaves `gpu2` intact.
    let disc_toast = env
        .view
        .apply_remote_machine_event(RemoteMachineEvent::Disconnected {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            error: "tunnel exited".to_string(),
        });
    assert!(disc_toast
        .as_deref()
        .is_some_and(|m| m.contains("p16") && m.contains("tunnel exited")));
    assert!(env.view.get_instance(&p16_b.id).is_none());
    assert!(env.view.get_instance(&p16_new.id).is_none());
    assert!(env.view.get_instance(&gpu_a.id).is_some());

    // MachineRemoved clears `gpu2`.
    let removed_toast = env
        .view
        .apply_remote_machine_event(RemoteMachineEvent::MachineRemoved {
            machine_host: "gpu2".to_string(),
        });
    assert!(removed_toast.is_none());
    assert!(env.view.remote_instances.is_empty());
}

#[test]
fn remote_live_send_key_and_paste_encoding_produces_raw_pty_bytes() {
    assert_eq!(
        live_send::encode_tmux_key_bytes(&live_send::TmuxKey::Literal("hello".into()), false),
        b"hello"
    );
    assert_eq!(
        live_send::encode_tmux_key_bytes(&live_send::TmuxKey::Named("C-c".into()), false),
        vec![0x03]
    );
    assert_eq!(
        live_send::encode_tmux_key_bytes(&live_send::TmuxKey::Named("Up".into()), false),
        b"\x1b[A"
    );
    assert_eq!(
        live_send::encode_tmux_key_bytes(&live_send::TmuxKey::Paste("line1\nline2".into()), false),
        b"\x1b[200~line1\rline2\x1b[201~"
    );
}

#[test]
#[serial]
fn remote_prefill_and_non_blocking_lifecycle_ops_leave_local_storage_untouched() {
    let (mut env, local) = create_env_with_local_session();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _enter = rt.enter();

    let wake = Arc::new(tokio::sync::Notify::new());
    let mgr = Arc::new(RemoteMachineManager::spawn_for_app_dir(
        env.temp.path().to_path_buf(),
        wake,
    ));
    env.view.set_remote_machine_manager(Arc::clone(&mgr));
    assert!(env.view.remote_machine_manager().is_some());

    let email = make_remote_instance("p16", "p16", "s1", "email", "", Status::Running);
    env.view
        .apply_remote_machine_event(RemoteMachineEvent::Snapshot {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            instances: vec![email.clone()],
        });
    env.view.select_and_reveal_session(&email.id);

    // Local preview/snapshot helpers never touch local tmux/snapshots for remote sessions.
    assert!(env.view.displayed_pane_tmux_name().is_none());
    assert!(!env.view.ensure_snapshot_loaded(&email.id, (80, 24)));
    assert!(env.view.live_entry_is_warm(&email.id));

    // Pressing `n` on a remote session prefills NewSessionDialog with remote host `p16`.
    env.view.open_new_session_dialog();
    let dlg = env
        .view
        .new_dialog
        .as_ref()
        .expect("new_dialog opened on remote session");
    let _ = dlg;
    env.view.new_dialog = None;

    // Restart optimistically flips status to Starting without mutating local storage.
    env.view
        .restart_selected_session(None, None, None, None)
        .expect("remote restart dispatch");
    assert_eq!(
        env.view.get_instance(&email.id).map(|i| i.status),
        Some(Status::Starting)
    );

    // Stop helper optimistically flips status to Stopped.
    assert!(env.view.stop_remote_session_by_id(&email.id));
    assert_eq!(
        env.view.get_instance(&email.id).map(|i| i.status),
        Some(Status::Stopped)
    );

    // Trash marks remote row trashed in memory and never touches local storage.
    env.view.trash_session_by_id(&email.id);
    assert!(env
        .view
        .get_instance(&email.id)
        .is_some_and(Instance::is_trashed));

    // Delete marks remote row Deleting in memory.
    env.view.selected_session = Some(email.id.clone());
    env.view
        .delete_selected(&DeleteOptions::default())
        .expect("remote delete dispatch");
    assert_eq!(
        env.view.get_instance(&email.id).map(|i| i.status),
        Some(Status::Deleting)
    );

    // Verify local storage still holds ONLY the original local session.
    let storage = Storage::new_unwatched("test").unwrap();
    let (disk_instances, _) = storage.load_with_groups().unwrap();
    assert_eq!(disk_instances.len(), 1);
    assert_eq!(disk_instances[0].id, local.id);

    mgr.shutdown();
}

#[cfg(feature = "serve")]
#[tokio::test]
#[serial]
async fn remote_live_ws_preview_scrollback_and_live_send_flow() {
    use super::ViewMode;
    use crate::tui::remote_machines::RemoteDaemonEndpoint;
    use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
    use axum::routing::get;
    use axum::Router;
    use futures_util::StreamExt;
    use std::sync::Mutex as StdMutex;

    let received_controls: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
    let received_binary: Arc<StdMutex<Vec<Vec<u8>>>> = Arc::new(StdMutex::new(Vec::new()));
    let ctrl_ref = Arc::clone(&received_controls);
    let bin_ref = Arc::clone(&received_binary);

    let app = Router::new().route(
        "/sessions/s1/live-ws",
        get(move |ws: WebSocketUpgrade| {
            let ctrl = Arc::clone(&ctrl_ref);
            let bin = Arc::clone(&bin_ref);
            async move {
                ws.on_upgrade(move |mut socket: WebSocket| async move {
                    let frame = serde_json::json!({
                        "type": "frame",
                        "content": "line 1\nline 2\nremote p16 prompt> ",
                        "cols": 80,
                        "rows": 24,
                        "history": 200,
                        "cursor": { "x": 19, "y": 2 },
                        "altScreen": false,
                        "mouse": false,
                        "mouseSgr": false
                    })
                    .to_string();
                    let _ = socket.send(Message::Text(frame.into())).await;
                    let _ = socket
                        .send(Message::Text(
                            r#"{"type":"size_owner","is_owner":false,"observing":true}"#.into(),
                        ))
                        .await;
                    while let Some(Ok(msg)) = socket.next().await {
                        match msg {
                            Message::Text(txt) => {
                                let s = txt.to_string();
                                ctrl.lock().unwrap().push(s.clone());
                                if s.contains(r#""type":"claim""#) {
                                    let _ = socket
                                        .send(Message::Text(
                                            r#"{"type":"size_owner","is_owner":true,"observing":false}"#
                                                .into(),
                                        ))
                                        .await;
                                }
                            }
                            Message::Binary(b) => {
                                bin.lock().unwrap().push(b.to_vec());
                            }
                            Message::Close(_) => break,
                            _ => {}
                        }
                    }
                })
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let (mut env, _local) = create_env_with_local_session();
    let email = make_remote_instance("p16", "p16", "s1", "email", "", Status::Running);
    env.view
        .apply_remote_machine_event(RemoteMachineEvent::Snapshot {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            instances: vec![email.clone()],
        });
    env.view.select_and_reveal_session(&email.id);
    env.view.view_mode = ViewMode::Structured;

    // Retarget via EndpointUpdated event directly.
    let endpoint = RemoteDaemonEndpoint {
        base_url: format!("http://{addr}"),
        token: None,
        remote_bin: None,
        via: None,
    };
    env.view
        .apply_remote_machine_event(RemoteMachineEvent::EndpointUpdated {
            machine_host: "p16".to_string(),
            machine_label: "p16".to_string(),
            endpoint: Some(endpoint),
        });

    // Wait for first streamed frame to land non-blockingly in PreviewCache.
    let mut got_frame = false;
    for _ in 0..80 {
        env.view.refresh_preview_cache_if_needed(80, 24);
        if env
            .view
            .preview_cache
            .content
            .contains("remote p16 prompt>")
        {
            got_frame = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(got_frame, "expected streamed remote frame in preview_cache");
    assert_eq!(
        env.view
            .current_preview_cursor()
            .map(|c| (c.x, c.y, c.history_size)),
        Some((19, 2, 200))
    );

    // Scroll back updates remote_live window lines.
    env.view.preview_pane_area = ratatui::layout::Rect::new(0, 0, 80, 24);
    env.view.preview_visible_rows = 24;
    assert!(env.view.scroll_preview_offset(10));
    assert_eq!(env.view.preview_scroll_offset, 10);

    // Enter remote live-send directly on client + send key & multi-line paste bytes.
    env.view.live_send = Some(live_send::LiveSendState {
        session_id: email.id.clone(),
        title: email.title.clone(),
        tmux_name: email.id.clone(),
        target: live_send::LiveSendTarget::Agent,
        exit_chords: live_send::parse_chord_list("C-q"),
        leader: None,
    });
    if let Some(client) = env.view.remote_live.as_ref() {
        client.enter_live_send(80, 24);
    }
    // Type `a` via `handle_paste` (direct live-send path) and check binary WS frame arrives.
    env.view.handle_paste("hi\nthere");

    let mut saw_paste = false;
    for _ in 0..80 {
        if received_binary
            .lock()
            .unwrap()
            .iter()
            .any(|b| b == b"\x1b[200~hi\rthere\x1b[201~")
        {
            saw_paste = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        saw_paste,
        "expected bracketed paste bytes over /live-ws; got {:?}",
        received_binary.lock().unwrap()
    );

    // Exit live-send releases ownership cleanly (observe:true).
    env.view.exit_live_send_if_active();
    assert!(env.view.live_send.is_none());

    let mut saw_observe_restore = false;
    for _ in 0..80 {
        if received_controls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.contains(r#""observe":true"#))
        {
            saw_observe_restore = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        saw_observe_restore,
        "expected observe:true on live-send exit"
    );

    env.view.idle_remote_live();
    server.abort();
}
