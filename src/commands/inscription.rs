use crate::cli::{Cli, InscriptionAction, InscriptionArgs};
use crate::commands::asset_plan::{self, Operation};
use crate::error::AppError;
use crate::load_wallet_session;
use crate::output::CommandOutput;
use zinc_core::ordinals::Inscription;

pub async fn run(cli: &Cli, args: &InscriptionArgs) -> Result<CommandOutput, AppError> {
    match &args.action {
        InscriptionAction::Send { id, to, plan } => {
            asset_plan::build(cli, Operation::Send { id, to }, plan).await
        }
        InscriptionAction::Salvage { outpoint, plan } => {
            asset_plan::build(cli, Operation::Salvage(outpoint), plan).await
        }
        InscriptionAction::List { limit } => {
            let session = load_wallet_session(cli)?;
            let mut sorted_inscriptions =
                sort_inscriptions_latest_first(session.wallet.inscriptions());
            if let Some(n) = limit {
                if *n == 0 {
                    return Err(AppError::Invalid(
                        "--limit must be greater than 0".to_string(),
                    ));
                }
                sorted_inscriptions.truncate(*n);
            }
            Ok(CommandOutput::InscriptionList {
                inscriptions: sorted_inscriptions,
            })
        }
    }
}

fn sort_inscriptions_latest_first(inscriptions: &[Inscription]) -> Vec<Inscription> {
    let mut sorted = inscriptions.to_vec();
    sorted.sort_by(|a, b| {
        b.timestamp
            .cmp(&a.timestamp)
            .then_with(|| b.number.cmp(&a.number))
            .then_with(|| b.id.cmp(&a.id))
    });
    sorted
}

#[cfg(test)]
mod tests {
    use super::sort_inscriptions_latest_first;
    use zinc_core::ordinals::{Inscription, Satpoint};

    fn sample(id: &str, number: i64, timestamp: Option<u64>) -> Inscription {
        Inscription {
            id: id.to_string(),
            number,
            satpoint: Satpoint::default(),
            content_type: None,
            value: None,
            content_length: None,
            timestamp,
        }
    }

    #[test]
    fn sorts_newest_timestamp_first_then_number() {
        let inscriptions = vec![
            sample("old", 10, Some(100)),
            sample("new", 1, Some(300)),
            sample("mid-high-number", 99, Some(200)),
            sample("no-ts", 500, None),
            sample("same-ts-lower-number", 5, Some(200)),
        ];

        let sorted = sort_inscriptions_latest_first(&inscriptions);
        let ids: Vec<&str> = sorted.iter().map(|i| i.id.as_str()).collect();

        assert_eq!(
            ids,
            vec![
                "new",
                "mid-high-number",
                "same-ts-lower-number",
                "old",
                "no-ts"
            ]
        );
    }
}
