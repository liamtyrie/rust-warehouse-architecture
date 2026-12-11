//! `reset`: empty the warehouse to start again. Drops every `warehouse_*` database, deletes the
//! declared topics (and their dead-letter topics) and the consumer groups. Stop the services
//! first; then run each service's `setup`, import the catalog, and stock the building
//! (`warehouse-sim restock`).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use common_events::topics;
use common_kafka::KafkaConfig;
use rdkafka::admin::{AdminClient, AdminOptions};
use rdkafka::client::DefaultClientContext;
use rdkafka::ClientConfig;

use crate::Result;

const TIMEOUT: Duration = Duration::from_secs(30);

/// The warehouse's own consumer groups: a service's name, optionally with a suffix
/// (`order-service.picking`), or the tools' (`warehouse-ops.dlq`, `warehouse-api`). Other
/// groups on the broker (Schema Registry's, say) are left alone.
fn ours(group: &str) -> bool {
    let base = group.split('.').next().unwrap_or_default();
    base.ends_with("-service") || base == "inbound-relay" || base.starts_with("warehouse-")
}

pub async fn run(config: &KafkaConfig, yes: bool) -> Result<()> {
    let client = common_outbox::connect("admin").await?.client().clone();
    let databases: Vec<String> = client
        .list_database_names()
        .await?
        .into_iter()
        .filter(|name| name.starts_with("warehouse_"))
        .collect();

    let admin: AdminClient<DefaultClientContext> = ClientConfig::new()
        .set("bootstrap.servers", &config.brokers)
        .create()?;
    let declared: HashSet<String> = topics::all().into_iter().map(|t| t.name).collect();
    let metadata = admin.inner().fetch_metadata(None, TIMEOUT)?;
    let doomed: Vec<String> = metadata
        .topics()
        .iter()
        .map(|t| t.name().to_string())
        .filter(|name| declared.contains(name))
        .collect();
    let groups: Vec<String> = admin
        .inner()
        .fetch_group_list(None, TIMEOUT)?
        .groups()
        .iter()
        .map(|g| g.name().to_string())
        .filter(|name| ours(name))
        .collect();

    println!("databases ({}): {}", databases.len(), databases.join(", "));
    println!("topics ({}): {}", doomed.len(), doomed.join(", "));
    println!("consumer groups ({}): {}", groups.len(), groups.join(", "));
    if !yes {
        println!("\nNothing removed. Stop the services, then run again with --yes to remove all of this.");
        return Ok(());
    }

    for name in &databases {
        client.database(name).drop().await?;
    }
    let options = AdminOptions::new().operation_timeout(Some(TIMEOUT));
    if !groups.is_empty() {
        let names: Vec<&str> = groups.iter().map(String::as_str).collect();
        for result in admin.delete_groups(&names, &options).await? {
            if let Err((group, code)) = result {
                eprintln!("couldn't delete group {group}: {code} (is a service still running?)");
            }
        }
    }
    if !doomed.is_empty() {
        let names: Vec<&str> = doomed.iter().map(String::as_str).collect();
        for result in admin.delete_topics(&names, &options).await? {
            if let Err((topic, code)) = result {
                eprintln!("couldn't delete topic {topic}: {code}");
            }
        }
    }
    // Deletion finishes in the background; wait so `setup` can create the topics again.
    let started = Instant::now();
    loop {
        let left = admin
            .inner()
            .fetch_metadata(None, TIMEOUT)?
            .topics()
            .iter()
            .filter(|t| declared.contains(t.name()))
            .count();
        if left == 0 {
            break;
        }
        if started.elapsed() > TIMEOUT {
            eprintln!("{left} topics are still being deleted; wait a moment before running setup");
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    println!(
        "\nRemoved. Next: each service's `setup`, `catalog-service import`, start the services, \
         then `warehouse-sim restock`."
    );
    Ok(())
}
