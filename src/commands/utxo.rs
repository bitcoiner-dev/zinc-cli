use crate::cli::{Cli, UtxoAction, UtxoArgs};
use crate::error::AppError;
use crate::load_wallet_session;
use crate::output::CommandOutput;
use crate::wallet_service::sync_and_reconcile_live;
use zinc_core::wallet::UtxoItem;

pub async fn run(cli: &Cli, args: &UtxoArgs) -> Result<CommandOutput, AppError> {
    match &args.action {
        UtxoAction::List {
            limit,
            spendable_only,
            sync,
        } => {
            if let Some(n) = limit {
                if *n == 0 {
                    return Err(AppError::Invalid(
                        "--limit must be greater than 0".to_string(),
                    ));
                }
            }

            let mut session = load_wallet_session(cli)?;
            if *sync || *spendable_only {
                sync_and_reconcile_live(
                    &mut session,
                    cli.network_timeout_secs,
                    cli.network_retries,
                )
                .await?;
                if let Ok(_lock) = crate::lock::ProfileLock::acquire(&session.profile_path) {
                    let _ = crate::persist_wallet_session(&mut session);
                }
                ensure_verified(&session.wallet)?;
            }

            let synced = *sync || *spendable_only;
            let cached = !synced;
            let reserved = crate::transfer::reserved_inputs(cli)?;
            let mut utxos = filter_and_sort_utxos(session.wallet.list_utxos(), *spendable_only);

            if *spendable_only {
                utxos.retain(|u| !reserved.contains(&crate::commands::portfolio::outpoint(u)));
            }
            if let Some(n) = limit {
                utxos.truncate(*n);
            }

            let reserved_outpoints = utxos
                .iter()
                .map(crate::commands::portfolio::outpoint)
                .filter(|op| reserved.contains(op))
                .collect();
            Ok(CommandOutput::UtxoList {
                reserved_outpoints,
                utxos,
                cached,
                synced,
            })
        }
    }
}

pub(crate) fn ensure_verified(wallet: &zinc_core::ZincWallet) -> Result<(), AppError> {
    if !wallet.ordinals_verified() || !wallet.ordinals_metadata_complete() {
        return Err(AppError::Policy(
            "asset classification incomplete, retry live reconciliation".into(),
        ));
    }
    Ok(())
}

pub(crate) fn is_spendable_utxo(utxo: &UtxoItem) -> bool {
    utxo.confirmed
        && !utxo.is_inscribed
        && !utxo.has_inscription
        && utxo.inscription_ids.is_empty()
        && !utxo.has_rare_sats
        && utxo.rare_sat_count == 0
        && utxo.rare_sats.is_empty()
        && utxo.runes.is_empty()
}

fn filter_and_sort_utxos(mut utxos: Vec<UtxoItem>, spendable_only: bool) -> Vec<UtxoItem> {
    if spendable_only {
        utxos.retain(is_spendable_utxo);
    }
    utxos.sort_by(|a, b| {
        b.confirmed
            .cmp(&a.confirmed)
            .then_with(|| b.value_sats.cmp(&a.value_sats))
            .then_with(|| a.txid.cmp(&b.txid))
            .then_with(|| a.vout.cmp(&b.vout))
    });
    utxos
}

#[cfg(test)]
mod tests {
    use super::{filter_and_sort_utxos, is_spendable_utxo};
    use zinc_core::ordinals::runes::RuneAmount;
    use zinc_core::wallet::UtxoItem;

    fn sample_utxo(txid: &str, vout: u32, value_sats: u64, confirmed: bool) -> UtxoItem {
        UtxoItem {
            txid: txid.to_string(),
            vout,
            value_sats,
            address: Some("tb1qexample".to_string()),
            keychain: "external".to_string(),
            wallet_role: "payment".to_string(),
            confirmed,
            confirmations: u32::from(confirmed),
            is_inscribed: false,
            has_inscription: false,
            has_rare_sats: false,
            rare_sat_count: 0,
            highest_rarity: None,
            rare_sats: vec![],
            inscription_ids: vec![],
            inscription_offsets: vec![],
            cardinal_salvageable_sats: 0,
            runes: vec![],
        }
    }

    #[test]
    fn spendable_only_excludes_inscriptions_runes_and_rare_sats() {
        let clean = sample_utxo("a", 0, 10_000, true);
        let mut inscribed = sample_utxo("b", 0, 546, true);
        inscribed.is_inscribed = true;
        inscribed.has_inscription = true;

        let mut rare = sample_utxo("c", 0, 5_000, true);
        rare.has_rare_sats = true;

        let mut runed = sample_utxo("d", 0, 546, true);
        runed.runes.push(RuneAmount {
            rune_id: "840000:1".to_string(),
            amount: "100".to_string(),
            name: None,
            divisibility: None,
            symbol: None,
        });

        assert!(is_spendable_utxo(&clean));
        assert!(!is_spendable_utxo(&sample_utxo(
            "pending", 0, 10_000, false
        )));
        assert!(!is_spendable_utxo(&inscribed));
        assert!(!is_spendable_utxo(&rare));
        assert!(!is_spendable_utxo(&runed));

        let filtered = filter_and_sort_utxos(vec![inscribed, rare, runed, clean], true);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].txid, "a");
    }

    #[test]
    fn sorts_confirmed_then_value_descending() {
        let u1 = sample_utxo("aa", 0, 5_000, false);
        let u2 = sample_utxo("bb", 0, 2_000, true);
        let u3 = sample_utxo("cc", 0, 9_000, true);
        let sorted = filter_and_sort_utxos(vec![u1, u2, u3], false);
        let ids: Vec<&str> = sorted.iter().map(|u| u.txid.as_str()).collect();
        assert_eq!(ids, vec!["cc", "bb", "aa"]);
    }
}
