//! Large-item delivery: customers' addresses, the linehaul driver taking each two-person
//! trailer to the partner's hub, and the van crews driving their route stop by stop. The hub
//! plans the routes itself (delivery-service, each evening for the next day).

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
    "Smith",
    "Jones",
    "Taylor",
    "Brown",
    "Wilson",
    "Robson",
    "Thompson",
    "Walker",
    "Wright",
    "Hall",
    "Wood",
    "Clarke",
    "Bell",
    "Dixon",
    "Armstrong",
    "Atkinson",
];
const STREETS: [&str; 16] = [
    "High Street",
    "Station Road",
    "Church Lane",
    "Victoria Road",
    "Park Avenue",
    "The Green",
    "Front Street",
    "Mill Lane",
    "Albert Road",
    "Queen Street",
    "Coronation Street",
    "Westbourne Grove",
    "Durham Road",
    "Linthorpe Road",
    "Marton Road",
    "Yarm Lane",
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

/// Simulated seconds from now until the next `HH:MM` (a full day if it's this minute). In real
/// time it's the actual next `HH:MM` on the site's clock, so the night the clocks change
/// doesn't send a crew out an hour early or late.
fn until(ctx: &Ctx, at: &str) -> f64 {
    if ctx.clock.live() {
        let next = common_runtime::site_time::parse_time(at)
            .ok()
            .and_then(|t| {
                common_runtime::site_time::next_at(
                    chrono::Utc::now() + chrono::Duration::seconds(1),
                    &[t],
                )
            });
        if let Some(next) = next {
            return ctx.clock.until(next).max(1.0);
        }
    }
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
    let Some(d) = &ctx.config.delivery else {
        return;
    };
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
                if !setback(
                    &ctx,
                    "linehaul",
                    "Couldn't see the trailers on the road",
                    other,
                )
                .await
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

#[derive(Deserialize)]
struct Route {
    route_id: String,
    /// When to leave the hub to reach stop 1 at the first drop.
    depart_at: Option<chrono::DateTime<chrono::Utc>>,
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
        let stops: f64 = self
            .stops
            .iter()
            .map(|s| s.drive_mins + s.service_mins)
            .sum();
        (self.planned_mins - stops).max(0.0)
    }
}

/// A van's two-person crew. They clock in, load the van with today's route, leave when the
/// plan says (to reach stop 1 at the first drop), drive to each stop in order, deliver (fitting
/// the new appliance and taking the old one when ordered), and drive back. One route a day.
pub async fn van_crew(ctx: Ctx, van: String) {
    let Some(d) = &ctx.config.delivery else {
        return;
    };
    let api = &ctx.config.apis.delivery;
    let crew = format!("{van} crew");
    let (start, end) = (
        time_of_day(&d.crew_start).unwrap_or(0.0),
        time_of_day(&d.crew_end).unwrap_or(DAY),
    );
    let in_hours = |t: f64| {
        if start <= end {
            (start..end).contains(&t)
        } else {
            t >= start || t < end
        }
    };
    loop {
        // A route already out (the simulation restarted mid-route) is carried on with.
        let out = match ctx
            .api
            .get::<Vec<Route>>(&format!("{api}/api/routes?van={van}&status=out&limit=1"))
            .await
        {
            Reply::Ok(mut rows) => rows.pop(),
            other => {
                if !setback(&ctx, &crew, "Couldn't see the van's route", other).await {
                    return;
                }
                continue;
            }
        };
        let mut route = match out {
            Some(route) => route,
            None => {
                if !in_hours(ctx.clock.time_of_day()) {
                    if !ctx.clock.wait(until(&ctx, &d.crew_start)).await {
                        return;
                    }
                    continue;
                }
                match go_out(&ctx, &van, &crew, end).await {
                    Some(Some(route)) => route,
                    // Nothing to take out today: back tomorrow.
                    Some(None) => {
                        if !ctx.clock.wait(until(&ctx, &d.crew_start)).await {
                            return;
                        }
                        continue;
                    }
                    None => return,
                }
            }
        };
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
            tracing::info!(
                time = ctx.clock.label(),
                van,
                route_id = route.route_id,
                "Route done, heading back"
            );
            if !ctx.clock.wait(vary(route.return_mins() * 60.0)).await {
                return;
            }
            tracing::info!(
                time = ctx.clock.label(),
                van,
                "Back at the hub; done for the day"
            );
        }
        // One route a day: back in tomorrow.
        if !ctx.clock.wait(until(&ctx, &d.crew_start)).await {
            return;
        }
    }
}

/// Today's route for the van: load it, wait for the departure time, and set off. `Some(None)`
/// if there's no route today or it can't leave before `crew_end` (its parcels never reached
/// the hub); `None` if the simulation is stopping.
async fn go_out(ctx: &Ctx, van: &str, crew: &str, crew_end: f64) -> Option<Option<Route>> {
    let Some(d) = &ctx.config.delivery else {
        return Some(None);
    };
    let api = &ctx.config.apis.delivery;
    let today = ctx.clock.date();
    let route = loop {
        match ctx
            .api
            .get::<Vec<Route>>(&format!(
                "{api}/api/routes?van={van}&status=planned&date={today}&limit=1"
            ))
            .await
        {
            Reply::Ok(mut rows) => break rows.pop(),
            other => {
                if !setback(ctx, crew, "Couldn't see the van's route", other).await {
                    return None;
                }
            }
        }
    };
    let Some(route) = route else {
        tracing::info!(time = ctx.clock.label(), van, "No route today");
        return Some(None);
    };
    if !ctx.clock.wait(vary(d.load_van_mins * 60.0)).await {
        return None;
    }
    if let Some(depart) = route.depart_at {
        let wait = ctx.clock.until(depart);
        if wait > 0.0 && !ctx.clock.wait(wait).await {
            return None;
        }
    }
    loop {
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
                return Some(Some(started));
            }
            // Parcels not at the hub yet (the trunk's late), or it's already gone.
            Reply::Refused(StatusCode::CONFLICT, message) => {
                if ctx.clock.date() != today || ctx.clock.time_of_day() >= crew_end {
                    tracing::warn!(time = ctx.clock.label(), van, "Route never left: {message}");
                    return Some(None);
                }
                tracing::info!(time = ctx.clock.label(), van, "Waiting to leave: {message}");
                if !ctx.clock.wait(900.0).await {
                    return None;
                }
            }
            other => {
                if !setback(ctx, crew, "Couldn't start the route", other).await {
                    return None;
                }
            }
        }
    }
}
