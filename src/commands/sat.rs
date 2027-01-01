use crate::assets_cli::{SatAction, SatArgs};
use crate::cli::Cli;
use crate::commands::asset_plan::{self, Operation};
use crate::commands::portfolio::{outpoint, reconcile};
use crate::error::AppError;
use crate::output::CommandOutput;
use serde_json::json;

pub async fn run(cli: &Cli, args: &SatArgs) -> Result<CommandOutput, AppError> {
    let (number, rarity, limit) = match &args.action {
        SatAction::Extract { outpoint, plan } => {
            return asset_plan::build(cli, Operation::Extract(outpoint), plan).await
        }
        SatAction::List { rarity, limit } => {
            if *limit == Some(0) {
                return Err(AppError::Invalid("--limit must be positive".into()));
            }
            if let Some(r) = rarity {
                if !matches!(
                    r.as_str(),
                    "uncommon" | "rare" | "epic" | "legendary" | "mythic"
                ) {
                    return Err(AppError::Invalid(
                        "expected ordinal rarity uncommon, rare, epic, legendary or mythic".into(),
                    ));
                }
            }
            (None, rarity.as_deref(), *limit)
        }
        SatAction::Locate { number } => (Some(*number), None, None),
    };
    let inventory = reconcile(cli).await?;
    let mut sats = vec![];
    for u in &inventory.outputs {
        for sat in &u.rare_sats {
            if rarity.is_some_and(|r| r != sat.rarity) || number.is_some_and(|n| n != sat.number) {
                continue;
            }
            let inscriptions = u
                .inscription_ids
                .iter()
                .zip(&u.inscription_offsets)
                .filter(|(_, off)| **off == sat.offset)
                .map(|(id, _)| id)
                .collect::<Vec<_>>();
            sats.push(json!({
                "number":sat.number,"offset":sat.offset,"rarity":sat.rarity,"outpoint":outpoint(u),
                "satpoint":format!("{}:{}",outpoint(u),sat.offset),"inscription_ids":inscriptions,
                "has_runes":!u.runes.is_empty(),"value_sats":u.value_sats,"reserved":inventory.reserved.contains(&outpoint(u))
            }));
        }
    }
    if let Some(n) = number {
        let sat = sats.pop().ok_or_else(|| {
            AppError::NotFound(format!(
                "non-common sat {n} not in verified wallet holdings"
            ))
        })?;
        return Ok(CommandOutput::Generic(
            json!({"sat":sat,"verification":inventory.verification}),
        ));
    }
    sats.sort_by_key(|s| s["number"].as_u64());
    let count = sats.len();
    if let Some(limit) = limit {
        sats.truncate(limit);
    }
    Ok(CommandOutput::Generic(
        json!({"sats":sats,"total":count,"verification":inventory.verification}),
    ))
}
