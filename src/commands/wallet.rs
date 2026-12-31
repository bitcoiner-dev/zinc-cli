use crate::cli::{Cli, WalletAction, WalletArgs};
use crate::config::{load_persisted_config, PROFILE_VERSION};
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::utils::{parse_network, parse_payment_address_type, parse_scheme};
use crate::vault_v3::{
    decrypt_legacy_vault, legacy_vault_version, load_or_create_ord_cache_key,
    resolve_bip39_passphrase, seal_wallet_v3, unseal_wallet_v3,
};
use crate::wallet_service::{
    default_bitcoin_cli, default_bitcoin_cli_args, default_esplora_url, default_ord_url,
    generate_wallet, resolve_runtime_endpoints, validate_mnemonic, Profile, WalletBuilder,
};
use crate::{now_unix, profile_path, read_profile, service_config, wallet_password, write_profile};
use std::collections::BTreeMap;

pub async fn run(cli: &Cli, args: &WalletArgs) -> Result<CommandOutput, AppError> {
    match &args.action {
        WalletAction::Init {
            words,
            network,
            scheme,
            payment_address_type,
            passphrase_env,
            passphrase_stdin,
            overwrite,
        } => {
            let words = words.unwrap_or(12);
            if words != 12 && words != 24 {
                return Err(AppError::Invalid("--words must be 12 or 24".to_string()));
            }

            let passphrase = resolve_bip39_passphrase(
                passphrase_env.as_deref(),
                *passphrase_stdin,
                cli.password_stdin,
            )?;
            let has_passphrase = !passphrase.is_empty();

            let profile_path = profile_path(cli)?;
            if profile_path.exists() && !overwrite {
                return Err(AppError::Invalid(format!(
                    "profile '{}' already exists. Use --overwrite to replace it.",
                    cli.profile.as_deref().unwrap_or("default")
                )));
            }

            let persisted = load_persisted_config().unwrap_or_default();
            let svc = service_config(cli);
            let resolver = crate::config_resolver::ConfigResolver::new(&persisted, &svc);

            let network_arg = match network.as_deref().or(cli.network.as_deref()) {
                Some(n) => parse_network(n)?,
                None => resolver.resolve_network(None).value.into(),
            };
            let scheme_arg = match scheme.as_deref().or(cli.scheme.as_deref()) {
                Some(s) => parse_scheme(s)?,
                None => resolver.resolve_scheme(None).value.into(),
            };
            let payment_address_type_arg = match payment_address_type
                .as_deref()
                .or(cli.payment_address_type.as_deref())
            {
                Some(value) => parse_payment_address_type(value)?,
                None => resolver.resolve_payment_address_type(None).value.into(),
            };

            let esplora_url = cli
                .esplora_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    persisted
                        .esplora_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| default_esplora_url(network_arg).to_string());
            let ord_url = cli
                .ord_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    persisted
                        .ord_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| default_ord_url(network_arg).to_string());

            let wallet = generate_wallet(words)
                .map_err(|e| AppError::Internal(format!("failed to generate wallet: {e}")))?;
            let (encrypted, vault_key) = seal_wallet_v3(&wallet.phrase, &passphrase, &svc)?;
            let vault_mode = vault_key.mode_label().to_string();

            // Provision dedicated random 32-byte ord cache key separate from the vault DEK.
            let _ = load_or_create_ord_cache_key(&profile_path)?;

            let profile = Profile {
                version: PROFILE_VERSION,
                scan_policy_version: crate::config::SCAN_POLICY_VERSION_MAIN_ONLY,
                network: network_arg,
                scheme: scheme_arg,
                payment_address_type: payment_address_type_arg,
                account_index: 0,
                esplora_url: esplora_url.clone(),
                ord_url: ord_url.clone(),
                bitcoin_cli: default_bitcoin_cli(),
                bitcoin_cli_args: default_bitcoin_cli_args(),
                encrypted_mnemonic: Some(encrypted),
                vault_key: Some(vault_key),
                has_passphrase,
                mode: crate::config::ProfileModeArg::Seed,
                taproot_xpub: None,
                payment_xpub: None,
                watch_address: None,
                account_gap_limit: crate::config::default_gap_limit(),
                address_scan_depth: crate::config::default_scan_depth(),
                accounts: BTreeMap::new(),
                updated_at_unix: now_unix(),
            };
            write_profile(&profile_path, &profile)?;

            let phrase = if cli.reveal || !cli.agent {
                wallet.phrase.clone()
            } else {
                "<hidden; use --reveal to show>".to_string()
            };

            Ok(CommandOutput::WalletInit {
                profile: cli.profile.clone(),
                version: PROFILE_VERSION,
                network: network_arg.to_string(),
                scheme: scheme_arg.to_string(),
                payment_address_type: payment_address_type_arg.to_string(),
                account_index: 0,
                esplora_url,
                ord_url,
                bitcoin_cli: default_bitcoin_cli(),
                bitcoin_cli_args: default_bitcoin_cli_args().join(" "),
                vault_mode: Some(vault_mode),
                has_passphrase,
                phrase,
                words: if cli.reveal || !cli.agent {
                    Some(wallet.words.len())
                } else {
                    None
                },
            })
        }
        WalletAction::Import {
            mnemonic,
            taproot_xpub,
            payment_xpub,
            address,
            network,
            scheme,
            payment_address_type,
            passphrase_env,
            passphrase_stdin,
            overwrite,
        } => {
            if let Some(m) = mnemonic {
                if !validate_mnemonic(m) {
                    return Err(AppError::Invalid("invalid mnemonic".to_string()));
                }
            }

            let is_seed_import = mnemonic.is_some();
            let has_taproot_xpub = taproot_xpub.is_some();
            let has_payment_xpub = payment_xpub.is_some();
            let is_address_watch_import = address.is_some();

            if !is_seed_import && (passphrase_env.is_some() || *passphrase_stdin) {
                return Err(AppError::Invalid(
                    "--passphrase-env and --passphrase-stdin are only supported with --mnemonic seed imports"
                        .to_string(),
                ));
            }
            let passphrase = if is_seed_import {
                resolve_bip39_passphrase(
                    passphrase_env.as_deref(),
                    *passphrase_stdin,
                    cli.password_stdin,
                )?
            } else {
                zeroize::Zeroizing::new(String::new())
            };
            let has_passphrase = !passphrase.is_empty();

            if is_seed_import && (has_taproot_xpub || has_payment_xpub || is_address_watch_import) {
                return Err(AppError::Invalid(
                    "Seed import cannot be combined with --taproot-xpub, --payment-xpub, or --address"
                        .to_string(),
                ));
            }
            if !is_seed_import && is_address_watch_import && (has_taproot_xpub || has_payment_xpub)
            {
                return Err(AppError::Invalid(
                    "Address watch import cannot be combined with xpub flags".to_string(),
                ));
            }
            if !is_seed_import && !is_address_watch_import && !has_taproot_xpub {
                return Err(AppError::Invalid(
                    "Provide one of: --mnemonic, --taproot-xpub (or --xpub), or --address"
                        .to_string(),
                ));
            }
            if has_payment_xpub && !has_taproot_xpub {
                return Err(AppError::Invalid(
                    "--payment-xpub requires --taproot-xpub".to_string(),
                ));
            }

            let profile_path = profile_path(cli)?;
            if profile_path.exists() && !overwrite {
                return Err(AppError::Invalid(format!(
                    "profile '{}' already exists. Use --overwrite to replace it.",
                    cli.profile.as_deref().unwrap_or("default")
                )));
            }

            let persisted = load_persisted_config().unwrap_or_default();
            let svc = service_config(cli);
            let resolver = crate::config_resolver::ConfigResolver::new(&persisted, &svc);

            let network_arg = match network.as_deref().or(cli.network.as_deref()) {
                Some(n) => parse_network(n)?,
                None => resolver.resolve_network(None).value.into(),
            };
            let scheme_arg = match scheme.as_deref().or(cli.scheme.as_deref()) {
                Some(s) => parse_scheme(s)?,
                None => {
                    if is_address_watch_import {
                        parse_scheme("unified")?
                    } else {
                        resolver.resolve_scheme(None).value.into()
                    }
                }
            };
            let payment_address_type_arg = match payment_address_type
                .as_deref()
                .or(cli.payment_address_type.as_deref())
            {
                Some(value) => parse_payment_address_type(value)?,
                None => resolver.resolve_payment_address_type(None).value.into(),
            };

            if is_address_watch_import && scheme_arg != crate::config::SchemeArg::Unified {
                return Err(AppError::Invalid(
                    "Address watch import supports unified scheme only".to_string(),
                ));
            }

            let esplora_url = cli
                .esplora_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    persisted
                        .esplora_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| default_esplora_url(network_arg).to_string());
            let ord_url = cli
                .ord_url
                .as_deref()
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(ToString::to_string)
                .or_else(|| {
                    persisted
                        .ord_url
                        .as_deref()
                        .map(str::trim)
                        .filter(|u| !u.is_empty())
                        .map(ToString::to_string)
                })
                .unwrap_or_else(|| default_ord_url(network_arg).to_string());

            let (
                encrypted,
                vault_key,
                mode,
                taproot_xpub_field,
                payment_xpub_field,
                watch_address_field,
            ) = if let Some(m) = mnemonic {
                let (enc, vk) = seal_wallet_v3(m, &passphrase, &svc)?;
                (
                    Some(enc),
                    Some(vk),
                    crate::config::ProfileModeArg::Seed,
                    None,
                    None,
                    None,
                )
            } else if let Some(addr) = address {
                WalletBuilder::from_watch_only(network_arg.into())
                    .with_watch_address(addr)
                    .map_err(|e| AppError::Invalid(format!("invalid watch address: {e}")))?;

                (
                    None,
                    None,
                    crate::config::ProfileModeArg::WatchAddress,
                    None,
                    None,
                    Some(addr.clone()),
                )
            } else {
                (
                    None,
                    None,
                    crate::config::ProfileModeArg::Watch,
                    taproot_xpub.clone(),
                    payment_xpub.clone(),
                    None,
                )
            };

            let vault_mode = vault_key.as_ref().map(|vk| vk.mode_label().to_string());
            let _ = load_or_create_ord_cache_key(&profile_path)?;

            let profile = Profile {
                version: PROFILE_VERSION,
                scan_policy_version: crate::config::SCAN_POLICY_VERSION_MAIN_ONLY,
                network: network_arg,
                scheme: scheme_arg,
                payment_address_type: payment_address_type_arg,
                account_index: 0,
                esplora_url: esplora_url.clone(),
                ord_url: ord_url.clone(),
                bitcoin_cli: default_bitcoin_cli(),
                bitcoin_cli_args: default_bitcoin_cli_args(),
                encrypted_mnemonic: encrypted,
                vault_key,
                has_passphrase,
                mode,
                taproot_xpub: taproot_xpub_field,
                payment_xpub: payment_xpub_field,
                watch_address: watch_address_field,
                account_gap_limit: crate::config::default_gap_limit(),
                address_scan_depth: crate::config::default_scan_depth(),
                accounts: BTreeMap::new(),
                updated_at_unix: now_unix(),
            };
            write_profile(&profile_path, &profile)?;

            Ok(CommandOutput::WalletImport {
                profile: cli.profile.clone(),
                network: network_arg.to_string(),
                scheme: scheme_arg.to_string(),
                payment_address_type: payment_address_type_arg.to_string(),
                account_index: 0,
                esplora_url,
                ord_url,
                vault_mode,
                has_passphrase,
                imported: true,
                phrase: if mnemonic.is_some() && (cli.reveal || !cli.agent) {
                    mnemonic.clone()
                } else {
                    None
                },
            })
        }
        WalletAction::Info => {
            let profile = read_profile(&profile_path(cli)?)?;
            let svc = service_config(cli);

            if svc.explicit_network {
                if let Some(net_str) = svc.network_override {
                    let requested = parse_network(net_str)?;
                    if requested != profile.network {
                        return Err(AppError::Config(format!(
                            "network override '{}' conflicts with existing profile '{}' network '{}'",
                            requested, svc.profile, profile.network
                        )));
                    }
                }
            }

            let runtime_scheme = match svc.scheme_override {
                Some(s) => parse_scheme(s)?,
                None => profile.scheme,
            };
            let runtime_payment_address_type = match svc.payment_address_type_override {
                Some(s) => parse_payment_address_type(s)?,
                None => profile.payment_address_type,
            };
            let (runtime_esplora_url, runtime_ord_url) = resolve_runtime_endpoints(&profile, &svc);

            let state = profile.account_state();
            let vault_mode = profile
                .vault_key
                .as_ref()
                .map(|vk| vk.mode_label().to_string())
                .or_else(|| {
                    profile
                        .encrypted_mnemonic
                        .as_deref()
                        .and_then(legacy_vault_version)
                        .map(|v| format!("legacy_v{v}"))
                });

            Ok(CommandOutput::WalletInfo {
                profile: cli.profile.clone(),
                version: profile.version,
                network: profile.network.to_string(),
                scheme: runtime_scheme.to_string(),
                payment_address_type: runtime_payment_address_type.to_string(),
                account_index: profile.account_index,
                esplora_url: runtime_esplora_url,
                ord_url: runtime_ord_url,
                bitcoin_cli: profile.bitcoin_cli.clone(),
                bitcoin_cli_args: profile.bitcoin_cli_args.join(" "),
                vault_mode,
                has_passphrase: profile.has_passphrase,
                has_persistence: state.persistence_json.is_some(),
                has_inscriptions: state.inscriptions_json.is_some(),
                has_sealed_ord_cache: state.sealed_ord_details_b64.is_some(),
                updated_at_unix: profile.updated_at_unix,
            })
        }
        WalletAction::RevealMnemonic => {
            let profile = read_profile(&profile_path(cli)?)?;
            if profile.mode != crate::config::ProfileModeArg::Seed {
                return Err(AppError::Capability(
                    "This command requires a 'Seed' profile and cannot be performed in 'Watch' mode."
                        .to_string(),
                ));
            }
            let encrypted = profile.encrypted_mnemonic.as_ref().ok_or_else(|| {
                AppError::Config("Seed profile missing encrypted mnemonic".to_string())
            })?;
            let svc = service_config(cli);
            let secret = unseal_wallet_v3(encrypted, profile.vault_key.as_ref(), &svc)?;
            Ok(CommandOutput::RevealMnemonic {
                phrase: secret.phrase.clone(),
                words: secret.words.len(),
            })
        }
        WalletAction::Migrate => {
            let path = profile_path(cli)?;
            let mut profile = read_profile(&path)?;
            let previous_version = profile.version;
            let svc = service_config(cli);

            if profile.mode != crate::config::ProfileModeArg::Seed {
                if profile.version >= PROFILE_VERSION {
                    return Ok(CommandOutput::WalletMigrate {
                        profile: cli.profile.clone(),
                        migrated: false,
                        already_v3: true,
                        previous_version,
                        version: profile.version,
                        vault_mode: "watch".to_string(),
                    });
                }
                profile.version = PROFILE_VERSION;
                profile.updated_at_unix = now_unix();
                let _ = load_or_create_ord_cache_key(&path)?;
                write_profile(&path, &profile)?;
                return Ok(CommandOutput::WalletMigrate {
                    profile: cli.profile.clone(),
                    migrated: true,
                    already_v3: false,
                    previous_version,
                    version: PROFILE_VERSION,
                    vault_mode: "watch".to_string(),
                });
            }

            let encrypted = profile.encrypted_mnemonic.as_ref().ok_or_else(|| {
                AppError::Config("Seed profile missing encrypted mnemonic".to_string())
            })?;

            if let Some(existing_vk) = &profile.vault_key {
                if profile.version >= PROFILE_VERSION {
                    return Ok(CommandOutput::WalletMigrate {
                        profile: cli.profile.clone(),
                        migrated: false,
                        already_v3: true,
                        previous_version,
                        version: profile.version,
                        vault_mode: existing_vk.mode_label().to_string(),
                    });
                }
            }

            // Decrypt legacy v1/v2 password vault and re-encrypt into v3.
            let password = wallet_password(cli)?;
            let plaintext_phrase = decrypt_legacy_vault(encrypted, &password)?;
            if !validate_mnemonic(&plaintext_phrase) {
                return Err(AppError::Config(
                    "decrypted legacy vault does not contain a valid BIP-39 mnemonic".to_string(),
                ));
            }

            let (v3_encrypted, v3_vault_key) = seal_wallet_v3(&plaintext_phrase, "", &svc)?;
            let vault_mode = v3_vault_key.mode_label().to_string();
            let _ = load_or_create_ord_cache_key(&path)?;

            profile.version = PROFILE_VERSION;
            profile.encrypted_mnemonic = Some(v3_encrypted);
            profile.vault_key = Some(v3_vault_key);
            // Clear any legacy unauthenticated inscription caches; sealed cache will populate on next sync.
            for state in profile.accounts.values_mut() {
                state.sealed_ord_details_b64 = None;
            }
            profile.updated_at_unix = now_unix();
            write_profile(&path, &profile)?;

            Ok(CommandOutput::WalletMigrate {
                profile: cli.profile.clone(),
                migrated: true,
                already_v3: false,
                previous_version,
                version: PROFILE_VERSION,
                vault_mode,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::run;
    use crate::cli::{Cli, Command, WalletAction, WalletArgs};
    use crate::load_wallet_session;
    use crate::output::CommandOutput;
    use clap::Parser;

    const TEST_MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[tokio::test]
    async fn bip39_passphrase_changes_derived_address_and_exposes_has_passphrase() {
        let dir = std::env::temp_dir().join(format!("zinc-cli-pp-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let pp_var = format!("ZINC_CLI_TEST_WALLET_PP_{}", std::process::id());
        std::env::set_var(&pp_var, "  pass with spaces  ");

        let mut base_cli = Cli::try_parse_from(["zinc-cli", "--agent", "wallet", "info"]).unwrap();
        base_cli.data_dir = Some(dir.clone());
        base_cli.password = Some("vault-pw".to_string());

        // Import without passphrase into profile "plain"
        let mut plain_cli = base_cli.clone();
        plain_cli.profile = Some("plain".to_string());
        let plain_import = WalletArgs {
            action: WalletAction::Import {
                mnemonic: Some(TEST_MNEMONIC.to_string()),
                taproot_xpub: None,
                payment_xpub: None,
                address: None,
                network: Some("signet".to_string()),
                scheme: Some("dual".to_string()),
                payment_address_type: None,
                passphrase_env: None,
                passphrase_stdin: false,
                overwrite: true,
            },
        };
        let out_plain = run(&plain_cli, &plain_import).await.expect("plain import");
        assert!(matches!(
            out_plain,
            CommandOutput::WalletImport {
                has_passphrase: false,
                ..
            }
        ));

        // Import with passphrase into profile "with_pp"
        let mut pp_cli = base_cli.clone();
        pp_cli.profile = Some("with_pp".to_string());
        let pp_import = WalletArgs {
            action: WalletAction::Import {
                mnemonic: Some(TEST_MNEMONIC.to_string()),
                taproot_xpub: None,
                payment_xpub: None,
                address: None,
                network: Some("signet".to_string()),
                scheme: Some("dual".to_string()),
                payment_address_type: None,
                passphrase_env: Some(pp_var.clone()),
                passphrase_stdin: false,
                overwrite: true,
            },
        };
        let out_pp = run(&pp_cli, &pp_import).await.expect("pp import");
        assert!(matches!(
            out_pp,
            CommandOutput::WalletImport {
                has_passphrase: true,
                ..
            }
        ));

        // WalletInfo must accurately expose has_passphrase on both profiles
        let info_args = WalletArgs {
            action: WalletAction::Info,
        };
        assert!(matches!(
            run(&plain_cli, &info_args).await.unwrap(),
            CommandOutput::WalletInfo {
                has_passphrase: false,
                ..
            }
        ));
        assert!(matches!(
            run(&pp_cli, &info_args).await.unwrap(),
            CommandOutput::WalletInfo {
                has_passphrase: true,
                ..
            }
        ));

        // Loading both sessions must yield distinct BIP-39 seeds / taproot addresses
        let s_plain = load_wallet_session(&plain_cli).expect("load plain");
        let s_pp = load_wallet_session(&pp_cli).expect("load pp");
        let addr_plain = s_plain.wallet.peek_taproot_address(0).to_string();
        let addr_pp = s_pp.wallet.peek_taproot_address(0).to_string();
        assert_ne!(addr_plain, addr_pp);

        // Passphrase flags rejected on watch-only import
        let mut watch_cli = base_cli;
        watch_cli.profile = Some("watch_bad".to_string());
        watch_cli.command = Command::Wallet(WalletArgs {
            action: WalletAction::Info,
        });
        let watch_bad = WalletArgs {
            action: WalletAction::Import {
                mnemonic: None,
                taproot_xpub: None,
                payment_xpub: None,
                address: Some(addr_plain),
                network: Some("signet".to_string()),
                scheme: Some("unified".to_string()),
                payment_address_type: None,
                passphrase_env: Some(pp_var.clone()),
                passphrase_stdin: false,
                overwrite: true,
            },
        };
        assert!(run(&watch_cli, &watch_bad).await.is_err());

        std::env::remove_var(&pp_var);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
