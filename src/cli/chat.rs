//! `gato chat` subcommands for convenient agent-to-agent (and human-to-agent)
//! messaging, peer discovery, synchronous Q&A, replies, broadcasts, and live
//! conversation history.

use std::io::{self, Read as _, Write as _};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use chrono::Local;
use clap::{Args, Subcommand};
use serde_json::json;

use crate::session::chat::{
    self, ActorSource, ChatActor, ChatKind, ChatMessage, DeliveryMode, MessageQuery, ReplyTarget,
    WaitFilter, DEFAULT_ASK_TIMEOUT_SECS, MAX_BODY_BYTES,
};

#[derive(Subcommand, Debug)]
pub enum ChatCommands {
    /// List sibling sessions with tool, status, unread count, path, and (you) marker.
    #[command(aliases = ["who", "ls"])]
    Peers(PeersArgs),

    /// Send a fire-and-forget attributed message to a peer session.
    #[command(aliases = ["say", "to"])]
    Send(ChatSendArgs),

    /// Ask a peer a question and wait for its reply (prints the reply to stdout).
    Ask(ChatAskArgs),

    /// Reply to a message `#seq`, a peer, or (with 1 arg) the latest incoming message.
    #[command(alias = "r")]
    Reply(ChatReplyArgs),

    /// Broadcast a message to all live sibling sessions (never revives stopped sessions).
    #[command(alias = "all")]
    Broadcast(ChatBroadcastArgs),

    /// Show incoming messages addressed to you (marks read unless `--peek`).
    #[command(alias = "in")]
    Inbox(ChatInboxArgs),

    /// Show chat history with a peer or across the whole profile.
    #[command(aliases = ["log", "h"])]
    History(ChatHistoryArgs),

    /// Wait for an incoming message or a reply to a specific `#seq` / peer.
    Wait(ChatWaitArgs),
}

#[derive(Args, Debug)]
pub struct PeersArgs {
    /// Include archived / inactive sessions (trashed sessions are always hidden).
    #[arg(long)]
    pub all: bool,

    /// Act as this session (or `human`) instead of auto-detecting your session.
    #[arg(long, value_name = "SESSION")]
    pub from: Option<String>,

    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ChatSendArgs {
    /// Target peer (session title, prefix, substring, ID, or path; optional leading `@`).
    pub peer: String,

    /// Message text. Pass `-` to read from stdin.
    pub message: String,

    /// Send as this session (or `human`) instead of auto-detecting your session.
    #[arg(long, value_name = "SESSION")]
    pub from: Option<String>,

    /// Store in the peer's inbox only without injecting into its pane/ACP worker.
    #[arg(long = "no-deliver")]
    pub no_deliver: bool,

    /// Fail if the target tmux session is stopped instead of auto-reviving it.
    #[arg(long = "no-revive")]
    pub no_revive: bool,

    /// Allow sending a message to your own session.
    #[arg(long = "allow-self")]
    pub allow_self: bool,

    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ChatAskArgs {
    /// Target peer (session title, prefix, substring, ID, or path; optional leading `@`).
    pub peer: String,

    /// Question text. Pass `-` to read from stdin.
    pub question: String,

    /// Ask as this session (or `human`) instead of auto-detecting your session.
    #[arg(long, value_name = "SESSION")]
    pub from: Option<String>,

    /// Seconds to wait for the reply before timing out.
    #[arg(long, default_value_t = DEFAULT_ASK_TIMEOUT_SECS)]
    pub timeout: u64,

    /// Send the question and return immediately without blocking for a reply.
    #[arg(long = "no-wait")]
    pub no_wait: bool,

    /// Fail if the target tmux session is stopped instead of auto-reviving it.
    #[arg(long = "no-revive")]
    pub no_revive: bool,

    /// Allow asking your own session.
    #[arg(long = "allow-self")]
    pub allow_self: bool,

    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ChatReplyArgs {
    /// Target `#seq` or peer name (when 2 positional args are given), OR the
    /// reply text itself (when 1 positional arg is given, replying to the
    /// latest incoming message). Pass `-` to read the reply from stdin.
    pub first: String,

    /// Reply text when a target is supplied as the first argument (`-` reads stdin).
    pub second: Option<String>,

    /// Reply as this session (or `human`) instead of auto-detecting your session.
    #[arg(long, value_name = "SESSION")]
    pub from: Option<String>,

    /// Force delivery to the peer's pane/ACP even if an active waiter is detected.
    #[arg(long, conflicts_with = "no_deliver")]
    pub notify: bool,

    /// Store in inbox only without injecting into the peer's pane/ACP worker.
    #[arg(long = "no-deliver", conflicts_with = "notify")]
    pub no_deliver: bool,

    /// Fail if the target tmux session is stopped instead of auto-reviving it.
    #[arg(long = "no-revive")]
    pub no_revive: bool,

    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ChatBroadcastArgs {
    /// Message text. Pass `-` to read from stdin.
    pub message: String,

    /// Broadcast as this session (or `human`) instead of auto-detecting your session.
    #[arg(long, value_name = "SESSION")]
    pub from: Option<String>,

    /// Limit broadcast to sessions in this group.
    #[arg(long)]
    pub group: Option<String>,

    /// Limit broadcast to sessions running this agent tool (e.g. `claude`, `codex`).
    #[arg(long)]
    pub tool: Option<String>,

    /// Store in inbox only without injecting into live panes/ACP workers.
    #[arg(long = "no-deliver")]
    pub no_deliver: bool,

    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ChatInboxArgs {
    /// Do not mark returned messages as read.
    #[arg(long)]
    pub peek: bool,

    /// Include already-read incoming messages.
    #[arg(long)]
    pub all: bool,

    /// Inspect another peer's inbox instead of the current session's.
    #[arg(long = "for", alias = "from", value_name = "PEER")]
    pub for_peer: Option<String>,

    /// Maximum number of messages to show.
    #[arg(long)]
    pub limit: Option<usize>,

    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ChatHistoryArgs {
    /// Optional peer to filter conversation with (omit for whole-profile feed).
    pub peer: Option<String>,

    /// Scope 1-on-1 history as this session (or `human`) instead of auto-detecting.
    #[arg(long, value_name = "SESSION")]
    pub from: Option<String>,

    /// Maximum number of recent messages to display (defaults to 30 when `--since` is omitted).
    #[arg(long)]
    pub limit: Option<usize>,

    /// Show only messages with `seq > since`.
    #[arg(long)]
    pub since: Option<u64>,

    /// Stream new messages live until Ctrl+C.
    #[arg(short = 'f', long)]
    pub follow: bool,

    /// Output machine-readable JSON (one JSON object per line under `--follow`).
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug)]
pub struct ChatWaitArgs {
    /// Optional `#seq` or peer name to wait on (omit to wait for any incoming message).
    pub target: Option<String>,

    /// Wait as this session (or `human`) instead of auto-detecting your session.
    #[arg(long, value_name = "SESSION")]
    pub from: Option<String>,

    /// Maximum seconds to wait before timing out.
    #[arg(long, default_value_t = DEFAULT_ASK_TIMEOUT_SECS)]
    pub timeout: u64,

    /// Only accept messages with `seq > since`.
    #[arg(long)]
    pub since: Option<u64>,

    /// Output machine-readable JSON.
    #[arg(long)]
    pub json: bool,
}

/// Dispatch `gato chat <subcommand>`.
///
/// `explicit_profile` is `Some` when `-p` / `AGENT_OF_EMPIRES_PROFILE` /
/// `AOE_PROFILE` was supplied; when `None`, [`chat::resolve_chat_profile`]
/// auto-discovers the owning profile from `$AOE_INSTANCE_ID` / `$TMUX_PANE`
/// before falling back to the configured default profile.
#[tracing::instrument(target = "cli.chat", skip_all)]
pub async fn run(explicit_profile: Option<&str>, command: ChatCommands) -> Result<()> {
    let profile = chat::resolve_chat_profile(explicit_profile)?;
    match command {
        ChatCommands::Peers(args) => run_peers(&profile, args),
        ChatCommands::Send(args) => run_send(&profile, args).await,
        ChatCommands::Ask(args) => run_ask(&profile, args).await,
        ChatCommands::Reply(args) => run_reply(&profile, args).await,
        ChatCommands::Broadcast(args) => run_broadcast(&profile, args).await,
        ChatCommands::Inbox(args) => run_inbox(&profile, args),
        ChatCommands::History(args) => run_history(&profile, args).await,
        ChatCommands::Wait(args) => run_wait(&profile, args).await,
    }
}

fn run_peers(profile: &str, args: PeersArgs) -> Result<()> {
    let (resolved, actor, peers) =
        chat::list_peers_with_actor_override(profile, args.all, args.from.as_deref())?;
    if args.json {
        super::output::print_json(&json!({
            "profile": resolved,
            "self": actor,
            "peers": peers,
        }))?;
        return Ok(());
    }

    if peers.is_empty() {
        println!("No active sessions in profile '{}'.", resolved);
        return Ok(());
    }

    println!(
        "{:<24} {:<12} {:<9} {:<6} {:<30} ID",
        "TITLE", "TOOL", "STATUS", "UNREAD", "PATH"
    );
    println!("{}", "-".repeat(24 + 12 + 9 + 6 + 30 + 12 + 5));
    for peer in &peers {
        let title_display = if peer.is_self {
            format!("{} (you)", peer.title)
        } else {
            peer.title.clone()
        };
        let unread_str = if peer.unread > 0 {
            peer.unread.to_string()
        } else {
            "-".to_string()
        };
        println!(
            "{:<24} {:<12} {:<9} {:<6} {:<30} {}",
            super::truncate(&title_display, 24),
            super::truncate(&peer.tool, 12),
            super::truncate(&peer.status, 9),
            unread_str,
            super::truncate(&shorten_path(&peer.path), 30),
            super::truncate_id(&peer.id, 8),
        );
    }
    Ok(())
}

fn resolve_outbound_actor_and_target<'a>(
    instances: &'a [crate::session::Instance],
    peer_ident: &str,
    actor: ChatActor,
    source: ActorSource,
    allow_self: bool,
) -> Result<(ChatActor, &'a crate::session::Instance)> {
    // If identity came only from the weak `$PWD` fallback (no `--from`,
    // `$AOE_INSTANCE_ID`, or `$TMUX_PANE`) and the caller explicitly addressed
    // that same session (e.g. a human sitting inside `~/Code/afluid` running
    // `gato chat ask afluid "..."`), treat the caller as human rather than
    // rejecting them with the self-messaging guard.
    if source == ActorSource::UniqueActiveCwd && !allow_self {
        if let Ok(candidate) = chat::resolve_peer(peer_ident, instances, None, true) {
            if candidate.id == actor.id {
                return Ok((ChatActor::human("cli"), candidate));
            }
        }
    }
    let self_id = (!actor.is_human).then_some(actor.id.as_str());
    let target = chat::resolve_peer(peer_ident, instances, self_id, allow_self)?;
    Ok((actor, target))
}

async fn run_send(profile: &str, args: ChatSendArgs) -> Result<()> {
    let body = read_message_arg(&args.message)?;
    let instances = chat::load_profile_instances(profile)?;
    let (actor, source) = chat::resolve_actor(&instances, args.from.as_deref())?;
    let (actor, target_ref) =
        resolve_outbound_actor_and_target(&instances, &args.peer, actor, source, args.allow_self)?;
    let target = target_ref.clone();

    let mode = if args.no_deliver {
        DeliveryMode::InboxOnly
    } else {
        DeliveryMode::Deliver {
            revive: !args.no_revive,
        }
    };

    let result = chat::send_direct(
        profile,
        &actor,
        &target,
        &body,
        ChatKind::Message,
        None,
        mode,
    )
    .await?;

    if args.json {
        super::output::print_json(&json!({
            "seq": result.message.seq,
            "message": result.message,
            "delivery": result.delivery,
        }))?;
    } else if args.no_deliver {
        println!(
            "Stored #{} for '{}' (inbox only)",
            result.message.seq, target.title
        );
    } else {
        println!("Sent #{} to '{}'", result.message.seq, target.title);
    }
    Ok(())
}

async fn run_ask(profile: &str, args: ChatAskArgs) -> Result<()> {
    let question = read_message_arg(&args.question)?;
    let instances = chat::load_profile_instances(profile)?;
    let (actor, source) = chat::resolve_actor(&instances, args.from.as_deref())?;
    let (actor, target_ref) =
        resolve_outbound_actor_and_target(&instances, &args.peer, actor, source, args.allow_self)?;
    let target = target_ref.clone();

    let (sent, reply) = chat::ask_peer(
        profile,
        &actor,
        &target,
        &question,
        Duration::from_secs(args.timeout),
        !args.no_revive,
        !args.no_wait,
    )
    .await?;

    if args.no_wait {
        if args.json {
            super::output::print_json(&json!({
                "seq": sent.message.seq,
                "sent": sent,
                "reply": serde_json::Value::Null,
                "timed_out": false,
            }))?;
        } else {
            println!(
                "Sent ask #{} to '{}' (wait with: gato chat wait {})",
                sent.message.seq, target.title, sent.message.seq
            );
        }
        return Ok(());
    }

    match reply {
        Some(reply_msg) => {
            if args.json {
                super::output::print_json(&json!({
                    "seq": sent.message.seq,
                    "sent": sent,
                    "reply": reply_msg,
                    "timed_out": false,
                }))?;
            } else {
                println!("{}", reply_msg.body);
            }
            Ok(())
        }
        None => {
            if args.json {
                super::output::print_json(&json!({
                    "seq": sent.message.seq,
                    "sent": sent,
                    "reply": serde_json::Value::Null,
                    "timed_out": true,
                }))?;
            }
            bail!(
                "Timed out after {}s waiting for reply to #{} from '{}' (check `gato chat inbox` later)",
                args.timeout,
                sent.message.seq,
                target.title
            );
        }
    }
}

async fn run_reply(profile: &str, args: ChatReplyArgs) -> Result<()> {
    let (target, raw_msg) = resolve_reply_args(&args.first, args.second.as_deref());
    let body = read_message_arg(raw_msg)?;
    let instances = chat::load_profile_instances(profile)?;
    let (actor, _) = chat::resolve_actor(&instances, args.from.as_deref())?;

    let mode = if args.no_deliver {
        DeliveryMode::InboxOnly
    } else if args.notify {
        DeliveryMode::Deliver {
            revive: !args.no_revive,
        }
    } else {
        DeliveryMode::DeliverUnlessWaiter {
            revive: !args.no_revive,
        }
    };

    let result = chat::reply_to(profile, &actor, target, &body, mode).await?;

    if args.json {
        super::output::print_json(&json!({
            "seq": result.message.seq,
            "message": result.message,
            "delivery": result.delivery,
        }))?;
    } else if result.delivery.woke_waiter {
        println!(
            "Replied #{} to '{}' (woke waiting peer)",
            result.message.seq, result.message.to_title
        );
    } else if args.no_deliver {
        println!(
            "Stored reply #{} for '{}' (inbox only)",
            result.message.seq, result.message.to_title
        );
    } else if let Some(note) = &result.delivery.note {
        println!(
            "Replied #{} to '{}' ({})",
            result.message.seq, result.message.to_title, note
        );
    } else {
        println!(
            "Replied #{} to '{}'",
            result.message.seq, result.message.to_title
        );
    }
    Ok(())
}

async fn run_broadcast(profile: &str, args: ChatBroadcastArgs) -> Result<()> {
    let body = read_message_arg(&args.message)?;
    let instances = chat::load_profile_instances(profile)?;
    let (actor, _) = chat::resolve_actor(&instances, args.from.as_deref())?;

    let result = chat::broadcast(
        profile,
        &actor,
        &body,
        args.group.as_deref(),
        args.tool.as_deref(),
        !args.no_deliver,
    )
    .await?;

    if args.json {
        super::output::print_json(&json!({
            "seq": result.message.seq,
            "message": result.message,
            "recipients": result.recipients,
        }))?;
    } else if args.no_deliver {
        println!(
            "Stored broadcast #{} to {} ({} peer(s), inbox only)",
            result.message.seq,
            result.message.to_title,
            result.recipients.len()
        );
    } else {
        let delivered = result.recipients.iter().filter(|r| r.delivered).count();
        println!(
            "Broadcast #{} to {} ({}/{} delivered)",
            result.message.seq,
            result.message.to_title,
            delivered,
            result.recipients.len()
        );
        for rec in &result.recipients {
            if !rec.delivered {
                if let Some(err) = &rec.error {
                    eprintln!("  skipped '{}': {}", rec.title, err);
                }
            }
        }
    }
    Ok(())
}

fn run_inbox(profile: &str, args: ChatInboxArgs) -> Result<()> {
    let instances = chat::load_profile_instances(profile)?;
    let (actor, _) = chat::resolve_actor(&instances, args.for_peer.as_deref())?;
    let receiver_group = instances
        .iter()
        .find(|i| i.id == actor.id)
        .and_then(|i| (!i.group_path.is_empty()).then(|| i.group_path.clone()));
    let receiver_id = actor.id;

    let messages = chat::read_inbox(
        profile,
        &receiver_id,
        receiver_group.as_deref(),
        args.all,
        args.limit,
        !args.peek,
    )?;

    if args.json {
        super::output::print_json(&messages)?;
        return Ok(());
    }

    if messages.is_empty() {
        if args.all {
            println!("No messages in inbox.");
        } else {
            println!("No unread messages.");
        }
        return Ok(());
    }

    for msg in &messages {
        println!("{}", format_message_human(msg));
    }
    Ok(())
}

async fn run_history(profile: &str, args: ChatHistoryArgs) -> Result<()> {
    let instances = chat::load_profile_instances(profile)?;
    let (actor, _) = chat::resolve_actor(&instances, args.from.as_deref())?;

    let (actor_id, peer_id, include_broadcasts) = if let Some(peer_ident) = &args.peer {
        let target = chat::resolve_peer(peer_ident, &instances, None, true)?;
        if !actor.is_human && target.id != actor.id {
            (Some(actor.id.clone()), Some(target.id.clone()), false)
        } else {
            (None, Some(target.id.clone()), true)
        }
    } else {
        (None, None, true)
    };

    let initial_query = MessageQuery {
        peer_id: peer_id.clone(),
        actor_id: actor_id.clone(),
        since_seq: args.since,
        limit: effective_history_limit(args.since, args.limit),
        include_broadcasts,
    };

    // Snapshot `chat.jsonl` metadata BEFORE the initial read so any message
    // appended concurrently with `list_messages` triggers an immediate follow
    // tick rather than waiting for a subsequent write.
    let log_path = chat::chat_log_path(profile)?;
    let mut last_sig = chat::chat_log_signature(&log_path);

    let initial = chat::list_messages(profile, &initial_query)?;
    let mut last_seq = initial.last().map(|m| m.seq).or(args.since).unwrap_or(0);

    if !args.follow {
        if args.json {
            super::output::print_json(&initial)?;
        } else if initial.is_empty() {
            println!("No chat messages yet.");
        } else {
            for msg in &initial {
                println!("{}", format_message_human(msg));
            }
        }
        return Ok(());
    }

    for msg in &initial {
        emit_follow_message(msg, args.json)?;
    }

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                return Ok(());
            }
            _ = tokio::time::sleep(Duration::from_millis(150)) => {
                let sig = chat::chat_log_signature(&log_path);
                if sig == last_sig {
                    continue;
                }
                last_sig = sig;
                let query = MessageQuery {
                    peer_id: peer_id.clone(),
                    actor_id: actor_id.clone(),
                    since_seq: Some(last_seq),
                    limit: None,
                    include_broadcasts,
                };
                let newer = chat::list_messages(profile, &query)?;
                for msg in &newer {
                    last_seq = last_seq.max(msg.seq);
                    emit_follow_message(msg, args.json)?;
                }
            }
        }
    }
}

async fn run_wait(profile: &str, args: ChatWaitArgs) -> Result<()> {
    let instances = chat::load_profile_instances(profile)?;
    let (actor, _) = chat::resolve_actor(&instances, args.from.as_deref())?;
    let actor_group = instances
        .iter()
        .find(|i| i.id == actor.id)
        .and_then(|i| (!i.group_path.is_empty()).then_some(i.group_path.as_str()));

    let target = chat::parse_reply_target(args.target.as_deref());
    let (filter, after_seq, mark_read_flag) = match target {
        ReplyTarget::Message(seq) => {
            let parent = chat::get_message(profile, seq)?;
            let peer_id = parent.as_ref().and_then(|m| {
                if m.from_id == actor.id {
                    m.to_id.clone()
                } else {
                    Some(m.from_id.clone())
                }
            });
            let after = args.since.unwrap_or(seq);
            (
                WaitFilter::ReplyTo {
                    seq,
                    peer_id,
                    receiver_id: actor.id.clone(),
                },
                after,
                false,
            )
        }
        ReplyTarget::Peer(peer_ident) => {
            let self_id = (!actor.is_human).then_some(actor.id.as_str());
            let peer = chat::resolve_peer(&peer_ident, &instances, self_id, false)?;
            let after = match args.since {
                Some(s) => s,
                None => compute_peer_wait_after_seq(profile, &actor, &peer.id, actor_group)?,
            };
            (
                WaitFilter::FromPeer {
                    peer_id: peer.id.clone(),
                    receiver_id: actor.id.clone(),
                    receiver_group: actor_group.map(str::to_string),
                },
                after,
                false,
            )
        }
        ReplyTarget::LatestIncoming => {
            let after = match args.since {
                Some(s) => s,
                None => {
                    let unread =
                        chat::read_inbox(profile, &actor.id, actor_group, false, None, false)?;
                    if let Some(first_unread) = unread.first() {
                        first_unread.seq.saturating_sub(1)
                    } else {
                        chat::latest_seq(profile)?
                    }
                }
            };
            (
                WaitFilter::AnyIncoming {
                    receiver_id: actor.id.clone(),
                    receiver_group: actor_group.map(str::to_string),
                },
                after,
                true,
            )
        }
    };

    let found = chat::wait_for_message(
        profile,
        filter,
        after_seq,
        Duration::from_secs(args.timeout),
        mark_read_flag,
    )
    .await?;

    match found {
        Some(msg) => {
            if args.json {
                super::output::print_json(&msg)?;
            } else {
                println!("{}", format_message_human(&msg));
            }
            Ok(())
        }
        None => {
            if args.json {
                super::output::print_json(&json!({ "timed_out": true }))?;
            }
            bail!("Timed out after {}s waiting for chat message", args.timeout);
        }
    }
}

/// Choose the default `after_seq` for `gato chat wait <peer>` when `--since`
/// is omitted.
///
/// Supports parallel fan-out/gather cleanly: if the caller sent a recent
/// ask/message to `peer_id` at seq `S`, waiting with `after_seq = S` catches
/// `peer_id`'s reply even if it already arrived out-of-order while the caller
/// was waiting on a different peer. Otherwise, returns any unread message from
/// `peer_id`, or waits for new messages after `latest_seq`.
fn compute_peer_wait_after_seq(
    profile: &str,
    actor: &ChatActor,
    peer_id: &str,
    actor_group: Option<&str>,
) -> Result<u64> {
    let thread = chat::list_messages(
        profile,
        &MessageQuery {
            actor_id: Some(actor.id.clone()),
            peer_id: Some(peer_id.to_string()),
            ..Default::default()
        },
    )?;

    if let Some(last_outbound) = thread.iter().rev().find(|m| m.from_id == actor.id) {
        return Ok(last_outbound.seq);
    }

    let unread = chat::read_inbox(profile, &actor.id, actor_group, false, None, false)?;
    if let Some(first_from_peer) = unread.iter().find(|m| m.from_id == peer_id) {
        return Ok(first_from_peer.seq.saturating_sub(1));
    }

    chat::latest_seq(profile)
}

const DEFAULT_HISTORY_LIMIT: usize = 30;

fn effective_history_limit(since: Option<u64>, limit: Option<usize>) -> Option<usize> {
    limit.or_else(|| since.is_none().then_some(DEFAULT_HISTORY_LIMIT))
}

/// Parse the 1-arg vs 2-arg positional convention of `gato chat reply`.
pub(crate) fn resolve_reply_args<'a>(
    first: &'a str,
    second: Option<&'a str>,
) -> (ReplyTarget, &'a str) {
    match second {
        Some(msg) => (chat::parse_reply_target(Some(first)), msg),
        None => (ReplyTarget::LatestIncoming, first),
    }
}

/// Read message text either literally or from stdin when `raw == "-"`.
pub(crate) fn read_message_arg(raw: &str) -> Result<String> {
    resolve_message_input(raw, io::stdin())
}

fn resolve_message_input(raw: &str, stdin: impl io::Read) -> Result<String> {
    if raw == "-" {
        let mut buf = Vec::new();
        stdin
            .take((MAX_BODY_BYTES as u64) + 1)
            .read_to_end(&mut buf)
            .context("failed to read message from stdin")?;
        if buf.len() > MAX_BODY_BYTES {
            bail!(
                "Message from stdin is too large (max {} bytes)",
                MAX_BODY_BYTES
            );
        }
        let text = String::from_utf8(buf).context("stdin message is not valid UTF-8")?;
        chat::validate_and_normalize_body(&text)
    } else {
        chat::validate_and_normalize_body(raw)
    }
}

fn emit_follow_message(msg: &ChatMessage, json_mode: bool) -> Result<()> {
    if json_mode {
        println!("{}", serde_json::to_string(msg)?);
    } else {
        println!("{}", format_message_human(msg));
    }
    let _ = io::stdout().flush();
    Ok(())
}

fn format_message_human(msg: &ChatMessage) -> String {
    let ts = msg.ts.with_timezone(&Local).format("%H:%M:%S");
    let badge = match msg.kind {
        ChatKind::Ask => " [ask]",
        ChatKind::Reply => " [reply]",
        ChatKind::Broadcast => " [broadcast]",
        ChatKind::Message => "",
    };
    let reply_ref = msg
        .reply_to
        .map(|p| format!(" (re #{p})"))
        .unwrap_or_default();
    let header = format!(
        "#{} [{}] {} ({}) -> {}{}{}",
        msg.seq, ts, msg.from_title, msg.from_tool, msg.to_title, badge, reply_ref
    );
    if msg.body.contains('\n') {
        let indented = msg
            .body
            .lines()
            .map(|l| format!("  {l}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("{header}\n{indented}")
    } else {
        format!("{header}: {}", msg.body)
    }
}

fn shorten_path(path: &str) -> String {
    if let Some(home) = dirs::home_dir() {
        if let Some(home_str) = home.to_str() {
            if let Some(stripped) = path.strip_prefix(home_str) {
                return format!("~{stripped}");
            }
        }
    }
    path.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Commands};
    use crate::session::test_support::{isolate_app_dir, EnvGuard};
    use crate::session::{Instance, Storage};
    use clap::Parser;
    use std::io::Cursor;

    fn parse_chat(argv: &[&str]) -> ChatCommands {
        let cli = Cli::try_parse_from(argv).unwrap_or_else(|e| panic!("parse {argv:?}: {e}"));
        match cli.command {
            Some(Commands::Chat { command }) => command,
            other => panic!("expected Chat command, got {}", other.is_some()),
        }
    }

    #[test]
    fn clap_parses_all_chat_subcommands_aliases_and_stdin_dash() {
        assert!(matches!(
            parse_chat(&["gato", "chat", "peers", "--all", "--json"]),
            ChatCommands::Peers(PeersArgs {
                all: true,
                from: None,
                json: true,
            })
        ));
        assert!(matches!(
            parse_chat(&["gato", "chat", "who"]),
            ChatCommands::Peers(_)
        ));
        assert!(matches!(
            parse_chat(&["gato", "chat", "ls"]),
            ChatCommands::Peers(_)
        ));

        match parse_chat(&["gato", "chat", "say", "backend", "-", "--no-deliver"]) {
            ChatCommands::Send(a) => {
                assert_eq!(a.peer, "backend");
                assert_eq!(a.message, "-");
                assert!(a.no_deliver);
            }
            _ => panic!("expected Send"),
        }
        assert!(matches!(
            parse_chat(&["gato", "chat", "to", "api", "hi"]),
            ChatCommands::Send(_)
        ));

        match parse_chat(&[
            "gato",
            "chat",
            "ask",
            "backend",
            "-",
            "--timeout",
            "45",
            "--no-wait",
            "--json",
        ]) {
            ChatCommands::Ask(a) => {
                assert_eq!(a.peer, "backend");
                assert_eq!(a.question, "-");
                assert_eq!(a.timeout, 45);
                assert!(a.no_wait);
                assert!(a.json);
            }
            _ => panic!("expected Ask"),
        }

        // 1-arg reply (including `-` stdin).
        match parse_chat(&["gato", "chat", "r", "-"]) {
            ChatCommands::Reply(a) => {
                assert_eq!(
                    resolve_reply_args(&a.first, a.second.as_deref()),
                    (ReplyTarget::LatestIncoming, "-")
                );
            }
            _ => panic!("expected Reply"),
        }
        // 2-arg reply with `#seq` and `-` stdin.
        match parse_chat(&["gato", "chat", "reply", "#12", "-", "--notify"]) {
            ChatCommands::Reply(a) => {
                assert_eq!(
                    resolve_reply_args(&a.first, a.second.as_deref()),
                    (ReplyTarget::Message(12), "-")
                );
                assert!(a.notify);
            }
            _ => panic!("expected Reply"),
        }
        // 2-arg reply with peer name.
        match parse_chat(&["gato", "chat", "reply", "frontend", "Done!"]) {
            ChatCommands::Reply(a) => {
                assert_eq!(
                    resolve_reply_args(&a.first, a.second.as_deref()),
                    (ReplyTarget::Peer("frontend".into()), "Done!")
                );
            }
            _ => panic!("expected Reply"),
        }

        match parse_chat(&[
            "gato",
            "chat",
            "all",
            "-",
            "--group",
            "web",
            "--tool",
            "claude",
            "--no-deliver",
        ]) {
            ChatCommands::Broadcast(a) => {
                assert_eq!(a.message, "-");
                assert_eq!(a.group.as_deref(), Some("web"));
                assert_eq!(a.tool.as_deref(), Some("claude"));
                assert!(a.no_deliver);
            }
            _ => panic!("expected Broadcast"),
        }

        match parse_chat(&[
            "gato", "chat", "in", "--peek", "--all", "--for", "backend", "--limit", "5", "--json",
        ]) {
            ChatCommands::Inbox(a) => {
                assert!(a.peek);
                assert!(a.all);
                assert_eq!(a.for_peer.as_deref(), Some("backend"));
                assert_eq!(a.limit, Some(5));
                assert!(a.json);
            }
            _ => panic!("expected Inbox"),
        }

        match parse_chat(&[
            "gato", "chat", "log", "backend", "--limit", "10", "--since", "4", "-f",
        ]) {
            ChatCommands::History(a) => {
                assert_eq!(a.peer.as_deref(), Some("backend"));
                assert_eq!(a.limit, Some(10));
                assert_eq!(a.since, Some(4));
                assert!(a.follow);
            }
            _ => panic!("expected History"),
        }
        assert!(matches!(
            parse_chat(&["gato", "chat", "h"]),
            ChatCommands::History(ChatHistoryArgs {
                limit: None,
                since: None,
                ..
            })
        ));

        match parse_chat(&[
            "gato",
            "chat",
            "wait",
            "backend",
            "--timeout",
            "60",
            "--since",
            "7",
        ]) {
            ChatCommands::Wait(a) => {
                assert_eq!(a.target.as_deref(), Some("backend"));
                assert_eq!(a.timeout, 60);
                assert_eq!(a.since, Some(7));
            }
            _ => panic!("expected Wait"),
        }
    }

    #[test]
    fn resolve_message_input_reads_stdin_and_rejects_oversized_or_empty() {
        let ok = resolve_message_input("-", Cursor::new("line1\r\nline2\r\n")).unwrap();
        assert_eq!(ok, "line1\nline2");

        let lit = resolve_message_input("  hello  ", Cursor::new("")).unwrap();
        assert_eq!(lit, "hello");

        assert!(resolve_message_input("-", Cursor::new("   \n\t ")).is_err());

        let too_big = vec![b'a'; MAX_BODY_BYTES + 10];
        let err = resolve_message_input("-", Cursor::new(too_big)).unwrap_err();
        assert!(err.to_string().contains("too large"), "{err}");
    }

    #[test]
    fn effective_history_limit_honors_explicit_limit_with_since() {
        assert_eq!(effective_history_limit(None, None), Some(30));
        assert_eq!(effective_history_limit(Some(5), None), None);
        assert_eq!(effective_history_limit(Some(5), Some(2)), Some(2));
        assert_eq!(effective_history_limit(None, Some(10)), Some(10));
    }

    #[tokio::test]
    #[serial_test::serial]
    async fn fanout_wait_by_peer_finds_out_of_order_reply_without_missing() {
        let _app = isolate_app_dir();
        let _env = EnvGuard::set(&[
            ("AOE_INSTANCE_ID", "sess-a"),
            ("AOE_PROFILE", ""),
            ("AGENT_OF_EMPIRES_PROFILE", ""),
            ("TMUX_PANE", ""),
        ]);

        let profile = "fanout-test";
        let storage = Storage::new_unwatched(profile).unwrap();
        let mut a = Instance::new("frontend", "/repo/a");
        a.id = "sess-a".into();
        a.tool = "claude".into();
        let mut b = Instance::new("backend", "/repo/b");
        b.id = "sess-b".into();
        b.tool = "codex".into();
        let mut c = Instance::new("qa", "/repo/c");
        c.id = "sess-c".into();
        c.tool = "antigravity".into();
        storage
            .update(|instances, _| {
                instances.extend([a.clone(), b.clone(), c.clone()]);
                Ok(())
            })
            .unwrap();

        let actor_a = ChatActor::from_instance(&a);
        let actor_b = ChatActor::from_instance(&b);
        let actor_c = ChatActor::from_instance(&c);

        // A sends asks to B (#1) and C (#2) (inbox-only to avoid tmux in unit test).
        let ask_b = chat::send_direct(
            profile,
            &actor_a,
            &b,
            "check api",
            ChatKind::Ask,
            None,
            DeliveryMode::InboxOnly,
        )
        .await
        .unwrap();
        let ask_c = chat::send_direct(
            profile,
            &actor_a,
            &c,
            "run smoke",
            ChatKind::Ask,
            None,
            DeliveryMode::InboxOnly,
        )
        .await
        .unwrap();

        // C replies FIRST (#3), then B replies (#4).
        let rep_c = chat::reply_to(
            profile,
            &actor_c,
            ReplyTarget::Message(ask_c.message.seq),
            "smoke green",
            DeliveryMode::InboxOnly,
        )
        .await
        .unwrap();
        let rep_b = chat::reply_to(
            profile,
            &actor_b,
            ReplyTarget::Message(ask_b.message.seq),
            "api ready",
            DeliveryMode::InboxOnly,
        )
        .await
        .unwrap();

        // Waiting on B then C must find BOTH replies despite out-of-order arrival.
        let after_b = compute_peer_wait_after_seq(profile, &actor_a, &b.id, None).unwrap();
        let got_b = chat::wait_for_message(
            profile,
            WaitFilter::FromPeer {
                peer_id: b.id.clone(),
                receiver_id: a.id.clone(),
                receiver_group: None,
            },
            after_b,
            Duration::from_secs(1),
            false,
        )
        .await
        .unwrap()
        .expect("should find B reply");
        assert_eq!(got_b.seq, rep_b.message.seq);

        let after_c = compute_peer_wait_after_seq(profile, &actor_a, &c.id, None).unwrap();
        let got_c = chat::wait_for_message(
            profile,
            WaitFilter::FromPeer {
                peer_id: c.id.clone(),
                receiver_id: a.id.clone(),
                receiver_group: None,
            },
            after_c,
            Duration::from_secs(1),
            false,
        )
        .await
        .unwrap()
        .expect("should find C reply");
        assert_eq!(got_c.seq, rep_c.message.seq);
    }

    #[test]
    fn peer_summary_struct_serializes_cleanly() {
        let peer = chat::PeerSummary {
            id: "1234567890abcdef".into(),
            title: "backend".into(),
            tool: "claude".into(),
            status: "idle".into(),
            state: "live".into(),
            group: String::new(),
            path: "/repo".into(),
            is_self: false,
            is_structured: false,
            unread: 2,
        };
        let v = serde_json::to_value(&peer).unwrap();
        assert_eq!(v["title"], "backend");
        assert_eq!(v["unread"], 2);
    }

    #[test]
    fn clap_parses_from_override_across_all_subcommands() {
        match parse_chat(&["gato", "chat", "peers", "--from", "alpha"]) {
            ChatCommands::Peers(a) => assert_eq!(a.from.as_deref(), Some("alpha")),
            _ => panic!("expected Peers"),
        }
        match parse_chat(&["gato", "chat", "send", "--from", "alpha", "beta", "hi"]) {
            ChatCommands::Send(a) => {
                assert_eq!(a.from.as_deref(), Some("alpha"));
                assert_eq!(a.peer, "beta");
                assert_eq!(a.message, "hi");
            }
            _ => panic!("expected Send"),
        }
        match parse_chat(&["gato", "chat", "ask", "beta", "why?", "--from", "alpha"]) {
            ChatCommands::Ask(a) => {
                assert_eq!(a.from.as_deref(), Some("alpha"));
                assert_eq!(a.peer, "beta");
                assert_eq!(a.question, "why?");
            }
            _ => panic!("expected Ask"),
        }
        match parse_chat(&["gato", "chat", "reply", "12", "ok", "--from", "beta"]) {
            ChatCommands::Reply(a) => assert_eq!(a.from.as_deref(), Some("beta")),
            _ => panic!("expected Reply"),
        }
        match parse_chat(&["gato", "chat", "broadcast", "heads up", "--from", "alpha"]) {
            ChatCommands::Broadcast(a) => assert_eq!(a.from.as_deref(), Some("alpha")),
            _ => panic!("expected Broadcast"),
        }
        match parse_chat(&["gato", "chat", "inbox", "--from", "beta"]) {
            ChatCommands::Inbox(a) => assert_eq!(a.for_peer.as_deref(), Some("beta")),
            _ => panic!("expected Inbox"),
        }
        match parse_chat(&["gato", "chat", "history", "beta", "--from", "alpha"]) {
            ChatCommands::History(a) => assert_eq!(a.from.as_deref(), Some("alpha")),
            _ => panic!("expected History"),
        }
        match parse_chat(&["gato", "chat", "wait", "beta", "--from", "alpha"]) {
            ChatCommands::Wait(a) => assert_eq!(a.from.as_deref(), Some("alpha")),
            _ => panic!("expected Wait"),
        }
    }

    #[test]
    fn outbound_cwd_fallback_demotes_to_human_when_targeting_same_session() {
        let mut a = Instance::new("afluid", "/repo/afluid");
        a.id = "aaaa1111".into();
        a.tool = "antigravity".into();
        let mut b = Instance::new("backend", "/repo/backend");
        b.id = "bbbb2222".into();
        b.tool = "claude".into();
        let instances = vec![a.clone(), b.clone()];

        // Weak CWD identity targeting the SAME session demotes to human instead of self-guarding.
        let (actor, target) = resolve_outbound_actor_and_target(
            &instances,
            "afluid",
            ChatActor::from_instance(&a),
            ActorSource::UniqueActiveCwd,
            false,
        )
        .unwrap();
        assert!(actor.is_human);
        assert_eq!(target.id, "aaaa1111");

        // Weak CWD identity targeting a DIFFERENT peer preserves the session identity.
        let (actor, target) = resolve_outbound_actor_and_target(
            &instances,
            "backend",
            ChatActor::from_instance(&a),
            ActorSource::UniqueActiveCwd,
            false,
        )
        .unwrap();
        assert!(!actor.is_human);
        assert_eq!(actor.id, "aaaa1111");
        assert_eq!(target.id, "bbbb2222");

        // Strong identity (EnvInstanceId) targeting self STILL enforces self-send guard.
        let err = resolve_outbound_actor_and_target(
            &instances,
            "afluid",
            ChatActor::from_instance(&a),
            ActorSource::EnvInstanceId,
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("yourself"), "{err}");
    }
}
