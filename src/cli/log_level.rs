//! `aoe log-level` — get or change the running daemon's tracing filter.
//!
//! Calls the daemon's `/api/log-level` endpoint over HTTP using the
//! token embedded in `serve.url`. Does not require the daemon to be
//! daemonised — a foreground `aoe serve` is reachable if its
//! `serve.url` file is current.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::Args;

use super::serve::read_serve_urls;
use super::url::extract_token;

const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Args)]
pub struct LogLevelArgs {
    /// Bare level (trace|debug|info|warn|error). Expands to all known
    /// target roots, avoiding the firehose of dependency logs you would
    /// get from `RUST_LOG=debug`.
    pub level: Option<String>,

    /// Raw EnvFilter directive. Use this for per-target tuning, e.g.
    /// `--filter acp.protocol=trace,info`. Bare `--filter debug` is
    /// rejected; use the positional `level` form instead.
    #[arg(long)]
    pub filter: Option<String>,

    /// Print the current filter without changing it.
    #[arg(long, conflicts_with_all = ["level", "filter"])]
    pub get: bool,
}

#[tracing::instrument(target = "cli.log_level", skip_all)]
pub async fn run(args: LogLevelArgs) -> Result<()> {
    let urls = read_serve_urls();
    let Some(primary) = urls.first() else {
        bail!("No gato serve daemon is running, or serve.url is empty/missing.");
    };

    let base = primary
        .url
        .split(['?', '#'])
        .next()
        .unwrap_or(&primary.url)
        .trim_end_matches('/');
    let endpoint = format!("{base}/api/log-level");
    let token = extract_token(&primary.url);

    let client = reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .build()
        .context("build HTTP client")?;

    if args.get || (args.level.is_none() && args.filter.is_none()) {
        let mut req = client.get(&endpoint);
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        let resp = req.send().await.context("GET /api/log-level")?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!("server returned {status}: {body}");
        }
        println!("{body}");
        return Ok(());
    }

    let body = match (args.level.as_deref(), args.filter.as_deref()) {
        (Some(level), None) => {
            if crate::logging::LogLevel::parse(level).is_some() {
                serde_json::json!({ "level": level })
            } else {
                bail!(
                    "{level:?} is not a known level. \
                     Use trace|debug|info|warn|error, or pass --filter for raw EnvFilter syntax."
                );
            }
        }
        (None, Some(filter)) => serde_json::json!({ "filter": filter }),
        (Some(_), Some(_)) => bail!("specify exactly one of <level> or --filter"),
        (None, None) => unreachable!("guarded above"),
    };

    let mut req = client.patch(&endpoint).json(&body);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let resp = req.send().await.context("PATCH /api/log-level")?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        bail!("server returned {status}: {text}");
    }
    println!("{text}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, Commands};
    use clap::Parser;

    #[test]
    fn clap_get_conflicts_with_level_and_filter() {
        assert!(Cli::try_parse_from(["gato", "log-level", "--get", "debug"]).is_err());
        assert!(Cli::try_parse_from(["gato", "log-level", "--get", "--filter", "info"]).is_err());
        let parsed = Cli::try_parse_from(["gato", "log-level", "--get"]).unwrap();
        let Some(Commands::LogLevel(args)) = parsed.command else {
            panic!("expected LogLevel");
        };
        assert!(args.get);
        assert!(args.level.is_none());
        assert!(args.filter.is_none());
    }

    #[test]
    fn clap_parses_level_and_filter_args() {
        let parsed = Cli::try_parse_from(["gato", "log-level", "debug"]).unwrap();
        let Some(Commands::LogLevel(args)) = parsed.command else {
            panic!("expected LogLevel");
        };
        assert_eq!(args.level.as_deref(), Some("debug"));
        assert!(!args.get);

        let parsed =
            Cli::try_parse_from(["gato", "log-level", "--filter", "acp.protocol=trace"]).unwrap();
        let Some(Commands::LogLevel(args)) = parsed.command else {
            panic!("expected LogLevel");
        };
        assert_eq!(args.filter.as_deref(), Some("acp.protocol=trace"));
    }

    #[test]
    fn shared_extract_token_handles_fragments_for_log_level() {
        assert_eq!(
            extract_token("http://127.0.0.1:8080/?token=tok123#view"),
            Some("tok123")
        );
    }
}
