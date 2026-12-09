//! The delivery config (`config/delivery.toml`): the hub, the vans, timings, and the areas
//! each van covers by postcode district.

use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliveryConfig {
    pub depot: Depot,
    pub vans: Vans,
    pub timing: Timing,
    #[serde(default)]
    pub overflow: Overflow,
    pub areas: Vec<Area>,
}

/// What happens to stops that don't fit their area's van.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Overflow {
    /// How many of the nearest other vans are offered them.
    pub neighbours: usize,
    /// Extra vans for whatever's still left, named `ADHOC-01`...
    pub adhoc_vans: usize,
}

impl Default for Overflow {
    fn default() -> Self {
        Self {
            neighbours: 2,
            adhoc_vans: 0,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Depot {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vans {
    pub volume_m3: f64,
    /// Share of the box that can be filled.
    pub fill: f64,
    pub max_weight_kg: f64,
    pub max_stops: usize,
    /// The longest day a crew works: driving there and back plus time at each door.
    pub max_route_hours: f64,
}

impl Vans {
    pub fn usable_m3(&self) -> f64 {
        self.volume_m3 * self.fill
    }

    pub fn max_route_mins(&self) -> f64 {
        self.max_route_hours * 60.0
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    pub speed_kmh: f64,
    /// Road distance per straight-line distance.
    pub road_factor: f64,
    pub stop_mins: f64,
    pub install_mins: f64,
    pub recycle_mins: f64,
    pub max_attempts: u32,
}

/// The districts one van covers.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Area {
    pub van: String,
    pub name: String,
    pub districts: Vec<District>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct District {
    /// The postcode district (outward code), e.g. `TS5`.
    pub code: String,
    pub town: String,
    pub lat: f64,
    pub lon: f64,
    /// Share of customers: read by the simulation, which gives customers addresses.
    #[serde(default = "one")]
    #[allow(dead_code)]
    pub weight: f64,
    /// How far from the centre addresses spread.
    #[serde(default = "two")]
    pub radius_km: f64,
}

impl Area {
    /// The middle of its districts.
    pub fn centre(&self) -> crate::planner::Point {
        let n = self.districts.len().max(1) as f64;
        crate::planner::Point {
            lat: self.districts.iter().map(|d| d.lat).sum::<f64>() / n,
            lon: self.districts.iter().map(|d| d.lon).sum::<f64>() / n,
        }
    }
}

fn one() -> f64 {
    1.0
}

fn two() -> f64 {
    2.0
}

impl DeliveryConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("can't read {}: {e}", path.display()))?;
        let config: Self = toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        config.check().map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(config)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.areas.is_empty() {
            return Err("no areas".into());
        }
        let mut vans = HashSet::new();
        let mut codes = HashSet::new();
        for area in &self.areas {
            if !vans.insert(&area.van) {
                return Err(format!("van {} covers two areas", area.van));
            }
            for d in &area.districts {
                if !codes.insert(d.code.to_uppercase()) {
                    return Err(format!("district {} is in two areas", d.code));
                }
            }
        }
        let v = &self.vans;
        if v.usable_m3() <= 0.0 || v.max_weight_kg <= 0.0 || v.max_stops == 0 || v.max_route_hours <= 0.0 {
            return Err("van capacity must be positive".into());
        }
        if self.timing.speed_kmh <= 0.0 || self.timing.road_factor < 1.0 {
            return Err("speed must be positive and road_factor at least 1".into());
        }
        Ok(())
    }

    /// The area and district a postcode district belongs to.
    /// The ad hoc vans' names.
    pub fn adhoc_vans(&self) -> Vec<String> {
        (1..=self.overflow.adhoc_vans)
            .map(|n| format!("ADHOC-{n:02}"))
            .collect()
    }

    pub fn locate(&self, district: &str) -> Option<(&Area, &District)> {
        self.areas.iter().find_map(|area| {
            area.districts
                .iter()
                .find(|d| d.code.eq_ignore_ascii_case(district))
                .map(|d| (area, d))
        })
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_config_loads() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/delivery.toml");
        let config = DeliveryConfig::load(&path).unwrap();
        assert_eq!(config.areas.len(), 8);
        let (area, district) = config.locate("ts18").unwrap();
        assert_eq!(area.van, "VAN-02");
        assert_eq!(district.town, "Stockton-on-Tees");
        assert!(config.locate("M1").is_none());
    }
}
