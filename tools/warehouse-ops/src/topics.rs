use common_events::topics::{self, Cleanup};
use common_kafka::{KafkaConfig, TopicAdmin, TopicState};

use crate::Result;

pub async fn run(config: &KafkaConfig, apply: bool) -> Result<()> {
    let admin = TopicAdmin::new(config)?;
    let declared = topics::all();

    if apply {
        let created = admin.ensure_topics(&declared).await?;
        if created.is_empty() {
            println!("All declared topics exist.");
        } else {
            for name in &created {
                println!("created {name}");
            }
        }
        println!();
    }

    println!(
        "{:<40} {:>8} {:>8}  {:<14} STATUS",
        "TOPIC", "DECLARED", "ACTUAL", "CLEANUP"
    );
    for (spec, state) in admin.state(&declared)? {
        let cleanup = match spec.cleanup {
            Cleanup::Compact => "compact".to_string(),
            Cleanup::Delete { retention } => {
                format!("delete {}d", retention.as_secs() / 86_400)
            }
        };
        let (actual, status) = match state {
            TopicState::Missing => ("-".to_string(), "missing (run with --apply)"),
            TopicState::Ok { partitions } => (partitions.to_string(), "ok"),
            TopicState::TooFewPartitions { partitions } => {
                (partitions.to_string(), "TOO FEW PARTITIONS")
            }
        };
        println!(
            "{:<40} {:>8} {:>8}  {:<14} {status}",
            spec.name, spec.partitions, actual, cleanup
        );
    }

    let declared_names: Vec<String> = declared.into_iter().map(|t| t.name).collect();
    let mut undeclared: Vec<String> = admin
        .existing_topics()?
        .into_keys()
        .filter(|name| !name.starts_with('_') && !declared_names.contains(name))
        .collect();
    undeclared.sort();
    if !undeclared.is_empty() {
        println!("\nOn the broker but not declared (typo, or a leftover?):");
        for name in undeclared {
            println!("  {name}");
        }
    }
    Ok(())
}
