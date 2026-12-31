//! Version-3 vault management, DEK wrapping/unlocking, legacy v1/v2 migration,
//! and dedicated Ord sealed-cache key lifecycle.

use crate::config::ServiceConfig;
use crate::error::AppError;
use crate::paths::{ord_cache_key_path, write_secure_file};
use crate::wallet_service::wallet_password;
use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use zeroize::Zeroizing;
use zinc_core::{
    decrypt_wallet_secret_with_key, encrypt_wallet_secret_with_key, generate_vault_key_hex,
    vault::derive_argon2id_key, WalletSecret,
};

pub const DEFAULT_VAULT_KEY_ENV: &str = "ZINC_WALLET_KEY";

pub const ARGON2_V3_MEMORY_KIB: u32 = 65_536;
pub const ARGON2_V3_ITERATIONS: u32 = 3;
pub const ARGON2_V3_PARALLELISM: u32 = 1;

const LEGACY_V1_MEMORY_KIB: u32 = 65_536;
const LEGACY_V1_ITERATIONS: u32 = 3;
const LEGACY_V1_PARALLELISM: u32 = 1;

const LEGACY_V2_MEMORY_KIB: u32 = 32_768;
const LEGACY_V2_ITERATIONS: u32 = 1;
const LEGACY_V2_PARALLELISM: u32 = 1;

/// How the profile's 256-bit v3 Data Encryption Key (DEK) is obtained at unlock time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum VaultKeyEnvelope {
    /// Random 256-bit DEK wrapped with AES-256-GCM under an Argon2id KEK derived from a password.
    PasswordKek {
        salt_b64: String,
        nonce_b64: String,
        wrapped_dek_b64: String,
        memory_kib: u32,
        iterations: u32,
        parallelism: u32,
    },
    /// Raw 256-bit hex DEK supplied via environment variable (`key_env`, default `ZINC_WALLET_KEY`)
    /// or a 0600 key file (`key_file`), bypassing Argon2 for fast headless agent loops.
    ExternalKey {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_env: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_file: Option<String>,
    },
}

impl VaultKeyEnvelope {
    pub fn mode_label(&self) -> &'static str {
        match self {
            Self::PasswordKek { .. } => "password_kek",
            Self::ExternalKey {
                key_file: Some(_), ..
            } => "key_file",
            Self::ExternalKey { .. } => "key_env",
        }
    }
}

#[derive(Debug, Deserialize)]
struct LegacyEncryptedVault {
    salt: String,
    nonce: String,
    ciphertext: String,
    version: u8,
}

/// Returns `Some(1)` or `Some(2)` if `encrypted_json` is a legacy zinc-core v1/v2 password vault.
pub fn legacy_vault_version(encrypted_json: &str) -> Option<u8> {
    let parsed: LegacyEncryptedVault = serde_json::from_str(encrypted_json).ok()?;
    if parsed.version == 1 || parsed.version == 2 {
        Some(parsed.version)
    } else {
        None
    }
}

/// Decrypt a legacy zinc-core 0.1-0.4 v1 or v2 password-encrypted vault.
///
/// Format:
/// - v1: Argon2id(65536 KiB, 3 iter, 1 par), salt = UTF-8 bytes of `salt` field
/// - v2: Argon2id(32768 KiB, 1 iter, 1 par), salt = UTF-8 bytes of `salt` field
/// - Cipher: AES-256-GCM with standard-base64 `nonce` (12B) and `ciphertext`.
pub fn decrypt_legacy_vault(
    encrypted_json: &str,
    password: &str,
) -> Result<Zeroizing<String>, AppError> {
    let parsed: LegacyEncryptedVault = serde_json::from_str(encrypted_json)
        .map_err(|e| AppError::Config(format!("failed to parse legacy vault json: {e}")))?;

    let (memory_kib, iterations, parallelism) = match parsed.version {
        1 => (
            LEGACY_V1_MEMORY_KIB,
            LEGACY_V1_ITERATIONS,
            LEGACY_V1_PARALLELISM,
        ),
        2 => (
            LEGACY_V2_MEMORY_KIB,
            LEGACY_V2_ITERATIONS,
            LEGACY_V2_PARALLELISM,
        ),
        other => {
            return Err(AppError::Config(format!(
                "unsupported legacy vault version {other}; expected version 1 or 2"
            )));
        }
    };

    let nonce_bytes = B64
        .decode(&parsed.nonce)
        .map_err(|e| AppError::Config(format!("invalid legacy vault nonce base64: {e}")))?;
    if nonce_bytes.len() != 12 {
        return Err(AppError::Config(
            "invalid legacy vault nonce length (expected 12 bytes)".to_string(),
        ));
    }
    let ciphertext = B64
        .decode(&parsed.ciphertext)
        .map_err(|e| AppError::Config(format!("invalid legacy vault ciphertext base64: {e}")))?;

    let key = derive_argon2id_key(
        password.as_bytes(),
        parsed.salt.as_bytes(),
        memory_kib,
        iterations,
        parallelism,
        32,
    )
    .map_err(|e| AppError::Auth(format!("legacy key derivation failed: {e}")))?;

    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|e| AppError::Internal(format!("cipher init failed: {e}")))?;
    let nonce = Nonce::try_from(nonce_bytes.as_slice())
        .map_err(|_| AppError::Auth("invalid legacy vault nonce".to_string()))?;
    let plaintext =
        Zeroizing::new(cipher.decrypt(&nonce, ciphertext.as_slice()).map_err(|_| {
            AppError::Auth(
                "legacy vault decrypt failed (wrong password or corrupted vault)".to_string(),
            )
        })?);

    let utf8 = String::from_utf8(plaintext.to_vec())
        .map_err(|e| AppError::Config(format!("legacy vault plaintext is not valid UTF-8: {e}")))?;
    Ok(Zeroizing::new(utf8))
}

fn validate_hex_key(raw: &str, source_label: &str) -> Result<Zeroizing<String>, AppError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 {
        return Err(AppError::Auth(format!(
            "vault key from {source_label} must be 32 bytes (64 hex chars), got {} chars",
            trimmed.len()
        )));
    }
    let mut bytes = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(trimmed, &mut *bytes).map_err(|e| {
        AppError::Auth(format!(
            "vault key from {source_label} is not valid hex: {e}"
        ))
    })?;
    Ok(Zeroizing::new(trimmed.to_ascii_lowercase()))
}

fn check_key_file_permissions(path: &Path) -> Result<(), AppError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = fs::metadata(path).map_err(|e| {
            AppError::Auth(format!(
                "failed to stat vault key file {}: {e}",
                path.display()
            ))
        })?;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(AppError::Config(format!(
                "vault key file {} has overly permissive mode {:04o}; set permissions to 0600",
                path.display(),
                mode
            )));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn read_key_from_file(path: &Path, create_if_missing: bool) -> Result<Zeroizing<String>, AppError> {
    if !path.exists() {
        if create_if_missing {
            let generated = generate_vault_key_hex();
            if let Some(parent) = path.parent() {
                crate::paths::create_secure_dir_all(parent).map_err(|e| {
                    AppError::Config(format!(
                        "failed to create directory for vault key file {}: {e}",
                        path.display()
                    ))
                })?;
            }
            write_secure_file(path, format!("{}\n", generated.as_str()).as_bytes()).map_err(
                |e| {
                    AppError::Config(format!(
                        "failed to write vault key file {}: {e}",
                        path.display()
                    ))
                },
            )?;
            return Ok(generated);
        }
        return Err(AppError::Auth(format!(
            "vault key file not found: {}",
            path.display()
        )));
    }
    check_key_file_permissions(path)?;
    let contents = Zeroizing::new(fs::read_to_string(path).map_err(|e| {
        AppError::Auth(format!(
            "failed to read vault key file {}: {e}",
            path.display()
        ))
    })?);
    validate_hex_key(&contents, &format!("file {}", path.display()))
}

fn read_key_from_env(var_name: &str) -> Result<Zeroizing<String>, AppError> {
    let raw = std::env::var(var_name).map_err(|_| {
        AppError::Auth(format!(
            "vault key missing (set environment variable {var_name}, or pass --vault-key-env / --vault-key-file)"
        ))
    })?;
    let raw = Zeroizing::new(raw);
    validate_hex_key(&raw, &format!("env {var_name}"))
}

fn wrap_dek_with_password(dek_hex: &str, password: &str) -> Result<VaultKeyEnvelope, AppError> {
    let mut dek_bytes = Zeroizing::new([0u8; 32]);
    hex::decode_to_slice(dek_hex.trim(), &mut *dek_bytes)
        .map_err(|e| AppError::Internal(format!("invalid generated DEK hex: {e}")))?;

    let mut salt = [0u8; 16];
    getrandom::getrandom(&mut salt)
        .map_err(|e| AppError::Internal(format!("failed to generate KDF salt: {e}")))?;
    let mut nonce_bytes = [0u8; 12];
    getrandom::getrandom(&mut nonce_bytes)
        .map_err(|e| AppError::Internal(format!("failed to generate wrap nonce: {e}")))?;

    let kek = derive_argon2id_key(
        password.as_bytes(),
        &salt,
        ARGON2_V3_MEMORY_KIB,
        ARGON2_V3_ITERATIONS,
        ARGON2_V3_PARALLELISM,
        32,
    )
    .map_err(|e| AppError::Internal(format!("failed to derive KEK: {e}")))?;

    let cipher = Aes256Gcm::new_from_slice(&kek)
        .map_err(|e| AppError::Internal(format!("failed to initialize KEK cipher: {e}")))?;
    let nonce = Nonce::from(nonce_bytes);
    let wrapped = cipher
        .encrypt(&nonce, dek_bytes.as_slice())
        .map_err(|e| AppError::Internal(format!("failed to wrap DEK: {e}")))?;

    Ok(VaultKeyEnvelope::PasswordKek {
        salt_b64: B64.encode(salt),
        nonce_b64: B64.encode(nonce_bytes),
        wrapped_dek_b64: B64.encode(wrapped),
        memory_kib: ARGON2_V3_MEMORY_KIB,
        iterations: ARGON2_V3_ITERATIONS,
        parallelism: ARGON2_V3_PARALLELISM,
    })
}

fn unwrap_dek_with_password(
    envelope: &VaultKeyEnvelope,
    password: &str,
) -> Result<Zeroizing<String>, AppError> {
    let VaultKeyEnvelope::PasswordKek {
        salt_b64,
        nonce_b64,
        wrapped_dek_b64,
        memory_kib,
        iterations,
        parallelism,
    } = envelope
    else {
        return Err(AppError::Internal(
            "expected password_kek vault envelope".to_string(),
        ));
    };

    let salt = B64
        .decode(salt_b64)
        .map_err(|e| AppError::Config(format!("invalid vault KDF salt base64: {e}")))?;
    let nonce_bytes = B64
        .decode(nonce_b64)
        .map_err(|e| AppError::Config(format!("invalid vault wrap nonce base64: {e}")))?;
    if nonce_bytes.len() != 12 {
        return Err(AppError::Config(
            "invalid vault wrap nonce length".to_string(),
        ));
    }
    let wrapped = B64
        .decode(wrapped_dek_b64)
        .map_err(|e| AppError::Config(format!("invalid wrapped DEK base64: {e}")))?;

    let kek = derive_argon2id_key(
        password.as_bytes(),
        &salt,
        *memory_kib,
        *iterations,
        *parallelism,
        32,
    )
    .map_err(|e| AppError::Auth(format!("vault KDF failed: {e}")))?;

    let cipher = Aes256Gcm::new_from_slice(&kek)
        .map_err(|e| AppError::Internal(format!("cipher init failed: {e}")))?;
    let nonce = Nonce::try_from(nonce_bytes.as_slice())
        .map_err(|_| AppError::Auth("invalid vault wrap nonce".to_string()))?;
    let dek_bytes = Zeroizing::new(cipher.decrypt(&nonce, wrapped.as_slice()).map_err(|_| {
        AppError::Auth("wallet decrypt failed (wrong password or corrupted vault)".to_string())
    })?);
    if dek_bytes.len() != 32 {
        return Err(AppError::Config(
            "unwrapped DEK has invalid length (expected 32 bytes)".to_string(),
        ));
    }
    Ok(Zeroizing::new(hex::encode(&*dek_bytes)))
}

/// Resolve or create a v3 DEK + envelope according to CLI flags / env vars.
///
/// Mode selection:
/// 1. `--vault-key-file` -> `ExternalKey { key_file }` (creates 0600 file if missing)
/// 2. `--vault-key-env` -> `ExternalKey { key_env }`
/// 3. `ZINC_WALLET_KEY` set AND no explicit password source -> `ExternalKey { key_env: Some("ZINC_WALLET_KEY") }`
/// 4. Default -> `PasswordKek` (random 256-bit DEK wrapped under Argon2id password KEK)
pub fn create_dek_for_config(
    config: &ServiceConfig<'_>,
) -> Result<(Zeroizing<String>, VaultKeyEnvelope), AppError> {
    if let Some(key_file) = config.vault_key_file {
        let dek_hex = read_key_from_file(key_file, true)?;
        let envelope = VaultKeyEnvelope::ExternalKey {
            key_env: None,
            key_file: Some(key_file.display().to_string()),
        };
        return Ok((dek_hex, envelope));
    }

    if let Some(key_env) = config.vault_key_env {
        let dek_hex = read_key_from_env(key_env)?;
        let envelope = VaultKeyEnvelope::ExternalKey {
            key_env: Some(key_env.to_string()),
            key_file: None,
        };
        return Ok((dek_hex, envelope));
    }

    let has_password_source = config.password_override.is_some()
        || config.password_stdin
        || std::env::var_os(config.password_env).is_some();

    if !has_password_source && std::env::var_os(DEFAULT_VAULT_KEY_ENV).is_some() {
        let dek_hex = read_key_from_env(DEFAULT_VAULT_KEY_ENV)?;
        let envelope = VaultKeyEnvelope::ExternalKey {
            key_env: Some(DEFAULT_VAULT_KEY_ENV.to_string()),
            key_file: None,
        };
        return Ok((dek_hex, envelope));
    }

    let password = wallet_password(config)?;
    let dek_hex = generate_vault_key_hex();
    let envelope = wrap_dek_with_password(&dek_hex, &password)?;
    Ok((dek_hex, envelope))
}

/// Unlock an existing v3 DEK from its `VaultKeyEnvelope`.
pub fn unlock_dek(
    envelope: &VaultKeyEnvelope,
    config: &ServiceConfig<'_>,
) -> Result<Zeroizing<String>, AppError> {
    match envelope {
        VaultKeyEnvelope::PasswordKek { .. } => {
            let password = wallet_password(config)?;
            unwrap_dek_with_password(envelope, &password)
        }
        VaultKeyEnvelope::ExternalKey { key_env, key_file } => {
            if let Some(override_file) = config.vault_key_file {
                return read_key_from_file(override_file, false);
            }
            if let Some(override_env) = config.vault_key_env {
                return read_key_from_env(override_env);
            }
            if let Some(path_str) = key_file {
                return read_key_from_file(Path::new(path_str), false);
            }
            let env_name = key_env.as_deref().unwrap_or(DEFAULT_VAULT_KEY_ENV);
            read_key_from_env(env_name)
        }
    }
}

/// Read and validate an optional BIP-39 passphrase for `wallet init` / `wallet import`.
///
/// Exact semantics matching `zinc-core`:
/// - Passphrases are NEVER trimmed or normalized by the CLI (leading/trailing spaces and
///   internal whitespace are preserved verbatim and passed to `zinc-core`).
/// - When `--passphrase-stdin` is used, only a single trailing `\n` (or `\r\n`) line
///   terminator is removed from the read line.
/// - `--passphrase-stdin` is mutually exclusive with `--passphrase-env`, `--password-stdin`,
///   and `--psbt-stdin`.
pub fn resolve_bip39_passphrase(
    passphrase_env: Option<&str>,
    passphrase_stdin: bool,
    password_stdin: bool,
) -> Result<Zeroizing<String>, AppError> {
    if passphrase_env.is_some() && passphrase_stdin {
        return Err(AppError::Invalid(
            "--passphrase-env cannot be combined with --passphrase-stdin".to_string(),
        ));
    }
    if passphrase_stdin && password_stdin {
        return Err(AppError::Invalid(
            "--passphrase-stdin cannot be combined with --password-stdin".to_string(),
        ));
    }

    let passphrase = if let Some(var_name) = passphrase_env {
        let raw = std::env::var(var_name).map_err(|_| {
            AppError::Auth(format!(
                "BIP-39 passphrase environment variable {var_name} is not set"
            ))
        })?;
        Zeroizing::new(raw)
    } else if passphrase_stdin {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map_err(|e| {
            AppError::Auth(format!("failed to read BIP-39 passphrase from stdin: {e}"))
        })?;
        Zeroizing::new(strip_single_trailing_newline(line))
    } else {
        Zeroizing::new(String::new())
    };

    zinc_core::validate_bip39_passphrase(&passphrase)
        .map_err(crate::wallet_service::map_zinc_error)?;
    Ok(passphrase)
}

fn strip_single_trailing_newline(mut line: String) -> String {
    if line.ends_with('\n') {
        line.pop();
        if line.ends_with('\r') {
            line.pop();
        }
    }
    line
}

/// Encrypt a mnemonic (and optional BIP-39 passphrase) into a zinc-core v3 vault + DEK envelope.
pub fn seal_wallet_v3(
    mnemonic: &str,
    passphrase: &str,
    config: &ServiceConfig<'_>,
) -> Result<(String, VaultKeyEnvelope), AppError> {
    zinc_core::validate_bip39_passphrase(passphrase)
        .map_err(crate::wallet_service::map_zinc_error)?;
    let (dek_hex, envelope) = create_dek_for_config(config)?;
    let encrypted = encrypt_wallet_secret_with_key(mnemonic, passphrase, &dek_hex)
        .map_err(|e| AppError::Internal(format!("failed to encrypt v3 wallet vault: {e}")))?;
    Ok((encrypted, envelope))
}

/// Decrypt a v3 wallet vault into its `WalletSecret`.
/// Fails with a clear migration hint if the profile still holds a legacy v1/v2 vault.
pub fn unseal_wallet_v3(
    encrypted_mnemonic: &str,
    vault_key: Option<&VaultKeyEnvelope>,
    config: &ServiceConfig<'_>,
) -> Result<WalletSecret, AppError> {
    let Some(envelope) = vault_key else {
        if let Some(legacy_ver) = legacy_vault_version(encrypted_mnemonic) {
            return Err(AppError::Config(format!(
                "legacy vault format (v{legacy_ver}) detected; run 'zinc-cli wallet migrate' to upgrade this profile to vault v3"
            )));
        }
        return Err(AppError::Config(
            "profile is missing v3 vault_key metadata; run 'zinc-cli wallet migrate' or re-import"
                .to_string(),
        ));
    };

    let dek_hex = unlock_dek(envelope, config)?;
    decrypt_wallet_secret_with_key(encrypted_mnemonic, &dek_hex).map_err(|_| {
        AppError::Auth("wallet decrypt failed (wrong key/password or corrupted vault)".to_string())
    })
}

/// Encrypt an arbitrary UTF-8 secret into a zinc-core v3 secret blob + DEK envelope.
#[cfg(feature = "linked-agents")]
pub fn seal_secret_v3(
    secret: &str,
    config: &ServiceConfig<'_>,
) -> Result<(String, VaultKeyEnvelope), AppError> {
    let (dek_hex, envelope) = create_dek_for_config(config)?;
    let encrypted = zinc_core::encrypt_secret_with_key(secret, &dek_hex)
        .map_err(|e| AppError::Internal(format!("failed to encrypt v3 secret: {e}")))?;
    Ok((encrypted, envelope))
}

/// Decrypt a zinc-core v3 arbitrary UTF-8 secret (with legacy v1/v2 fallback for agent key stores).
#[cfg(feature = "linked-agents")]
pub fn unseal_secret_v3(
    encrypted_secret: &str,
    vault_key: Option<&VaultKeyEnvelope>,
    config: &ServiceConfig<'_>,
) -> Result<Zeroizing<String>, AppError> {
    if let Some(envelope) = vault_key {
        let dek_hex = unlock_dek(envelope, config)?;
        return zinc_core::decrypt_secret_with_key(encrypted_secret, &dek_hex).map_err(|_| {
            AppError::Auth(
                "secret decrypt failed (wrong key/password or corrupted store)".to_string(),
            )
        });
    }
    if legacy_vault_version(encrypted_secret).is_some() {
        let password = wallet_password(config)?;
        return decrypt_legacy_vault(encrypted_secret, &password);
    }
    Err(AppError::Config(
        "secret store is missing v3 vault_key metadata".to_string(),
    ))
}

/// Load or generate a dedicated random 32-byte key for `ZincWallet::seal_ord_details` /
/// `OrdChainContext::open_ord_details`, stored in `<profile>.ordkey` (0600).
///
/// This key is strictly independent of the vault DEK and works for both Seed and Watch profiles.
pub fn load_or_create_ord_cache_key(profile_path: &Path) -> Result<[u8; 32], AppError> {
    let key_path = ord_cache_key_path(profile_path);
    if key_path.exists() {
        let raw = Zeroizing::new(fs::read_to_string(&key_path).map_err(|e| {
            AppError::Config(format!(
                "failed to read ord cache key {}: {e}",
                key_path.display()
            ))
        })?);
        let trimmed = raw.trim();
        if trimmed.len() == 64 {
            let mut key = [0u8; 32];
            if hex::decode_to_slice(trimmed, &mut key).is_ok() {
                return Ok(key);
            }
        }
    }

    let mut key = [0u8; 32];
    getrandom::getrandom(&mut key)
        .map_err(|e| AppError::Internal(format!("failed to generate ord cache key: {e}")))?;
    if let Some(parent) = key_path.parent() {
        crate::paths::create_secure_dir_all(parent).map_err(|e| {
            AppError::Config(format!("failed to create directory for ord cache key: {e}"))
        })?;
    }
    let hex_str = Zeroizing::new(format!("{}\n", hex::encode(key)));
    write_secure_file(&key_path, hex_str.as_bytes()).map_err(|e| {
        AppError::Config(format!(
            "failed to write ord cache key {}: {e}",
            key_path.display()
        ))
    })?;
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_MNEMONIC: &str =
        "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

    fn base_cfg<'a>(
        password_override: Option<&'a str>,
        vault_key_env: Option<&'a str>,
        vault_key_file: Option<&'a Path>,
    ) -> ServiceConfig<'a> {
        ServiceConfig {
            data_dir: None,
            profile: "default",
            password_env: "ZINC_CLI_TEST_UNUSED_PW",
            password_stdin: false,
            password_override,
            vault_key_env,
            vault_key_file,
            agent: true,
            network_override: None,
            explicit_network: false,
            scheme_override: None,
            payment_address_type_override: None,
            esplora_url_override: None,
            ord_url_override: None,
            ascii_mode: false,
        }
    }

    fn make_legacy_blob(plaintext: &str, password: &str, version: u8) -> String {
        let salt = "c29tZV9zYWx0X3N0cmluZw==";
        let (mem, iter, par) = if version == 1 {
            (
                LEGACY_V1_MEMORY_KIB,
                LEGACY_V1_ITERATIONS,
                LEGACY_V1_PARALLELISM,
            )
        } else {
            (
                LEGACY_V2_MEMORY_KIB,
                LEGACY_V2_ITERATIONS,
                LEGACY_V2_PARALLELISM,
            )
        };
        let key = derive_argon2id_key(password.as_bytes(), salt.as_bytes(), mem, iter, par, 32)
            .expect("derive legacy key");
        let nonce_bytes = [7u8; 12];
        let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
        let ct = cipher
            .encrypt(&Nonce::from(nonce_bytes), plaintext.as_bytes())
            .unwrap();
        serde_json::json!({
            "salt": salt,
            "nonce": B64.encode(nonce_bytes),
            "ciphertext": B64.encode(ct),
            "version": version
        })
        .to_string()
    }

    #[test]
    fn v3_password_kek_roundtrip_and_wrong_password_rejected() {
        let cfg = base_cfg(Some("correct-horse-battery"), None, None);
        let (encrypted, envelope) = seal_wallet_v3(TEST_MNEMONIC, "", &cfg).expect("seal v3");
        assert_eq!(envelope.mode_label(), "password_kek");

        let recovered = unseal_wallet_v3(&encrypted, Some(&envelope), &cfg).expect("unseal v3");
        assert_eq!(recovered.phrase, TEST_MNEMONIC);

        let wrong_cfg = base_cfg(Some("wrong-password"), None, None);
        let err = unseal_wallet_v3(&encrypted, Some(&envelope), &wrong_cfg)
            .expect_err("wrong password must fail");
        assert!(matches!(err, AppError::Auth(_)));
    }

    #[test]
    fn v3_key_env_roundtrip() {
        let var = format!("ZINC_CLI_TEST_DEK_{}", std::process::id());
        let dek = generate_vault_key_hex();
        std::env::set_var(&var, dek.as_str());

        let cfg = base_cfg(None, Some(&var), None);
        let (encrypted, envelope) = seal_wallet_v3(TEST_MNEMONIC, "", &cfg).expect("seal key_env");
        assert_eq!(envelope.mode_label(), "key_env");

        let recovered =
            unseal_wallet_v3(&encrypted, Some(&envelope), &cfg).expect("unseal key_env");
        assert_eq!(recovered.phrase, TEST_MNEMONIC);

        std::env::remove_var(&var);
    }

    #[test]
    fn v3_key_file_creates_0600_and_roundtrips() {
        let dir = std::env::temp_dir().join(format!("zinc-cli-v3-kf-{}", std::process::id()));
        let key_file = dir.join("vault.key");
        let _ = fs::remove_dir_all(&dir);

        let cfg = base_cfg(None, None, Some(&key_file));
        let (encrypted, envelope) = seal_wallet_v3(TEST_MNEMONIC, "", &cfg).expect("seal key_file");
        assert_eq!(envelope.mode_label(), "key_file");
        assert!(key_file.exists());

        // Subsequent open without explicit CLI override uses path stored in envelope.
        let reopen_cfg = base_cfg(None, None, None);
        let recovered =
            unseal_wallet_v3(&encrypted, Some(&envelope), &reopen_cfg).expect("unseal key_file");
        assert_eq!(recovered.phrase, TEST_MNEMONIC);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_v1_and_v2_vaults_decrypt_and_prompt_migration() {
        for version in [1u8, 2u8] {
            let blob = make_legacy_blob(TEST_MNEMONIC, "oldpass", version);
            assert_eq!(legacy_vault_version(&blob), Some(version));

            // Opening directly without vault_key reports migration required.
            let cfg = base_cfg(Some("oldpass"), None, None);
            let err = unseal_wallet_v3(&blob, None, &cfg).expect_err("legacy requires migration");
            assert!(matches!(err, AppError::Config(_)));
            assert_eq!(err.code(), "vault_migration_required");

            // Migration helper decrypts properly.
            let decrypted = decrypt_legacy_vault(&blob, "oldpass").expect("legacy decrypt");
            assert_eq!(decrypted.as_str(), TEST_MNEMONIC);

            // Wrong password fails with Auth error.
            let wrong = decrypt_legacy_vault(&blob, "nope").expect_err("wrong legacy pass");
            assert!(matches!(wrong, AppError::Auth(_)));
        }
    }

    #[test]
    fn ord_cache_key_is_persisted_and_distinct() {
        let dir = std::env::temp_dir().join(format!("zinc-cli-ordkey-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let profile_path = dir.join("profiles").join("default.json");

        let k1 = load_or_create_ord_cache_key(&profile_path).expect("create ord key");
        let k2 = load_or_create_ord_cache_key(&profile_path).expect("reload ord key");
        assert_eq!(k1, k2);
        assert_ne!(k1, [0u8; 32]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn passphrase_preserves_spaces_and_strips_only_single_newline() {
        assert_eq!(
            strip_single_trailing_newline("  secret phrase  \r\n".to_string()),
            "  secret phrase  "
        );
        assert_eq!(
            strip_single_trailing_newline("  secret\n".to_string()),
            "  secret"
        );
        assert_eq!(
            strip_single_trailing_newline("line1\n\n".to_string()),
            "line1\n"
        );

        let var = format!("ZINC_CLI_TEST_BIP39_PP_{}", std::process::id());
        std::env::set_var(&var, "  exact spaces  ");
        let resolved = resolve_bip39_passphrase(Some(&var), false, false).expect("resolve env");
        assert_eq!(resolved.as_str(), "  exact spaces  ");
        std::env::remove_var(&var);

        let err_both = resolve_bip39_passphrase(Some("VAR"), true, false)
            .expect_err("mutually exclusive env+stdin");
        assert!(matches!(err_both, AppError::Invalid(_)));

        let err_pw_stdin = resolve_bip39_passphrase(None, true, true)
            .expect_err("mutually exclusive passphrase+password stdin");
        assert!(matches!(err_pw_stdin, AppError::Invalid(_)));

        let cfg = base_cfg(Some("pw"), None, None);
        let (enc, env) = seal_wallet_v3(TEST_MNEMONIC, "  exact spaces  ", &cfg).expect("seal");
        let secret = unseal_wallet_v3(&enc, Some(&env), &cfg).expect("unseal");
        assert!(secret.has_passphrase());
        assert_eq!(secret.passphrase, "  exact spaces  ");

        let too_long = "x".repeat(zinc_core::MAX_BIP39_PASSPHRASE_BYTES + 1);
        let err_len = seal_wallet_v3(TEST_MNEMONIC, &too_long, &cfg)
            .expect_err("over-length passphrase rejected");
        assert!(matches!(err_len, AppError::Invalid(_)));
    }
}
