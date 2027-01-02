use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[value(rename_all = "lower")]
pub enum PolicyMode {
    #[default]
    Warn,
    Strict,
}

#[derive(Parser, Debug, Clone)]
#[command(
    name = "zinc-cli",
    version,
    about = "CLI wallet for Zinc Bitcoin + Ordinals"
)]
#[allow(clippy::struct_excessive_bools)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,

    #[arg(
        long,
        global = true,
        help = "Agent mode (machine-readable JSON output; defaults to --policy-mode strict)"
    )]
    pub agent: bool,

    #[arg(long, global = true, help = "Automatically say yes to prompts")]
    pub yes: bool,

    #[arg(
        long,
        global = true,
        help = "Environment variable containing password (default: ZINC_WALLET_PASSWORD)"
    )]
    pub password_env: Option<String>,

    #[arg(long, global = true, help = "Read password from stdin")]
    pub password_stdin: bool,

    #[arg(
        long,
        global = true,
        help = "Environment variable containing 32-byte hex v3 vault DEK (default: ZINC_WALLET_KEY)"
    )]
    pub vault_key_env: Option<String>,

    #[arg(
        long,
        global = true,
        help = "Path to 0600 file containing 32-byte hex v3 vault DEK"
    )]
    pub vault_key_file: Option<PathBuf>,

    #[arg(long, global = true, help = "Reveal secrets in output")]
    pub reveal: bool,

    #[arg(long, global = true, help = "Custom data directory")]
    pub data_dir: Option<PathBuf>,

    #[arg(long, global = true, help = "Profile name to use")]
    pub profile: Option<String>,

    #[arg(long, global = true, help = "Override network")]
    pub network: Option<String>,

    #[arg(long, global = true, help = "Override address scheme")]
    pub scheme: Option<String>,

    #[arg(
        long,
        global = true,
        help = "Override payment address type (native, nested, legacy)"
    )]
    pub payment_address_type: Option<String>,

    #[arg(long, global = true, help = "Override Esplora API URL")]
    pub esplora_url: Option<String>,

    #[arg(long, global = true, help = "Override Ordinals indexer URL")]
    pub ord_url: Option<String>,

    #[arg(long, global = true, help = "Force ASCII fallback mode")]
    pub ascii: bool,

    #[arg(
        long,
        global = true,
        help = "Correlation ID for agent workflows (auto-generated if omitted)"
    )]
    pub correlation_id: Option<String>,

    #[arg(
        long,
        global = true,
        help = "Emit structured JSON logs to stderr with command lifecycle events"
    )]
    pub log_json: bool,

    #[arg(
        long,
        global = true,
        help = "Idempotency key for mutating commands (replays cached success for same command+key)"
    )]
    pub idempotency_key: Option<String>,

    #[arg(
        long,
        global = true,
        default_value_t = 30,
        help = "Network timeout in seconds for remote calls"
    )]
    pub network_timeout_secs: u64,

    #[arg(
        long,
        global = true,
        default_value_t = 0,
        help = "Retry count for transient network failures/timeouts"
    )]
    pub network_retries: u32,

    #[arg(
        long,
        global = true,
        value_enum,
        help = "Policy behavior for potentially risky PSBT operations: warn|strict (defaults to strict in --agent mode, warn otherwise)"
    )]
    pub policy_mode: Option<PolicyMode>,

    #[arg(skip)]
    pub explicit_network: bool,

    #[arg(skip)]
    pub started_at_unix_ms: u128,

    #[arg(skip)]
    pub password: Option<String>,

    #[cfg(feature = "mcp")]
    #[arg(skip)]
    pub mcp_binding: Option<crate::mcp::Binding>,
}

impl Cli {
    pub fn effective_policy_mode(&self) -> PolicyMode {
        self.policy_mode.unwrap_or(if self.agent {
            PolicyMode::Strict
        } else {
            PolicyMode::Warn
        })
    }
}

#[derive(Subcommand, Debug, Clone)]
pub enum Command {
    Setup(SetupArgs),
    Config(ConfigArgs),
    Wallet(WalletArgs),
    Sync(SyncArgs),
    Address(AddressArgs),
    /// Cached totals or verified spendability with --sync.
    Balance(crate::assets_cli::BalanceArgs),
    /// Inspect holdings and changes from a verified snapshot.
    Portfolio(crate::assets_cli::PortfolioArgs),
    /// Explain an asset and what shares its carrier.
    Asset(crate::assets_cli::AssetArgs),
    /// Locate or plan extraction of protected sats.
    Sat(crate::assets_cli::SatArgs),
    /// Reserve, review and execute a specific transfer.
    Transfer(crate::transfer::TransferArgs),
    /// Recover a transfer receipt after a restart.
    Operation(crate::transfer::OperationArgs),
    /// Manage time-limited transfer authority on the isolated signer.
    Grant(crate::transfer::GrantArgs),
    Utxo(UtxoArgs),
    Rune(RuneArgs),
    Message(MessageArgs),
    Policy(PolicyArgs),
    Schema(SchemaArgs),
    #[cfg(feature = "mcp")]
    Mcp(McpArgs),
    Tx(TxArgs),
    Psbt(PsbtArgs),
    /// Explicit carrier-disposal sale review and authorization (`0x83`/`0x81`, separate from ordinary `psbt sign`)
    Sale(SaleArgs),
    #[cfg(feature = "linked-agents")]
    #[command(hide = true)]
    Intent(IntentArgs),
    #[cfg(feature = "linked-agents")]
    #[command(hide = true)]
    Pair(IntentPairArgs),
    Account(AccountArgs),
    Wait(WaitArgs),
    Snapshot(SnapshotArgs),
    Lock(LockArgs),
    Scenario(ScenarioArgs),
    Inscription(InscriptionArgs),
    Version,
    Doctor,
}

#[derive(Parser, Debug, Clone)]
pub struct SetupArgs {
    #[arg(long)]
    pub profile: Option<String>,
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
    #[arg(long)]
    pub password_env: Option<String>,
    #[arg(long)]
    pub default_network: Option<String>,
    #[arg(long)]
    pub default_scheme: Option<String>,
    #[arg(long)]
    pub default_payment_address_type: Option<String>,
    #[arg(long)]
    pub default_esplora_url: Option<String>,
    #[arg(long)]
    pub default_ord_url: Option<String>,
    #[arg(long)]
    pub restore_mnemonic: Option<String>,
    #[arg(long)]
    pub words: Option<u8>,
}

#[derive(Parser, Debug, Clone)]
pub struct ConfigArgs {
    #[command(subcommand)]
    pub action: ConfigAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ConfigAction {
    Show,
    Set { key: String, value: String },
    Unset { key: String },
}

#[derive(Parser, Debug, Clone)]
pub struct WalletArgs {
    #[command(subcommand)]
    pub action: WalletAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum WalletAction {
    Init {
        #[arg(long)]
        words: Option<u8>,
        #[arg(long)]
        network: Option<String>,
        #[arg(long)]
        scheme: Option<String>,
        #[arg(long)]
        payment_address_type: Option<String>,
        #[arg(
            long,
            help = "Environment variable containing optional BIP-39 passphrase (exact bytes, never trimmed)"
        )]
        passphrase_env: Option<String>,
        #[arg(
            long,
            help = "Read optional BIP-39 passphrase from stdin (strips only a single trailing newline; mutually exclusive with --password-stdin)"
        )]
        passphrase_stdin: bool,
        #[arg(long)]
        overwrite: bool,
    },
    Import {
        #[arg(long)]
        mnemonic: Option<String>,
        #[arg(long = "taproot-xpub", visible_alias = "xpub")]
        taproot_xpub: Option<String>,
        #[arg(long = "payment-xpub")]
        payment_xpub: Option<String>,
        #[arg(long)]
        address: Option<String>,
        #[arg(long)]
        network: Option<String>,
        #[arg(long)]
        scheme: Option<String>,
        #[arg(long)]
        payment_address_type: Option<String>,
        #[arg(
            long,
            help = "Environment variable containing optional BIP-39 passphrase (exact bytes, never trimmed)"
        )]
        passphrase_env: Option<String>,
        #[arg(
            long,
            help = "Read optional BIP-39 passphrase from stdin (strips only a single trailing newline; mutually exclusive with --password-stdin)"
        )]
        passphrase_stdin: bool,
        #[arg(long)]
        overwrite: bool,
    },
    Info,
    RevealMnemonic,
    /// Migrate a legacy v1/v2 password vault profile to version-3 vault encryption.
    Migrate,
}

#[derive(Parser, Debug, Clone)]
pub struct SyncArgs {
    #[command(subcommand)]
    pub target: SyncTarget,
}

#[derive(Subcommand, Debug, Clone)]
pub enum SyncTarget {
    Chain,
    Ordinals,
}

#[derive(Parser, Debug, Clone)]
pub struct AddressArgs {
    #[command(subcommand)]
    pub kind: AddressKind,
}

#[derive(Subcommand, Debug, Clone)]
pub enum AddressKind {
    Taproot {
        #[arg(long)]
        index: Option<u32>,
        #[arg(long)]
        new: bool,
    },
    Payment {
        #[arg(long)]
        index: Option<u32>,
        #[arg(long)]
        new: bool,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct TxArgs {
    #[command(subcommand)]
    pub action: TxAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum TxAction {
    List {
        #[arg(long)]
        limit: Option<usize>,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct PsbtArgs {
    #[command(subcommand)]
    pub action: PsbtAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum PsbtAction {
    Create {
        #[arg(long)]
        to: String,
        #[arg(long)]
        amount_sats: u64,
        #[arg(long, help = "Fee rate in sat/vB (fractional values supported)")]
        fee_rate: f64,
        #[arg(long)]
        out_file: Option<PathBuf>,
        #[arg(
            long,
            help = "Preview PSBT and psbt_sha256 without writing files or persisting wallet state"
        )]
        dry_run: bool,
    },
    Analyze {
        #[arg(long)]
        psbt: Option<String>,
        #[arg(long)]
        psbt_file: Option<PathBuf>,
        #[arg(long)]
        psbt_stdin: bool,
        #[arg(
            long,
            help = "Skip live Esplora/Ord sync and perform offline read-only inspection"
        )]
        offline: bool,
    },
    Sign {
        #[arg(long)]
        psbt: Option<String>,
        #[arg(long)]
        psbt_file: Option<PathBuf>,
        #[arg(long)]
        psbt_stdin: bool,
        #[arg(long)]
        sign_inputs: Option<String>,
        #[arg(long)]
        sighash: Option<u8>,
        #[arg(long)]
        finalize: bool,
        #[arg(
            long,
            help = "Opt in to spending proven-clean unconfirmed wallet change via strict one-shot ancestor proofs (never weakens global UTXO classification)"
        )]
        allow_unconfirmed_change: bool,
        #[arg(
            long,
            help = "Requires --allow-unconfirmed-change. Also accept verified observed foreign SegWit v0 / P2TR key-path witnesses on unconfirmed ancestors (conditional on no same-TXID Tapscript witness substitution before confirmation)"
        )]
        allow_observed_foreign_witness: bool,
        #[arg(
            long,
            help = "Preserve wallet BIP-32 derivation paths and master key fingerprints in the returned PSBT (stripped by default for privacy)"
        )]
        keep_derivation: bool,
        #[arg(long)]
        out_file: Option<PathBuf>,
        #[arg(
            long,
            help = "Verify policy and preview without signing or writing files"
        )]
        dry_run: bool,
    },
    /// Sign a batch of 1-16 PSBTs atomically under one unlock and one live sync
    SignBatch {
        #[arg(
            long,
            help = "JSON batch request string (array of entries or {entries: [...]})"
        )]
        batch: Option<String>,
        #[arg(long, help = "Path to JSON batch request file")]
        batch_file: Option<PathBuf>,
        #[arg(
            long,
            help = "Read JSON batch request from stdin (mutually exclusive with --password-stdin)"
        )]
        batch_stdin: bool,
        #[arg(
            long,
            help = "Opt in to spending proven-clean unconfirmed wallet change via strict one-shot ancestor proofs (never weakens global UTXO classification)"
        )]
        allow_unconfirmed_change: bool,
        #[arg(
            long,
            help = "Requires --allow-unconfirmed-change. Also accept verified observed foreign SegWit v0 / P2TR key-path witnesses on unconfirmed ancestors (conditional on no same-TXID Tapscript witness substitution before confirmation)"
        )]
        allow_observed_foreign_witness: bool,
        #[arg(
            long,
            help = "Preserve wallet BIP-32 derivation paths and master key fingerprints in the returned PSBT (stripped by default for privacy)"
        )]
        keep_derivation: bool,
        #[arg(long, help = "Write signed batch JSON output to file")]
        out_file: Option<PathBuf>,
        #[arg(
            long,
            help = "Preflight all entries and verify policy without signing or writing files"
        )]
        dry_run: bool,
    },
    Broadcast {
        #[arg(long)]
        psbt: Option<String>,
        #[arg(long)]
        psbt_file: Option<PathBuf>,
        #[arg(long)]
        psbt_stdin: bool,
        #[arg(
            long,
            help = "Verify policy and preview deterministic txid/psbt_sha256 without broadcasting"
        )]
        dry_run: bool,
    },
}

#[cfg(feature = "linked-agents")]
#[derive(Parser, Debug, Clone)]
pub struct IntentArgs {
    #[command(subcommand)]
    pub action: IntentAction,
}

#[cfg(feature = "linked-agents")]
#[derive(Subcommand, Debug, Clone)]
pub enum IntentAction {
    Pair(IntentPairArgs),
    Send {
        #[arg(long)]
        pairing_id: String,
        #[arg(long)]
        payload_json: String,
        #[arg(long)]
        now_unix: Option<u64>,
        #[arg(long)]
        expires_in_secs: Option<u64>,
        #[arg(long)]
        nonce: Option<u64>,
        #[arg(long)]
        agent_secret_key_hex: Option<String>,
        #[arg(long = "relay")]
        relay: Vec<String>,
        #[arg(long, default_value = "bitcoin")]
        network: String,
    },
    WaitReceipt {
        #[arg(long)]
        pairing_id: String,
        #[arg(long)]
        intent_id: String,
        #[arg(long, default_value_t = 30_000)]
        timeout_ms: u64,
        #[arg(long)]
        agent_secret_key_hex: Option<String>,
        #[arg(long = "relay")]
        relay: Vec<String>,
        #[arg(
            long,
            default_value_t = false,
            help = "Allow wait-receipt to proceed when intent action cannot be resolved locally (cross-device recovery)"
        )]
        allow_unknown_intent_action: bool,
    },
    FixtureGenerate {
        #[arg(long)]
        now_unix: Option<u64>,
        #[arg(long)]
        agent_secret_key_hex: Option<String>,
        #[arg(long)]
        wallet_secret_key_hex: Option<String>,
    },
    FixtureVerify {
        #[arg(long)]
        fixture_json: Option<String>,
        #[arg(long)]
        fixture_file: Option<PathBuf>,
        #[arg(long)]
        fixture_stdin: bool,
    },
}

#[cfg(feature = "linked-agents")]
#[derive(Parser, Debug, Clone)]
pub struct IntentPairArgs {
    #[command(subcommand)]
    pub action: IntentPairAction,
}

#[cfg(feature = "linked-agents")]
#[derive(Subcommand, Debug, Clone)]
pub enum IntentPairAction {
    Start {
        #[arg(long)]
        now_unix: Option<u64>,
        #[arg(long)]
        expires_in_secs: Option<u64>,
        #[arg(long)]
        agent_secret_key_hex: Option<String>,
        #[arg(long = "relay")]
        relay: Vec<String>,
        #[arg(long, default_value = "bitcoin")]
        network: String,
        #[arg(long)]
        show_json: bool,
        #[arg(long)]
        no_wait: bool,
    },
    Finish {
        #[arg(long)]
        now_unix: Option<u64>,
        #[arg(long)]
        request_json: Option<String>,
        #[arg(long)]
        request_file: Option<PathBuf>,
        #[arg(long)]
        agent_secret_key_hex: Option<String>,
        #[arg(long)]
        ack_json: Option<String>,
        #[arg(long)]
        ack_file: Option<PathBuf>,
        #[arg(long)]
        ack_code: Option<String>,
    },
    List {},
    Show {
        #[arg(long)]
        pairing_id: String,
    },
    Pause {
        #[arg(long)]
        pairing_id: String,
        #[arg(long)]
        now_unix: Option<u64>,
    },
    Resume {
        #[arg(long)]
        pairing_id: String,
        #[arg(long)]
        now_unix: Option<u64>,
    },
    Revoke {
        #[arg(long)]
        pairing_id: String,
        #[arg(long)]
        now_unix: Option<u64>,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct AccountArgs {
    #[command(subcommand)]
    pub action: AccountAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum AccountAction {
    List {
        #[arg(long)]
        count: Option<u32>,
    },
    Use {
        #[arg(long)]
        index: u32,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct WaitArgs {
    #[command(subcommand)]
    pub action: WaitAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum WaitAction {
    TxConfirmed {
        #[arg(long)]
        txid: String,
        #[arg(long, default_value_t = 300)]
        timeout_secs: u64,
        #[arg(long, default_value_t = 5)]
        poll_secs: u64,
    },
    Balance {
        #[arg(long)]
        confirmed_at_least: u64,
        #[arg(long, default_value_t = 300)]
        timeout_secs: u64,
        #[arg(long, default_value_t = 5)]
        poll_secs: u64,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct SnapshotArgs {
    #[command(subcommand)]
    pub action: SnapshotAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum SnapshotAction {
    Save {
        #[arg(long)]
        name: String,
        #[arg(long)]
        overwrite: bool,
    },
    Restore {
        #[arg(long)]
        name: String,
    },
    List,
}

#[derive(Parser, Debug, Clone)]
pub struct LockArgs {
    #[command(subcommand)]
    pub action: LockAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum LockAction {
    Info,
    Clear,
}

#[derive(Parser, Debug, Clone)]
pub struct ScenarioArgs {
    #[command(subcommand)]
    pub action: ScenarioAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum ScenarioAction {
    Mine {
        #[arg(long, default_value_t = 1)]
        blocks: u32,
        #[arg(long)]
        address: Option<String>,
    },
    Fund {
        #[arg(long, default_value = "1.0")]
        amount_btc: String,
        #[arg(long)]
        address: Option<String>,
        #[arg(long, default_value_t = 1)]
        mine_blocks: u32,
    },
    Reset {
        #[arg(long)]
        remove_profile: bool,
        #[arg(long)]
        remove_snapshots: bool,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct InscriptionArgs {
    #[command(subcommand)]
    pub action: InscriptionAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum InscriptionAction {
    /// Plan delivery of one inscription, refusing mixed protected outputs
    Send {
        #[arg(long)]
        id: String,
        #[arg(long)]
        to: String,
        #[command(flatten)]
        plan: crate::assets_cli::PlanArgs,
    },
    /// Recover excess cardinal sats while retaining the inscription in this wallet
    Salvage {
        #[arg(long)]
        outpoint: String,
        #[command(flatten)]
        plan: crate::assets_cli::PlanArgs,
    },
    List {
        #[arg(long)]
        limit: Option<usize>,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct UtxoArgs {
    #[command(subcommand)]
    pub action: UtxoAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum UtxoAction {
    /// List wallet UTXOs with confirmation and asset-protection metadata
    List {
        #[arg(long, help = "Maximum number of UTXOs to return")]
        limit: Option<usize>,
        #[arg(
            long,
            help = "Require live verification and include only confirmed cardinal outputs"
        )]
        spendable_only: bool,
        #[arg(long, help = "Run live Esplora + Ord sync before listing UTXOs")]
        sync: bool,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct RuneArgs {
    #[command(subcommand)]
    pub action: RuneAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum RuneAction {
    /// List wallet Rune balances
    List {
        #[arg(long, help = "Maximum number of Rune balances to return")]
        limit: Option<usize>,
        #[arg(long, help = "Run live Esplora + Ord sync before listing Runes")]
        sync: bool,
    },
    /// Show verified raw balances and the units held with inscriptions or rare sats
    Sendable,
    /// Build an audited Rune transfer PSBT with live sync, spending guardrails, and Shield analysis
    Send {
        #[arg(long, help = "Rune ID (block:tx) or spaced/unspaced Rune name")]
        rune: String,
        #[arg(long, help = "Recipient Bitcoin address")]
        to: String,
        #[arg(long, conflicts_with_all = ["amount_raw", "amount_display"],
            required_unless_present_any = ["amount_raw", "amount_display"],
            help = "Deprecated. Integers are raw base units, values with a dot are display units")]
        amount: Option<String>,
        #[arg(
            long,
            conflicts_with = "amount_display",
            help = "Exact positive integer base units"
        )]
        amount_raw: Option<String>,
        #[arg(
            long,
            help = "Display units, including whole numbers, scaled by verified divisibility"
        )]
        amount_display: Option<String>,
        #[arg(long, help = "Fee rate in sat/vB (fractional values supported)")]
        fee_rate: f64,
        #[arg(long, help = "Write resulting PSBT base64 to file")]
        out_file: Option<PathBuf>,
        #[arg(
            long,
            help = "Preview PSBT, psbt_sha256, and Shield analysis without writing files or persisting state"
        )]
        dry_run: bool,
    },
    /// Transfer several different Runes to one recipient in one audited PSBT
    SendBatch {
        #[arg(
            long,
            required_unless_present = "file",
            conflicts_with = "file",
            help = "JSON array of 2–32 items, each with rune and amount_raw or amount_display strings"
        )]
        batch: Option<String>,
        #[arg(long, alias = "batch-file", help = "Read the JSON array from a file")]
        file: Option<PathBuf>,
        #[arg(long, help = "Recipient Bitcoin address for all Runes")]
        to: String,
        #[arg(long, help = "Fee rate in sat/vB")]
        fee_rate: f64,
        #[arg(long, help = "Write resulting PSBT base64 to file")]
        out_file: Option<PathBuf>,
        #[arg(long, help = "Preview without writing files or persisting state")]
        dry_run: bool,
    },
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
#[value(rename_all = "kebab-case")]
pub enum MessageProofFormatArg {
    BareBase64,
    Prefixed,
}

#[derive(Parser, Debug, Clone)]
pub struct MessageArgs {
    #[command(subcommand)]
    pub action: MessageAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum MessageAction {
    /// Create a BIP-322 simple message proof for an owned wallet address (Seed profile required)
    Sign {
        #[arg(long, help = "Owned Bitcoin address to sign with")]
        address: String,
        #[arg(
            long,
            help = "Exact UTF-8 message string to sign (never trimmed; mutually exclusive with --message-stdin)"
        )]
        message: Option<String>,
        #[arg(
            long,
            help = "Read exact UTF-8 message bytes from stdin (never trimmed; mutually exclusive with --message and --password-stdin)"
        )]
        message_stdin: bool,
        #[arg(
            long,
            value_enum,
            help = "Proof encoding format: bare-base64 (default) or prefixed (smp...)"
        )]
        format: Option<MessageProofFormatArg>,
    },
    /// Verify a BIP-322 simple message proof offline (no wallet profile required)
    Verify {
        #[arg(long, help = "Bitcoin address that purportedly signed the message")]
        address: String,
        #[arg(
            long,
            help = "Exact UTF-8 message string (never trimmed; mutually exclusive with --message-stdin)"
        )]
        message: Option<String>,
        #[arg(
            long,
            help = "Read exact UTF-8 message bytes from stdin (never trimmed; mutually exclusive with --message)"
        )]
        message_stdin: bool,
        #[arg(long, help = "BIP-322 simple signature proof")]
        signature: String,
        #[arg(
            long,
            value_enum,
            help = "Proof encoding format (auto-detected from 'smp' prefix when omitted)"
        )]
        format: Option<MessageProofFormatArg>,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct SaleArgs {
    #[command(subcommand)]
    pub action: SaleAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum SaleAction {
    /// Review a carrier-disposal sale PSBT (key-path or 2-of-2 lockbox) without signing
    Review {
        #[arg(long)]
        psbt: Option<String>,
        #[arg(long)]
        psbt_file: Option<PathBuf>,
        #[arg(long)]
        psbt_stdin: bool,
        #[arg(
            long,
            help = "Optional unconfirmed ALL/DEFAULT Rune split parent PSBT (base64)"
        )]
        parent_psbt: Option<String>,
        #[arg(
            long,
            help = "Optional path to unconfirmed ALL/DEFAULT Rune split parent PSBT file"
        )]
        parent_psbt_file: Option<PathBuf>,
        #[arg(
            long,
            help = "Partial sighash mode: 131 (0x83 SINGLE|ANYONECANPAY, default) or 129 (0x81 ALL|ANYONECANPAY)"
        )]
        sighash: Option<u8>,
    },
    /// Authorize explicit carrier disposal (0x83/0x81) after verifying assets, payout, and lockbox safety
    Authorize {
        #[arg(long)]
        psbt: Option<String>,
        #[arg(long)]
        psbt_file: Option<PathBuf>,
        #[arg(long)]
        psbt_stdin: bool,
        #[arg(
            long,
            help = "Optional unconfirmed ALL/DEFAULT Rune split parent PSBT (base64)"
        )]
        parent_psbt: Option<String>,
        #[arg(
            long,
            help = "Optional path to unconfirmed ALL/DEFAULT Rune split parent PSBT file"
        )]
        parent_psbt_file: Option<PathBuf>,
        #[arg(
            long,
            help = "Partial sighash mode: 131 (0x83 SINGLE|ANYONECANPAY, default) or 129 (0x81 ALL|ANYONECANPAY)"
        )]
        sighash: Option<u8>,
        #[arg(
            long,
            help = "Required minimum net proceeds in sats (committed owned payout minus carrier input value)"
        )]
        min_proceeds_sats: Option<u64>,
        #[arg(
            long = "dispose-rune",
            help = "Exact Rune holding disposed on the carrier (<block:tx>=<raw_u128>, repeatable)"
        )]
        dispose_rune: Vec<String>,
        #[arg(
            long = "dispose-inscription",
            help = "Exact inscription ID disposed on the carrier (repeatable)"
        )]
        dispose_inscription: Vec<String>,
        #[arg(
            long,
            help = "Explicitly acknowledge carrier disposal, non-expiring partial signature, and uncommitted future fee/destination"
        )]
        ack_carrier_disposal: bool,
        #[arg(
            long,
            help = "Preserve wallet BIP-32 derivation paths and master key fingerprints in the returned PSBT (stripped by default for privacy)"
        )]
        keep_derivation: bool,
        #[arg(long, help = "Optional path to write the signed sale PSBT")]
        out_file: Option<PathBuf>,
        #[arg(
            long,
            help = "Run full Core review and guardrail checks without signing"
        )]
        dry_run: bool,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct PolicyArgs {
    #[command(subcommand)]
    pub action: PolicyAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum PolicyAction {
    /// Show active merged spending guardrails and their sources (user / system)
    Show,
}

#[derive(Parser, Debug, Clone)]
pub struct SchemaArgs {
    /// Return just the matching command descriptions, argument types and effects
    #[arg(long)]
    pub compact: bool,

    /// Optional command path filter (e.g. "psbt create" or "balance")
    pub command: Vec<String>,
}

#[cfg(feature = "mcp")]
#[derive(Parser, Debug, Clone)]
pub struct McpArgs {
    #[command(subcommand)]
    pub action: McpAction,
}

#[cfg(feature = "mcp")]
#[derive(Subcommand, Debug, Clone)]
pub enum McpAction {
    /// Serve Zinc wallet tools over stdio JSON-RPC 2.0 (Model Context Protocol)
    Serve {
        /// Add capabilities to the read-only baseline. Only grant needed actions
        #[arg(long, value_enum, value_delimiter = ',')]
        capabilities: Vec<McpCapability>,

        /// Require this account. Otherwise bind to the active account at startup
        #[arg(long)]
        account_index: Option<u32>,
    },
}

#[cfg(feature = "mcp")]
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpCapability {
    /// Read balances, asset data and transaction information (always allowed)
    Read,
    /// Derive new addresses, sync state, build or cancel unsigned plans
    Plan,
    /// Execute an approved plan without exporting the signed PSBT
    Execute,
    /// Sign arbitrary policy-compliant PSBTs and export signatures
    Sign,
    /// Submit policy-compliant transactions
    Broadcast,
    /// Sign BIP-322 proofs
    Message,
    /// Authorize carrier-disposal listings
    Sale,
}

#[cfg(test)]
mod tests {
    use super::{Cli, Command, InscriptionAction, PolicyMode, PsbtAction, WalletAction};
    use clap::Parser;

    #[test]
    fn agent_mode_defaults_to_strict_policy_human_defaults_to_warn() {
        let human = Cli::try_parse_from(["zinc-cli", "balance"]).expect("parse human");
        assert_eq!(human.effective_policy_mode(), PolicyMode::Warn);

        let agent = Cli::try_parse_from(["zinc-cli", "--agent", "balance"]).expect("parse agent");
        assert_eq!(agent.effective_policy_mode(), PolicyMode::Strict);

        let agent_warn =
            Cli::try_parse_from(["zinc-cli", "--agent", "--policy-mode", "warn", "balance"])
                .expect("parse agent warn override");
        assert_eq!(agent_warn.effective_policy_mode(), PolicyMode::Warn);
    }

    #[test]
    fn parses_fractional_fee_rate_and_dry_run_flags() {
        let cli = Cli::try_parse_from([
            "zinc-cli",
            "psbt",
            "create",
            "--to",
            "bc1qexample",
            "--amount-sats",
            "5000",
            "--fee-rate",
            "1.5",
            "--dry-run",
        ])
        .expect("parse psbt create");

        match cli.command {
            Command::Psbt(args) => match args.action {
                PsbtAction::Create {
                    fee_rate, dry_run, ..
                } => {
                    assert!((fee_rate - 1.5).abs() < f64::EPSILON);
                    assert!(dry_run);
                }
                _ => panic!("expected psbt create"),
            },
            _ => panic!("expected psbt command"),
        }
    }

    #[test]
    fn parses_psbt_analyze_offline_and_inscription_limit_and_wallet_migrate() {
        let analyze = Cli::try_parse_from([
            "zinc-cli",
            "psbt",
            "analyze",
            "--psbt",
            "cHNidP8=",
            "--offline",
        ])
        .expect("parse analyze offline");
        assert!(matches!(
            analyze.command,
            Command::Psbt(args) if matches!(args.action, PsbtAction::Analyze { offline: true, .. })
        ));

        let ins = Cli::try_parse_from(["zinc-cli", "inscription", "list", "--limit", "5"])
            .expect("parse inscription list limit");
        assert!(matches!(
            ins.command,
            Command::Inscription(args) if matches!(args.action, InscriptionAction::List { limit: Some(5) })
        ));

        let migrate =
            Cli::try_parse_from(["zinc-cli", "wallet", "migrate"]).expect("parse wallet migrate");
        assert!(matches!(
            migrate.command,
            Command::Wallet(args) if matches!(args.action, WalletAction::Migrate)
        ));
    }

    #[test]
    fn parses_wave2_subcommands_and_passphrase_flags() {
        use super::{MessageAction, PolicyAction, RuneAction, UtxoAction};

        let utxo = Cli::try_parse_from([
            "zinc-cli",
            "utxo",
            "list",
            "--limit",
            "10",
            "--spendable-only",
            "--sync",
        ])
        .expect("parse utxo list");
        assert!(matches!(
            utxo.command,
            Command::Utxo(args) if matches!(
                args.action,
                UtxoAction::List {
                    limit: Some(10),
                    spendable_only: true,
                    sync: true
                }
            )
        ));

        let rune_send = Cli::try_parse_from([
            "zinc-cli",
            "rune",
            "send",
            "--rune",
            "840000:1",
            "--to",
            "bc1qexample",
            "--amount",
            "12.5",
            "--fee-rate",
            "2.25",
            "--dry-run",
        ])
        .expect("parse rune send");
        assert!(matches!(
            rune_send.command,
            Command::Rune(args) if matches!(args.action, RuneAction::Send { dry_run: true, .. })
        ));

        let init_pp = Cli::try_parse_from([
            "zinc-cli",
            "wallet",
            "init",
            "--passphrase-env",
            "MY_PASSPHRASE",
        ])
        .expect("parse wallet init passphrase-env");
        assert!(matches!(
            init_pp.command,
            Command::Wallet(args) if matches!(
                args.action,
                WalletAction::Init { passphrase_env: Some(_), passphrase_stdin: false, .. }
            )
        ));

        let msg_verify = Cli::try_parse_from([
            "zinc-cli",
            "message",
            "verify",
            "--address",
            "tb1pexample",
            "--message",
            "hello",
            "--signature",
            "sig",
        ])
        .expect("parse message verify");
        assert!(matches!(
            msg_verify.command,
            Command::Message(args) if matches!(args.action, MessageAction::Verify { .. })
        ));

        let pol = Cli::try_parse_from(["zinc-cli", "policy", "show"]).expect("parse policy show");
        assert!(matches!(
            pol.command,
            Command::Policy(args) if matches!(args.action, PolicyAction::Show)
        ));

        let schema = Cli::try_parse_from(["zinc-cli", "schema", "psbt create"])
            .expect("parse schema with filter");
        assert!(matches!(schema.command, Command::Schema(args) if args.command == ["psbt create"]));
    }

    #[test]
    fn parses_keep_derivation_flags_with_false_default() {
        use super::SaleAction;

        let sign_default = Cli::try_parse_from(["zinc-cli", "psbt", "sign", "--psbt", "cHNidP8="])
            .expect("parse psbt sign default");
        assert!(matches!(
            sign_default.command,
            Command::Psbt(args) if matches!(args.action, PsbtAction::Sign { keep_derivation: false, .. })
        ));

        let sign_keep = Cli::try_parse_from([
            "zinc-cli",
            "psbt",
            "sign",
            "--psbt",
            "cHNidP8=",
            "--keep-derivation",
        ])
        .expect("parse psbt sign keep-derivation");
        assert!(matches!(
            sign_keep.command,
            Command::Psbt(args) if matches!(args.action, PsbtAction::Sign { keep_derivation: true, .. })
        ));

        let batch_keep = Cli::try_parse_from([
            "zinc-cli",
            "psbt",
            "sign-batch",
            "--batch",
            "[]",
            "--keep-derivation",
        ])
        .expect("parse psbt sign-batch keep-derivation");
        assert!(matches!(
            batch_keep.command,
            Command::Psbt(args) if matches!(args.action, PsbtAction::SignBatch { keep_derivation: true, .. })
        ));

        let sale_keep = Cli::try_parse_from([
            "zinc-cli",
            "sale",
            "authorize",
            "--psbt",
            "cHNidP8=",
            "--keep-derivation",
        ])
        .expect("parse sale authorize keep-derivation");
        assert!(matches!(
            sale_keep.command,
            Command::Sale(args) if matches!(args.action, SaleAction::Authorize { keep_derivation: true, .. })
        ));
    }

    #[cfg(feature = "linked-agents")]
    #[test]
    fn parses_linked_agents_subcommands() {
        use super::{IntentAction, IntentPairAction};

        let cli = Cli::try_parse_from([
            "zinc-cli",
            "intent",
            "pair",
            "start",
            "--network",
            "signet",
            "--expires-in-secs",
            "900",
            "--relay",
            "wss://relay.one",
        ])
        .expect("cli parse");

        match cli.command {
            Command::Intent(args) => match args.action {
                IntentAction::Pair(pair_args) => match pair_args.action {
                    IntentPairAction::Start {
                        network,
                        expires_in_secs,
                        relay,
                        ..
                    } => {
                        assert_eq!(network, "signet");
                        assert_eq!(expires_in_secs, Some(900));
                        assert_eq!(relay, vec!["wss://relay.one"]);
                    }
                    _ => panic!("expected intent pair start action"),
                },
                _ => panic!("expected intent pair action"),
            },
            _ => panic!("expected intent command"),
        }
    }
}
