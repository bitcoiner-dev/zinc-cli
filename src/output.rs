#![allow(clippy::unused_self, clippy::format_push_string)]
use serde::Serialize;
use serde_json::Value;
use zinc_core::{Account, TxItem};

#[derive(Serialize, schemars::JsonSchema)]
pub struct BtcBalance {
    pub immature: u64,
    pub trusted_pending: u64,
    pub untrusted_pending: u64,
    pub confirmed: u64,
}

#[cfg(feature = "linked-agents")]
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IntentPairLinkEntry {
    pub pairing_id: String,
    pub fingerprint: String,
    pub agent_pubkey_hex: String,
    pub wallet_pubkey_hex: String,
    pub status: String,
    pub send_allowed: bool,
    pub linked_at_unix: i64,
    pub status_updated_at_unix: Option<i64>,
    pub request_expires_at_unix: i64,
    pub ack_expires_at_unix: i64,
    pub granted_capabilities: serde_json::Value,
}

#[derive(Serialize)]
#[serde(untagged)]
#[allow(dead_code)]
pub enum CommandOutput {
    WalletInit {
        profile: Option<String>,
        version: u32,
        network: String,
        scheme: String,
        payment_address_type: String,
        account_index: u32,
        esplora_url: String,
        ord_url: String,
        bitcoin_cli: String,
        bitcoin_cli_args: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        vault_mode: Option<String>,
        has_passphrase: bool,
        phrase: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        words: Option<usize>,
    },
    WalletImport {
        profile: Option<String>,
        network: String,
        scheme: String,
        payment_address_type: String,
        account_index: u32,
        esplora_url: String,
        ord_url: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        vault_mode: Option<String>,
        has_passphrase: bool,
        imported: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        phrase: Option<String>,
    },
    WalletInfo {
        profile: Option<String>,
        version: u32,
        network: String,
        scheme: String,
        payment_address_type: String,
        account_index: u32,
        esplora_url: String,
        ord_url: String,
        bitcoin_cli: String,
        bitcoin_cli_args: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        vault_mode: Option<String>,
        has_passphrase: bool,
        has_persistence: bool,
        has_inscriptions: bool,
        has_sealed_ord_cache: bool,
        updated_at_unix: u64,
    },
    WalletMigrate {
        profile: Option<String>,
        migrated: bool,
        already_v3: bool,
        previous_version: u32,
        version: u32,
        vault_mode: String,
    },
    RevealMnemonic {
        phrase: String,
        words: usize,
    },
    Address {
        #[serde(rename = "type")]
        kind: String,
        address: String,
    },
    Balance {
        total: BtcBalance,
        spendable: Option<BtcBalance>,
        inscribed_sats: Option<u64>,
        synced: bool,
        cached: bool,
    },
    AccountList {
        accounts: Vec<Account>,
    },
    AccountUse {
        previous_account_index: u32,
        account_index: u32,
        taproot_address: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        payment_address: Option<String>,
    },
    TxList {
        transactions: Vec<TxItem>,
    },
    PsbtCreate {
        psbt: String,
        psbt_sha256: String,
        dry_run: bool,
    },
    PsbtAnalyze {
        analysis: Value,
        safe_to_send: bool,
        inscription_risk: String,
        policy_reasons: Vec<String>,
        policy: Value,
    },
    PsbtSign {
        psbt: String,
        psbt_sha256: String,
        dry_run: bool,
        safe_to_send: bool,
        inscription_risk: String,
        policy_reasons: Vec<String>,
        analysis: Value,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unconfirmed_change_authorizations: Vec<Value>,
    },
    PsbtBroadcast {
        txid: String,
        psbt_sha256: String,
        dry_run: bool,
        safe_to_send: bool,
        inscription_risk: String,
        policy_reasons: Vec<String>,
        analysis: Value,
    },
    SyncChain {
        events: Vec<String>,
    },
    SyncOrdinals {
        inscriptions: usize,
        ord_indexed_height: u32,
        sealed_cache_hit: bool,
    },
    WaitTxConfirmed {
        txid: String,
        confirmation_time: Option<u64>,
        confirmed: bool,
        waited_secs: u64,
    },
    WaitBalance {
        confirmed: u64,
        confirmed_balance: u64,
        target: u64,
        waited_secs: u64,
    },
    SnapshotSave {
        snapshot: String,
    },
    SnapshotRestore {
        restored: String,
    },
    SnapshotList {
        snapshots: Vec<String>,
    },
    ConfigShow {
        config: Value,
    },
    ConfigSet {
        key: String,
        value: String,
        saved: bool,
    },
    ConfigUnset {
        key: String,
        was_set: bool,
        saved: bool,
    },
    LockInfo {
        profile: Option<String>,
        lock_path: String,
        locked: bool,
        owner_pid: Option<u32>,
        created_at_unix: Option<u64>,
        age_secs: Option<u64>,
    },
    LockClear {
        profile: Option<String>,
        lock_path: String,
        cleared: bool,
    },
    Doctor {
        healthy: bool,
        esplora_url: String,
        esplora_reachable: bool,
        ord_url: String,
        ord_reachable: bool,
        ord_indexing_height: Option<u64>,
        ord_error: Option<String>,
    },
    InscriptionList {
        inscriptions: Vec<zinc_core::ordinals::Inscription>,
    },
    UtxoList {
        reserved_outpoints: Vec<String>,
        utxos: Vec<zinc_core::wallet::UtxoItem>,
        cached: bool,
        synced: bool,
    },
    RuneList {
        runes: Vec<zinc_core::ordinals::types::RuneBalanceDisplay>,
        cached: bool,
        synced: bool,
    },
    RuneSend {
        psbt: String,
        psbt_sha256: String,
        dry_run: bool,
        safe_to_send: bool,
        inscription_risk: String,
        policy_reasons: Vec<String>,
        analysis: Value,
        rune_id: String,
        amount: String,
        amount_raw: String,
        amount_display: Option<String>,
        divisibility: Option<u8>,
        fee_sats: u64,
        vsize: u64,
        postage_sats: u64,
        intent: Value,
    },
    PsbtSignBatch {
        entries: Value,
        dry_run: bool,
        request_sha256: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        unconfirmed_change_authorizations: Vec<Value>,
    },
    SaleAuthorize {
        psbt: String,
        psbt_sha256: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        parent_psbt: Option<String>,
        dry_run: bool,
        review_id: String,
        request_sha256: String,
        unsigned_txid: String,
        sighash: u8,
        minimum_proceeds_sats: u64,
        committed_owned_payment_sats: u64,
        carrier_value_sats: u64,
        asset_set_verified: bool,
        future_fee_verified: bool,
        asset_destination_verified: bool,
        payment_exclusivity: String,
        authorized_inputs: Value,
        lockbox: Value,
        analysis: Value,
    },
    MessageSign {
        address: String,
        message: String,
        signature: String,
        scheme: String,
        format: String,
        network: String,
    },
    MessageVerify {
        valid: bool,
        address: String,
        scheme: String,
        format: String,
        network: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    PolicyShow(crate::policy::LoadedSpendingPolicy),
    Schema(Value),
    #[cfg(feature = "linked-agents")]
    IntentFixtureGenerate {
        schema_version: String,
        pairing_id: String,
        intent_id: String,
        signed_pairing_request: serde_json::Value,
        signed_pairing_ack: serde_json::Value,
        signed_sign_intent: serde_json::Value,
        signed_sign_intent_receipt: serde_json::Value,
    },
    #[cfg(feature = "linked-agents")]
    IntentFixtureVerify {
        schema_version: String,
        valid: bool,
        pairing_id: String,
        intent_id: String,
    },
    #[cfg(feature = "linked-agents")]
    IntentSend {
        pairing_id: String,
        fingerprint: String,
        intent_id: String,
        action: String,
        accepted_relays: u64,
        total_relays: u64,
    },
    #[cfg(feature = "linked-agents")]
    IntentWaitReceipt {
        pairing_id: String,
        fingerprint: String,
        intent_id: String,
        receipt_id: String,
        status: String,
        signer_pubkey_hex: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_message: Option<String>,
    },
    #[cfg(feature = "linked-agents")]
    IntentPairStart {
        schema_version: String,
        pairing_id: String,
        agent_pubkey_hex: String,
        fingerprint: String,
        pairing_uri: String,
        signed_pairing_request: serde_json::Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        pairing_request_json: Option<String>,
        request_path: String,
        links_path: String,
        await_ack: bool,
    },
    #[cfg(feature = "linked-agents")]
    IntentPairAwaitTimeout {
        pairing_id: String,
        fingerprint: String,
        request_path: String,
        links_path: String,
    },
    #[cfg(feature = "linked-agents")]
    IntentPairFinish {
        paired: bool,
        pairing_id: String,
        fingerprint: String,
        agent_pubkey_hex: String,
        wallet_pubkey_hex: String,
        granted_capabilities: serde_json::Value,
        linked_at_unix: i64,
        ack_source: String,
        completion_receipt_published: bool,
        links_path: String,
    },
    #[cfg(feature = "linked-agents")]
    IntentPairList {
        links_path: String,
        total: usize,
        active: usize,
        paused: usize,
        revoked: usize,
        rotated: usize,
        links: Vec<IntentPairLinkEntry>,
    },
    #[cfg(feature = "linked-agents")]
    IntentPairShow {
        links_path: String,
        link: IntentPairLinkEntry,
    },
    #[cfg(feature = "linked-agents")]
    IntentPairStatusUpdate {
        links_path: String,
        pairing_id: String,
        fingerprint: String,
        status: String,
        updated_at_unix: i64,
    },
    Setup {
        config_saved: bool,
        wizard_used: bool,
        profile: Option<String>,
        data_dir: String,
        password_env: String,
        default_network: String,
        default_scheme: String,
        default_esplora_url: String,
        default_ord_url: String,
        wallet_requested: bool,
        wallet_initialized: bool,
        wallet_mode: Option<String>,
        wallet_phrase: Option<String>,
        wallet_word_count: Option<usize>,
    },
    ScenarioMine {
        blocks: u64,
        address: String,
        raw_output: String,
    },
    ScenarioFund {
        address: String,
        amount_btc: String,
        txid: String,
        mine_blocks: u64,
        mine_address: String,
        generated_blocks: String,
    },
    ScenarioReset {
        removed: Vec<String>,
    },
    Message(String),
    RawJson(serde_json::Value),
    Generic(Value),
}

pub trait Presenter {
    fn render(&self, output: &CommandOutput) -> String;
}

fn pluralize(value: u64, unit: &str) -> String {
    if value == 1 {
        format!("1 {unit}")
    } else {
        format!("{value} {unit}s")
    }
}

fn format_relative_age(updated_at_unix: u64) -> String {
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    if updated_at_unix > now_unix {
        let diff = updated_at_unix - now_unix;
        let future = if diff < 60 {
            pluralize(diff, "second")
        } else if diff < 3_600 {
            pluralize(diff / 60, "minute")
        } else if diff < 86_400 {
            pluralize(diff / 3_600, "hour")
        } else if diff < 604_800 {
            pluralize(diff / 86_400, "day")
        } else if diff < 2_592_000 {
            pluralize(diff / 604_800, "week")
        } else if diff < 31_536_000 {
            pluralize(diff / 2_592_000, "month")
        } else {
            pluralize(diff / 31_536_000, "year")
        };
        return format!("in {future}");
    }

    let diff = now_unix - updated_at_unix;
    if diff < 5 {
        "just now".to_string()
    } else if diff < 60 {
        format!("{} ago", pluralize(diff, "second"))
    } else if diff < 3_600 {
        format!("{} ago", pluralize(diff / 60, "minute"))
    } else if diff < 86_400 {
        format!("{} ago", pluralize(diff / 3_600, "hour"))
    } else if diff < 604_800 {
        format!("{} ago", pluralize(diff / 86_400, "day"))
    } else if diff < 2_592_000 {
        format!("{} ago", pluralize(diff / 604_800, "week"))
    } else if diff < 31_536_000 {
        format!("{} ago", pluralize(diff / 2_592_000, "month"))
    } else {
        format!("{} ago", pluralize(diff / 31_536_000, "year"))
    }
}

pub struct AgentPresenter;

impl AgentPresenter {
    pub fn new() -> Self {
        Self
    }
}

impl Presenter for AgentPresenter {
    fn render(&self, output: &CommandOutput) -> String {
        match output {
            CommandOutput::UtxoList {
                synced: false,
                utxos,
                reserved_outpoints,
                ..
            } => {
                // Cached profiles only restore display data. Absence of an
                // asset from this cache is never evidence of a clean output.
                let mut rows = serde_json::json!(utxos);
                if let Some(items) = rows.as_array_mut() {
                    for row in items {
                        for key in [
                            "hasRareSats",
                            "rareSatCount",
                            "rareSats",
                            "runes",
                            "isInscribed",
                            "hasInscription",
                            "cardinalSalvageableSats",
                        ] {
                            row[key] = Value::Null;
                        }
                        row["eligibility"] = Value::String("unknown".into());
                    }
                }
                serde_json::json!({"utxos":rows, "cached":true, "synced":false,"reserved_outpoints":reserved_outpoints}).to_string()
            }
            CommandOutput::ConfigShow { config } => {
                serde_json::to_string_pretty(config).unwrap_or_default()
            }
            CommandOutput::Setup {
                config_saved,
                wizard_used,
                profile,
                data_dir,
                password_env,
                default_network,
                default_scheme,
                default_esplora_url,
                default_ord_url,
                wallet_requested,
                wallet_initialized,
                wallet_mode,
                wallet_phrase,
                wallet_word_count,
            } => {
                let wallet_info = if *wallet_requested || *wallet_initialized {
                    serde_json::json!({
                        "wallet_initialized": wallet_initialized,
                        "mode": wallet_mode,
                        "phrase": wallet_phrase,
                        "word_count": wallet_word_count,
                    })
                } else {
                    serde_json::json!({
                        "requested": false,
                        "initialized": false,
                    })
                };

                let base = serde_json::json!({
                    "config_saved": config_saved,
                    "wizard_used": wizard_used,
                    "profile": profile,
                    "data_dir": data_dir,
                    "password_env": password_env,
                    "defaults": {
                        "network": default_network,
                        "scheme": default_scheme,
                        "esplora_url": default_esplora_url,
                        "ord_url": default_ord_url,
                    },
                    "wallet": wallet_info
                });
                serde_json::to_string_pretty(&base).unwrap_or_default()
            }
            CommandOutput::Message(msg) => serde_json::to_string(msg).unwrap_or_default(),
            CommandOutput::RawJson(val) | CommandOutput::Schema(val) => {
                serde_json::to_string_pretty(val).unwrap_or_default()
            }
            _ => serde_json::to_string_pretty(output).unwrap_or_default(),
        }
    }
}

pub struct HumanPresenter {
    #[allow(dead_code)]
    pub use_color: bool,
}

impl HumanPresenter {
    #[cfg(feature = "linked-agents")]
    fn render_qr(content: &str) -> Option<String> {
        use qrcode::render::unicode;
        let qr = qrcode::QrCode::new(content.as_bytes()).ok()?;
        Some(qr.render::<unicode::Dense1x2>().build())
    }

    pub fn new(use_color: bool) -> Self {
        Self { use_color }
    }

    fn print_doctor(&self, output: &CommandOutput) -> String {
        if let CommandOutput::Doctor {
            healthy,
            esplora_url,
            esplora_reachable,
            ord_url,
            ord_reachable,
            ord_indexing_height,
            ord_error,
        } = output
        {
            use console::style;
            let mut out = String::new();
            let status = if *healthy {
                style("Healthy").green()
            } else {
                style("Unhealthy").red()
            };
            out.push_str(&format!("{} {}\n\n", style("Status:").bold(), status));

            out.push_str(&format!(
                "{} {}\n",
                style("Esplora RPC:").bold(),
                esplora_url
            ));
            out.push_str(&format!(
                "  Reachable: {}\n",
                if *esplora_reachable {
                    style("Yes").green()
                } else {
                    style("No").red()
                }
            ));

            out.push_str(&format!("{} {}\n", style("Ord RPC:").bold(), ord_url));
            out.push_str(&format!(
                "  Reachable: {}\n",
                if *ord_reachable {
                    style("Yes").green()
                } else {
                    style("No").red()
                }
            ));
            if let Some(h) = ord_indexing_height {
                out.push_str(&format!("  Height:    {}\n", h));
            }
            if let Some(e) = ord_error {
                out.push_str(&format!("  Error:     {}\n", style(e).red()));
            }
            out
        } else {
            String::new()
        }
    }

    fn print_inscription_list(&self, inscriptions: &[zinc_core::ordinals::Inscription]) -> String {
        let table = crate::presenter::inscription::format_inscriptions(inscriptions);
        format!("{table}\n")
    }

    #[cfg(feature = "linked-agents")]
    fn print_intent_fixture_generate(&self, output: &CommandOutput) -> String {
        if let CommandOutput::IntentFixtureGenerate {
            schema_version,
            pairing_id,
            intent_id,
            ..
        } = output
        {
            use console::style;
            let mut out = String::new();
            out.push_str(&format!("{}\n", style("INTENT FIXTURE GENERATE").bold()));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Schema").dim(),
                schema_version
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Pairing ID").dim(),
                crate::utils::abbreviate(pairing_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Intent ID").dim(),
                crate::utils::abbreviate(intent_id, 12, 8)
            ));
            out.push_str(&format!(
                "\n{}\n",
                style("Use `intent fixture-verify --fixture-file <file>` to validate.").dim()
            ));
            out
        } else {
            String::new()
        }
    }

    #[cfg(feature = "linked-agents")]
    fn print_intent_fixture_verify(&self, output: &CommandOutput) -> String {
        if let CommandOutput::IntentFixtureVerify {
            schema_version,
            valid,
            pairing_id,
            intent_id,
        } = output
        {
            use console::style;
            let mut out = String::new();
            let status = if *valid {
                style("VALID").green().bold()
            } else {
                style("INVALID").red().bold()
            };
            out.push_str(&format!("{} {}\n", style("INTENT FIXTURE").bold(), status));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Schema").dim(),
                schema_version
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Pairing ID").dim(),
                crate::utils::abbreviate(pairing_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Intent ID").dim(),
                crate::utils::abbreviate(intent_id, 12, 8)
            ));
            out
        } else {
            String::new()
        }
    }

    #[cfg(feature = "linked-agents")]
    fn print_intent_pair_start(&self, output: &CommandOutput) -> String {
        if let CommandOutput::IntentPairStart {
            pairing_id,
            fingerprint,
            pairing_uri,
            pairing_request_json,
            request_path,
            links_path,
            await_ack,
            ..
        } = output
        {
            use console::style;
            let mut out = String::new();
            out.push_str(&format!("{}\n", style("INTENT PAIR START").bold()));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Pairing ID").dim(),
                crate::utils::abbreviate(pairing_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Fingerprint").dim(),
                fingerprint
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Request File").dim(),
                request_path
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Links File").dim(),
                links_path
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Pairing Link").dim(),
                pairing_uri
            ));
            if let Some(qr) = Self::render_qr(pairing_uri) {
                out.push_str(&format!(
                    "\n{}\n{}\n",
                    style("Scan this QR in Zinc wallet:").bold(),
                    qr
                ));
            }
            out.push_str(&format!(
                "\n{}\n{}\n",
                style("No scanner?").bold(),
                style("Copy the Pairing Link above and paste it in wallet pairing.").dim()
            ));
            if *await_ack {
                out.push_str(&format!(
                    "\n{}\n{}\n{}\n",
                    style("No relay approval received yet").bold(),
                    style("CLI waited briefly for wallet approval but did not receive an ack.")
                        .dim(),
                    style(
                        "Run `zinc-cli pair finish` to retry relay fetch now (or use `--ack-code` fallback)."
                    )
                    .dim()
                ));
            } else {
                out.push_str(&format!(
                    "\n{}\n{}\n",
                    style("After wallet approval").bold(),
                    style("Run `zinc-cli pair finish` (or `--ack-code <code>` fallback).").dim()
                ));
            }
            if let Some(request_json) = pairing_request_json {
                out.push_str(&format!(
                    "\n{}\n{}\n",
                    style("Pairing Request JSON (advanced/debug):").bold(),
                    request_json
                ));
            }
            out
        } else {
            String::new()
        }
    }

    #[cfg(feature = "linked-agents")]
    fn print_intent_send(&self, output: &CommandOutput) -> String {
        if let CommandOutput::IntentSend {
            pairing_id,
            fingerprint,
            intent_id,
            action,
            accepted_relays,
            total_relays,
        } = output
        {
            use console::style;
            let mut out = String::new();
            out.push_str(&format!("{}\n", style("INTENT SENT").bold()));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Pairing ID").dim(),
                crate::utils::abbreviate(pairing_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Fingerprint").dim(),
                fingerprint
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Intent ID").dim(),
                crate::utils::abbreviate(intent_id, 12, 8)
            ));
            out.push_str(&format!("  {:<14} {}\n", style("Action").dim(), action));
            out.push_str(&format!(
                "  {:<14} {}/{}\n",
                style("Relays").dim(),
                accepted_relays,
                total_relays
            ));
            out
        } else {
            String::new()
        }
    }

    #[cfg(feature = "linked-agents")]
    fn print_intent_wait_receipt(&self, output: &CommandOutput) -> String {
        if let CommandOutput::IntentWaitReceipt {
            pairing_id,
            fingerprint,
            intent_id,
            receipt_id,
            status,
            signer_pubkey_hex,
            error_message,
        } = output
        {
            use console::style;
            let mut out = String::new();
            let status_text = if status.eq_ignore_ascii_case("rejected") {
                style(status).red().bold().to_string()
            } else {
                style(status).green().bold().to_string()
            };
            out.push_str(&format!("{}\n", style("INTENT RECEIPT").bold()));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Pairing ID").dim(),
                crate::utils::abbreviate(pairing_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Fingerprint").dim(),
                fingerprint
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Intent ID").dim(),
                crate::utils::abbreviate(intent_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Receipt ID").dim(),
                crate::utils::abbreviate(receipt_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Status").dim(),
                status_text
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Signer").dim(),
                crate::utils::abbreviate(signer_pubkey_hex, 12, 8)
            ));
            if let Some(err) = error_message {
                out.push_str(&format!("  {:<14} {}\n", style("Reason").dim(), err));
            }
            out
        } else {
            String::new()
        }
    }

    #[cfg(feature = "linked-agents")]
    fn print_intent_pair_finish(&self, output: &CommandOutput) -> String {
        if let CommandOutput::IntentPairFinish {
            paired,
            pairing_id,
            fingerprint,
            wallet_pubkey_hex,
            ack_source,
            completion_receipt_published,
            links_path,
            ..
        } = output
        {
            use console::style;
            let mut out = String::new();
            let status = if *paired {
                style("PAIRED").green().bold()
            } else {
                style("NOT PAIRED").red().bold()
            };
            out.push_str(&format!("{} {}\n", style("INTENT PAIR").bold(), status));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Pairing ID").dim(),
                crate::utils::abbreviate(pairing_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Fingerprint").dim(),
                fingerprint
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Wallet Key").dim(),
                crate::utils::abbreviate(wallet_pubkey_hex, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Ack Source").dim(),
                ack_source
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Receipt Sent").dim(),
                if *completion_receipt_published {
                    "yes"
                } else {
                    "no"
                }
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Links File").dim(),
                links_path
            ));
            out
        } else {
            String::new()
        }
    }

    #[cfg(feature = "linked-agents")]
    fn print_intent_pair_list(&self, output: &CommandOutput) -> String {
        if let CommandOutput::IntentPairList {
            links_path,
            total,
            active,
            paused,
            revoked,
            rotated,
            links,
        } = output
        {
            use console::style;
            let mut out = String::new();
            out.push_str(&format!(
                "{} {}\n",
                style("INTENT LINKS").bold(),
                style(total).bold()
            ));
            out.push_str(&format!(
                "  {:<14} active={} paused={} revoked={} rotated={}\n",
                style("Status").dim(),
                active,
                paused,
                revoked,
                rotated
            ));
            if links.is_empty() {
                out.push_str(&format!(
                    "  {:<14} {}\n",
                    style("Links").dim(),
                    style("No linked agents yet.").dim()
                ));
            } else {
                for link in links {
                    out.push_str(&format!(
                        "  {}  {:<8}  agent {}  wallet {}\n",
                        crate::utils::abbreviate(&link.pairing_id, 12, 8),
                        link.status,
                        crate::utils::abbreviate(&link.agent_pubkey_hex, 8, 6),
                        crate::utils::abbreviate(&link.wallet_pubkey_hex, 8, 6),
                    ));
                }
            }
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Links File").dim(),
                links_path
            ));
            out
        } else {
            String::new()
        }
    }

    #[cfg(feature = "linked-agents")]
    fn print_intent_pair_show(&self, output: &CommandOutput) -> String {
        if let CommandOutput::IntentPairShow { links_path, link } = output {
            use console::style;
            let mut out = String::new();
            out.push_str(&format!("{}\n", style("INTENT LINK").bold()));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Pairing ID").dim(),
                crate::utils::abbreviate(&link.pairing_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Fingerprint").dim(),
                link.fingerprint
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Status").dim(),
                link.status
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Can Send").dim(),
                if link.send_allowed { "yes" } else { "no" }
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Agent Key").dim(),
                crate::utils::abbreviate(&link.agent_pubkey_hex, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Wallet Key").dim(),
                crate::utils::abbreviate(&link.wallet_pubkey_hex, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Linked At").dim(),
                link.linked_at_unix
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Status At").dim(),
                link.status_updated_at_unix.unwrap_or(link.linked_at_unix)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Req Expires").dim(),
                link.request_expires_at_unix
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Ack Expires").dim(),
                link.ack_expires_at_unix
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Policy").dim(),
                serde_json::to_string_pretty(&link.granted_capabilities).unwrap_or_default()
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Links File").dim(),
                links_path
            ));
            out
        } else {
            String::new()
        }
    }

    #[cfg(feature = "linked-agents")]
    fn print_intent_pair_status_update(&self, output: &CommandOutput) -> String {
        if let CommandOutput::IntentPairStatusUpdate {
            links_path,
            pairing_id,
            fingerprint,
            status,
            updated_at_unix,
        } = output
        {
            use console::style;
            let mut out = String::new();
            out.push_str(&format!("{}\n", style("INTENT LINK UPDATED").bold()));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Pairing ID").dim(),
                crate::utils::abbreviate(pairing_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Fingerprint").dim(),
                fingerprint
            ));
            out.push_str(&format!("  {:<14} {}\n", style("Status").dim(), status));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Updated At").dim(),
                updated_at_unix
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Links File").dim(),
                links_path
            ));
            out
        } else {
            String::new()
        }
    }

    #[cfg(feature = "linked-agents")]
    fn print_intent_pair_await_timeout(&self, output: &CommandOutput) -> String {
        if let CommandOutput::IntentPairAwaitTimeout {
            pairing_id,
            fingerprint,
            request_path,
            links_path,
        } = output
        {
            use console::style;
            let mut out = String::new();
            out.push_str(&format!("{}\n", style("INTENT PAIR").bold()));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Pairing ID").dim(),
                crate::utils::abbreviate(pairing_id, 12, 8)
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Fingerprint").dim(),
                fingerprint
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Request File").dim(),
                request_path
            ));
            out.push_str(&format!(
                "  {:<14} {}\n",
                style("Links File").dim(),
                links_path
            ));
            out.push_str(&format!(
                "\n{}\n{}\n",
                style("No relay approval received yet").bold(),
                style("Run `zinc-cli pair finish` to retry relay fetch now (or use `--ack-code` fallback).").dim()
            ));
            out
        } else {
            String::new()
        }
    }
}

impl Presenter for HumanPresenter {
    fn render(&self, output: &CommandOutput) -> String {
        use console::style;
        match output {
            CommandOutput::WalletInfo {
                profile,
                network,
                scheme,
                payment_address_type,
                account_index,
                esplora_url,
                ord_url,
                vault_mode,
                has_passphrase,
                has_persistence,
                has_inscriptions,
                has_sealed_ord_cache,
                updated_at_unix,
                ..
            } => {
                let mut out = String::new();
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Profile").dim(),
                    profile.as_deref().unwrap_or("default")
                ));
                out.push_str(&format!("  {:<12} {}\n", style("Network").dim(), network));
                out.push_str(&format!("  {:<12} {}\n", style("Scheme").dim(), scheme));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Payment").dim(),
                    payment_address_type
                ));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Account").dim(),
                    account_index
                ));
                if let Some(vm) = vault_mode {
                    out.push_str(&format!("  {:<12} {}\n", style("Vault").dim(), vm));
                }
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Passphrase").dim(),
                    if *has_passphrase { "yes" } else { "no" }
                ));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Esplora").dim(),
                    esplora_url
                ));
                out.push_str(&format!("  {:<12} {}\n", style("Ord").dim(), ord_url));

                let check = style("✓").green();
                let dash = style("-").dim();
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Storage").dim(),
                    if *has_persistence { &check } else { &dash }
                ));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Inscriptions").dim(),
                    if *has_inscriptions { &check } else { &dash }
                ));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Ord Cache").dim(),
                    if *has_sealed_ord_cache { &check } else { &dash }
                ));
                let time_str = format_relative_age(*updated_at_unix);
                out.push_str(&format!("  {:<12} {}\n", style("Updated").dim(), time_str));
                out
            }
            CommandOutput::WalletInit {
                profile,
                network,
                payment_address_type,
                phrase,
                words,
                ..
            } => {
                let mut out = format!("{}  {}\n", style("✓").green().bold(), "Wallet initialized");
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Profile").dim(),
                    profile.as_deref().unwrap_or("default")
                ));
                out.push_str(&format!("  {:<12} {}\n", style("Network").dim(), network));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Payment").dim(),
                    payment_address_type
                ));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Phrase").dim(),
                    if phrase.contains("<hidden") {
                        style(phrase).dim()
                    } else {
                        style(phrase)
                    }
                ));
                if let Some(w) = words {
                    out.push_str(&format!("  {:<12} {}\n", style("Words").dim(), w));
                }
                out
            }
            CommandOutput::WalletImport {
                profile,
                network,
                payment_address_type,
                phrase,
                ..
            } => {
                let mut out = format!("{}  {}\n", style("✓").green().bold(), "Wallet imported");
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Profile").dim(),
                    profile.as_deref().unwrap_or("default")
                ));
                out.push_str(&format!("  {:<12} {}\n", style("Network").dim(), network));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Payment").dim(),
                    payment_address_type
                ));
                if let Some(p) = phrase {
                    out.push_str(&format!(
                        "  {:<12} {}\n",
                        style("Phrase").dim(),
                        if p.contains("<hidden") {
                            style(p).dim()
                        } else {
                            style(p)
                        }
                    ));
                }
                out
            }
            CommandOutput::WalletMigrate {
                profile,
                migrated,
                already_v3,
                previous_version,
                version,
                vault_mode,
            } => {
                if *already_v3 && !*migrated {
                    format!(
                        "{}  Profile '{}' is already on vault v{} ({})\n",
                        style("ℹ").blue().bold(),
                        profile.as_deref().unwrap_or("default"),
                        version,
                        vault_mode
                    )
                } else {
                    format!(
                        "{}  Migrated profile '{}' from v{} to vault v{} ({})\n",
                        style("✓").green().bold(),
                        profile.as_deref().unwrap_or("default"),
                        previous_version,
                        version,
                        vault_mode
                    )
                }
            }
            CommandOutput::RevealMnemonic { phrase, words } => {
                let mut out = String::new();
                out.push_str(&format!("  {:<12} {}\n", style("Phrase").dim(), phrase));
                out.push_str(&format!("  {:<12} {}\n", style("Words").dim(), words));
                out
            }
            CommandOutput::Address { kind, address } => {
                let mut table = comfy_table::Table::new();
                table.set_header(vec![
                    comfy_table::Cell::new("Type").fg(comfy_table::Color::Cyan),
                    comfy_table::Cell::new("Address").fg(comfy_table::Color::Green),
                ]);
                table.add_row(vec![
                    comfy_table::Cell::new(kind),
                    comfy_table::Cell::new(address),
                ]);
                format!("{table}")
            }
            CommandOutput::Balance {
                total,
                spendable,
                inscribed_sats,
                ..
            } => {
                let mut table = comfy_table::Table::new();
                table.set_header(vec![
                    comfy_table::Cell::new("Type").fg(comfy_table::Color::Cyan),
                    comfy_table::Cell::new("Confirmed (sats)").fg(comfy_table::Color::Green),
                    comfy_table::Cell::new("Trusted Pending (sats)").fg(comfy_table::Color::Yellow),
                    comfy_table::Cell::new("Untrusted Pending (sats)")
                        .fg(comfy_table::Color::Magenta),
                ]);
                table.add_row(vec![
                    comfy_table::Cell::new("Total (Combined)"),
                    comfy_table::Cell::new(total.confirmed.to_string()),
                    comfy_table::Cell::new(total.trusted_pending.to_string()),
                    comfy_table::Cell::new(total.untrusted_pending.to_string()),
                ]);
                if let Some(spendable) = spendable {
                    table.add_row(vec![
                        comfy_table::Cell::new("Spendable (confirmed cardinal)"),
                        comfy_table::Cell::new(spendable.confirmed.to_string()),
                        comfy_table::Cell::new("-"),
                        comfy_table::Cell::new("-"),
                    ]);
                }
                if let Some(sats) = inscribed_sats {
                    format!("{table}\nInscribed sats {sats}")
                } else {
                    format!("{table}\nSpendability unknown in cached data. Run balance --sync.")
                }
            }
            CommandOutput::AccountList { accounts } => {
                let mut table = comfy_table::Table::new();
                table.set_header(vec![
                    comfy_table::Cell::new("Index").fg(comfy_table::Color::Cyan),
                    comfy_table::Cell::new("Label").fg(comfy_table::Color::Green),
                    comfy_table::Cell::new("Taproot Address").fg(comfy_table::Color::Yellow),
                ]);
                for account in accounts {
                    table.add_row(vec![
                        comfy_table::Cell::new(account.index.to_string()),
                        comfy_table::Cell::new(&account.label),
                        comfy_table::Cell::new(&account.taproot_address),
                    ]);
                }
                format!("{table}")
            }
            CommandOutput::AccountUse {
                account_index,
                taproot_address,
                payment_address,
                ..
            } => {
                let mut out = format!("{}  {}\n", style("✓").green().bold(), "Switched account");
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Index").dim(),
                    account_index
                ));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Taproot").dim(),
                    taproot_address
                ));
                if let Some(payment) = payment_address {
                    out.push_str(&format!("  {:<12} {}\n", style("Payment").dim(), payment));
                }
                out
            }
            CommandOutput::TxList { transactions } => {
                let mut table = comfy_table::Table::new();
                table.set_header(vec![
                    comfy_table::Cell::new("TxID").fg(comfy_table::Color::Cyan),
                    comfy_table::Cell::new("Type").fg(comfy_table::Color::Green),
                    comfy_table::Cell::new("Amount (sats)").fg(comfy_table::Color::Yellow),
                    comfy_table::Cell::new("Fee (sats)").fg(comfy_table::Color::Magenta),
                    comfy_table::Cell::new("Confirm Time (UTC)").fg(comfy_table::Color::Blue),
                    comfy_table::Cell::new("Inscription #s").fg(comfy_table::Color::Red),
                ]);

                for tx in transactions {
                    let time_str = tx
                        .confirmation_time
                        .map(|t| {
                            let d = std::time::UNIX_EPOCH + std::time::Duration::from_secs(t);
                            let datetime: chrono::DateTime<chrono::Utc> = d.into();
                            datetime.format("%Y-%m-%d %H:%M:%S").to_string()
                        })
                        .unwrap_or_else(|| "Unconfirmed".to_string());

                    let ins_str = if tx.inscriptions.is_empty() {
                        "-".to_string()
                    } else {
                        tx.inscriptions
                            .iter()
                            .map(|i| format!("#{}", i.number))
                            .collect::<Vec<_>>()
                            .join(", ")
                    };

                    table.add_row(vec![
                        comfy_table::Cell::new(crate::utils::abbreviate(&tx.txid, 6, 6)),
                        comfy_table::Cell::new(&tx.tx_type),
                        comfy_table::Cell::new(tx.amount_sats.to_string()),
                        comfy_table::Cell::new(tx.fee_sats.to_string()),
                        comfy_table::Cell::new(time_str),
                        comfy_table::Cell::new(ins_str),
                    ]);
                }

                format!("{table}")
            }
            CommandOutput::PsbtCreate {
                psbt,
                psbt_sha256,
                dry_run,
            } => {
                let title = if *dry_run {
                    "PSBT Preview (dry-run)"
                } else {
                    "PSBT Created"
                };
                let mut out = format!("{}  {}\n", style("✓").green().bold(), title);
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("SHA-256").dim(),
                    psbt_sha256
                ));
                out.push_str(&format!("  {:<12} {}\n", style("PSBT").dim(), psbt));
                out
            }
            CommandOutput::PsbtAnalyze {
                safe_to_send,
                inscription_risk,
                policy_reasons,
                ..
            } => {
                let mut out = format!("{}  {}\n", style("ℹ").blue().bold(), "PSBT Analysis");
                let risk_style = if *safe_to_send {
                    style(inscription_risk.as_str()).green()
                } else {
                    style(inscription_risk.as_str()).red()
                };
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Safe").dim(),
                    if *safe_to_send { "yes" } else { "no" }
                ));
                out.push_str(&format!("  {:<12} {}\n", style("Risk").dim(), risk_style));
                if !policy_reasons.is_empty() {
                    out.push_str(&format!("  {:<12}\n", style("Reasons").dim()));
                    for r in policy_reasons {
                        out.push_str(&format!("    - {}\n", r));
                    }
                }
                out
            }
            CommandOutput::PsbtSign {
                psbt,
                psbt_sha256,
                dry_run,
                safe_to_send,
                inscription_risk,
                unconfirmed_change_authorizations,
                ..
            } => {
                let title = if *dry_run {
                    "PSBT Sign Preview (dry-run)"
                } else {
                    "PSBT Signed"
                };
                let mut out = format!("{}  {}\n", style("✓").green().bold(), title);
                let risk_style = if *safe_to_send {
                    style(inscription_risk.as_str()).green()
                } else {
                    style(inscription_risk.as_str()).red()
                };
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Safe").dim(),
                    if *safe_to_send { "yes" } else { "no" }
                ));
                out.push_str(&format!("  {:<12} {}\n", style("Risk").dim(), risk_style));
                if !unconfirmed_change_authorizations.is_empty() {
                    out.push_str(&format!(
                        "  {:<12} {} scoped authorization(s)\n",
                        style("Unconfirmed").dim(),
                        unconfirmed_change_authorizations.len()
                    ));
                }
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("SHA-256").dim(),
                    psbt_sha256
                ));
                out.push_str(&format!("  {:<12} {}\n", style("PSBT").dim(), psbt));
                out
            }
            CommandOutput::PsbtBroadcast {
                txid,
                psbt_sha256,
                dry_run,
                safe_to_send,
                inscription_risk,
                ..
            } => {
                let title = if *dry_run {
                    "PSBT Broadcast Preview (dry-run)"
                } else {
                    "PSBT Broadcasted"
                };
                let mut out = format!("{}  {}\n", style("✓").green().bold(), title);
                let risk_style = if *safe_to_send {
                    style(inscription_risk.as_str()).green()
                } else {
                    style(inscription_risk.as_str()).red()
                };
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Safe").dim(),
                    if *safe_to_send { "yes" } else { "no" }
                ));
                out.push_str(&format!("  {:<12} {}\n", style("Risk").dim(), risk_style));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("SHA-256").dim(),
                    psbt_sha256
                ));
                out.push_str(&format!("  {:<12} {}\n", style("TxID").dim(), txid));
                out
            }
            CommandOutput::PsbtSignBatch {
                entries,
                dry_run,
                request_sha256,
                unconfirmed_change_authorizations,
            } => {
                let count = entries.as_array().map_or(0, Vec::len);
                let title = if *dry_run {
                    format!("PSBT Batch Preview (dry-run, {count} entries)")
                } else {
                    format!("PSBT Batch Signed ({count} entries)")
                };
                let mut out = format!("{}  {}\n", style("✓").green().bold(), title);
                out.push_str(&format!(
                    "  {:<16} {}\n",
                    style("Request SHA-256").dim(),
                    request_sha256
                ));
                if !unconfirmed_change_authorizations.is_empty() {
                    out.push_str(&format!(
                        "  {:<16} {} scoped authorization(s)\n",
                        style("Unconfirmed").dim(),
                        unconfirmed_change_authorizations.len()
                    ));
                }
                if let Some(items) = entries.as_array() {
                    for item in items {
                        let id = item.get("id").and_then(Value::as_str).unwrap_or("-");
                        let sha = item
                            .get("psbt_sha256")
                            .and_then(Value::as_str)
                            .unwrap_or("-");
                        out.push_str(&format!("  - {id}: {sha}\n"));
                    }
                }
                out
            }
            CommandOutput::SaleAuthorize {
                psbt,
                psbt_sha256,
                dry_run,
                sighash,
                minimum_proceeds_sats,
                committed_owned_payment_sats,
                carrier_value_sats,
                payment_exclusivity,
                ..
            } => {
                let title = if *dry_run {
                    "Sale Authorization Review (dry-run)"
                } else {
                    "Sale Carrier Disposal Authorized"
                };
                let mut out = format!("{}  {}\n", style("✓").green().bold(), title);
                out.push_str(&format!(
                    "  {:<18} 0x{sighash:02x} ({sighash})\n",
                    style("Sighash").dim()
                ));
                out.push_str(&format!(
                    "  {:<18} {} sats\n",
                    style("Carrier Value").dim(),
                    carrier_value_sats
                ));
                out.push_str(&format!(
                    "  {:<18} {} sats\n",
                    style("Committed Payout").dim(),
                    committed_owned_payment_sats
                ));
                out.push_str(&format!(
                    "  {:<18} {} sats\n",
                    style("Minimum Proceeds").dim(),
                    minimum_proceeds_sats
                ));
                out.push_str(&format!(
                    "  {:<18} {}\n",
                    style("Exclusivity").dim(),
                    payment_exclusivity
                ));
                out.push_str(&format!(
                    "  {:<18} {}\n",
                    style("SHA-256").dim(),
                    psbt_sha256
                ));
                out.push_str(&format!("  {:<18} {}\n", style("PSBT").dim(), psbt));
                out
            }
            CommandOutput::SyncChain { events } => {
                format!(
                    "{}  Synced {} events\n",
                    style("✓").green().bold(),
                    events.len()
                )
            }
            CommandOutput::SyncOrdinals {
                inscriptions,
                ord_indexed_height,
                ..
            } => {
                format!(
                    "{}  Synced {} inscriptions (ord height {})\n",
                    style("✓").green().bold(),
                    inscriptions,
                    ord_indexed_height
                )
            }
            CommandOutput::WaitTxConfirmed {
                txid, waited_secs, ..
            } => {
                format!(
                    "{}  Tx {} confirmed after {}s\n",
                    style("✓").green().bold(),
                    txid,
                    waited_secs
                )
            }
            CommandOutput::WaitBalance {
                confirmed_balance,
                target,
                waited_secs,
                ..
            } => {
                format!(
                    "{}  Target balance {} reached (current: {}) after {}s\n",
                    style("✓").green().bold(),
                    target,
                    confirmed_balance,
                    waited_secs
                )
            }
            CommandOutput::SnapshotSave { snapshot } => {
                format!(
                    "{}  Saved snapshot to {}\n",
                    style("✓").green().bold(),
                    snapshot
                )
            }
            CommandOutput::SnapshotRestore { restored } => {
                format!(
                    "{}  Restored snapshot from {}\n",
                    style("✓").green().bold(),
                    restored
                )
            }
            CommandOutput::SnapshotList { snapshots } => {
                let mut table = comfy_table::Table::new();
                table.set_header(vec![
                    comfy_table::Cell::new("Name").fg(comfy_table::Color::Cyan),
                    comfy_table::Cell::new("Path").fg(comfy_table::Color::Green),
                ]);

                for path_str in snapshots {
                    let path = std::path::Path::new(path_str);
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or(path_str);
                    table.add_row(vec![
                        comfy_table::Cell::new(name),
                        comfy_table::Cell::new(path_str),
                    ]);
                }
                format!("{table}")
            }
            CommandOutput::ConfigShow { config } => {
                let mut table = comfy_table::Table::new();
                table.set_header(vec![
                    comfy_table::Cell::new("Setting").fg(comfy_table::Color::Cyan),
                    comfy_table::Cell::new("Value").fg(comfy_table::Color::Green),
                ]);

                if let Some(obj) = config.as_object() {
                    for (k, v) in obj {
                        let val_str = match v {
                            Value::String(s) => s.clone(),
                            Value::Number(n) => n.to_string(),
                            Value::Bool(b) => b.to_string(),
                            Value::Null => "-".to_string(),
                            _ => v.to_string(),
                        };
                        table.add_row(vec![
                            comfy_table::Cell::new(k),
                            comfy_table::Cell::new(val_str),
                        ]);
                    }
                }
                format!("{table}")
            }
            CommandOutput::ConfigSet { key, value, .. } => {
                format!("{}  Set {} to {}\n", style("✓").green().bold(), key, value)
            }
            CommandOutput::ConfigUnset { key, was_set, .. } => {
                if *was_set {
                    format!("{}  Unset {}\n", style("✓").green().bold(), key)
                } else {
                    format!("{}  {} was not set\n", style("ℹ").blue().bold(), key)
                }
            }
            CommandOutput::LockInfo {
                lock_path,
                locked,
                owner_pid,
                age_secs,
                ..
            } => {
                let mut out = format!("{}  {}\n", style("ℹ").blue().bold(), "Lock Status");
                let status = if *locked {
                    style("Locked").red()
                } else {
                    style("Unlocked").green()
                };
                out.push_str(&format!("  {:<12} {}\n", style("Status").dim(), status));
                out.push_str(&format!("  {:<12} {}\n", style("Path").dim(), lock_path));
                if let Some(pid) = owner_pid {
                    out.push_str(&format!("  {:<12} {}\n", style("Owner PID").dim(), pid));
                }
                if let Some(age) = age_secs {
                    out.push_str(&format!("  {:<12} {}s\n", style("Age").dim(), age));
                }
                out
            }
            CommandOutput::LockClear {
                lock_path, cleared, ..
            } => {
                if *cleared {
                    format!(
                        "{}  Cleared lock at {}\n",
                        style("✓").green().bold(),
                        lock_path
                    )
                } else {
                    format!(
                        "{}  No lock to clear at {}\n",
                        style("ℹ").blue().bold(),
                        lock_path
                    )
                }
            }
            CommandOutput::Doctor { .. } => self.print_doctor(output),
            CommandOutput::Setup {
                config_saved,
                wizard_used,
                profile,
                default_network,
                default_scheme,
                wallet_initialized,
                wallet_mode,
                wallet_phrase,
                ..
            } => {
                let mut out = String::new();
                out.push_str(&format!("{}  Setup complete\n", style("✓").green().bold()));
                out.push_str(&format!(
                    "  {:<15} {}\n",
                    style("Config Saved:").dim(),
                    config_saved
                ));
                out.push_str(&format!(
                    "  {:<15} {}\n",
                    style("Wizard Used:").dim(),
                    wizard_used
                ));
                out.push_str(&format!(
                    "  {:<15} {}\n",
                    style("Profile:").dim(),
                    profile.as_deref().unwrap_or("default")
                ));
                out.push_str(&format!(
                    "  {:<15} {}\n",
                    style("Network:").dim(),
                    default_network
                ));
                out.push_str(&format!(
                    "  {:<15} {}\n",
                    style("Scheme:").dim(),
                    default_scheme
                ));
                if *wallet_initialized {
                    out.push_str(&format!(
                        "  {:<15} {}\n",
                        style("Wallet:").dim(),
                        "Initialized"
                    ));
                    if let Some(mode) = wallet_mode {
                        out.push_str(&format!("  {:<15} {}\n", style("Mode:").dim(), mode));
                    }
                    if let Some(phrase) = wallet_phrase {
                        if phrase == "<hidden; use --reveal to show>" {
                            out.push_str(&format!("  {:<15} {}\n", style("Phrase:").dim(), phrase));
                        } else {
                            out.push_str(&format!(
                                "\n{}\n{}\n",
                                style("Mnemonic Phrase (keep this safe!):").red().bold(),
                                phrase
                            ));
                        }
                    }
                }
                out
            }
            CommandOutput::ScenarioMine {
                blocks,
                address,
                raw_output,
            } => {
                format!(
                    "{}  Mined {} blocks to {}\nOutput:\n{}\n",
                    style("✓").green().bold(),
                    blocks,
                    address,
                    raw_output
                )
            }
            CommandOutput::ScenarioFund {
                address,
                amount_btc,
                txid,
                mine_blocks,
                mine_address,
                generated_blocks,
            } => {
                format!(
                    "{}  Funded {} with {} BTC\nTxID: {}\n{}  Mined {} blocks to {}\nOutput:\n{}\n",
                    style("✓").green().bold(),
                    address,
                    amount_btc,
                    txid,
                    style("✓").green().bold(),
                    mine_blocks,
                    mine_address,
                    generated_blocks
                )
            }
            CommandOutput::ScenarioReset { removed } => {
                let mut out = format!("{}  Scenario Reset\n", style("✓").green().bold());
                for path in removed {
                    out.push_str(&format!("  Removed: {}\n", path));
                }
                out
            }
            CommandOutput::InscriptionList { inscriptions } => {
                self.print_inscription_list(inscriptions)
            }
            CommandOutput::UtxoList {
                reserved_outpoints,
                utxos,
                cached,
                synced,
            } => {
                let mut table = comfy_table::Table::new();
                table.set_header(vec![
                    comfy_table::Cell::new("Outpoint").fg(comfy_table::Color::Cyan),
                    comfy_table::Cell::new("Role").fg(comfy_table::Color::Blue),
                    comfy_table::Cell::new("Value (sats)").fg(comfy_table::Color::Yellow),
                    comfy_table::Cell::new("Conf").fg(comfy_table::Color::Green),
                    comfy_table::Cell::new("Status").fg(comfy_table::Color::Magenta),
                    comfy_table::Cell::new("Address").fg(comfy_table::Color::Cyan),
                ]);
                for u in utxos {
                    let outpoint =
                        format!("{}:{}", crate::utils::abbreviate(&u.txid, 6, 6), u.vout);
                    let role = format!("{}/{}", u.wallet_role, u.keychain);
                    let conf = if u.confirmed {
                        u.confirmations.to_string()
                    } else {
                        "unconfirmed".to_string()
                    };
                    let mut tags = Vec::new();
                    if u.has_inscription || !u.inscription_ids.is_empty() {
                        tags.push("inscribed");
                    }
                    if !u.runes.is_empty() {
                        tags.push("runes");
                    }
                    if u.has_rare_sats {
                        tags.push("rare-sat");
                    }
                    if tags.is_empty() && u.is_inscribed {
                        tags.push("protected");
                    }
                    let status =
                        if reserved_outpoints.contains(&crate::commands::portfolio::outpoint(u)) {
                            "reserved".to_string()
                        } else if !synced {
                            "unverified".to_string()
                        } else if !u.confirmed && tags.is_empty() {
                            "pending".to_string()
                        } else if tags.is_empty() {
                            "spendable".to_string()
                        } else {
                            tags.join(",")
                        };
                    let addr = u
                        .address
                        .as_deref()
                        .map(|a| crate::utils::abbreviate(a, 10, 6))
                        .unwrap_or_else(|| "-".to_string());
                    table.add_row(vec![
                        comfy_table::Cell::new(outpoint),
                        comfy_table::Cell::new(role),
                        comfy_table::Cell::new(u.value_sats.to_string()),
                        comfy_table::Cell::new(conf),
                        comfy_table::Cell::new(status),
                        comfy_table::Cell::new(addr),
                    ]);
                }
                let mode_note = if *synced {
                    "live verified state"
                } else if *cached {
                    "cached local state (pass --sync for live asset verification)"
                } else {
                    "local state"
                };
                format!("{table}\n{}\n", style(format!("({mode_note})")).dim())
            }
            CommandOutput::RuneList {
                runes,
                cached,
                synced,
            } => {
                let mut table = comfy_table::Table::new();
                table.set_header(vec![
                    comfy_table::Cell::new("Rune").fg(comfy_table::Color::Cyan),
                    comfy_table::Cell::new("ID").fg(comfy_table::Color::Blue),
                    comfy_table::Cell::new("Amount").fg(comfy_table::Color::Green),
                    comfy_table::Cell::new("Raw").fg(comfy_table::Color::Yellow),
                ]);
                for r in runes {
                    let formatted = crate::commands::rune::format_rune_display_amount(
                        &r.balance.amount,
                        r.balance.divisibility,
                    );
                    let display_amt = match &r.balance.symbol {
                        Some(sym) => format!("{formatted} {sym}"),
                        None => formatted,
                    };
                    table.add_row(vec![
                        comfy_table::Cell::new(&r.balance.rune),
                        comfy_table::Cell::new(r.balance.id.as_deref().unwrap_or("-")),
                        comfy_table::Cell::new(display_amt),
                        comfy_table::Cell::new(&r.balance.amount),
                    ]);
                }
                let mode_note = if *synced {
                    "live verified state"
                } else if *cached {
                    "cached local state (run 'sync ordinals' or pass --sync for live balances)"
                } else {
                    "local state"
                };
                format!("{table}\n{}\n", style(format!("({mode_note})")).dim())
            }
            CommandOutput::RuneSend {
                psbt,
                psbt_sha256,
                dry_run,
                safe_to_send,
                inscription_risk,
                rune_id,
                amount,
                amount_display,
                fee_sats,
                postage_sats,
                ..
            } => {
                let title = if *dry_run {
                    "Rune Transfer Preview (dry-run)"
                } else {
                    "Rune Transfer PSBT Created"
                };
                let risk_style = if *safe_to_send {
                    style(inscription_risk.as_str()).green()
                } else {
                    style(inscription_risk.as_str()).red()
                };
                let mut out = format!("{}  {}\n", style("✓").green().bold(), title);
                out.push_str(&format!("  {:<12} {}\n", style("Rune ID").dim(), rune_id));
                out.push_str(&format!("  {:<12} {}\n", style("Raw units").dim(), amount));
                if let Some(display) = amount_display {
                    out.push_str(&format!("  {:<12} {}\n", style("Display").dim(), display));
                }
                out.push_str(&format!("  {:<12} {} sats\n", style("Fee").dim(), fee_sats));
                out.push_str(&format!(
                    "  {:<12} {} sats\n",
                    style("Postage").dim(),
                    postage_sats
                ));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Safe").dim(),
                    if *safe_to_send { "yes" } else { "no" }
                ));
                out.push_str(&format!("  {:<12} {}\n", style("Risk").dim(), risk_style));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("SHA-256").dim(),
                    psbt_sha256
                ));
                out.push_str(&format!("  {:<12} {}\n", style("PSBT").dim(), psbt));
                out
            }
            CommandOutput::MessageSign {
                address,
                signature,
                scheme,
                format,
                network,
                ..
            } => {
                let mut out = format!("{}  {}\n", style("✓").green().bold(), "Message Signed");
                out.push_str(&format!("  {:<12} {}\n", style("Address").dim(), address));
                out.push_str(&format!("  {:<12} {}\n", style("Network").dim(), network));
                out.push_str(&format!("  {:<12} {}\n", style("Scheme").dim(), scheme));
                out.push_str(&format!("  {:<12} {}\n", style("Format").dim(), format));
                out.push_str(&format!(
                    "  {:<12} {}\n",
                    style("Signature").dim(),
                    signature
                ));
                out
            }
            CommandOutput::MessageVerify {
                valid,
                address,
                scheme,
                format,
                network,
                reason,
            } => {
                let status = if *valid {
                    style("VALID").green().bold()
                } else {
                    style("INVALID").red().bold()
                };
                let mut out = format!("{}  {}\n", style("BIP-322 Proof:").bold(), status);
                out.push_str(&format!("  {:<12} {}\n", style("Address").dim(), address));
                out.push_str(&format!("  {:<12} {}\n", style("Network").dim(), network));
                out.push_str(&format!("  {:<12} {}\n", style("Scheme").dim(), scheme));
                out.push_str(&format!("  {:<12} {}\n", style("Format").dim(), format));
                if let Some(r) = reason {
                    out.push_str(&format!("  {:<12} {}\n", style("Reason").dim(), r));
                }
                out
            }
            CommandOutput::PolicyShow(loaded) => {
                let mut table = comfy_table::Table::new();
                table.set_header(vec![
                    comfy_table::Cell::new("Guardrail").fg(comfy_table::Color::Cyan),
                    comfy_table::Cell::new("Effective Value").fg(comfy_table::Color::Green),
                ]);
                let eff = &loaded.effective;
                table.add_row(vec![
                    "max_sats_per_tx".to_string(),
                    eff.max_sats_per_tx
                        .map_or_else(|| "unrestricted".to_string(), |v| format!("{v} sats")),
                ]);
                table.add_row(vec![
                    "max_fee_sats".to_string(),
                    eff.max_fee_sats
                        .map_or_else(|| "unrestricted".to_string(), |v| format!("{v} sats")),
                ]);
                table.add_row(vec![
                    "max_fee_rate_sat_vb".to_string(),
                    eff.max_fee_rate_sat_vb
                        .map_or_else(|| "unrestricted".to_string(), |v| format!("{v} sat/vB")),
                ]);
                table.add_row(vec![
                    "allow_broadcast".to_string(),
                    eff.allow_broadcast
                        .map_or_else(|| "unrestricted".to_string(), |v| v.to_string()),
                ]);
                table.add_row(vec![
                    "allow_protected_assets".to_string(),
                    eff.allow_protected_assets
                        .map_or_else(|| "unrestricted".to_string(), |v| v.to_string()),
                ]);
                table.add_row(vec![
                    "allowed_networks".to_string(),
                    eff.allowed_networks.as_ref().map_or_else(
                        || "unrestricted".to_string(),
                        |nets| {
                            nets.iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join(", ")
                        },
                    ),
                ]);
                table.add_row(vec![
                    "allowed_recipients".to_string(),
                    eff.allowed_recipients.as_ref().map_or_else(
                        || "unrestricted".to_string(),
                        |recs| {
                            if recs.is_empty() {
                                "none".to_string()
                            } else {
                                recs.join(", ")
                            }
                        },
                    ),
                ]);
                let mut out = format!("{table}\n\n{}\n", style("Sources:").bold());
                for src in &loaded.sources {
                    let state = if src.loaded { "loaded" } else { "not present" };
                    out.push_str(&format!("  {:<8} {} ({})\n", src.source, src.path, state));
                }
                out
            }
            CommandOutput::Schema(val) => serde_json::to_string_pretty(val).unwrap_or_default(),
            #[cfg(feature = "linked-agents")]
            CommandOutput::IntentFixtureGenerate { .. } => {
                self.print_intent_fixture_generate(output)
            }
            #[cfg(feature = "linked-agents")]
            CommandOutput::IntentFixtureVerify { .. } => self.print_intent_fixture_verify(output),
            #[cfg(feature = "linked-agents")]
            CommandOutput::IntentSend { .. } => self.print_intent_send(output),
            #[cfg(feature = "linked-agents")]
            CommandOutput::IntentWaitReceipt { .. } => self.print_intent_wait_receipt(output),
            #[cfg(feature = "linked-agents")]
            CommandOutput::IntentPairStart { .. } => self.print_intent_pair_start(output),
            #[cfg(feature = "linked-agents")]
            CommandOutput::IntentPairAwaitTimeout { .. } => {
                self.print_intent_pair_await_timeout(output)
            }
            #[cfg(feature = "linked-agents")]
            CommandOutput::IntentPairFinish { .. } => self.print_intent_pair_finish(output),
            #[cfg(feature = "linked-agents")]
            CommandOutput::IntentPairList { .. } => self.print_intent_pair_list(output),
            #[cfg(feature = "linked-agents")]
            CommandOutput::IntentPairShow { .. } => self.print_intent_pair_show(output),
            #[cfg(feature = "linked-agents")]
            CommandOutput::IntentPairStatusUpdate { .. } => {
                self.print_intent_pair_status_update(output)
            }
            CommandOutput::Message(msg) => msg.clone(),
            CommandOutput::RawJson(val) => serde_json::to_string_pretty(val).unwrap_or_default(),
            CommandOutput::Generic(val) => serde_json::to_string_pretty(val).unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AgentPresenter, CommandOutput, HumanPresenter, Presenter};
    #[cfg(feature = "linked-agents")]
    use serde_json::json;

    fn balance() -> super::BtcBalance {
        super::BtcBalance {
            immature: 0,
            trusted_pending: 10,
            untrusted_pending: 20,
            confirmed: 1000,
        }
    }

    fn account() -> zinc_core::Account {
        zinc_core::Account {
            index: 0,
            label: "primary".to_string(),
            taproot_address: "tb1ptaproot".to_string(),
            taproot_public_key: "aa".repeat(32),
            payment_address: Some("tb1qpayment".to_string()),
            payment_public_key: Some("bb".repeat(33)),
        }
    }

    fn tx_item() -> zinc_core::TxItem {
        zinc_core::TxItem {
            txid: "f".repeat(64),
            amount_sats: -2500,
            fee_sats: 250,
            confirmation_time: Some(1_700_000_000),
            tx_type: "send".to_string(),
            inscriptions: vec![zinc_core::history::InscriptionDetails {
                id: "insc1".to_string(),
                number: 42,
                content_type: Some("image/png".to_string()),
            }],
            parent_txids: vec![],
            index: 0,
        }
    }

    fn render_both(output: &CommandOutput) -> String {
        let agent = AgentPresenter::new().render(output);
        serde_json::from_str::<serde_json::Value>(&agent)
            .unwrap_or_else(|e| panic!("agent output must be valid JSON: {e}\n{agent}"));
        let human = HumanPresenter::new(false).render(output);
        assert!(!human.is_empty(), "human output should not be empty");
        human
    }

    #[test]
    fn agent_presenter_message_renders_valid_json_string() {
        let presenter = AgentPresenter::new();
        let rendered = presenter.render(&CommandOutput::Message("OK".to_string()));
        let parsed: serde_json::Value =
            serde_json::from_str(&rendered).expect("agent message should be valid JSON");
        assert_eq!(parsed.as_str(), Some("OK"));
    }

    #[test]
    fn wallet_info_human_lists_profile_and_network() {
        let out = CommandOutput::WalletInfo {
            profile: Some("acct".to_string()),
            version: 3,
            network: "signet".to_string(),
            scheme: "dual".to_string(),
            payment_address_type: "native".to_string(),
            account_index: 0,
            esplora_url: "https://esplora-signet.zincwallet.app".to_string(),
            ord_url: "https://ord-signet.zincwallet.app".to_string(),
            bitcoin_cli: "bitcoin-cli".to_string(),
            bitcoin_cli_args: "-signet".to_string(),
            vault_mode: Some("password_kek".to_string()),
            has_passphrase: true,
            has_persistence: true,
            has_inscriptions: false,
            has_sealed_ord_cache: true,
            updated_at_unix: 1_700_000_000,
        };
        let human = render_both(&out);
        assert!(human.contains("signet"));
        assert!(human.contains("acct"));
        assert!(human.contains("password_kek"));
    }

    #[test]
    fn wallet_init_and_migrate_human_outputs() {
        let init = CommandOutput::WalletInit {
            profile: None,
            version: 3,
            network: "bitcoin".to_string(),
            scheme: "dual".to_string(),
            payment_address_type: "native".to_string(),
            account_index: 0,
            esplora_url: "https://esplora.zincwallet.app".to_string(),
            ord_url: "https://ord.zincwallet.app".to_string(),
            bitcoin_cli: "bitcoin-cli".to_string(),
            bitcoin_cli_args: String::new(),
            vault_mode: Some("password_kek".to_string()),
            has_passphrase: false,
            phrase: "abandon ability able".to_string(),
            words: Some(12),
        };
        let human = render_both(&init);
        assert!(human.contains("Wallet initialized"));
        assert!(human.contains("abandon ability able"));

        let migrate = CommandOutput::WalletMigrate {
            profile: Some("default".to_string()),
            migrated: true,
            already_v3: false,
            previous_version: 1,
            version: 3,
            vault_mode: "password_kek".to_string(),
        };
        let human_mig = render_both(&migrate);
        assert!(human_mig.contains("Migrated profile"));
    }

    #[test]
    fn balance_account_tx_psbt_sync_outputs_render() {
        let bal = CommandOutput::Balance {
            total: balance(),
            spendable: Some(balance()),
            inscribed_sats: Some(546),
            synced: true,
            cached: false,
        };
        assert!(render_both(&bal).contains("Spendable"));

        let accts = CommandOutput::AccountList {
            accounts: vec![account()],
        };
        assert!(render_both(&accts).contains("primary"));

        let txs = CommandOutput::TxList {
            transactions: vec![tx_item()],
        };
        assert!(render_both(&txs).contains("#42"));

        let psbt = CommandOutput::PsbtCreate {
            psbt: "cHNidP8=".to_string(),
            psbt_sha256: "ab".repeat(32),
            dry_run: true,
        };
        assert!(render_both(&psbt).contains("dry-run"));

        let ord = CommandOutput::SyncOrdinals {
            inscriptions: 5,
            ord_indexed_height: 850_000,
            sealed_cache_hit: true,
        };
        assert!(render_both(&ord).contains("Synced 5 inscriptions"));

        let ins = CommandOutput::InscriptionList {
            inscriptions: vec![],
        };
        let agent = AgentPresenter::new().render(&ins);
        serde_json::from_str::<serde_json::Value>(&agent).expect("valid json");

        let utxos = CommandOutput::UtxoList {
            reserved_outpoints: vec![],
            utxos: vec![],
            cached: true,
            synced: false,
        };
        assert!(render_both(&utxos).contains("cached local state"));

        let runes = CommandOutput::RuneList {
            runes: vec![],
            cached: false,
            synced: true,
        };
        assert!(render_both(&runes).contains("live verified state"));

        let rune_send = CommandOutput::RuneSend {
            psbt: "cHNidP8=".to_string(),
            psbt_sha256: "cd".repeat(32),
            dry_run: true,
            safe_to_send: true,
            inscription_risk: "none".to_string(),
            policy_reasons: vec![],
            analysis: serde_json::json!({}),
            rune_id: "840000:1".to_string(),
            amount: "100".to_string(),
            amount_raw: "100".to_string(),
            amount_display: Some("1".to_string()),
            divisibility: Some(2),
            fee_sats: 300,
            vsize: 150,
            postage_sats: 546,
            intent: serde_json::json!({}),
        };
        assert!(render_both(&rune_send).contains("840000:1"));

        let msg_sign = CommandOutput::MessageSign {
            address: "tb1pexample".to_string(),
            message: "hi".to_string(),
            signature: "c2ln".to_string(),
            scheme: "bip322-simple".to_string(),
            format: "bare-base64".to_string(),
            network: "signet".to_string(),
        };
        assert!(render_both(&msg_sign).contains("Message Signed"));

        let msg_verify = CommandOutput::MessageVerify {
            valid: true,
            address: "tb1pexample".to_string(),
            scheme: "bip322-simple".to_string(),
            format: "bare-base64".to_string(),
            network: "signet".to_string(),
            reason: None,
        };
        assert!(render_both(&msg_verify).contains("VALID"));

        let pol = CommandOutput::PolicyShow(crate::policy::LoadedSpendingPolicy {
            effective: crate::policy::SpendingPolicy::default(),
            sources: vec![],
        });
        assert!(render_both(&pol).contains("max_sats_per_tx"));

        let schema = CommandOutput::Schema(serde_json::json!({"schema_version": "1.0"}));
        assert!(render_both(&schema).contains("schema_version"));
    }

    #[cfg(feature = "linked-agents")]
    #[test]
    fn pair_start_human_output_shows_pairing_link_and_qr_section() {
        let out = CommandOutput::IntentPairStart {
            schema_version: "pairing-request-v1".to_string(),
            pairing_id: "a".repeat(64),
            agent_pubkey_hex: "b".repeat(64),
            fingerprint: "aaaaaaaaaaaa".to_string(),
            pairing_uri: "zinc://pair?request=eyJmb28iOiJiYXIifQ".to_string(),
            signed_pairing_request: json!({"request":{"version":1},"signatureHex":"ff"}),
            pairing_request_json: None,
            request_path: "/tmp/request.json".to_string(),
            links_path: "/tmp/links.json".to_string(),
            await_ack: true,
        };
        let rendered = HumanPresenter::new(false).render(&out);
        assert!(rendered.contains("Pairing Link"));
        assert!(rendered.contains("Scan this QR in Zinc wallet:"));
    }
}
