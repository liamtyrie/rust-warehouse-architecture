//! Route planning: a pure function from the parcels waiting at the hub to each van's route.
//!
//! 1. Each parcel's postcode district gives its area, and so its van.
//! 2. Parcels for the same address are one stop.
//! 3. A van takes its area's stops oldest first while they fit: by volume (the usable share of
//!    the box), weight and number of stops. The rest are held for the next run.
//! 4. The stops are ordered into a route: nearest neighbour from the hub, then improved with
//!    2-opt (reversing any stretch that shortens the round trip), so a route never crosses
//!    itself.
//!
//! A stop's position is its district's centre plus a fixed offset derived from the full
//! postcode, so the same address always lands in the same place.

use std::collections::{HashMap, HashSet};

use common_events::orders::{Address, DeliveryService};
use serde::Serialize;

use crate::config::{DeliveryConfig, District};

/// A parcel waiting at the hub.
#[derive(Debug, Clone)]
pub struct ParcelIn {
    pub package_id: String,
    pub order_id: String,
    pub tracking_number: String,
    pub address: Address,
    pub volume_m3: f64,
    pub weight_kg: f64,
    pub services: Vec<DeliveryService>,
    /// When it first reached the hub, in epoch millis.
    pub waiting_since: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Point {
    pub lat: f64,
    pub lon: f64,
}

/// Straight-line distance between two points, in km.
pub fn haversine_km(a: Point, b: Point) -> f64 {
    const EARTH_KM: f64 = 6371.0;
    let (la1, la2) = (a.lat.to_radians(), b.lat.to_radians());
    let dlat = la2 - la1;
    let dlon = (b.lon - a.lon).to_radians();
    let h = (dlat / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * EARTH_KM * h.sqrt().asin()
}

/// FNV-1a: a stable hash, so positions don't change between builds or runs.
fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// Where an address in this district is: its centre plus an offset from the full postcode.
pub fn position(district: &District, postcode: &str) -> Point {
    let key: String = postcode
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_uppercase();
    let h = fnv(&key);
    let angle = (h & 0xffff) as f64 / 65536.0 * std::f64::consts::TAU;
    // sqrt spreads positions evenly over the disc rather than bunching them in the middle.
    let r = ((h >> 16) & 0xffff) as f64 / 65536.0;
    let km = district.radius_km * r.sqrt();
    let dlat = km * angle.sin() / 111.0;
    let dlon = km * angle.cos() / (111.0 * district.lat.to_radians().cos());
    Point {
        lat: district.lat + dlat,
        lon: district.lon + dlon,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlannedStop {
    pub address: Address,
    pub point: Point,
    pub orders: Vec<String>,
    pub packages: Vec<String>,
    pub tracking_numbers: Vec<String>,
    pub services: Vec<DeliveryService>,
    /// Road distance from the previous stop (or the hub).
    pub leg_km: f64,
    pub drive_mins: f64,
    pub service_mins: f64,
    pub volume_m3: f64,
    pub weight_kg: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlannedRoute {
    pub van: String,
    pub area: String,
    pub stops: Vec<PlannedStop>,
    /// From the last stop back to the hub.
    pub return_km: f64,
    pub distance_km: f64,
    /// Driving and time at the stops, there and back.
    pub planned_mins: f64,
    pub volume_m3: f64,
    pub weight_kg: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldReason {
    /// The area's van already has a route today.
    VanBusy,
    /// The van filled up with older parcels.
    VanFull,
    /// Bigger or heavier than an empty van takes.
    TooBig,
    /// The postcode isn't in any area.
    UnknownArea,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub routes: Vec<PlannedRoute>,
    /// Parcels left at the hub, and why.
    pub held: Vec<(String, HoldReason)>,
}

struct Draft {
    address: Address,
    point: Point,
    parcels: Vec<ParcelIn>,
    volume_m3: f64,
    weight_kg: f64,
    oldest: i64,
}

/// Same building: postcode without spaces, and the first line, case-insensitively.
fn stop_key(a: &Address) -> String {
    let postcode: String = a.postcode.split_whitespace().collect();
    format!(
        "{}|{}",
        postcode.to_uppercase(),
        a.line1.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
    )
}

/// Plan a route for every van that's free (not in `busy`) and has parcels waiting.
pub fn plan(config: &DeliveryConfig, parcels: Vec<ParcelIn>, busy: &HashSet<String>) -> Plan {
    let mut out = Plan::default();
    // Per van: stops keyed by address, in first-seen order.
    let mut drafts: HashMap<&str, Vec<Draft>> = HashMap::new();
    for parcel in parcels {
        let Some((area, district)) = config.locate(&parcel.address.district()) else {
            out.held.push((parcel.package_id, HoldReason::UnknownArea));
            continue;
        };
        let stops = drafts.entry(area.van.as_str()).or_default();
        let key = stop_key(&parcel.address);
        let i = match stops.iter().position(|d| stop_key(&d.address) == key) {
            Some(i) => i,
            None => {
                stops.push(Draft {
                    address: parcel.address.clone(),
                    point: position(district, &parcel.address.postcode),
                    parcels: Vec::new(),
                    volume_m3: 0.0,
                    weight_kg: 0.0,
                    oldest: i64::MAX,
                });
                stops.len() - 1
            }
        };
        let d = &mut stops[i];
        d.volume_m3 += parcel.volume_m3;
        d.weight_kg += parcel.weight_kg;
        d.oldest = d.oldest.min(parcel.waiting_since);
        d.parcels.push(parcel);
    }

    let vans = &config.vans;
    for area in &config.areas {
        let Some(mut stops) = drafts.remove(area.van.as_str()) else {
            continue;
        };
        if busy.contains(&area.van) {
            hold(&mut out, stops, HoldReason::VanBusy);
            continue;
        }
        stops.sort_by_key(|d| d.oldest);
        let (mut volume, mut weight) = (0.0, 0.0);
        let mut taken = Vec::new();
        for d in stops {
            if d.volume_m3 > vans.usable_m3() || d.weight_kg > vans.max_weight_kg {
                hold(&mut out, vec![d], HoldReason::TooBig);
            } else if taken.len() < vans.max_stops
                && volume + d.volume_m3 <= vans.usable_m3()
                && weight + d.weight_kg <= vans.max_weight_kg
            {
                volume += d.volume_m3;
                weight += d.weight_kg;
                taken.push(d);
            } else {
                hold(&mut out, vec![d], HoldReason::VanFull);
            }
        }
        if !taken.is_empty() {
            out.routes.push(route(config, &area.van, &area.name, taken));
        }
    }
    out
}

fn hold(out: &mut Plan, stops: Vec<Draft>, reason: HoldReason) {
    for d in stops {
        out.held
            .extend(d.parcels.into_iter().map(|p| (p.package_id, reason)));
    }
}

fn route(config: &DeliveryConfig, van: &str, area: &str, drafts: Vec<Draft>) -> PlannedRoute {
    let depot = Point {
        lat: config.depot.lat,
        lon: config.depot.lon,
    };
    let points: Vec<Point> = drafts.iter().map(|d| d.point).collect();
    let order = order_stops(depot, &points);
    let t = &config.timing;
    let road = |a: Point, b: Point| haversine_km(a, b) * t.road_factor;
    let mut drafts: Vec<Option<Draft>> = drafts.into_iter().map(Some).collect();
    let mut previous = depot;
    let mut stops = Vec::with_capacity(order.len());
    for i in order {
        let d = drafts[i].take().expect("each stop once");
        let leg_km = road(previous, d.point);
        previous = d.point;
        let mut services: Vec<DeliveryService> = d
            .parcels
            .iter()
            .flat_map(|p| p.services.iter().copied())
            .collect();
        services.sort();
        services.dedup();
        let service_mins = t.stop_mins
            + d.parcels
                .iter()
                .map(|p| {
                    p.services
                        .iter()
                        .map(|s| match s {
                            DeliveryService::Installation => t.install_mins,
                            DeliveryService::Recycling => t.recycle_mins,
                        })
                        .sum::<f64>()
                })
                .sum::<f64>();
        let mut orders: Vec<String> = Vec::new();
        for p in &d.parcels {
            if !orders.contains(&p.order_id) {
                orders.push(p.order_id.clone());
            }
        }
        stops.push(PlannedStop {
            address: d.address,
            point: d.point,
            orders,
            packages: d.parcels.iter().map(|p| p.package_id.clone()).collect(),
            tracking_numbers: d.parcels.iter().map(|p| p.tracking_number.clone()).collect(),
            services,
            leg_km: round2(leg_km),
            drive_mins: round2(leg_km / t.speed_kmh * 60.0),
            service_mins,
            volume_m3: d.volume_m3,
            weight_kg: d.weight_kg,
        });
    }
    let return_km = round2(road(previous, depot));
    let distance_km = round2(stops.iter().map(|s| s.leg_km).sum::<f64>() + return_km);
    let planned_mins = round2(
        stops
            .iter()
            .map(|s| s.drive_mins + s.service_mins)
            .sum::<f64>()
            + return_km / t.speed_kmh * 60.0,
    );
    PlannedRoute {
        van: van.to_string(),
        area: area.to_string(),
        volume_m3: round2(stops.iter().map(|s| s.volume_m3).sum()),
        weight_kg: round2(stops.iter().map(|s| s.weight_kg).sum()),
        stops,
        return_km,
        distance_km,
        planned_mins,
    }
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// Visit order for the points (indexes), starting and ending at the depot.
pub fn order_stops(depot: Point, points: &[Point]) -> Vec<usize> {
    // Nearest neighbour.
    let mut left: Vec<usize> = (0..points.len()).collect();
    let mut tour = Vec::with_capacity(points.len());
    let mut at = depot;
    while !left.is_empty() {
        let (k, _) = left
            .iter()
            .enumerate()
            .map(|(k, &i)| (k, haversine_km(at, points[i])))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .expect("not empty");
        let i = left.swap_remove(k);
        at = points[i];
        tour.push(i);
    }
    two_opt(depot, points, &mut tour);
    tour
}

/// Reverse any stretch of the round trip that makes it shorter, until none does.
fn two_opt(depot: Point, points: &[Point], tour: &mut [usize]) {
    let n = tour.len();
    if n < 3 {
        return;
    }
    let p = |tour: &[usize], i: usize| -> Point {
        // Positions 0 and n+1 are the depot; 1..=n the stops.
        if i == 0 || i == n + 1 {
            depot
        } else {
            points[tour[i - 1]]
        }
    };
    let d = haversine_km;
    let mut improved = true;
    while improved {
        improved = false;
        for i in 1..n {
            for k in i + 1..=n {
                let before = d(p(tour, i - 1), p(tour, i)) + d(p(tour, k), p(tour, k + 1));
                let after = d(p(tour, i - 1), p(tour, k)) + d(p(tour, i), p(tour, k + 1));
                if after < before - 1e-9 {
                    tour[i - 1..k].reverse();
                    improved = true;
                }
            }
        }
    }
}

/// Length of the round trip depot → points in this order → depot, straight-line km.
#[cfg(test)]
fn tour_km(depot: Point, points: &[Point], order: &[usize]) -> f64 {
    let mut at = depot;
    let mut km = 0.0;
    for &i in order {
        km += haversine_km(at, points[i]);
        at = points[i];
    }
    km + haversine_km(at, depot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn config() -> DeliveryConfig {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/delivery.toml");
        DeliveryConfig::load(&path).unwrap()
    }

    fn parcel(id: &str, postcode: &str, line1: &str, waiting: i64) -> ParcelIn {
        ParcelIn {
            package_id: id.into(),
            order_id: format!("O-{id}"),
            tracking_number: format!("TP{id}"),
            address: Address {
                name: "Customer".into(),
                line1: line1.into(),
                town: "Town".into(),
                postcode: postcode.into(),
            },
            volume_m3: 0.5,
            weight_kg: 70.0,
            services: vec![DeliveryService::Installation, DeliveryService::Recycling],
            waiting_since: waiting,
        }
    }

    #[test]
    fn distances() {
        let mbro = Point { lat: 54.574, lon: -1.236 };
        let toon = Point { lat: 54.972, lon: -1.613 };
        let km = haversine_km(mbro, toon);
        assert!((48.0..54.0).contains(&km), "{km}");
        assert_eq!(haversine_km(mbro, mbro), 0.0);
    }

    #[test]
    fn positions_are_fixed_and_inside_the_district() {
        let c = config();
        let (_, ts5) = c.locate("TS5").unwrap();
        let a = position(ts5, "TS5 6AB");
        assert_eq!(a, position(ts5, "ts56ab"));
        assert_ne!(a, position(ts5, "TS5 6AD"));
        let centre = Point { lat: ts5.lat, lon: ts5.lon };
        for pc in ["TS5 1AA", "TS5 4QQ", "TS5 7ZZ", "TS5 8LB"] {
            assert!(haversine_km(centre, position(ts5, pc)) <= ts5.radius_km + 0.05);
        }
    }

    #[test]
    fn sorts_by_area_and_shares_stops() {
        let c = config();
        let parcels = vec![
            parcel("1", "TS5 6AB", "1 Acklam Road", 1),
            parcel("2", "TS5 6AB", "1  ACKLAM road", 2), // same house, second order
            parcel("3", "TS18 1AA", "2 High Street", 3),
            parcel("4", "NE3 1AA", "3 Gosforth Way", 4),
            parcel("5", "M1 1AA", "Manchester", 5),
        ];
        let plan = plan(&c, parcels, &HashSet::new());
        let vans: Vec<&str> = plan.routes.iter().map(|r| r.van.as_str()).collect();
        assert_eq!(vans, ["VAN-01", "VAN-02", "VAN-08"]);
        let mbro = &plan.routes[0];
        assert_eq!(mbro.stops.len(), 1);
        assert_eq!(mbro.stops[0].packages, ["1", "2"]);
        assert_eq!(mbro.stops[0].orders, ["O-1", "O-2"]);
        // 10 at the door + 2 × (30 install + 10 recycle).
        assert_eq!(mbro.stops[0].service_mins, 90.0);
        assert_eq!(plan.held, [("5".to_string(), HoldReason::UnknownArea)]);
    }

    #[test]
    fn a_full_van_takes_the_oldest_first() {
        let mut c = config();
        c.vans.max_stops = 3;
        // Newest first, so taking the oldest means reordering.
        let parcels: Vec<ParcelIn> = (0..5)
            .map(|i| parcel(&i.to_string(), &format!("TS7 {i}AB"), "House", 100 - i))
            .collect();
        let plan = plan(&c, parcels, &HashSet::new());
        let mut taken: Vec<String> = plan.routes[0]
            .stops
            .iter()
            .flat_map(|s| s.packages.clone())
            .collect();
        taken.sort();
        assert_eq!(taken, ["2", "3", "4"]);
        assert_eq!(
            plan.held,
            [
                ("1".to_string(), HoldReason::VanFull),
                ("0".to_string(), HoldReason::VanFull)
            ]
        );
    }

    #[test]
    fn weight_and_volume_limit_a_van() {
        let mut c = config();
        c.vans.max_weight_kg = 150.0; // two appliances
        let parcels: Vec<ParcelIn> = (0..3)
            .map(|i| parcel(&i.to_string(), &format!("DH1 {i}AB"), "House", i))
            .collect();
        let heavy = plan(&c, parcels.clone(), &HashSet::new());
        assert_eq!(heavy.routes[0].stops.len(), 2);
        assert_eq!(heavy.held, [("2".to_string(), HoldReason::VanFull)]);

        let mut c = config();
        c.vans.volume_m3 = 0.5; // 0.4 usable: nothing fits
        let bulky = plan(&c, parcels, &HashSet::new());
        assert!(bulky.routes.is_empty());
        assert!(bulky.held.iter().all(|(_, r)| *r == HoldReason::TooBig));
    }

    #[test]
    fn busy_vans_hold_their_parcels() {
        let c = config();
        let busy = HashSet::from(["VAN-01".to_string()]);
        let plan = plan(&c, vec![parcel("1", "TS1 1AA", "House", 0)], &busy);
        assert!(plan.routes.is_empty());
        assert_eq!(plan.held, [("1".to_string(), HoldReason::VanBusy)]);
    }

    #[test]
    fn routes_visit_in_a_sensible_order() {
        let depot = Point { lat: 54.0, lon: -1.0 };
        // Points on a line north of the depot, given shuffled: visited outwards in order.
        let points: Vec<Point> = [3, 0, 4, 1, 2]
            .iter()
            .map(|&k| Point { lat: 54.1 + 0.05 * f64::from(k), lon: -1.0 })
            .collect();
        let order = order_stops(depot, &points);
        let lats: Vec<f64> = order.iter().map(|&i| points[i].lat).collect();
        assert!(lats.windows(2).all(|w| w[0] < w[1]) || lats.windows(2).all(|w| w[0] > w[1]));

        // 2-opt never makes the nearest-neighbour tour longer, and fixes a crossing.
        let square = [
            Point { lat: 54.1, lon: -1.1 },
            Point { lat: 54.2, lon: -0.9 },
            Point { lat: 54.2, lon: -1.1 },
            Point { lat: 54.1, lon: -0.9 },
        ];
        let crossed = [0, 1, 2, 3];
        let mut fixed = crossed;
        two_opt(depot, &square, &mut fixed);
        assert!(tour_km(depot, &square, &fixed) < tour_km(depot, &square, &crossed) - 1.0);
    }

    #[test]
    fn legs_and_totals() {
        let c = config();
        let plan = plan(
            &c,
            vec![
                parcel("1", "TS10 1AA", "House", 0),
                parcel("2", "YO21 1AA", "Farm", 0),
            ],
            &HashSet::new(),
        );
        let r = &plan.routes[0];
        assert_eq!(r.van, "VAN-04");
        // Redcar is nearer the hub than Whitby, so it comes first.
        assert_eq!(r.stops[0].packages, ["1"]);
        let legs: f64 = r.stops.iter().map(|s| s.leg_km).sum();
        assert!((r.distance_km - legs - r.return_km).abs() < 0.02);
        assert!(r.return_km > 40.0, "Whitby is a long way back: {}", r.return_km);
        let s = &r.stops[0];
        assert!((s.drive_mins - s.leg_km / 45.0 * 60.0).abs() < 0.02);
    }
}
