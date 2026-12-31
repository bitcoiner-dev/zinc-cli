use crate::cli::Cli;
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::wallet_service::{ord_client_for_url, resolve_runtime_endpoints};
use crate::{profile_path, read_profile, service_config};
use zinc_core::ZincWallet;

pub async fn run(cli: &Cli) -> Result<CommandOutput, AppError> {
    let profile = read_profile(&profile_path(cli)?)?;
    let (esplora_url, ord_url) = resolve_runtime_endpoints(&profile, &service_config(cli));

    let esplora_ok = ZincWallet::check_connection(&esplora_url).await;
    let ord_height_result = ord_client_for_url(&ord_url).get_indexing_height().await;

    let (ord_ok, ord_height, ord_error) = match ord_height_result {
        Ok(height) => (true, Some(height), None),
        Err(err) => (false, None, Some(err.to_string())),
    };

    Ok(CommandOutput::Doctor {
        healthy: esplora_ok && ord_ok,
        esplora_url,
        esplora_reachable: esplora_ok,
        ord_url,
        ord_reachable: ord_ok,
        ord_indexing_height: ord_height.map(u64::from),
        ord_error,
    })
}
