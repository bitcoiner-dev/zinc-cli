use crate::config::{
    default_esplora_url, default_ord_url, NetworkArg, PersistedConfig, Profile, ServiceConfig,
};
use std::fmt;
use zinc_core::{AddressScheme, Network, PaymentAddressType};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConfigSource {
    Default,
    GlobalConfig,
    Profile,
    ExplicitCli,
}

impl fmt::Display for ConfigSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfigSource::Default => write!(f, "default"),
            ConfigSource::GlobalConfig => write!(f, "global config"),
            ConfigSource::Profile => write!(f, "profile"),
            ConfigSource::ExplicitCli => write!(f, "cli override"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedValue<T> {
    pub value: T,
    #[allow(dead_code)]
    pub source: ConfigSource,
}

#[derive(Clone)]
pub struct ConfigResolver<'a> {
    persisted: &'a PersistedConfig,
    service: &'a ServiceConfig<'a>,
}

impl<'a> ConfigResolver<'a> {
    pub fn new(persisted: &'a PersistedConfig, service: &'a ServiceConfig<'a>) -> Self {
        Self { persisted, service }
    }

    pub fn resolve_network(&self, profile: Option<&Profile>) -> ResolvedValue<Network> {
        // Priority 1: Explicit CLI / ZINC_CLI_NETWORK env var
        if self.service.explicit_network {
            if let Some(net_str) = self.service.network_override {
                if let Ok(net) = crate::utils::parse_network(net_str) {
                    return ResolvedValue {
                        value: net.into(),
                        source: ConfigSource::ExplicitCli,
                    };
                }
            }
        }

        // Priority 2: Profile
        if let Some(profile) = profile {
            return ResolvedValue {
                value: profile.network.into(),
                source: ConfigSource::Profile,
            };
        }

        // Priority 3: Global Config
        if let Some(net_str) = self.persisted.network.as_deref() {
            if let Ok(net) = crate::utils::parse_network(net_str) {
                return ResolvedValue {
                    value: net.into(),
                    source: ConfigSource::GlobalConfig,
                };
            }
        }

        // Priority 4: Default fallback (Bitcoin mainnet)
        ResolvedValue {
            value: Network::Bitcoin,
            source: ConfigSource::Default,
        }
    }

    pub fn resolve_scheme(&self, profile: Option<&Profile>) -> ResolvedValue<AddressScheme> {
        // Priority 1: Explicit CLI / ZINC_CLI_SCHEME env var
        if let Some(scheme_str) = self.service.scheme_override {
            if let Ok(scheme) = crate::utils::parse_scheme(scheme_str) {
                return ResolvedValue {
                    value: scheme.into(),
                    source: ConfigSource::ExplicitCli,
                };
            }
        }

        // Priority 2: Profile
        if let Some(profile) = profile {
            return ResolvedValue {
                value: profile.scheme.into(),
                source: ConfigSource::Profile,
            };
        }

        // Priority 3: Global Config
        if let Some(scheme_str) = self.persisted.scheme.as_deref() {
            if let Ok(scheme) = crate::utils::parse_scheme(scheme_str) {
                return ResolvedValue {
                    value: scheme.into(),
                    source: ConfigSource::GlobalConfig,
                };
            }
        }

        // Priority 4: Default fallback
        ResolvedValue {
            value: AddressScheme::Dual,
            source: ConfigSource::Default,
        }
    }

    pub fn resolve_payment_address_type(
        &self,
        profile: Option<&Profile>,
    ) -> ResolvedValue<PaymentAddressType> {
        // Priority 1: Explicit CLI / ZINC_CLI_PAYMENT_ADDRESS_TYPE env var
        if let Some(payment_type_str) = self.service.payment_address_type_override {
            if let Ok(payment_type) = crate::utils::parse_payment_address_type(payment_type_str) {
                return ResolvedValue {
                    value: payment_type.into(),
                    source: ConfigSource::ExplicitCli,
                };
            }
        }

        // Priority 2: Profile
        if let Some(profile) = profile {
            return ResolvedValue {
                value: profile.payment_address_type.into(),
                source: ConfigSource::Profile,
            };
        }

        // Priority 3: Global Config
        if let Some(payment_type_str) = self.persisted.payment_address_type.as_deref() {
            if let Ok(payment_type) = crate::utils::parse_payment_address_type(payment_type_str) {
                return ResolvedValue {
                    value: payment_type.into(),
                    source: ConfigSource::GlobalConfig,
                };
            }
        }

        // Priority 4: Default fallback
        ResolvedValue {
            value: PaymentAddressType::NativeSegwit,
            source: ConfigSource::Default,
        }
    }

    pub fn resolve_esplora_url(
        &self,
        profile: Option<&Profile>,
        network: NetworkArg,
    ) -> ResolvedValue<String> {
        // Priority 1: Explicit CLI / ZINC_CLI_ESPLORA_URL env var
        if let Some(url) = self
            .service
            .esplora_url_override
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            return ResolvedValue {
                value: url.to_string(),
                source: ConfigSource::ExplicitCli,
            };
        }

        // Priority 2: Profile
        if let Some(profile) = profile {
            let trimmed = profile.esplora_url.trim();
            if !trimmed.is_empty() {
                return ResolvedValue {
                    value: trimmed.to_string(),
                    source: ConfigSource::Profile,
                };
            }
        }

        // Priority 3: Global Config
        if let Some(url) = self
            .persisted
            .esplora_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            return ResolvedValue {
                value: url.to_string(),
                source: ConfigSource::GlobalConfig,
            };
        }

        // Priority 4: Default for network
        ResolvedValue {
            value: default_esplora_url(network).to_string(),
            source: ConfigSource::Default,
        }
    }

    pub fn resolve_ord_url(
        &self,
        profile: Option<&Profile>,
        network: NetworkArg,
    ) -> ResolvedValue<String> {
        // Priority 1: Explicit CLI / ZINC_CLI_ORD_URL env var
        if let Some(url) = self
            .service
            .ord_url_override
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            return ResolvedValue {
                value: url.to_string(),
                source: ConfigSource::ExplicitCli,
            };
        }

        // Priority 2: Profile
        if let Some(profile) = profile {
            let trimmed = profile.ord_url.trim();
            if !trimmed.is_empty() {
                return ResolvedValue {
                    value: trimmed.to_string(),
                    source: ConfigSource::Profile,
                };
            }
        }

        // Priority 3: Global Config
        if let Some(url) = self
            .persisted
            .ord_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
        {
            return ResolvedValue {
                value: url.to_string(),
                source: ConfigSource::GlobalConfig,
            };
        }

        // Priority 4: Default for network
        ResolvedValue {
            value: default_ord_url(network).to_string(),
            source: ConfigSource::Default,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ConfigResolver, ConfigSource};
    use crate::config::{
        default_gap_limit, default_scan_depth, NetworkArg, PaymentAddressTypeArg, PersistedConfig,
        Profile, ProfileModeArg, SchemeArg, ServiceConfig, PROFILE_VERSION,
    };
    use std::collections::BTreeMap;
    use std::path::Path;
    use zinc_core::{Network, PaymentAddressType};

    fn service_config(override_payment_type: Option<&str>) -> ServiceConfig<'_> {
        ServiceConfig {
            data_dir: Some(Path::new("/tmp")),
            profile: "default",
            password_env: "ZINC_WALLET_PASSWORD",
            password_stdin: false,
            password_override: None,
            vault_key_env: None,
            vault_key_file: None,
            agent: false,
            network_override: None,
            explicit_network: false,
            scheme_override: None,
            payment_address_type_override: override_payment_type,
            esplora_url_override: None,
            ord_url_override: None,
            ascii_mode: false,
        }
    }

    fn profile(payment_address_type: PaymentAddressTypeArg) -> Profile {
        Profile {
            version: PROFILE_VERSION,
            scan_policy_version: 1,
            network: NetworkArg::Signet,
            scheme: SchemeArg::Dual,
            payment_address_type,
            account_index: 0,
            esplora_url: "https://esplora-signet.zincwallet.app".to_string(),
            ord_url: "https://ord-signet.zincwallet.app".to_string(),
            bitcoin_cli: "bitcoin-cli".to_string(),
            bitcoin_cli_args: vec!["-regtest".to_string()],
            encrypted_mnemonic: Some("encrypted".to_string()),
            vault_key: None,
            has_passphrase: false,
            mode: ProfileModeArg::Seed,
            taproot_xpub: None,
            payment_xpub: None,
            watch_address: None,
            account_gap_limit: default_gap_limit(),
            address_scan_depth: default_scan_depth(),
            accounts: BTreeMap::new(),
            updated_at_unix: 1,
        }
    }

    #[test]
    fn default_network_is_bitcoin_mainnet() {
        let persisted = PersistedConfig::default();
        let cfg = service_config(None);
        let resolver = ConfigResolver::new(&persisted, &cfg);
        let net = resolver.resolve_network(None);
        assert_eq!(net.value, Network::Bitcoin);
        assert_eq!(net.source, ConfigSource::Default);
    }

    #[test]
    fn resolve_payment_address_type_prefers_cli_override() {
        let persisted = PersistedConfig {
            payment_address_type: Some("legacy".to_string()),
            ..PersistedConfig::default()
        };
        let cfg = service_config(Some("nested"));
        let resolver = ConfigResolver::new(&persisted, &cfg);
        let result =
            resolver.resolve_payment_address_type(Some(&profile(PaymentAddressTypeArg::Native)));
        assert_eq!(result.value, PaymentAddressType::NestedSegwit);
        assert_eq!(result.source, ConfigSource::ExplicitCli);
    }

    #[test]
    fn resolve_payment_address_type_uses_profile_then_persisted_then_default() {
        let persisted = PersistedConfig {
            payment_address_type: Some("legacy".to_string()),
            ..PersistedConfig::default()
        };
        let cfg = service_config(None);
        let resolver = ConfigResolver::new(&persisted, &cfg);

        let profile_result =
            resolver.resolve_payment_address_type(Some(&profile(PaymentAddressTypeArg::Native)));
        assert_eq!(profile_result.value, PaymentAddressType::NativeSegwit);
        assert_eq!(profile_result.source, ConfigSource::Profile);

        let persisted_result = resolver.resolve_payment_address_type(None);
        assert_eq!(persisted_result.value, PaymentAddressType::Legacy);
        assert_eq!(persisted_result.source, ConfigSource::GlobalConfig);

        let persisted_empty = PersistedConfig::default();
        let resolver_default = ConfigResolver::new(&persisted_empty, &cfg);
        let default_result = resolver_default.resolve_payment_address_type(None);
        assert_eq!(default_result.value, PaymentAddressType::NativeSegwit);
        assert_eq!(default_result.source, ConfigSource::Default);
    }

    #[test]
    fn resolve_endpoints_follow_cli_profile_global_default_precedence() {
        let persisted = PersistedConfig {
            esplora_url: Some("https://global-esplora.example".to_string()),
            ord_url: Some("https://global-ord.example".to_string()),
            ..PersistedConfig::default()
        };
        let prof = profile(PaymentAddressTypeArg::Native);

        let mut cfg = service_config(None);
        cfg.esplora_url_override = Some("https://cli-esplora.example");
        let resolver = ConfigResolver::new(&persisted, &cfg);
        assert_eq!(
            resolver
                .resolve_esplora_url(Some(&prof), NetworkArg::Signet)
                .value,
            "https://cli-esplora.example"
        );
        // Without CLI override, profile wins over global config.
        assert_eq!(
            resolver
                .resolve_ord_url(Some(&prof), NetworkArg::Signet)
                .value,
            "https://ord-signet.zincwallet.app"
        );
        // Without profile, global config wins over default.
        assert_eq!(
            resolver.resolve_ord_url(None, NetworkArg::Bitcoin).value,
            "https://global-ord.example"
        );
        // Without profile or global config, default wins.
        let empty = PersistedConfig::default();
        let default_svc = service_config(None);
        let default_resolver = ConfigResolver::new(&empty, &default_svc);
        assert_eq!(
            default_resolver
                .resolve_esplora_url(None, NetworkArg::Bitcoin)
                .value,
            "https://esplora.zincwallet.app"
        );
    }
}
