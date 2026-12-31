use crate::cli::{Cli, WaitAction, WaitArgs};
use crate::error::AppError;
use crate::lock::ProfileLock;
use crate::network_retry::with_network_retry;
use crate::output::CommandOutput;
use crate::wallet_service::{map_wallet_error, resolve_runtime_endpoints};
use crate::{
    load_wallet_session, persist_wallet_session, profile_path, read_profile, service_config,
};
use bitcoin::Txid;
use indicatif::{ProgressBar, ProgressStyle};
use std::str::FromStr;
use std::time::Duration;
use tokio::time::sleep;
use zinc_core::{BackendFailureCategoryV1, BackendFailureV1, BackendOperationV1};

pub async fn run(cli: &Cli, args: &WaitArgs) -> Result<CommandOutput, AppError> {
    let spinner = if cli.agent {
        None
    } else {
        let pb = ProgressBar::new_spinner();
        pb.set_style(
            ProgressStyle::default_spinner()
                .template("{spinner:.green} {msg}")
                .unwrap(),
        );
        pb.enable_steady_tick(std::time::Duration::from_millis(100));
        Some(pb)
    };

    match &args.action {
        WaitAction::TxConfirmed {
            txid,
            timeout_secs,
            poll_secs,
        } => {
            let parsed_txid = Txid::from_str(txid.trim())
                .map_err(|e| AppError::Invalid(format!("invalid txid '{txid}': {e}")))?;

            let profile = read_profile(&profile_path(cli)?)?;
            let (esplora_url, _) = resolve_runtime_endpoints(&profile, &service_config(cli));
            let client =
                zinc_core::wallet::configured_esplora_client(&esplora_url).map_err(|err| {
                    AppError::from_backend_failure(BackendFailureV1::from_esplora(
                        &err,
                        BackendOperationV1::Connect,
                    ))
                })?;

            if let Some(ref pb) = spinner {
                pb.set_message(format!("Waiting for tx {txid}..."));
            }
            let start = std::time::Instant::now();
            let timeout = Duration::from_secs(*timeout_secs);
            let poll = Duration::from_secs((*poll_secs).max(1));

            loop {
                let mut client_ref = client.clone();
                let status_res =
                    with_network_retry(cli, "wait tx-confirmed status", &mut client_ref, |c| {
                        let c = c.clone();
                        Box::pin(async move {
                            c.get_tx_status(&parsed_txid).await.map_err(|err| {
                                AppError::from_backend_failure(BackendFailureV1::from_esplora(
                                    &err,
                                    BackendOperationV1::TransactionLookup,
                                ))
                            })
                        })
                    })
                    .await;

                match status_res {
                    Ok(status) if status.confirmed => {
                        if let Some(pb) = spinner {
                            pb.finish_with_message("Transaction confirmed!");
                        }
                        return Ok(CommandOutput::WaitTxConfirmed {
                            txid: parsed_txid.to_string(),
                            confirmation_time: status.block_time,
                            confirmed: true,
                            waited_secs: start.elapsed().as_secs(),
                        });
                    }
                    Ok(_) => {
                        // Transaction seen in mempool / not yet confirmed.
                    }
                    Err(AppError::Backend { failure, .. })
                        if failure.category == BackendFailureCategoryV1::ProtocolRejected =>
                    {
                        // 404 / not yet visible on Esplora; keep polling until timeout.
                    }
                    Err(err) => return Err(err),
                }

                if start.elapsed() >= timeout {
                    return Err(AppError::Network(format!(
                        "timed out waiting for tx {txid} after {timeout_secs}s"
                    )));
                }

                sleep(poll).await;
            }
        }
        WaitAction::Balance {
            confirmed_at_least,
            timeout_secs,
            poll_secs,
        } => {
            let mut session = load_wallet_session(cli)?;
            if *confirmed_at_least == 0 {
                return Ok(CommandOutput::WaitBalance {
                    confirmed: 0,
                    confirmed_balance: 0,
                    target: *confirmed_at_least,
                    waited_secs: 0,
                });
            }

            if let Some(ref pb) = spinner {
                pb.set_message(format!("Waiting for balance {confirmed_at_least}..."));
            }
            let start = std::time::Instant::now();
            let timeout = Duration::from_secs(*timeout_secs);
            let poll = Duration::from_secs((*poll_secs).max(1));
            let esplora_url = session.runtime_esplora_url.clone();

            loop {
                let _: Vec<String> =
                    with_network_retry(cli, "wait balance sync", &mut session.wallet, |wallet| {
                        let url = esplora_url.clone();
                        Box::pin(async move { wallet.sync(&url).await.map_err(map_wallet_error) })
                    })
                    .await?;

                let confirmed = session.wallet.get_balance().total.confirmed.to_sat();
                if confirmed >= *confirmed_at_least {
                    // Acquire a brief advisory lock only around persisting the synced state.
                    let _lock = ProfileLock::acquire(&session.profile_path)?;
                    persist_wallet_session(&mut session)?;
                    if let Some(pb) = spinner {
                        pb.finish_with_message("Balance reached!");
                    }
                    return Ok(CommandOutput::WaitBalance {
                        confirmed,
                        confirmed_balance: confirmed,
                        target: *confirmed_at_least,
                        waited_secs: start.elapsed().as_secs(),
                    });
                }

                if start.elapsed() >= timeout {
                    // Persist latest synced progress before returning timeout error.
                    if let Ok(_lock) = ProfileLock::acquire(&session.profile_path) {
                        let _ = persist_wallet_session(&mut session);
                    }
                    return Err(AppError::Network(format!(
                        "timed out waiting for balance {confirmed_at_least} after {timeout_secs}s"
                    )));
                }

                sleep(poll).await;
            }
        }
    }
}
