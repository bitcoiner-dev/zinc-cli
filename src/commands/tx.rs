use crate::cli::{Cli, TxAction, TxArgs};
use crate::error::AppError;
use crate::load_wallet_session;
use crate::network_retry::with_network_retry;
use crate::output::CommandOutput;
use crate::wallet_service::map_wallet_error;
use zinc_core::{BackendFailureV1, BackendOperationV1};

pub async fn run(cli: &Cli, args: &TxArgs) -> Result<CommandOutput, AppError> {
    match &args.action {
        TxAction::List { limit } => {
            let limit = limit.unwrap_or(20);
            if limit == 0 {
                return Err(AppError::Invalid(
                    "--limit must be greater than 0".to_string(),
                ));
            }
            let mut session = load_wallet_session(cli)?;
            let esplora_url = session.runtime_esplora_url.clone();
            let pager = session
                .wallet
                .prepare_activity_page(&esplora_url, None)
                .map_err(map_wallet_error)?;

            let client =
                zinc_core::wallet::configured_esplora_client(&esplora_url).map_err(|err| {
                    AppError::from_backend_failure(BackendFailureV1::from_esplora(
                        &err,
                        BackendOperationV1::Connect,
                    ))
                })?;

            let (_, page) =
                with_network_retry(cli, "tx list", &mut (pager, client), |(pager, client)| {
                    let p = pager.clone();
                    let c = client.clone();
                    Box::pin(async move { p.fetch(&c, limit).await.map_err(map_wallet_error) })
                })
                .await?;

            Ok(CommandOutput::TxList {
                transactions: page.items,
            })
        }
    }
}
