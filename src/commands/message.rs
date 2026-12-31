use crate::cli::{Cli, MessageAction, MessageArgs, MessageProofFormatArg};
use crate::config::NetworkArg;
use crate::error::AppError;
use crate::output::CommandOutput;
use crate::utils::parse_network;
use crate::{load_wallet_session, profile_path, read_profile};
use bitcoin::address::NetworkUnchecked;
use bitcoin::Address;
use std::io::Read;
use std::str::FromStr;
use zinc_core::message_signing::{
    verify_simple, MessageEncoding, MessageSigningError, SimpleMessageRequestV1, SimpleProofFormat,
    SimpleProofScheme,
};

const MAX_MESSAGE_STDIN_BYTES: usize = 64 * 1024;

pub async fn run(cli: &Cli, args: &MessageArgs) -> Result<CommandOutput, AppError> {
    match &args.action {
        MessageAction::Sign {
            address,
            message,
            message_stdin,
            format,
        } => {
            let message = resolve_message_input(cli, message.as_deref(), *message_stdin)?;
            let session = load_wallet_session(cli)?;
            session.require_seed_mode()?;
            let network = session.profile.network;
            let btc_network: bitcoin::Network = network.into();

            let parsed = parse_address_for_network(address, btc_network)?;
            let scheme = infer_simple_scheme(&parsed)?;
            let proof_format = resolve_sign_format(*format, scheme)?;

            let request = SimpleMessageRequestV1 {
                version: 1,
                scheme,
                address: address.clone(),
                message: message.clone(),
                encoding: MessageEncoding::Utf8,
                format: proof_format,
            };

            let signature = session
                .wallet
                .sign_message_simple(&request)
                .map_err(map_message_signing_error)?;

            Ok(CommandOutput::MessageSign {
                address: address.clone(),
                message,
                signature,
                scheme: scheme_label(scheme).to_string(),
                format: format_label(proof_format).to_string(),
                network: network.to_string(),
            })
        }
        MessageAction::Verify {
            address,
            message,
            message_stdin,
            signature,
            format,
        } => {
            let message = resolve_message_input(cli, message.as_deref(), *message_stdin)?;
            let network = resolve_verify_network(cli, address)?;
            let btc_network: bitcoin::Network = network.into();

            let parsed = parse_address_for_network(address, btc_network)?;
            let scheme = infer_simple_scheme(&parsed)?;
            let proof_format = resolve_verify_format(*format, scheme, signature)?;

            let request = SimpleMessageRequestV1 {
                version: 1,
                scheme,
                address: address.clone(),
                message,
                encoding: MessageEncoding::Utf8,
                format: proof_format,
            };

            match verify_simple(&request, btc_network, signature) {
                Ok(()) => Ok(CommandOutput::MessageVerify {
                    valid: true,
                    address: address.clone(),
                    scheme: scheme_label(scheme).to_string(),
                    format: format_label(proof_format).to_string(),
                    network: network.to_string(),
                    reason: None,
                }),
                Err(MessageSigningError::InvalidProof) => Ok(CommandOutput::MessageVerify {
                    valid: false,
                    address: address.clone(),
                    scheme: scheme_label(scheme).to_string(),
                    format: format_label(proof_format).to_string(),
                    network: network.to_string(),
                    reason: Some("invalid BIP-322 simple signature proof".to_string()),
                }),
                Err(err) => Err(map_message_signing_error(err)),
            }
        }
    }
}

fn resolve_message_input(
    cli: &Cli,
    message: Option<&str>,
    message_stdin: bool,
) -> Result<String, AppError> {
    if message_stdin && cli.password_stdin {
        return Err(AppError::Invalid(
            "--password-stdin cannot be combined with --message-stdin".to_string(),
        ));
    }
    match (message, message_stdin) {
        (Some(_), true) => Err(AppError::Invalid(
            "specify exactly one of --message or --message-stdin".to_string(),
        )),
        (None, false) => Err(AppError::Invalid(
            "missing message: specify --message <text> or --message-stdin".to_string(),
        )),
        (Some(text), false) => Ok(text.to_string()),
        (None, true) => {
            let mut raw = Vec::new();
            std::io::stdin()
                .take((MAX_MESSAGE_STDIN_BYTES + 1) as u64)
                .read_to_end(&mut raw)
                .map_err(|e| {
                    AppError::Invalid(format!("failed to read message from stdin: {e}"))
                })?;
            if raw.len() > MAX_MESSAGE_STDIN_BYTES {
                return Err(AppError::Invalid(format!(
                    "message from stdin exceeds maximum size of {MAX_MESSAGE_STDIN_BYTES} bytes"
                )));
            }
            String::from_utf8(raw).map_err(|e| {
                AppError::Invalid(format!("message from stdin is not valid UTF-8: {e}"))
            })
        }
    }
}

fn parse_address_for_network(
    address: &str,
    network: bitcoin::Network,
) -> Result<Address, AppError> {
    Address::<NetworkUnchecked>::from_str(address)
        .map_err(|e| AppError::Invalid(format!("invalid Bitcoin address '{address}': {e}")))?
        .require_network(network)
        .map_err(|e| {
            AppError::Invalid(format!(
                "address '{address}' does not match network '{network}': {e}"
            ))
        })
}

fn infer_simple_scheme(address: &Address) -> Result<SimpleProofScheme, AppError> {
    let script = address.script_pubkey();
    if script.is_p2wpkh() || script.is_p2tr() {
        Ok(SimpleProofScheme::Bip322Simple)
    } else if script.is_p2sh() {
        Ok(SimpleProofScheme::Bip322P2shP2wpkh)
    } else {
        Err(AppError::Invalid(
            "BIP-322 simple proofs support P2WPKH (bech32), P2TR (bech32m), and P2SH-P2WPKH addresses only"
                .to_string(),
        ))
    }
}

fn resolve_sign_format(
    requested: Option<MessageProofFormatArg>,
    scheme: SimpleProofScheme,
) -> Result<SimpleProofFormat, AppError> {
    let format = match requested {
        Some(MessageProofFormatArg::Prefixed) => SimpleProofFormat::Prefixed,
        Some(MessageProofFormatArg::BareBase64) | None => SimpleProofFormat::BareBase64,
    };
    if scheme == SimpleProofScheme::Bip322P2shP2wpkh && format != SimpleProofFormat::BareBase64 {
        return Err(AppError::Invalid(
            "P2SH-P2WPKH BIP-322 compatibility proofs only support --format bare-base64"
                .to_string(),
        ));
    }
    Ok(format)
}

fn resolve_verify_format(
    requested: Option<MessageProofFormatArg>,
    scheme: SimpleProofScheme,
    signature: &str,
) -> Result<SimpleProofFormat, AppError> {
    let format = match requested {
        Some(MessageProofFormatArg::Prefixed) => SimpleProofFormat::Prefixed,
        Some(MessageProofFormatArg::BareBase64) => SimpleProofFormat::BareBase64,
        None => {
            if signature.starts_with("smp") && scheme == SimpleProofScheme::Bip322Simple {
                SimpleProofFormat::Prefixed
            } else {
                SimpleProofFormat::BareBase64
            }
        }
    };
    if scheme == SimpleProofScheme::Bip322P2shP2wpkh && format != SimpleProofFormat::BareBase64 {
        return Err(AppError::Invalid(
            "P2SH-P2WPKH BIP-322 compatibility proofs only support --format bare-base64"
                .to_string(),
        ));
    }
    Ok(format)
}

/// Resolve network for standalone offline `message verify`:
/// 1. Explicit `--network` / `ZINC_CLI_NETWORK` if provided.
/// 2. Existing profile network if a profile exists and matches the address.
/// 3. Inferred directly from the Bitcoin address prefix (so no wallet profile is required).
fn resolve_verify_network(cli: &Cli, address: &str) -> Result<NetworkArg, AppError> {
    if cli.explicit_network {
        if let Some(net) = cli.network.as_deref() {
            return parse_network(net);
        }
    }

    let unchecked = Address::<NetworkUnchecked>::from_str(address)
        .map_err(|e| AppError::Invalid(format!("invalid Bitcoin address '{address}': {e}")))?;

    if let Ok(path) = profile_path(cli) {
        if let Ok(profile) = read_profile(&path) {
            let net: bitcoin::Network = profile.network.into();
            if unchecked.is_valid_for_network(net) {
                return Ok(profile.network);
            }
        }
    }

    for candidate in [
        NetworkArg::Bitcoin,
        NetworkArg::Regtest,
        NetworkArg::Signet,
        NetworkArg::Testnet,
    ] {
        let net: bitcoin::Network = candidate.into();
        if unchecked.is_valid_for_network(net) {
            return Ok(candidate);
        }
    }

    Err(AppError::Invalid(format!(
        "could not determine Bitcoin network for address '{address}'"
    )))
}

fn scheme_label(scheme: SimpleProofScheme) -> &'static str {
    match scheme {
        SimpleProofScheme::Bip322Simple => "bip322-simple",
        SimpleProofScheme::Bip322P2shP2wpkh => "bip322-p2sh-p2wpkh",
    }
}

fn format_label(format: SimpleProofFormat) -> &'static str {
    match format {
        SimpleProofFormat::BareBase64 => "bare-base64",
        SimpleProofFormat::Prefixed => "prefixed",
    }
}

fn map_message_signing_error(err: MessageSigningError) -> AppError {
    match err {
        MessageSigningError::InvalidRequest => {
            AppError::Invalid("invalid BIP-322 message request".to_string())
        }
        MessageSigningError::UnsupportedScript => AppError::Invalid(
            "unsupported address script type for BIP-322 simple proof".to_string(),
        ),
        MessageSigningError::AddressNotOwned => {
            AppError::NotFound("address is not owned by the active wallet account".to_string())
        }
        MessageSigningError::InvalidProof => {
            AppError::Invalid("invalid BIP-322 simple signature proof".to_string())
        }
        MessageSigningError::CapabilityMissing => AppError::Capability(
            "message signing requires a Seed profile and cannot be performed in Watch mode"
                .to_string(),
        ),
        MessageSigningError::InvalidSelection => {
            AppError::Invalid("invalid message signing selection".to_string())
        }
        MessageSigningError::BackendUnavailable => {
            AppError::Network("backend unavailable for message signing".to_string())
        }
        MessageSigningError::FundsSpentOrStale => {
            AppError::Invalid("referenced funds are spent or stale".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zinc_core::{AddressScheme, Network, WalletBuilder, ZincMnemonic};

    const TEST_MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    #[test]
    fn bip322_simple_sign_and_verify_roundtrip_taproot_and_segwit() {
        let mnemonic = ZincMnemonic::parse(TEST_MNEMONIC).expect("mnemonic");
        let wallet = WalletBuilder::from_mnemonic(Network::Signet, &mnemonic)
            .with_scheme(AddressScheme::Dual)
            .build()
            .expect("wallet");

        let taproot_addr = wallet.peek_taproot_address(0).to_string();
        let payment_addr = wallet
            .peek_payment_address(0)
            .expect("payment addr")
            .to_string();

        for (addr, fmt) in [
            (taproot_addr.clone(), SimpleProofFormat::BareBase64),
            (taproot_addr, SimpleProofFormat::Prefixed),
            (payment_addr, SimpleProofFormat::BareBase64),
        ] {
            let req = SimpleMessageRequestV1 {
                version: 1,
                scheme: SimpleProofScheme::Bip322Simple,
                address: addr.clone(),
                message: "  exact message with spaces  ".to_string(),
                encoding: MessageEncoding::Utf8,
                format: fmt,
            };
            let sig = wallet.sign_message_simple(&req).expect("sign");
            verify_simple(&req, Network::Signet, &sig).expect("verify ok");

            // Tampered message must fail with InvalidProof.
            let mut bad_req = req.clone();
            bad_req.message = "exact message with spaces".to_string();
            assert_eq!(
                verify_simple(&bad_req, Network::Signet, &sig),
                Err(MessageSigningError::InvalidProof)
            );
        }
    }
}
