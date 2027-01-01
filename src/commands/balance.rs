use crate::assets_cli::BalanceArgs;
use crate::cli::Cli;
use crate::commands::utxo::{ensure_verified, is_spendable_utxo};
use crate::error::AppError;
use crate::load_wallet_session;
use crate::output::{BtcBalance, CommandOutput};
use crate::wallet_service::sync_and_reconcile_live;

pub async fn run(cli: &Cli, args: &BalanceArgs) -> Result<CommandOutput, AppError> {
    let mut session = load_wallet_session(cli)?;
    let (spendable, inscribed_sats) = if args.sync {
        sync_and_reconcile_live(&mut session, cli.network_timeout_secs, cli.network_retries)
            .await?;
        if let Ok(_lock) = crate::lock::ProfileLock::acquire(&session.profile_path) {
            let _ = crate::persist_wallet_session(&mut session);
        }
        ensure_verified(&session.wallet)?;
        let utxos = session.wallet.list_utxos();
        let reserved = crate::transfer::reserved_inputs(cli)?;
        let confirmed = utxos
            .iter()
            .filter(|u| {
                is_spendable_utxo(u) && !reserved.contains(&crate::commands::portfolio::outpoint(u))
            })
            .map(|u| u.value_sats)
            .sum();
        let inscribed = utxos
            .iter()
            .filter(|u| u.has_inscription)
            .map(|u| u.value_sats)
            .sum();
        (
            Some(BtcBalance {
                confirmed,
                immature: 0,
                trusted_pending: 0,
                untrusted_pending: 0,
            }),
            Some(inscribed),
        )
    } else {
        (None, None)
    };
    let total = session.wallet.get_raw_balance();
    Ok(CommandOutput::Balance {
        total: BtcBalance {
            immature: total.immature.to_sat(),
            trusted_pending: total.trusted_pending.to_sat(),
            untrusted_pending: total.untrusted_pending.to_sat(),
            confirmed: total.confirmed.to_sat(),
        },
        spendable,
        inscribed_sats,
        cached: !args.sync,
        synced: args.sync,
    })
}
