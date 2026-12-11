//! Runs the whole building around the clock, in real time by default, from one config file:
//! trucks arriving through the day and night, unloaders, receivers, stowers, customers
//! ordering, pickers, ICQA counters, packers and Problem Solve, each working their shift (with
//! breaks) and taking realistic time over each task. Large items go on the nightly trunk to the
//! two-person partner's hub, which plans the next day's routes; each van's crew delivers its
//! route from mid-morning. Everything goes through the services' HTTP APIs, exactly as the
//! dashboard's stations do, so a person at a station works alongside the simulated staff.
//!
//! Usage: `warehouse-sim [CONFIG]` (default `config/warehouse-sim.toml`, or `SIM_CONFIG`).
//! `warehouse-sim restock [CONFIG]` stocks an empty building straight into bins, each product
//! between its reorder level and its target, and exits.
//! See the config file for the settings and their environment overrides.

mod config;
mod delivery;
mod inbound;
mod outbound;
mod problems;
mod sim;
mod stow;
mod supply;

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
    let mut args = std::env::args().skip(1).peekable();
    let restock = args.peek().map(String::as_str) == Some("restock");
    if restock {
        args.next();
    }
    let path: PathBuf = args
        .next()
        .or_else(|| std::env::var("SIM_CONFIG").ok())
        .unwrap_or_else(|| "config/warehouse-sim.toml".into())
        .into();
    let config = SimConfig::load(&path)?;
    let popularity = Arc::new(Popularity::load(&config.orders.catalog, &config.orders)?);
    if restock {
        let api = Api::new()?;
        let i = &config.inbound;
        supply::restock(
            &api,
            &config.apis.stow,
            &popularity,
            i.reorder_days,
            i.target_days,
        )
        .await?;
        return Ok(());
    }
    let areas = match &config.delivery {
        Some(d) => Some(Arc::new(delivery::Areas::load(&d.config)?)),
        None => None,
    };

    let stop = common_runtime::shutdown_token();
    let start = config.start_time()?;
    let ctx = Arc::new(Sim {
        clock: Clock::new(config.clock.speed, start, stop.clone()),
        api: Api::new()?,
        stats: Stats::default(),
        pipeline: supply::Pipeline::default(),
        config,
    });

    let most = ctx.config.most_staff();
    tracing::info!(
        config = %path.display(),
        speed = ctx.clock.speed(),
        real_time = ctx.clock.live(),
        starts = ctx.clock.label(),
        hours = ctx.config.clock.hours,
        products = popularity.demand().len(),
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
    tasks.spawn(inbound::trucks(ctx.clone(), popularity.clone()));
    tasks.spawn(outbound::customers(ctx.clone(), popularity, areas.clone()));
    if let Some(areas) = &areas {
        tasks.spawn(delivery::linehaul_driver(ctx.clone()));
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
                Role::ProblemSolver => tasks.spawn(problems::solver(ctx, n)),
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
                problem_solvers = staff.problem_solvers,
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
