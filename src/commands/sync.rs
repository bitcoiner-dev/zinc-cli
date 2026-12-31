use crate::cli::{Cli, SyncArgs, SyncTarget};
use crate::error::AppError;
use crate::network_retry::with_network_retry;
use crate::output::CommandOutput;
use crate::wallet_service::{map_wallet_error, sync_and_reconcile_live};
use crate::{load_wallet_session, persist_wallet_session};
use indicatif::{ProgressBar, ProgressStyle};

pub async fn run(cli: &Cli, args: &SyncArgs) -> Result<CommandOutput, AppError> {
    match &args.target {
        SyncTarget::Chain => {
            let mut session = load_wallet_session(cli)?;
            let spinner = make_spinner(cli, "Syncing wallet...");
            let esplora_url = session.runtime_esplora_url.clone();
            let events = with_network_retry(cli, "sync chain", &mut session.wallet, |wallet| {
                let url = esplora_url.clone();
                Box::pin(async move { wallet.sync(&url).await.map_err(map_wallet_error) })
            })
            .await?;
            persist_wallet_session(&mut session)?;
            if let Some(pb) = spinner {
                pb.finish_and_clear();
            }
            Ok(CommandOutput::SyncChain { events })
        }
        SyncTarget::Ordinals => {
            let mut session = load_wallet_session(cli)?;
            let spinner = make_spinner(cli, "Syncing chain & ordinals...");
            let summary = sync_and_reconcile_live(
                &mut session,
                cli.network_timeout_secs,
                cli.network_retries,
            )
            .await?;
            persist_wallet_session(&mut session)?;
            if let Some(pb) = spinner {
                pb.finish_and_clear();
            }
            Ok(CommandOutput::SyncOrdinals {
                inscriptions: summary.inscription_count,
                ord_indexed_height: summary.ord_indexed_height,
                sealed_cache_hit: summary.sealed_cache_hit,
            })
        }
    }
}

fn make_spinner(cli: &Cli, message: &str) -> Option<ProgressBar> {
    if cli.agent {
        return None;
    }

    let pb = ProgressBar::new_spinner();
    pb.set_style(
        ProgressStyle::default_spinner()
            .template("{spinner:.green} {msg}")
            .unwrap(),
    );
    pb.set_message(message.to_string());
    pb.enable_steady_tick(std::time::Duration::from_millis(100));
    Some(pb)
}
