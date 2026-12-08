//! Runs the whole building in (scaled) real time, from one config file: trucks arriving through
//! the day, unloaders, receivers, stowers, customers ordering, pickers, ICQA counters and
//! packers, each working their shift and taking realistic time over each task. Large items
//! then go by linehaul to the two-person partner's hub, where routes are planned each morning
//! and eight van crews deliver them. Everything goes
//! through the services' HTTP APIs, exactly as the dashboard's stations do, so a person at a
//! station works alongside the simulated staff.
//!
//! Usage: `warehouse-sim [CONFIG]` (default `config/warehouse-sim.toml`, or `SIM_CONFIG`).
//! See the config file for the settings and their environment overrides.

mod config;
mod delivery;
mod inbound;
mod outbound;
mod sim;
mod stow;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use config::SimConfig;
use outbound::Popularity;
use sim::{Api, Clock, Role, Sim, Stats};

#[tokio::main]
async fn main() -> ExitCode {
    common_runtime::init_logging();
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), common_runtime::BoxError> {
    let path: PathBuf = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("SIM_CONFIG").ok())
        .unwrap_or_else(|| "config/warehouse-sim.toml".into())
        .into();
    let config = SimConfig::load(&path)?;
    let skus = inbound::load_manifest(&config.inbound.manifest)?;
    let popularity = Popularity::load(&config.orders.catalog)?;
    let areas = match &config.delivery {
        Some(d) => Some(Arc::new(delivery::Areas::load(&d.config)?)),
        None => None,
    };

    let stop = common_runtime::shutdown_token();
    let start = config::time_of_day(&config.clock.start)?;
    let ctx = Arc::new(Sim {
        clock: Clock::new(config.clock.speed, start, stop.clone()),
        api: Api::new()?,
        stats: Stats::default(),
        config,
    });

    let most = ctx.config.most_staff();
    tracing::info!(
        config = %path.display(),
        speed = ctx.clock.speed(),
        starts = ctx.clock.label(),
        hours = ctx.config.clock.hours,
        products_inbound = skus.len(),
        vans = areas.as_ref().map_or(0, |a| a.vans.len()),
        "Opening the building"
    );

    let mut tasks = tokio::task::JoinSet::new();
    if let Some(hours) = ctx.config.clock.hours {
        let ctx = ctx.clone();
        tasks.spawn(async move {
            if ctx.clock.wait(hours * 3600.0).await {
                tracing::info!(time = ctx.clock.label(), "Simulated time is up");
                ctx.clock.stop_token().cancel();
            }
        });
    }
    tasks.spawn(inbound::trucks(ctx.clone(), skus, popularity.large_items()));
    tasks.spawn(outbound::customers(ctx.clone(), popularity, areas.clone()));
    if let Some(areas) = &areas {
        tasks.spawn(delivery::linehaul_driver(ctx.clone()));
        tasks.spawn(delivery::planner(ctx.clone()));
        for van in &areas.vans {
            tasks.spawn(delivery::van_crew(ctx.clone(), van.clone()));
        }
    }
    for role in Role::ALL {
        for n in 1..=role.headcount(&most) {
            let ctx = ctx.clone();
            match role {
                Role::Unloader => tasks.spawn(inbound::unloader(ctx, n)),
                Role::Receiver => tasks.spawn(inbound::receiver(ctx, n)),
                Role::Stower => tasks.spawn(stow::stower(ctx, n)),
                Role::Picker => tasks.spawn(outbound::picker(ctx, n)),
                Role::Counter => tasks.spawn(outbound::counter(ctx, n)),
                Role::Packer => tasks.spawn(outbound::packer(ctx, n)),
            };
        }
    }
    tasks.spawn(report(ctx.clone()));

    while let Some(done) = tasks.join_next().await {
        done?;
    }
    tracing::info!(time = ctx.clock.label(), totals = %ctx.stats.snapshot(), "Building closed");
    Ok(())
}

/// Log the totals every simulated hour, and announce each shift as it starts.
async fn report(ctx: sim::Ctx) {
    let mut shift: Option<String> = None;
    loop {
        let (name, staff) = ctx.config.staff_at(ctx.clock.time_of_day());
        if name.map(String::from) != shift {
            shift = name.map(String::from);
            tracing::info!(
                time = ctx.clock.label(),
                shift = shift.as_deref().unwrap_or("none"),
                unloaders = staff.unloaders,
                receivers = staff.receivers,
                stowers = staff.stowers,
                pickers = staff.pickers,
                counters = staff.counters,
                packers = staff.packers,
                "Shift change"
            );
        }
        // Check for shift changes each simulated minute; report on the hour.
        let before = ctx.clock.hour();
        if !ctx.clock.wait(60.0).await {
            return;
        }
        if ctx.clock.hour() != before {
            tracing::info!(time = ctx.clock.label(), totals = %ctx.stats.snapshot(), "Hourly totals");
        }
    }
}
