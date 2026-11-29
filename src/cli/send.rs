//! `gato send` subcommand implementation

use anyhow::Result;
use clap::Args;

use crate::session::{chat, Storage};

#[derive(Args)]
pub struct SendArgs {
    /// Session ID, prefix, title, or path (optional leading `@`)
    identifier: String,

    /// Message to send to the agent. Pass `-` to read from stdin.
    message: String,

    /// Fail loud on dead/stopped sessions instead of auto-respawning. Default
    /// behavior is to revive the session so a `send` after a crash or stop
    /// just works; pass this for scripts that want the previous bail-out.
    #[arg(long = "no-revive")]
    no_revive: bool,
}

#[tracing::instrument(target = "cli.send", skip_all, fields(profile = %profile))]
pub async fn run(profile: &str, args: SendArgs) -> Result<()> {
    let message = super::chat::read_message_arg(&args.message)?;
    let storage = Storage::open_unwatched(profile)?;
    let (instances, _) = storage.load_with_groups()?;

    let inst = chat::resolve_peer(&args.identifier, &instances, None, true)?;
    let session_title = inst.title.clone();

    chat::deliver_to_instance(storage.profile(), inst, &message, !args.no_revive).await?;

    println!("Sent message to '{}'", session_title);
    Ok(())
}
