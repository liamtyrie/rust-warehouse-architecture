//! Operational tooling for the warehouse's Kafka topics.
//!
//! ```text
//! warehouse-ops topics                 Declared topics vs what's on the broker
//! warehouse-ops topics --apply         Create any declared topics that are missing
//!
//! warehouse-ops dlq list               Dead-letter topics with total and pending counts
//! warehouse-ops dlq show <topic>       Pending dead-lettered messages, with why they failed
//! warehouse-ops dlq replay <topic>     Put pending messages back on their original topic
//! warehouse-ops dlq skip <topic>       Mark pending messages as handled without replaying
//!
//! warehouse-ops reset [--yes]         Empty the warehouse: databases, topics, consumer groups
//! ```
//!
//! `<topic>` may be given with or without the `.dlq` suffix.

mod dlq;
mod reset;
mod topics;

use clap::{Parser, Subcommand};
use common_kafka::KafkaConfig;

#[derive(Parser)]
#[command(
    name = "warehouse-ops",
    about = "Operate the warehouse's Kafka topics, or reset it"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Compare declared topics with the broker.
    Topics {
        /// Create declared topics that are missing.
        #[arg(long)]
        apply: bool,
    },
    /// Inspect and recover dead-lettered messages.
    Dlq {
        #[command(subcommand)]
        command: DlqCommand,
    },
    /// Empty the warehouse to start again: drop every `warehouse_*` database and delete the
    /// topics and consumer groups. Lists what it would remove unless given `--yes`.
    Reset {
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand)]
pub enum DlqCommand {
    /// Every dead-letter topic with its total and pending message counts.
    List,
    /// Print dead-lettered messages.
    Show {
        topic: String,
        /// Include messages already replayed or skipped.
        #[arg(long)]
        all: bool,
        /// Print payloads in full instead of truncating them.
        #[arg(long)]
        full: bool,
    },
    /// Republish pending messages to the topic they originally failed on, then mark them
    /// handled. Messages that fail again are dead-lettered again as new messages.
    Replay {
        topic: String,
        /// Only messages at or before this offset.
        #[arg(long)]
        up_to: Option<i64>,
        /// Show what would be replayed without doing it.
        #[arg(long)]
        dry_run: bool,
    },
    /// Mark pending messages as handled without replaying them (e.g. after a manual fix).
    Skip {
        topic: String,
        /// Only messages at or before this offset.
        #[arg(long)]
        up_to: Option<i64>,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let config = KafkaConfig::from_env();

    let result = match cli.command {
        Command::Topics { apply } => topics::run(&config, apply).await,
        Command::Dlq { command } => dlq::run(&config, command).await,
        Command::Reset { yes } => reset::run(&config, yes).await,
    };

    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
