//! The simulation's config file (TOML): the clock, the building's rhythm (trucks and orders by
//! hour of day), staff per shift, and how long each task takes. See
//! `config/warehouse-sim.toml` for a commented example.

use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimConfig {
    pub clock: ClockConfig,
    #[serde(default)]
    pub apis: Apis,
    pub inbound: InboundConfig,
    pub orders: OrderConfig,
    pub shifts: Vec<Shift>,
    pub work: Work,
    /// Large-item delivery: customers' addresses, the linehaul to the partner's hub, route
    /// planning and van crews. Absent = orders carry no address and nobody delivers.
    #[serde(default)]
    pub delivery: Option<DeliverySim>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverySim {
    /// The hub, vans and areas (`config/delivery.toml`), shared with delivery-service.
    pub config: String,
    /// Driving time from the building to the hub, in simulated hours.
    pub linehaul_hours: f64,
    /// Times of day the hub plans the vans' routes, "HH:MM".
    pub plan_at: Vec<String>,
    /// The van crews' day: they set off on a planned route only within it (and finish the
    /// route they're on even if it runs late).
    pub crew_start: String,
    pub crew_end: String,
    /// Loading the van before setting off, in simulated minutes.
    pub load_van_mins: f64,
    /// Share of stops where nobody's in (or there's no way in) and the delivery fails.
    pub failed_rate: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClockConfig {
    /// Simulated seconds per real second: 1 is real time, 10 runs a day in 2.4 hours.
    pub speed: f64,
    /// Time of day the simulation starts at, "HH:MM".
    pub start: String,
    /// Stop after this many simulated hours; absent = run until stopped.
    pub hours: Option<f64>,
}

/// Base URLs of the services the simulated staff use.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Apis {
    pub inbound: String,
    pub stow: String,
    pub order: String,
    pub pick: String,
    pub pack: String,
    pub icqa: String,
    pub inventory: String,
    pub delivery: String,
}

impl Default for Apis {
    fn default() -> Self {
        let local = |port: u16| format!("http://localhost:{port}");
        Self {
            inbound: local(8092),
            stow: local(8093),
            inventory: local(8094),
            order: local(8096),
            pick: local(8097),
            icqa: local(8098),
            pack: local(8099),
            delivery: local(8101),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InboundConfig {
    /// Average supplier deliveries in each hour of the day (24 values, from midnight). A truck
    /// only comes if something needs ordering.
    pub trucks_per_hour: Vec<f64>,
    /// Different products on one truck, `[min, max]`.
    pub skus_per_truck: [u32; 2],
    pub max_cases_per_truck: u32,
    /// Units in a case of an ordinary product, `[min, max]` (each product has its own size).
    /// Large items come one per carton.
    pub units_per_case: [u32; 2],
    /// Reorder a product when its stock, plus what's on its way, is below this many days of
    /// demand; order it up to `target_days`.
    pub reorder_days: f64,
    pub target_days: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderConfig {
    /// The product catalog CSV (needs a `sku` column).
    pub catalog: String,
    /// Average orders placed in each hour of the day (24 values, from midnight).
    pub per_hour: Vec<f64>,
    pub lines: [u32; 2],
    pub units_per_line: [u32; 2],
    /// Large items (too big or heavy for one person) ordered a day, each on its own order:
    /// what the two-person partner's vans deliver.
    #[serde(default)]
    pub large_items_per_day: f64,
    /// Share of large appliances ordered with installation, and with the old one taken away
    /// for recycling.
    #[serde(default)]
    pub installation_rate: f64,
    #[serde(default)]
    pub recycling_rate: f64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shift {
    pub name: String,
    /// "HH:MM". A shift may run past midnight (start later than end).
    pub start: String,
    pub end: String,
    pub staff: Staff,
}

#[derive(Debug, Default, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Staff {
    pub unloaders: u32,
    pub receivers: u32,
    pub stowers: u32,
    pub pickers: u32,
    pub counters: u32,
    pub packers: u32,
}

/// How long tasks take, in simulated seconds (each one varies ±30%), and how often things go
/// wrong.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Work {
    /// Pull one case off a truck onto the dock.
    pub unload_case: f64,
    /// Fetch and open a case, plus per unit scanned into the tote.
    pub receive_case: f64,
    pub receive_unit: f64,
    /// Walk to the suggested bin, plus per unit put in it.
    pub stow_walk: f64,
    pub stow_unit: f64,
    /// Walk to the next bin on a pick list, plus per unit taken.
    pub pick_walk: f64,
    pub pick_unit: f64,
    pub orders_per_pick_list: u32,
    /// Scan the totes and build the boxes, plus per unit packed.
    pub pack_order: f64,
    pub pack_unit: f64,
    /// Walk to a bin and count it.
    pub count_bin: f64,
    /// Share of units found damaged when a case is opened.
    pub damage_rate: f64,
    /// Share of picks where the bin holds fewer units than the books say.
    pub short_pick_rate: f64,
}

/// Seconds since midnight for "HH:MM".
pub fn time_of_day(s: &str) -> Result<f64, String> {
    let (h, m) = s
        .split_once(':')
        .ok_or_else(|| format!("time {s:?} isn't HH:MM"))?;
    let (h, m): (u32, u32) = (
        h.trim().parse().map_err(|_| format!("bad hour in {s:?}"))?,
        m.trim()
            .parse()
            .map_err(|_| format!("bad minute in {s:?}"))?,
    );
    if h > 23 || m > 59 {
        return Err(format!("time {s:?} is out of range"));
    }
    Ok(f64::from(h * 3600 + m * 60))
}

impl SimConfig {
    /// Read and check the file, then apply environment overrides: `SIM_SPEED`, `SIM_HOURS`,
    /// `CATALOG_CSV`, `DELIVERY_CONFIG`, and each API's base URL (`INBOUND_API`,
    /// `STOW_API`, `ORDER_API`, `PICK_API`, `PACK_API`, `ICQA_API`, `INVENTORY_API`,
    /// `DELIVERY_API`).
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("can't read {}: {e}", path.display()))?;
        let mut config: SimConfig =
            toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        config.apply_env();
        config.validate()?;
        Ok(config)
    }

    fn apply_env(&mut self) {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
        if let Some(speed) = var("SIM_SPEED").and_then(|v| v.parse().ok()) {
            self.clock.speed = speed;
        }
        if let Some(hours) = var("SIM_HOURS").and_then(|v| v.parse::<f64>().ok()) {
            self.clock.hours = (hours > 0.0).then_some(hours);
        }
        if let Some(path) = var("CATALOG_CSV") {
            self.orders.catalog = path;
        }
        for (name, url) in [
            ("INBOUND_API", &mut self.apis.inbound),
            ("STOW_API", &mut self.apis.stow),
            ("ORDER_API", &mut self.apis.order),
            ("PICK_API", &mut self.apis.pick),
            ("PACK_API", &mut self.apis.pack),
            ("ICQA_API", &mut self.apis.icqa),
            ("INVENTORY_API", &mut self.apis.inventory),
            ("DELIVERY_API", &mut self.apis.delivery),
        ] {
            if let Some(v) = var(name) {
                *url = v;
            }
        }
        for url in [
            &mut self.apis.inbound,
            &mut self.apis.stow,
            &mut self.apis.order,
            &mut self.apis.pick,
            &mut self.apis.pack,
            &mut self.apis.icqa,
            &mut self.apis.inventory,
            &mut self.apis.delivery,
        ] {
            *url = url.trim_end_matches('/').to_string();
        }
        if let (Some(d), Some(path)) = (self.delivery.as_mut(), var("DELIVERY_CONFIG")) {
            d.config = path;
        }
    }

    fn validate(&self) -> Result<(), String> {
        let positive = |x: f64| x.is_finite() && x > 0.0;
        let non_negative = |x: f64| x.is_finite() && x >= 0.0;
        if !positive(self.clock.speed) {
            return Err("clock.speed must be above zero".into());
        }
        time_of_day(&self.clock.start)?;
        for (name, curve) in [
            ("inbound.trucks_per_hour", &self.inbound.trucks_per_hour),
            ("orders.per_hour", &self.orders.per_hour),
        ] {
            if curve.len() != 24 || !curve.iter().all(|x| non_negative(*x)) {
                return Err(format!("{name} needs 24 values, none negative"));
            }
        }
        for (name, [lo, hi]) in [
            ("inbound.skus_per_truck", self.inbound.skus_per_truck),
            ("inbound.units_per_case", self.inbound.units_per_case),
            ("orders.lines", self.orders.lines),
            ("orders.units_per_line", self.orders.units_per_line),
        ] {
            if lo == 0 || lo > hi {
                return Err(format!("{name} must be [min, max] with 1 <= min <= max"));
            }
        }
        if self.shifts.is_empty() {
            return Err("at least one [[shifts]] is needed".into());
        }
        for shift in &self.shifts {
            time_of_day(&shift.start)?;
            time_of_day(&shift.end)?;
        }
        let w = &self.work;
        for (name, x) in [
            ("unload_case", w.unload_case),
            ("receive_case", w.receive_case),
            ("receive_unit", w.receive_unit),
            ("stow_walk", w.stow_walk),
            ("stow_unit", w.stow_unit),
            ("pick_walk", w.pick_walk),
            ("pick_unit", w.pick_unit),
            ("pack_order", w.pack_order),
            ("pack_unit", w.pack_unit),
            ("count_bin", w.count_bin),
        ] {
            if !non_negative(x) {
                return Err(format!("work.{name} can't be negative"));
            }
        }
        for (name, x) in [
            ("work.damage_rate", w.damage_rate),
            ("work.short_pick_rate", w.short_pick_rate),
            ("orders.installation_rate", self.orders.installation_rate),
            ("orders.recycling_rate", self.orders.recycling_rate),
        ] {
            if !(0.0..=1.0).contains(&x) {
                return Err(format!("{name} must be between 0 and 1"));
            }
        }
        if let Some(d) = &self.delivery {
            if !non_negative(d.linehaul_hours) || !non_negative(d.load_van_mins) {
                return Err("delivery.linehaul_hours and load_van_mins can't be negative".into());
            }
            if !(0.0..=1.0).contains(&d.failed_rate) {
                return Err("delivery.failed_rate must be between 0 and 1".into());
            }
            for t in d.plan_at.iter().chain([&d.crew_start, &d.crew_end]) {
                time_of_day(t)?;
            }
        }
        let i = &self.inbound;
        if i.max_cases_per_truck == 0 {
            return Err("inbound.max_cases_per_truck must be at least 1".into());
        }
        if !positive(i.target_days) || !non_negative(i.reorder_days) || i.reorder_days >= i.target_days {
            return Err("inbound needs 0 <= reorder_days < target_days".into());
        }
        let per_day: f64 = self.orders.per_hour.iter().sum();
        if !non_negative(self.orders.large_items_per_day) || self.orders.large_items_per_day > per_day {
            return Err("orders.large_items_per_day must be between 0 and the orders a day".into());
        }
        if w.orders_per_pick_list == 0 {
            return Err("work.orders_per_pick_list must be at least 1".into());
        }
        Ok(())
    }

    /// Who's on shift at a time of day (seconds since midnight). Nobody, between shifts.
    pub fn staff_at(&self, time_of_day: f64) -> (Option<&str>, Staff) {
        for shift in &self.shifts {
            let (Ok(start), Ok(end)) = (
                self::time_of_day(&shift.start),
                self::time_of_day(&shift.end),
            ) else {
                continue;
            };
            let on = if start <= end {
                (start..end).contains(&time_of_day)
            } else {
                time_of_day >= start || time_of_day < end
            };
            if on {
                return (Some(&shift.name), shift.staff);
            }
        }
        (None, Staff::default())
    }

    /// The most of each role any shift needs: how many workers to create.
    pub fn most_staff(&self) -> Staff {
        self.shifts.iter().fold(Staff::default(), |a, s| Staff {
            unloaders: a.unloaders.max(s.staff.unloaders),
            receivers: a.receivers.max(s.staff.receivers),
            stowers: a.stowers.max(s.staff.stowers),
            pickers: a.pickers.max(s.staff.pickers),
            counters: a.counters.max(s.staff.counters),
            packers: a.packers.max(s.staff.packers),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_config_is_valid() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/warehouse-sim.toml");
        let config = SimConfig::load(&path).unwrap();
        assert!(config.most_staff().pickers > 0);
    }

    #[test]
    fn shifts_can_run_past_midnight() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/warehouse-sim.toml");
        let mut config = SimConfig::load(&path).unwrap();
        config.shifts = vec![Shift {
            name: "Nights".into(),
            start: "22:00".into(),
            end: "06:00".into(),
            staff: Staff {
                pickers: 3,
                ..Staff::default()
            },
        }];
        assert_eq!(config.staff_at(23.0 * 3600.0).1.pickers, 3);
        assert_eq!(config.staff_at(5.0 * 3600.0).1.pickers, 3);
        assert_eq!(config.staff_at(12.0 * 3600.0).1.pickers, 0);
        assert_eq!(config.staff_at(6.0 * 3600.0).0, None);
    }

    #[test]
    fn times_of_day() {
        assert_eq!(time_of_day("06:30"), Ok(23_400.0));
        assert!(time_of_day("24:00").is_err());
        assert!(time_of_day("6").is_err());
    }
}
