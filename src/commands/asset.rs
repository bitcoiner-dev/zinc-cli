use crate::assets_cli::{AssetAction, AssetArgs};
use crate::cli::Cli;
use crate::commands::portfolio::{describe, outpoint, reconcile};
use crate::error::AppError;
use crate::output::CommandOutput;
use serde_json::json;

pub async fn run(cli: &Cli, args: &AssetArgs) -> Result<CommandOutput, AppError> {
    let AssetAction::Explain { id } = &args.action;
    let inventory = reconcile(cli).await?;
    let number = id.parse::<u64>().ok();
    let carriers: Vec<_> = inventory
        .outputs
        .iter()
        .filter(|u| {
            outpoint(u) == *id
                || u.inscription_ids.contains(id)
                || u.runes.iter().any(|r| r.rune_id == *id)
                || u.rare_sats.iter().any(|s| Some(s.number) == number)
        })
        .map(|u| describe(u, &inventory.reserved))
        .collect();
    if carriers.is_empty() {
        return Err(AppError::NotFound(format!("no verified carrier for {id}")));
    }
    Ok(CommandOutput::Generic(
        json!({"id":id,"carriers":carriers,"verification":inventory.verification}),
    ))
}
