use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser, Debug, Clone)]
pub struct BalanceArgs {
    /// Reconcile chain and Ord data to determine verified spendability
    #[arg(long)]
    pub sync: bool,
}

#[derive(Parser, Debug, Clone)]
pub struct PortfolioArgs {
    #[command(subcommand)]
    pub action: PortfolioAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum PortfolioAction {
    /// Reconcile all holdings and show a verified summary and a page of outputs
    Inspect {
        /// Explicitly request the default live reconciliation
        #[arg(long)]
        sync: bool,
        /// Number of outputs per page (default 25, maximum 250)
        #[arg(long)]
        limit: Option<usize>,
        /// Continue a previous inspect response while the snapshot is current
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Compare current holdings with a previous inspect or changes snapshot
    Changes {
        #[arg(long)]
        since: String,
    },
}

#[derive(Parser, Debug, Clone)]
pub struct AssetArgs {
    #[command(subcommand)]
    pub action: AssetAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum AssetAction {
    /// Explain an inscription ID, Rune ID, rare sat number or outpoint
    Explain { id: String },
}

#[derive(Parser, Debug, Clone)]
pub struct SatArgs {
    #[command(subcommand)]
    pub action: SatAction,
}

#[derive(Subcommand, Debug, Clone)]
pub enum SatAction {
    /// List verified non-common sats, optionally filtered by exact ordinal rarity
    List {
        #[arg(long)]
        rarity: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Locate a verified non-common sat by its absolute ordinal number
    Locate { number: u64 },
    /// Plan extraction of a protected range to the wallet's Taproot address
    Extract {
        #[arg(long)]
        outpoint: String,
        #[command(flatten)]
        plan: PlanArgs,
    },
}

#[derive(clap::Args, Debug, Clone)]
pub struct PlanArgs {
    /// Fee rate in sats per virtual byte
    #[arg(long)]
    pub fee_rate: f64,
    /// Target protected postage, or maximum intact carrier value for sends (at least 546 sats)
    #[arg(long, default_value_t = 546)]
    pub postage_sats: u64,
    /// Optionally export the unsigned PSBT
    #[arg(long)]
    pub out_file: Option<PathBuf>,
    /// Return the unsigned plan without writing the output file
    #[arg(long)]
    pub dry_run: bool,
}
