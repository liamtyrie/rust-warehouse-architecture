//! Large-item delivery: customers' addresses, the linehaul driver taking each two-person
//! trailer to the partner's hub, the hub planning the day's routes, and the van crews driving
//! them stop by stop.

use std::collections::HashMap;

use rand::RngExt;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;

use crate::config::time_of_day;
use crate::sim::{setback, vary, Ctx, Reply, Stats, DAY};

#[derive(Deserialize)]
struct AreasFile {
    areas: Vec<AreaEntry>,
    #[serde(default)]
    overflow: OverflowEntry,
}

#[derive(Deserialize, Default)]
struct OverflowEntry {
    #[serde(default)]
    adhoc_vans: usize,
}

#[derive(Deserialize)]
struct AreaEntry {
    van: String,
    districts: Vec<DistrictEntry>,
}

#[derive(Deserialize)]
struct DistrictEntry {
    code: String,
    town: String,
    #[serde(default = "one")]
    weight: f64,
}

fn one() -> f64 {
    1.0
}

const FIRST_NAMES: [&str; 16] = [
    "Olivia", "George", "Amelia", "Harry", "Isla", "Jack", "Ava", "Noah", "Mia", "Leo", "Grace",
    "Oscar", "Freya", "Charlie", "Ella", "Alfie",
];
const SURNAMES: [&str; 16] = [
    "Smith", "Jones", "Taylor", "Brown", "Wilson", "Robson", "Thompson", "Walker", "Wright",
    "Hall", "Wood", "Clarke", "Bell", "Dixon", "Armstrong", "Atkinson",
];
const STREETS: [&str; 16] = [
    "High Street", "Station Road", "Church Lane", "Victoria Road", "Park Avenue", "The Green",
    "Front Street", "Mill Lane", "Albert Road", "Queen Street", "Coronation Street",
    "Westbourne Grove", "Durham Road", "Linthorpe Road", "Marton Road", "Yarm Lane",
];
/// Letters UK postcodes use in the inward code.
const INWARD_LETTERS: &[u8] = b"ABDEFGHJLNPQRSTUWXYZ";

/// The delivery areas, as the simulation needs them: the vans (each area's, then the ad hoc
/// ones), and where customers live.
pub struct Areas {
    pub vans: Vec<String>,
    districts: Vec<(String, String)>,
    cumulative: Vec<f64>,
}

impl Areas {
    pub fn load(path: &str) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("can't read {path}: {e}"))?;
        let file: AreasFile = toml::from_str(&text).map_err(|e| format!("{path}: {e}"))?;
        let mut total = 0.0;
        let mut districts = Vec::new();
        let mut cumulative = Vec::new();
        for d in file.areas.iter().flat_map(|a| &a.districts) {
            total += d.weight.max(0.0);
            districts.push((d.code.clone(), d.town.clone()));
            cumulative.push(total);
        }
        if districts.is_empty() || total <= 0.0 {
            return Err(format!("{path}: no districts"));
        }
        let adhoc = (1..=file.overflow.adhoc_vans).map(|n| format!("ADHOC-{n:02}"));
        Ok(Self {
            vans: file.areas.into_iter().map(|a| a.van).chain(adhoc).collect(),
            districts,
            cumulative,
        })
    }

    /// A customer's address somewhere in the areas, districts weighted by population.
    pub fn address(&self, rng: &mut impl rand::Rng) -> serde_json::Value {
        let target = rng.random_range(0.0..*self.cumulative.last().unwrap_or(&1.0));
        let i = self.cumulative.partition_point(|c| *c < target);
        let (code, town) = &self.districts[i.min(self.districts.len() - 1)];
        let letter = |rng: &mut dyn rand::Rng| {
            INWARD_LETTERS[rng.random_range(0..INWARD_LETTERS.len())] as char
        };
        let postcode = format!(
            "{code} {}{}{}",
            rng.random_range(0..10),
            letter(rng),
            letter(rng)
        );
        json!({
            "name": format!(
                "{} {}",
                FIRST_NAMES[rng.random_range(0..FIRST_NAMES.len())],
                SURNAMES[rng.random_range(0..SURNAMES.len())]
            ),
            "line1": format!(
                "{} {}",
                rng.random_range(1..160),
                STREETS[rng.random_range(0..STREETS.len())]
            ),
            "town": town,
            "postcode": postcode,
        })
    }
}

/// Simulated seconds from now until the next `HH:MM` (a full day if it's this minute).
fn until(ctx: &Ctx, at: &str) -> f64 {
    let target = time_of_day(at).unwrap_or(0.0);
    let gap = (target - ctx.clock.time_of_day()).rem_euclid(DAY);
    if gap < 1.0 {
        gap + DAY
    } else {
        gap
    }
}

#[derive(Deserialize)]
struct Linehaul {
    trailer_id: String,
}

/// Drives each two-person trailer from the building to the hub, and unloads it there.
pub async fn linehaul_driver(ctx: Ctx) {
    let Some(d) = &ctx.config.delivery else { return };
    let api = &ctx.config.apis.delivery;
    // Trailer → simulated time it reaches the hub.
    let mut due: HashMap<String, f64> = HashMap::new();
    loop {
        if !ctx.clock.wait(300.0).await {
            return;
        }
        let on_road: Vec<Linehaul> = match ctx
            .api
            .get(&format!("{api}/api/linehaul?status=in_transit&limit=200"))
            .await
        {
            Reply::Ok(rows) => rows,
            other => {
                if !setback(&ctx, "linehaul", "Couldn't see the trailers on the road", other).await
                {
                    return;
                }
                continue;
            }
        };
        let now = ctx.clock.now();
        due.retain(|id, _| on_road.iter().any(|t| &t.trailer_id == id));
        for t in &on_road {
            due.entry(t.trailer_id.clone())
                .or_insert_with(|| now + vary(d.linehaul_hours * 3600.0));
        }
        let arrived: Vec<String> = due
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in arrived {
            match ctx
                .api
                .post::<serde_json::Value>(&format!("{api}/api/linehaul/{id}/arrive"), &json!({}))
                .await
            {
                Reply::Ok(l) => {
                    Stats::add(&ctx.stats.linehaul_arrived, 1);
                    tracing::info!(
                        time = ctx.clock.label(),
                        trailer_id = id,
                        parcels = l["packages"].as_u64(),
                        "Linehaul at the hub"
                    );
                    due.remove(&id);
                }
                Reply::Refused(StatusCode::CONFLICT, _) => {
                    due.remove(&id);
                }
                other => {
                    if !setback(&ctx, "linehaul", "Couldn't unload at the hub", other).await {
                        return;
                    }
                }
            }
        }
    }
}

/// Plans the day's routes at the hub at the configured times.
pub async fn planner(ctx: Ctx) {
    let Some(d) = &ctx.config.delivery else { return };
    let url = format!("{}/api/routes/plan", ctx.config.apis.delivery);
    loop {
        let next = d
            .plan_at
            .iter()
            .map(|t| until(&ctx, t))
            .fold(f64::INFINITY, f64::min);
        if !next.is_finite() || !ctx.clock.wait(next).await {
            return;
        }
        loop {
            match ctx.api.post::<serde_json::Value>(&url, &json!({})).await {
                Reply::Ok(plan) => {
                    let routes = plan["routes"].as_array().map_or(0, Vec::len);
                    Stats::add(&ctx.stats.routes_planned, routes as u64);
                    tracing::info!(
                        time = ctx.clock.label(),
                        routes,
                        stops = plan["routes"]
                            .as_array()
                            .map_or(0, |r| r.iter().filter_map(|r| r["stops_total"].as_u64()).sum::<u64>()),
                        held = plan["held"].as_array().map_or(0, Vec::len),
                        "Routes planned"
                    );
                    break;
                }
                other => {
                    if !setback(&ctx, "planner", "Couldn't plan routes", other).await {
                        return;
                    }
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct Route {
    route_id: String,
    status: String,
    planned_mins: f64,
    stops: Vec<Stop>,
}

#[derive(Deserialize)]
struct Stop {
    seq: u32,
    status: String,
    drive_mins: f64,
    service_mins: f64,
    services: Vec<String>,
}

impl Route {
    fn next(&self) -> Option<&Stop> {
        self.stops.iter().find(|s| s.status == "pending")
    }

    /// The drive back to the hub: what's left of the planned time after the stops.
    fn return_mins(&self) -> f64 {
        let stops: f64 = self.stops.iter().map(|s| s.drive_mins + s.service_mins).sum();
        (self.planned_mins - stops).max(0.0)
    }
}

/// A van's two-person crew: loads the van with its planned route, drives to each stop in
/// order, delivers (fitting the new appliance and taking the old one when ordered), and
/// drives back.
pub async fn van_crew(ctx: Ctx, van: String) {
    let Some(d) = &ctx.config.delivery else { return };
    let api = &ctx.config.apis.delivery;
    let crew = format!("{van} crew");
    let (start, end) = (
        time_of_day(&d.crew_start).unwrap_or(0.0),
        time_of_day(&d.crew_end).unwrap_or(DAY),
    );
    let on_shift = |t: f64| {
        if start <= end {
            (start..end).contains(&t)
        } else {
            t >= start || t < end
        }
    };
    loop {
        // A route already out (the simulation restarted mid-route) is carried on with.
        let mut route = None;
        for status in ["out", "planned"] {
            if status == "planned" && !on_shift(ctx.clock.time_of_day()) {
                break;
            }
            match ctx
                .api
                .get::<Vec<Route>>(&format!("{api}/api/routes?van={van}&status={status}&limit=1"))
                .await
            {
                Reply::Ok(mut rows) if !rows.is_empty() => {
                    route = rows.pop();
                    break;
                }
                Reply::Ok(_) => {}
                other => {
                    if !setback(&ctx, &crew, "Couldn't see the van's route", other).await {
                        return;
                    }
                }
            }
        }
        let Some(mut route) = route else {
            if !ctx.clock.wait(600.0).await {
                return;
            }
            continue;
        };
        if route.status == "planned" {
            if !ctx.clock.wait(vary(d.load_van_mins * 60.0)).await {
                return;
            }
            match ctx
                .api
                .post::<Route>(
                    &format!("{api}/api/routes/{}/start", route.route_id),
                    &json!({ "crew": crew }),
                )
                .await
            {
                Reply::Ok(started) => {
                    tracing::info!(
                        time = ctx.clock.label(),
                        van,
                        route_id = started.route_id,
                        stops = started.stops.len(),
                        "Van out for delivery"
                    );
                    route = started;
                }
                Reply::Refused(StatusCode::CONFLICT, _) => continue,
                other => {
                    if !setback(&ctx, &crew, "Couldn't start the route", other).await {
                        return;
                    }
                    continue;
                }
            }
        }
        while let Some(stop) = route.next() {
            if !ctx.clock.wait(vary(stop.drive_mins * 60.0)).await {
                return;
            }
            let failed = rand::rng().random_bool(d.failed_rate);
            let at_door = if failed { 5.0 } else { stop.service_mins };
            if !ctx.clock.wait(vary(at_door * 60.0)).await {
                return;
            }
            let wants = |s: &str| !failed && stop.services.iter().any(|x| x == s);
            let (installed, recycled) = (wants("installation"), wants("recycling"));
            let body = if failed {
                let reasons = ["no one home", "no safe access", "customer refused delivery"];
                let reason = reasons[rand::rng().random_range(0..reasons.len())];
                json!({ "outcome": "failed", "reason": reason })
            } else {
                json!({ "outcome": "delivered", "installed": installed, "recycled": recycled })
            };
            let url = format!(
                "{api}/api/routes/{}/stops/{}/complete",
                route.route_id, stop.seq
            );
            match ctx.api.post::<Route>(&url, &body).await {
                Reply::Ok(updated) => {
                    if failed {
                        Stats::add(&ctx.stats.stops_failed, 1);
                    } else {
                        Stats::add(&ctx.stats.stops_delivered, 1);
                        Stats::add(&ctx.stats.installed, u64::from(installed));
                        Stats::add(&ctx.stats.recycled, u64::from(recycled));
                    }
                    route = updated;
                }
                other => {
                    if !setback(&ctx, &crew, "Couldn't report a stop", other).await {
                        return;
                    }
                    // Look again: someone at the dashboard may have reported it.
                    match ctx
                        .api
                        .get::<Route>(&format!("{api}/api/routes/{}", route.route_id))
                        .await
                    {
                        Reply::Ok(fresh) => route = fresh,
                        _ => break,
                    }
                }
            }
        }
        if route.next().is_none() {
            tracing::info!(time = ctx.clock.label(), van, route_id = route.route_id, "Route done, heading back");
            if !ctx.clock.wait(vary(route.return_mins() * 60.0)).await {
                return;
            }
        }
    }
}
