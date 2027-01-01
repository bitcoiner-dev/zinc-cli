use crate::cli::{Cli, SetupArgs};
use crate::config::{load_persisted_config, save_persisted_config, PROFILE_VERSION};
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::paths::validate_profile_name;
use crate::utils::{parse_network, parse_payment_address_type, parse_scheme};
use crate::vault_v3::{load_or_create_ord_cache_key, seal_wallet_v3};
use crate::wallet_service::{
    default_bitcoin_cli, default_bitcoin_cli_args, default_esplora_url, default_ord_url,
    generate_wallet, validate_mnemonic, Profile,
};
use crate::{now_unix, profile_path, service_config, write_profile};
use serde_json::json;

#[derive(Debug, Clone)]
struct SetupValues {
    profile: String,
    data_dir: Option<String>,
    password_env: String,
    default_network: Option<String>,
    default_scheme: Option<String>,
    default_payment_address_type: Option<String>,
    default_esplora_url: Option<String>,
    default_ord_url: Option<String>,
    initialize_wallet: bool,
    restore_mnemonic: Option<String>,
    words: Option<u8>,
}

fn resolve_setup_values(cli: &Cli, args: &SetupArgs) -> Result<SetupValues, AppError> {
    let profile = args
        .profile
        .clone()
        .unwrap_or_else(|| cli.profile.clone().unwrap_or_else(|| "default".to_string()));
    validate_profile_name(&profile)?;
    let data_dir = args
        .data_dir
        .as_ref()
        .map(|path| path.display().to_string());
    let password_env = args.password_env.clone().unwrap_or_else(|| {
        cli.password_env
            .clone()
            .unwrap_or_else(|| "ZINC_WALLET_PASSWORD".to_string())
    });
    let default_network = args.default_network.clone().or(cli.network.clone());
    let default_scheme = args.default_scheme.clone().or(cli.scheme.clone());
    let default_payment_address_type = args
        .default_payment_address_type
        .clone()
        .or(cli.payment_address_type.clone());
    let default_esplora_url = args.default_esplora_url.clone().or(cli.esplora_url.clone());
    let default_ord_url = args.default_ord_url.clone().or(cli.ord_url.clone());

    Ok(SetupValues {
        profile,
        data_dir,
        password_env,
        default_network,
        default_scheme,
        default_payment_address_type,
        default_esplora_url,
        default_ord_url,
        initialize_wallet: args.restore_mnemonic.is_some() || args.words.is_some(),
        restore_mnemonic: args.restore_mnemonic.clone(),
        words: args.words,
    })
}

pub async fn run(cli: &Cli, args: &SetupArgs) -> Result<CommandOutput, AppError> {
    let values = resolve_setup_values(cli, args)?;

    let mut config = load_persisted_config()?;
    config.profile = Some(values.profile.clone());
    config.data_dir.clone_from(&values.data_dir);
    config.password_env = Some(values.password_env.clone());
    config.network.clone_from(&values.default_network);
    config.scheme.clone_from(&values.default_scheme);
    config
        .payment_address_type
        .clone_from(&values.default_payment_address_type);
    config.esplora_url.clone_from(&values.default_esplora_url);
    config.ord_url.clone_from(&values.default_ord_url);
    save_persisted_config(&config)?;

    let network_str = values
        .default_network
        .as_deref()
        .or(cli.network.as_deref())
        .unwrap_or("bitcoin");
    let network = parse_network(network_str)?;
    let scheme_str = values
        .default_scheme
        .as_deref()
        .or(cli.scheme.as_deref())
        .unwrap_or("dual");
    let scheme = parse_scheme(scheme_str)?;
    let payment_address_type_str = values
        .default_payment_address_type
        .as_deref()
        .or(cli.payment_address_type.as_deref())
        .unwrap_or("native");
    let payment_address_type = parse_payment_address_type(payment_address_type_str)?;

    let esplora_url = values
        .default_esplora_url
        .clone()
        .unwrap_or_else(|| default_esplora_url(network).to_string());
    let ord_url = values
        .default_ord_url
        .clone()
        .unwrap_or_else(|| default_ord_url(network).to_string());

    let wallet_result = if values.initialize_wallet {
        let wallet_cli = Cli {
            profile: Some(values.profile.clone()),
            data_dir: values
                .data_dir
                .as_ref()
                .map(std::path::PathBuf::from)
                .or_else(|| cli.data_dir.clone()),
            password_env: Some(values.password_env.clone()),
            password_stdin: cli.password_stdin,
            vault_key_env: cli.vault_key_env.clone(),
            vault_key_file: cli.vault_key_file.clone(),
            reveal: cli.reveal,
            yes: cli.yes,
            agent: cli.agent,
            ascii: cli.ascii,
            correlation_id: cli.correlation_id.clone(),
            log_json: cli.log_json,
            idempotency_key: cli.idempotency_key.clone(),
            network_timeout_secs: cli.network_timeout_secs,
            network_retries: cli.network_retries,
            policy_mode: cli.policy_mode,
            explicit_network: false,
            started_at_unix_ms: cli.started_at_unix_ms,
            network: values.default_network.clone(),
            scheme: values.default_scheme.clone(),
            payment_address_type: values.default_payment_address_type.clone(),
            esplora_url: values.default_esplora_url.clone(),
            ord_url: values.default_ord_url.clone(),
            command: crate::cli::Command::Doctor,
            password: None,
            #[cfg(feature = "mcp")]
            mcp_binding: None,
        };

        let words = values.words.unwrap_or(12);
        if words != 12 && words != 24 {
            return Err(AppError::Invalid(
                "setup --words must be 12 or 24".to_string(),
            ));
        }

        let (phrase, word_count) = if let Some(ref mnemonic) = values.restore_mnemonic {
            let p = mnemonic.trim().to_string();
            if !validate_mnemonic(&p) {
                return Err(AppError::Invalid(
                    "setup restore mnemonic is invalid".to_string(),
                ));
            }
            let count = p.split_whitespace().count();
            (p, count)
        } else {
            let result = generate_wallet(words)
                .map_err(|e| AppError::Internal(format!("failed to generate wallet: {e}")))?;
            (result.phrase.clone(), result.words.len())
        };

        let svc = service_config(&wallet_cli);
        let (encrypted, vault_key) = seal_wallet_v3(&phrase, "", &svc)?;
        let profile_path = profile_path(&wallet_cli)?;
        let _ = load_or_create_ord_cache_key(&profile_path)?;

        let profile = Profile {
            version: PROFILE_VERSION,
            scan_policy_version: crate::config::SCAN_POLICY_VERSION_MAIN_ONLY,
            network,
            scheme,
            payment_address_type,
            account_index: 0,
            esplora_url: esplora_url.clone(),
            ord_url: ord_url.clone(),
            bitcoin_cli: default_bitcoin_cli(),
            bitcoin_cli_args: default_bitcoin_cli_args(),
            encrypted_mnemonic: Some(encrypted),
            vault_key: Some(vault_key),
            has_passphrase: false,
            mode: crate::config::ProfileModeArg::Seed,
            taproot_xpub: None,
            payment_xpub: None,
            watch_address: None,
            account_gap_limit: crate::config::default_gap_limit(),
            address_scan_depth: crate::config::default_scan_depth(),
            accounts: std::collections::BTreeMap::new(),
            updated_at_unix: now_unix(),
        };
        write_profile(&profile_path, &profile)?;

        let display_phrase = if cli.reveal {
            phrase
        } else {
            "<hidden; use --reveal to show>".to_string()
        };

        Some(json!({
            "wallet_initialized": true,
            "mode": if values.restore_mnemonic.is_some() { "restore" } else { "generate" },
            "phrase": display_phrase,
            "word_count": word_count,
        }))
    } else {
        None
    };

    let mut wallet_initialized = false;
    let mut wallet_mode = None;
    let mut wallet_phrase = None;
    let mut wallet_word_count = None;
    if let Some(wallet_info) = wallet_result {
        wallet_initialized = wallet_info["wallet_initialized"].as_bool().unwrap_or(false);
        wallet_mode = wallet_info["mode"].as_str().map(ToString::to_string);
        wallet_phrase = wallet_info["phrase"].as_str().map(ToString::to_string);
        wallet_word_count = wallet_info["word_count"].as_u64().map(|v| v as usize);
    }

    Ok(CommandOutput::Setup {
        config_saved: true,
        wizard_used: false,
        profile: Some(values.profile),
        data_dir: crate::wallet_service::data_dir(&service_config(cli))
            .display()
            .to_string(),
        default_network: network.to_string(),
        default_scheme: scheme.to_string(),
        default_esplora_url: esplora_url,
        default_ord_url: ord_url,
        password_env: values.password_env,
        wallet_requested: values.initialize_wallet,
        wallet_initialized,
        wallet_mode,
        wallet_phrase,
        wallet_word_count,
    })
}
