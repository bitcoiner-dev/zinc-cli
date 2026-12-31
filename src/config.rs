use crate::error::AppError;
use crate::paths::{validate_profile_name, write_bytes_atomic};
use crate::utils::{
    parse_bool_value, parse_network, parse_payment_address_type, parse_scheme, unknown_with_hint,
};
use crate::vault_v3::VaultKeyEnvelope;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use zinc_core::{AddressScheme, Network, PaymentAddressType};

pub const PROFILE_VERSION: u32 = 3;
pub const SCAN_POLICY_VERSION_MAIN_ONLY: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PersistedConfig {
    pub profile: Option<String>,
    pub data_dir: Option<String>,
    pub password_env: Option<String>,
    pub network: Option<String>,
    pub scheme: Option<String>,
    pub payment_address_type: Option<String>,
    pub esplora_url: Option<String>,
    pub ord_url: Option<String>,
    pub ascii: Option<bool>,
}

pub(crate) fn persisted_config_path() -> PathBuf {
    crate::utils::home_dir()
        .join(".zinc-cli")
        .join("config.json")
}

pub(crate) fn load_persisted_config() -> Result<PersistedConfig, AppError> {
    let path = persisted_config_path();
    if !path.exists() {
        return Ok(PersistedConfig::default());
    }

    let data = fs::read_to_string(&path)
        .map_err(|e| AppError::Config(format!("failed to read config {}: {e}", path.display())))?;
    serde_json::from_str::<PersistedConfig>(&data)
        .map_err(|e| AppError::Config(format!("failed to parse config {}: {e}", path.display())))
}

pub(crate) fn save_persisted_config(config: &PersistedConfig) -> Result<(), AppError> {
    let path = persisted_config_path();
    let bytes = serde_json::to_vec_pretty(config)
        .map_err(|e| AppError::Internal(format!("failed to serialize config: {e}")))?;
    write_bytes_atomic(&path, &bytes, "config")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigField {
    Profile,
    DataDir,
    PasswordEnv,
    Network,
    Scheme,
    PaymentAddressType,
    EsploraUrl,
    OrdUrl,
    Ascii,
}

pub const CONFIG_KEYS: &[&str] = &[
    "profile",
    "data-dir",
    "password-env",
    "network",
    "scheme",
    "payment-address-type",
    "esplora-url",
    "ord-url",
    "ascii",
];

impl ConfigField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Profile => "profile",
            Self::DataDir => "data-dir",
            Self::PasswordEnv => "password-env",
            Self::Network => "network",
            Self::Scheme => "scheme",
            Self::PaymentAddressType => "payment-address-type",
            Self::EsploraUrl => "esplora-url",
            Self::OrdUrl => "ord-url",
            Self::Ascii => "ascii",
        }
    }

    pub fn parse(key: &str) -> Result<Self, AppError> {
        match key {
            "profile" => Ok(Self::Profile),
            "data-dir" | "data_dir" => Ok(Self::DataDir),
            "password-env" | "password_env" => Ok(Self::PasswordEnv),
            "network" => Ok(Self::Network),
            "scheme" => Ok(Self::Scheme),
            "payment-address-type" | "payment_address_type" => Ok(Self::PaymentAddressType),
            "esplora-url" | "esplora_url" => Ok(Self::EsploraUrl),
            "ord-url" | "ord_url" => Ok(Self::OrdUrl),
            "ascii" => Ok(Self::Ascii),
            other => Err(AppError::Invalid(unknown_with_hint(
                "config key",
                other,
                CONFIG_KEYS,
            ))),
        }
    }
}

pub(crate) fn set_config_field(
    config: &mut PersistedConfig,
    key: ConfigField,
    raw_value: &str,
) -> Result<Value, AppError> {
    let value = raw_value.trim();
    if value.is_empty() {
        return Err(AppError::Invalid(format!(
            "config value for {} cannot be empty",
            key.as_str()
        )));
    }

    match key {
        ConfigField::Profile => {
            validate_profile_name(value)?;
            config.profile = Some(value.to_string());
            Ok(Value::String(value.to_string()))
        }
        ConfigField::DataDir => {
            config.data_dir = Some(value.to_string());
            Ok(Value::String(value.to_string()))
        }
        ConfigField::PasswordEnv => {
            config.password_env = Some(value.to_string());
            Ok(Value::String(value.to_string()))
        }
        ConfigField::Network => {
            let parsed = parse_network(value)?;
            let canonical = parsed.to_string();
            config.network = Some(canonical.clone());
            Ok(Value::String(canonical))
        }
        ConfigField::Scheme => {
            let parsed = parse_scheme(value)?;
            let canonical = parsed.to_string();
            config.scheme = Some(canonical.clone());
            Ok(Value::String(canonical))
        }
        ConfigField::PaymentAddressType => {
            let parsed = parse_payment_address_type(value)?;
            let canonical = parsed.to_string();
            config.payment_address_type = Some(canonical.clone());
            Ok(Value::String(canonical))
        }
        ConfigField::EsploraUrl => {
            config.esplora_url = Some(value.to_string());
            Ok(Value::String(value.to_string()))
        }
        ConfigField::OrdUrl => {
            config.ord_url = Some(value.to_string());
            Ok(Value::String(value.to_string()))
        }
        ConfigField::Ascii => {
            let parsed = parse_bool_value(value, "config ascii").map_err(AppError::Invalid)?;
            config.ascii = Some(parsed);
            Ok(Value::Bool(parsed))
        }
    }
}

pub(crate) fn unset_config_field(config: &mut PersistedConfig, key: ConfigField) -> bool {
    match key {
        ConfigField::Profile => config.profile.take().is_some(),
        ConfigField::DataDir => config.data_dir.take().is_some(),
        ConfigField::PasswordEnv => config.password_env.take().is_some(),
        ConfigField::Network => config.network.take().is_some(),
        ConfigField::Scheme => config.scheme.take().is_some(),
        ConfigField::PaymentAddressType => config.payment_address_type.take().is_some(),
        ConfigField::EsploraUrl => config.esplora_url.take().is_some(),
        ConfigField::OrdUrl => config.ord_url.take().is_some(),
        ConfigField::Ascii => config.ascii.take().is_some(),
    }
}

#[derive(Debug, Clone, Copy)]
#[allow(clippy::struct_excessive_bools)]
pub struct ServiceConfig<'a> {
    pub data_dir: Option<&'a Path>,
    pub profile: &'a str,
    pub password_env: &'a str,
    pub password_stdin: bool,
    pub password_override: Option<&'a str>,
    pub vault_key_env: Option<&'a str>,
    pub vault_key_file: Option<&'a Path>,
    pub agent: bool,
    pub network_override: Option<&'a str>,
    pub explicit_network: bool,
    pub scheme_override: Option<&'a str>,
    pub payment_address_type_override: Option<&'a str>,
    pub esplora_url_override: Option<&'a str>,
    pub ord_url_override: Option<&'a str>,
    pub ascii_mode: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum NetworkArg {
    Bitcoin,
    Signet,
    Testnet,
    Regtest,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SchemeArg {
    Unified,
    Dual,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum PaymentAddressTypeArg {
    #[default]
    Native,
    Nested,
    Legacy,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProfileModeArg {
    #[default]
    Seed,
    Watch,
    WatchAddress,
}

impl std::fmt::Display for NetworkArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            NetworkArg::Bitcoin => "bitcoin",
            NetworkArg::Signet => "signet",
            NetworkArg::Testnet => "testnet",
            NetworkArg::Regtest => "regtest",
        };
        write!(f, "{s}")
    }
}

impl std::fmt::Display for SchemeArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            SchemeArg::Unified => "unified",
            SchemeArg::Dual => "dual",
        };
        write!(f, "{s}")
    }
}

impl std::fmt::Display for ProfileModeArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            ProfileModeArg::Seed => "seed",
            ProfileModeArg::Watch => "watch",
            ProfileModeArg::WatchAddress => "watch-address",
        };
        write!(f, "{s}")
    }
}

impl std::fmt::Display for PaymentAddressTypeArg {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            PaymentAddressTypeArg::Native => "native",
            PaymentAddressTypeArg::Nested => "nested",
            PaymentAddressTypeArg::Legacy => "legacy",
        };
        write!(f, "{s}")
    }
}

impl From<NetworkArg> for Network {
    fn from(value: NetworkArg) -> Self {
        match value {
            NetworkArg::Bitcoin => Network::Bitcoin,
            NetworkArg::Signet => Network::Signet,
            NetworkArg::Testnet => Network::Testnet,
            NetworkArg::Regtest => Network::Regtest,
        }
    }
}

impl From<Network> for NetworkArg {
    fn from(value: Network) -> Self {
        match value {
            Network::Bitcoin => NetworkArg::Bitcoin,
            Network::Signet => NetworkArg::Signet,
            Network::Testnet | Network::Testnet4 => NetworkArg::Testnet,
            Network::Regtest => NetworkArg::Regtest,
        }
    }
}

impl From<ProfileModeArg> for zinc_core::ProfileMode {
    fn from(value: ProfileModeArg) -> Self {
        match value {
            ProfileModeArg::Seed => zinc_core::ProfileMode::Seed,
            ProfileModeArg::Watch | ProfileModeArg::WatchAddress => zinc_core::ProfileMode::Watch,
        }
    }
}

impl From<zinc_core::ProfileMode> for ProfileModeArg {
    fn from(value: zinc_core::ProfileMode) -> Self {
        match value {
            zinc_core::ProfileMode::Seed => ProfileModeArg::Seed,
            zinc_core::ProfileMode::Watch => ProfileModeArg::Watch,
        }
    }
}

impl From<SchemeArg> for AddressScheme {
    fn from(value: SchemeArg) -> Self {
        match value {
            SchemeArg::Unified => AddressScheme::Unified,
            SchemeArg::Dual => AddressScheme::Dual,
        }
    }
}

impl From<AddressScheme> for SchemeArg {
    fn from(value: AddressScheme) -> Self {
        match value {
            AddressScheme::Unified => SchemeArg::Unified,
            AddressScheme::Dual => SchemeArg::Dual,
        }
    }
}

impl From<PaymentAddressTypeArg> for PaymentAddressType {
    fn from(value: PaymentAddressTypeArg) -> Self {
        match value {
            PaymentAddressTypeArg::Native => PaymentAddressType::NativeSegwit,
            PaymentAddressTypeArg::Nested => PaymentAddressType::NestedSegwit,
            PaymentAddressTypeArg::Legacy => PaymentAddressType::Legacy,
        }
    }
}

impl From<PaymentAddressType> for PaymentAddressTypeArg {
    fn from(value: PaymentAddressType) -> Self {
        match value {
            PaymentAddressType::NativeSegwit => PaymentAddressTypeArg::Native,
            PaymentAddressType::NestedSegwit => PaymentAddressTypeArg::Nested,
            PaymentAddressType::Legacy => PaymentAddressTypeArg::Legacy,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, Default)]
pub struct AccountState {
    pub persistence_json: Option<String>,
    /// Display-only inscription cache (never treated as verified protection state).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inscriptions_json: Option<String>,
    /// Display-only rune balance cache (never treated as verified protection state).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runes_json: Option<String>,
    /// Authenticated sealed Ord details blob encrypted with the profile's dedicated `ord_cache_key`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed_ord_details_b64: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Profile {
    pub version: u32,
    #[serde(default)]
    pub scan_policy_version: u32,
    pub network: NetworkArg,
    pub scheme: SchemeArg,
    #[serde(default)]
    pub payment_address_type: PaymentAddressTypeArg,
    pub account_index: u32,
    pub esplora_url: String,
    pub ord_url: String,
    #[serde(default = "default_bitcoin_cli")]
    pub bitcoin_cli: String,
    #[serde(default = "default_bitcoin_cli_args")]
    pub bitcoin_cli_args: Vec<String>,
    pub encrypted_mnemonic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_key: Option<VaultKeyEnvelope>,
    #[serde(default)]
    pub has_passphrase: bool,
    #[serde(default)]
    pub mode: ProfileModeArg,
    #[serde(default, alias = "xpub")]
    pub taproot_xpub: Option<String>,
    #[serde(default)]
    pub payment_xpub: Option<String>,
    #[serde(default)]
    pub watch_address: Option<String>,
    #[serde(default = "default_gap_limit")]
    pub account_gap_limit: u32,
    #[serde(default = "default_scan_depth")]
    pub address_scan_depth: u32,
    pub accounts: BTreeMap<u32, AccountState>,
    pub updated_at_unix: u64,
}

pub fn default_gap_limit() -> u32 {
    20
}

pub fn default_scan_depth() -> u32 {
    1
}

impl Profile {
    #[must_use]
    pub fn account_state(&self) -> AccountState {
        self.accounts
            .get(&self.account_index)
            .cloned()
            .unwrap_or_default()
    }

    pub fn set_account_state(&mut self, state: AccountState) {
        self.accounts.insert(self.account_index, state);
        self.updated_at_unix = crate::lock::now_unix();
    }
}

#[must_use]
pub fn default_esplora_url(network: NetworkArg) -> &'static str {
    match network {
        NetworkArg::Bitcoin => "https://esplora.zincwallet.app",
        NetworkArg::Signet => "https://esplora-signet.zincwallet.app",
        NetworkArg::Testnet => "https://blockstream.info/testnet/api",
        NetworkArg::Regtest => "https://esplora-regtest.zincwallet.app",
    }
}

#[must_use]
pub fn default_ord_url(network: NetworkArg) -> &'static str {
    match network {
        NetworkArg::Bitcoin => "https://ord.zincwallet.app",
        NetworkArg::Signet => "https://ord-signet.zincwallet.app",
        NetworkArg::Testnet => "https://testnet.ordinals.com",
        NetworkArg::Regtest => "https://ord-regtest.zincwallet.app",
    }
}

#[must_use]
pub fn default_bitcoin_cli() -> String {
    "bitcoin-cli".to_string()
}

#[must_use]
pub fn default_bitcoin_cli_args() -> Vec<String> {
    vec!["-regtest".to_string()]
}

pub fn write_profile(path: &Path, profile: &Profile) -> Result<(), AppError> {
    let bytes = serde_json::to_vec_pretty(profile)
        .map_err(|e| AppError::Internal(format!("failed to serialize profile: {e}")))?;
    write_bytes_atomic(path, &bytes, "profile")
}

pub fn read_profile(path: &Path) -> Result<Profile, AppError> {
    if !path.exists() {
        return Err(AppError::NotFound(format!(
            "profile not found: {}",
            path.display()
        )));
    }
    let data = fs::read_to_string(path)
        .map_err(|e| AppError::Config(format!("failed to read profile: {e}")))?;
    serde_json::from_str::<Profile>(&data)
        .map_err(|e| AppError::Config(format!("failed to parse profile: {e}")))
}

#[cfg(test)]
mod tests {
    use super::{
        default_esplora_url, default_ord_url, read_profile, set_config_field, unset_config_field,
        write_profile, AccountState, ConfigField, NetworkArg, PaymentAddressTypeArg,
        PersistedConfig, Profile, ProfileModeArg, SchemeArg, PROFILE_VERSION,
    };
    use crate::error::AppError;
    use zinc_core::{AddressScheme, Network, PaymentAddressType, ProfileMode};

    fn sample_profile() -> Profile {
        Profile {
            version: PROFILE_VERSION,
            scan_policy_version: 1,
            network: NetworkArg::Signet,
            scheme: SchemeArg::Dual,
            payment_address_type: PaymentAddressTypeArg::Native,
            account_index: 0,
            esplora_url: "https://esplora-signet.zincwallet.app".to_string(),
            ord_url: "https://ord-signet.zincwallet.app".to_string(),
            bitcoin_cli: "bitcoin-cli".to_string(),
            bitcoin_cli_args: vec!["-signet".to_string()],
            encrypted_mnemonic: Some("ciphertext".to_string()),
            vault_key: None,
            has_passphrase: false,
            mode: ProfileModeArg::Seed,
            taproot_xpub: None,
            payment_xpub: None,
            watch_address: None,
            account_gap_limit: super::default_gap_limit(),
            address_scan_depth: super::default_scan_depth(),
            accounts: std::collections::BTreeMap::new(),
            updated_at_unix: 1,
        }
    }

    #[test]
    fn set_config_network_validates_and_canonicalizes() {
        let mut cfg = PersistedConfig::default();
        let value = set_config_field(&mut cfg, ConfigField::Network, "mainnet")
            .expect("mainnet should parse");
        assert_eq!(value.as_str(), Some("bitcoin"));
        assert_eq!(cfg.network.as_deref(), Some("bitcoin"));
    }

    #[test]
    fn set_config_profile_rejects_traversal() {
        let mut cfg = PersistedConfig::default();
        let err = set_config_field(&mut cfg, ConfigField::Profile, "../bad")
            .expect_err("traversal profile name should be rejected");
        assert!(matches!(err, AppError::Invalid(_)));
    }

    #[test]
    fn set_config_scheme_validates() {
        let mut cfg = PersistedConfig::default();
        let err = set_config_field(&mut cfg, ConfigField::Scheme, "legacy")
            .expect_err("invalid scheme should be rejected");
        assert!(matches!(err, AppError::Invalid(_)));
    }

    #[test]
    fn set_config_payment_address_type_validates_and_canonicalizes() {
        let mut cfg = PersistedConfig::default();
        let value = set_config_field(&mut cfg, ConfigField::PaymentAddressType, "NESTED")
            .expect("nested should parse");
        assert_eq!(value.as_str(), Some("nested"));
        assert_eq!(cfg.payment_address_type.as_deref(), Some("nested"));
    }

    #[test]
    fn config_field_parse_roundtrips_canonical_keys() {
        for key in super::CONFIG_KEYS {
            let field = ConfigField::parse(key).expect("known key parses");
            assert_eq!(&field.as_str(), key);
        }
    }

    #[test]
    fn config_field_parse_accepts_underscore_aliases() {
        assert_eq!(
            ConfigField::parse("data_dir").unwrap(),
            ConfigField::DataDir
        );
        assert_eq!(
            ConfigField::parse("password_env").unwrap(),
            ConfigField::PasswordEnv
        );
        assert_eq!(
            ConfigField::parse("payment_address_type").unwrap(),
            ConfigField::PaymentAddressType
        );
        assert_eq!(
            ConfigField::parse("esplora_url").unwrap(),
            ConfigField::EsploraUrl
        );
        assert_eq!(ConfigField::parse("ord_url").unwrap(), ConfigField::OrdUrl);
    }

    #[test]
    fn config_field_parse_unknown_key_suggests_close_match() {
        let err = ConfigField::parse("netwrok").expect_err("unknown key rejected");
        match err {
            AppError::Invalid(msg) => {
                assert!(msg.contains("unknown config key"));
                assert!(msg.contains("network"));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn set_config_field_stores_string_fields_trimmed() {
        let mut cfg = PersistedConfig::default();
        set_config_field(&mut cfg, ConfigField::Profile, "  alpha ").unwrap();
        assert_eq!(cfg.profile.as_deref(), Some("alpha"));
        set_config_field(&mut cfg, ConfigField::DataDir, "/data").unwrap();
        assert_eq!(cfg.data_dir.as_deref(), Some("/data"));
        set_config_field(&mut cfg, ConfigField::PasswordEnv, "ENV").unwrap();
        assert_eq!(cfg.password_env.as_deref(), Some("ENV"));
        set_config_field(&mut cfg, ConfigField::EsploraUrl, "https://e").unwrap();
        assert_eq!(cfg.esplora_url.as_deref(), Some("https://e"));
        set_config_field(&mut cfg, ConfigField::OrdUrl, "https://o").unwrap();
        assert_eq!(cfg.ord_url.as_deref(), Some("https://o"));
    }

    #[test]
    fn set_config_field_rejects_empty_value() {
        let mut cfg = PersistedConfig::default();
        let err = set_config_field(&mut cfg, ConfigField::Profile, "   ")
            .expect_err("empty value rejected");
        assert!(matches!(err, AppError::Invalid(_)));
    }

    #[test]
    fn set_config_field_ascii_parses_bool() {
        let mut cfg = PersistedConfig::default();
        let value = set_config_field(&mut cfg, ConfigField::Ascii, "yes").unwrap();
        assert_eq!(value.as_bool(), Some(true));
        assert_eq!(cfg.ascii, Some(true));
        let err = set_config_field(&mut cfg, ConfigField::Ascii, "maybe")
            .expect_err("invalid bool rejected");
        assert!(matches!(err, AppError::Invalid(_)));
    }

    #[test]
    fn unset_config_field_reports_presence() {
        let mut cfg = PersistedConfig::default();
        assert!(!unset_config_field(&mut cfg, ConfigField::Network));
        cfg.network = Some("signet".to_string());
        assert!(unset_config_field(&mut cfg, ConfigField::Network));
        assert!(cfg.network.is_none());
    }

    #[test]
    fn display_impls_are_canonical() {
        assert_eq!(NetworkArg::Bitcoin.to_string(), "bitcoin");
        assert_eq!(NetworkArg::Regtest.to_string(), "regtest");
        assert_eq!(SchemeArg::Unified.to_string(), "unified");
        assert_eq!(SchemeArg::Dual.to_string(), "dual");
        assert_eq!(ProfileModeArg::Seed.to_string(), "seed");
        assert_eq!(ProfileModeArg::WatchAddress.to_string(), "watch-address");
        assert_eq!(PaymentAddressTypeArg::Legacy.to_string(), "legacy");
    }

    #[test]
    fn network_arg_converts_to_and_from_core() {
        for arg in [
            NetworkArg::Bitcoin,
            NetworkArg::Signet,
            NetworkArg::Testnet,
            NetworkArg::Regtest,
        ] {
            let core: Network = arg.into();
            let back: NetworkArg = core.into();
            assert_eq!(arg.to_string(), back.to_string());
        }
        let folded: NetworkArg = Network::Testnet4.into();
        assert!(matches!(folded, NetworkArg::Testnet));
    }

    #[test]
    fn scheme_and_payment_and_mode_conversions() {
        assert_eq!(
            AddressScheme::from(SchemeArg::Unified),
            AddressScheme::Unified
        );
        assert_eq!(SchemeArg::from(AddressScheme::Dual), SchemeArg::Dual);

        assert_eq!(
            PaymentAddressType::from(PaymentAddressTypeArg::Nested),
            PaymentAddressType::NestedSegwit
        );
        assert_eq!(
            PaymentAddressTypeArg::from(PaymentAddressType::Legacy),
            PaymentAddressTypeArg::Legacy
        );

        assert_eq!(ProfileMode::from(ProfileModeArg::Seed), ProfileMode::Seed);
        assert_eq!(ProfileMode::from(ProfileModeArg::Watch), ProfileMode::Watch);
        assert_eq!(
            ProfileMode::from(ProfileModeArg::WatchAddress),
            ProfileMode::Watch
        );
        assert_eq!(
            ProfileModeArg::from(ProfileMode::Watch),
            ProfileModeArg::Watch
        );
    }

    #[test]
    fn default_url_helpers_match_zincwallet_endpoints() {
        assert_eq!(
            default_esplora_url(NetworkArg::Bitcoin),
            "https://esplora.zincwallet.app"
        );
        assert_eq!(
            default_ord_url(NetworkArg::Bitcoin),
            "https://ord.zincwallet.app"
        );
        assert_eq!(
            default_esplora_url(NetworkArg::Signet),
            "https://esplora-signet.zincwallet.app"
        );
        assert_eq!(
            default_ord_url(NetworkArg::Signet),
            "https://ord-signet.zincwallet.app"
        );
        assert_eq!(
            default_esplora_url(NetworkArg::Testnet),
            "https://blockstream.info/testnet/api"
        );
        assert_eq!(
            default_ord_url(NetworkArg::Testnet),
            "https://testnet.ordinals.com"
        );
        assert_eq!(
            default_esplora_url(NetworkArg::Regtest),
            "https://esplora-regtest.zincwallet.app"
        );
        assert_eq!(
            default_ord_url(NetworkArg::Regtest),
            "https://ord-regtest.zincwallet.app"
        );
    }

    #[test]
    fn persisted_config_serde_roundtrip() {
        let cfg = PersistedConfig {
            network: Some("signet".to_string()),
            ascii: Some(true),
            ..PersistedConfig::default()
        };
        let json = serde_json::to_string(&cfg).unwrap();
        let back: PersistedConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back.network.as_deref(), Some("signet"));
        assert_eq!(back.ascii, Some(true));
    }

    #[test]
    fn profile_account_state_default_and_set() {
        let mut profile = sample_profile();
        let state = profile.account_state();
        assert!(state.persistence_json.is_none());
        assert!(state.inscriptions_json.is_none());
        assert!(state.sealed_ord_details_b64.is_none());

        profile.set_account_state(AccountState {
            persistence_json: Some("{\"p\":1}".to_string()),
            inscriptions_json: None,
            runes_json: None,
            sealed_ord_details_b64: Some("YWJj".to_string()),
        });
        let state = profile.account_state();
        assert_eq!(state.persistence_json.as_deref(), Some("{\"p\":1}"));
        assert_eq!(state.sealed_ord_details_b64.as_deref(), Some("YWJj"));
    }

    #[test]
    fn write_then_read_profile_roundtrips() {
        let dir = std::env::temp_dir().join(format!("zinc-cli-cfg-{}", std::process::id()));
        let path = dir.join("profile.json");
        let profile = sample_profile();
        write_profile(&path, &profile).expect("write profile");
        let loaded = read_profile(&path).expect("read profile");
        assert_eq!(loaded.network.to_string(), "signet");
        assert_eq!(loaded.esplora_url, "https://esplora-signet.zincwallet.app");
        assert_eq!(loaded.encrypted_mnemonic.as_deref(), Some("ciphertext"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_profile_missing_path_is_not_found() {
        let path = std::path::Path::new("/nonexistent/zinc-cli/profile-does-not-exist.json");
        let err = read_profile(path).expect_err("missing profile errors");
        assert!(matches!(err, AppError::NotFound(_)));
    }
}
