//! Site configuration: the physical layout of a warehouse.
//!
//! Nothing about a particular building is compiled in. A site is described in a TOML file
//! (see `config/warehouse.toml`) and this crate expands it into the concrete list of storage
//! locations ("bins"), validating it on the way.
//!
//! The model follows how warehouse management systems usually describe space:
//!
//! - **Location types** are defined once: physical dimensions, weight limit, how full they can
//!   realistically get, and whether they may hold more than one SKU.
//! - **Zones** group locations with the same handling rules: temperature, whether dangerous
//!   goods are allowed, and the structural weight limit of each racking bay.
//! - **Floors → zones → aisles × bays × shelves** say where every location physically is; each
//!   shelf refers to a location type.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub use common_events::catalog::Temperature;
use serde::{Deserialize, Serialize};

/// Environment variable pointing at the site's config file.
pub const CONFIG_ENV: &str = "WAREHOUSE_CONFIG";

#[derive(Debug, thiserror::Error)]
pub enum LayoutError {
    #[error("Could not read {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("Invalid warehouse config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("Invalid label range {from:?}..{to:?}: {reason}")]
    InvalidRange {
        from: String,
        to: String,
        reason: &'static str,
    },
    #[error("Invalid layout: {0}")]
    Invalid(String),
}

#[derive(Debug, Clone, Deserialize)]
pub struct WarehouseConfig {
    pub site: Site,
    pub location_types: HashMap<String, LocationType>,
    pub layout: Layout,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Site {
    /// Short code, e.g. `"MAN1"`.
    pub id: String,
    pub name: String,
}

/// What kind of physical storage a location is. Later services (picking, replenishment) will
/// treat these differently, e.g. pallet positions need a reach truck.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocationKind {
    ShelfBin,
    PalletPosition,
    FlowRack,
    Floor,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LocationType {
    pub kind: LocationKind,
    pub dimensions_mm: SpaceDimensions,
    pub max_weight_kg: f64,
    /// Share of the volume that can actually be filled. Items never pack perfectly, so a bin is
    /// treated as full well before 100%.
    #[serde(default = "default_fill_ratio")]
    pub max_fill_ratio: f64,
    /// Whether different SKUs may share the location. Amazon-style shelving: yes. Pallets: no.
    #[serde(default = "default_true")]
    pub mixed_sku: bool,
    /// Kept for items too big or heavy for one person (over 23 kg or longer than 1 m), so
    /// random stow doesn't fill large-item space with small things. Default false.
    #[serde(default)]
    pub large_items_only: bool,
}

fn default_fill_ratio() -> f64 {
    0.85
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct SpaceDimensions {
    pub width: u32,
    pub depth: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Layout {
    /// How bin ids are built. Placeholders: `{site}`, `{floor}`, `{zone}`, `{aisle}`, `{bay}`,
    /// `{shelf}`. Ids must come out unique, so include enough placeholders to tell bins apart.
    #[serde(default = "default_bin_id_format")]
    pub bin_id_format: String,
    pub floors: Vec<Floor>,
}

fn default_bin_id_format() -> String {
    "{floor}-{zone}-{aisle}{bay}-{shelf}".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct Floor {
    pub label: String,
    pub zones: Vec<Zone>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Zone {
    pub name: String,
    #[serde(default)]
    pub temperature: Temperature,
    /// Dangerous goods may only be stored in zones that allow them, and zones that allow them
    /// hold nothing else.
    #[serde(default)]
    pub hazmat_allowed: bool,
    /// Structural load limit of one racking bay (all its shelves together), from the racking's
    /// load notice. Omit if the bins' own limits are the only constraint.
    pub bay_max_weight_kg: Option<f64>,
    pub aisles: Labels,
    pub bays: Labels,
    /// Shelves in every bay of this zone, usually from the floor up.
    pub shelves: Vec<Shelf>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Shelf {
    pub label: String,
    /// Name of an entry in `[location_types]`.
    #[serde(rename = "type")]
    pub location_type: String,
    /// Between waist and shoulder height: the fastest, safest place to pick from.
    #[serde(default)]
    pub golden_zone: bool,
}

/// A set of labels, written either as an explicit list or as an inclusive range.
///
/// Ranges work on single letters (`"A"`..`"J"`) or integers (`"1"`..`"40"`). For integers the
/// width of `from` sets the zero-padding, so `"01"`..`"20"` gives `01, 02, ... 20`.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum Labels {
    List(Vec<String>),
    Range { from: String, to: String },
}

impl Labels {
    pub fn expand(&self) -> Result<Vec<String>, LayoutError> {
        match self {
            Labels::List(labels) => Ok(labels.clone()),
            Labels::Range { from, to } => expand_range(from, to),
        }
    }
}

fn expand_range(from: &str, to: &str) -> Result<Vec<String>, LayoutError> {
    let invalid = |reason| LayoutError::InvalidRange {
        from: from.to_string(),
        to: to.to_string(),
        reason,
    };

    if let (Ok(start), Ok(end)) = (from.parse::<u32>(), to.parse::<u32>()) {
        if start > end {
            return Err(invalid("`from` is greater than `to`"));
        }
        let width = from.len();
        return Ok((start..=end).map(|n| format!("{n:0width$}")).collect());
    }

    let mut from_chars = from.chars();
    let mut to_chars = to.chars();
    match (
        from_chars.next(),
        from_chars.next(),
        to_chars.next(),
        to_chars.next(),
    ) {
        (Some(start), None, Some(end), None)
            if start.is_ascii_alphabetic()
                && end.is_ascii_alphabetic()
                && start.is_ascii_uppercase() == end.is_ascii_uppercase() =>
        {
            if start > end {
                return Err(invalid("`from` is greater than `to`"));
            }
            Ok((start..=end).map(String::from).collect())
        }
        _ => Err(invalid(
            "ranges must be two integers or two single letters of the same case; use a list for anything else",
        )),
    }
}

/// The static description of one storage location, fully resolved from the config.
///
/// Serialisable so services can store it alongside their own runtime state for the bin and
/// detect when the configuration has changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BinSpec {
    #[serde(skip)]
    pub id: String,
    pub floor: String,
    pub zone: String,
    pub aisle: String,
    pub bay: String,
    pub shelf: String,
    /// Identifies the racking bay, for bay-level weight limits.
    pub bay_id: String,
    pub location_type: String,
    pub kind: LocationKind,
    /// Internal dimensions, largest first, for orientation-independent fit checks.
    pub dimensions_sorted_mm: [i64; 3],
    /// Volume that can actually be used (dimensions × fill ratio).
    pub usable_volume_mm3: i64,
    pub max_weight_g: i64,
    pub mixed_sku: bool,
    pub temperature: Temperature,
    pub hazmat_allowed: bool,
    pub golden_zone: bool,
    pub bay_max_weight_g: Option<i64>,
    #[serde(default)]
    pub large_items_only: bool,
}

/// True for finite numbers above zero (rejects NaN, which a plain `<= 0.0` check would let through).
fn is_positive(x: f64) -> bool {
    x.is_finite() && x > 0.0
}

fn kg_to_g(kg: f64) -> i64 {
    (kg * 1000.0).round() as i64
}

impl WarehouseConfig {
    /// Load the file named by `WAREHOUSE_CONFIG`, falling back to the repo's
    /// `config/warehouse.toml` for local development.
    pub fn from_env() -> Result<Self, LayoutError> {
        let path = std::env::var(CONFIG_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|_| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/warehouse.toml")
            });
        Self::load(&path)
    }

    pub fn load(path: &Path) -> Result<Self, LayoutError> {
        let text = std::fs::read_to_string(path).map_err(|source| LayoutError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::from_toml(&text)
    }

    /// Parse and validate. A config that parses but can't produce a sensible layout is rejected
    /// here, at start-up, rather than surfacing later as odd stow behaviour.
    pub fn from_toml(text: &str) -> Result<Self, LayoutError> {
        let config: Self = toml::from_str(text)?;
        config.validate_location_types()?;
        config.bins()?;
        Ok(config)
    }

    fn validate_location_types(&self) -> Result<(), LayoutError> {
        for (name, t) in &self.location_types {
            let d = t.dimensions_mm;
            if d.width == 0 || d.depth == 0 || d.height == 0 {
                return Err(LayoutError::Invalid(format!(
                    "location type {name}: dimensions must be greater than zero"
                )));
            }
            if !is_positive(t.max_weight_kg) {
                return Err(LayoutError::Invalid(format!(
                    "location type {name}: max_weight_kg must be greater than zero"
                )));
            }
            if !(t.max_fill_ratio > 0.0 && t.max_fill_ratio <= 1.0) {
                return Err(LayoutError::Invalid(format!(
                    "location type {name}: max_fill_ratio must be in (0, 1]"
                )));
            }
        }
        Ok(())
    }

    /// Expand the layout into every bin in the building.
    pub fn bins(&self) -> Result<Vec<BinSpec>, LayoutError> {
        let layout = &self.layout;
        if layout.floors.is_empty() {
            return Err(LayoutError::Invalid("no floors defined".into()));
        }

        let mut bins = Vec::new();
        for floor in &layout.floors {
            if floor.zones.is_empty() {
                return Err(LayoutError::Invalid(format!(
                    "floor {} has no zones",
                    floor.label
                )));
            }
            for zone in &floor.zones {
                let context = format!("floor {} zone {}", floor.label, zone.name);
                let aisles = zone.aisles.expand()?;
                let bays = zone.bays.expand()?;
                if aisles.is_empty() || bays.is_empty() || zone.shelves.is_empty() {
                    return Err(LayoutError::Invalid(format!(
                        "{context} needs at least one aisle, bay and shelf"
                    )));
                }
                if zone.bay_max_weight_kg.is_some_and(|w| !is_positive(w)) {
                    return Err(LayoutError::Invalid(format!(
                        "{context}: bay_max_weight_kg must be greater than zero"
                    )));
                }

                let mut shelf_types = Vec::with_capacity(zone.shelves.len());
                for shelf in &zone.shelves {
                    let t = self
                        .location_types
                        .get(&shelf.location_type)
                        .ok_or_else(|| {
                            LayoutError::Invalid(format!(
                                "{context} shelf {} uses unknown location type {:?}",
                                shelf.label, shelf.location_type
                            ))
                        })?;
                    shelf_types.push((shelf, t));
                }

                for aisle in &aisles {
                    for bay in &bays {
                        for (shelf, t) in &shelf_types {
                            let d = t.dimensions_mm;
                            let mut sorted =
                                [i64::from(d.width), i64::from(d.depth), i64::from(d.height)];
                            sorted.sort_unstable_by(|a, b| b.cmp(a));
                            let volume = sorted.iter().product::<i64>() as f64;

                            bins.push(BinSpec {
                                id: layout
                                    .bin_id_format
                                    .replace("{site}", &self.site.id)
                                    .replace("{floor}", &floor.label)
                                    .replace("{zone}", &zone.name)
                                    .replace("{aisle}", aisle)
                                    .replace("{bay}", bay)
                                    .replace("{shelf}", &shelf.label),
                                floor: floor.label.clone(),
                                zone: zone.name.clone(),
                                aisle: aisle.clone(),
                                bay: bay.clone(),
                                shelf: shelf.label.clone(),
                                bay_id: format!("{}/{}/{}/{}", floor.label, zone.name, aisle, bay),
                                location_type: shelf.location_type.clone(),
                                kind: t.kind,
                                dimensions_sorted_mm: sorted,
                                usable_volume_mm3: (volume * t.max_fill_ratio).floor() as i64,
                                max_weight_g: kg_to_g(t.max_weight_kg),
                                mixed_sku: t.mixed_sku,
                                temperature: zone.temperature,
                                hazmat_allowed: zone.hazmat_allowed,
                                golden_zone: shelf.golden_zone,
                                bay_max_weight_g: zone.bay_max_weight_kg.map(kg_to_g),
                                large_items_only: t.large_items_only,
                            });
                        }
                    }
                }
            }
        }

        if let Some(bad) = bins
            .iter()
            .find(|b| b.id.contains('{') || b.id.contains('}'))
        {
            return Err(LayoutError::Invalid(format!(
                "bin_id_format has an unknown placeholder (produced {:?})",
                bad.id
            )));
        }

        let mut seen = HashSet::with_capacity(bins.len());
        if let Some(dup) = bins.iter().find(|b| !seen.insert(b.id.as_str())) {
            return Err(LayoutError::Invalid(format!(
                "bin id {:?} is generated more than once; add placeholders to bin_id_format \
                 or make labels unique",
                dup.id
            )));
        }

        Ok(bins)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TYPES: &str = r#"
        [site]
        id = "TST1"
        name = "Test"
        [location_types.bin]
        kind = "shelf_bin"
        dimensions_mm = { width = 600, depth = 400, height = 300 }
        max_weight_kg = 20
        [location_types.pallet]
        kind = "pallet_position"
        dimensions_mm = { width = 1200, depth = 1000, height = 1500 }
        max_weight_kg = 1000
        max_fill_ratio = 0.9
        mixed_sku = false
        [layout]
        bin_id_format = "P{floor}-{aisle}{bay}-{shelf}"
    "#;

    fn config(floors: &str) -> Result<WarehouseConfig, LayoutError> {
        WarehouseConfig::from_toml(&format!("{TYPES}\n{floors}"))
    }

    fn one_zone(zone_body: &str) -> String {
        format!(
            r#"
            [[layout.floors]]
            label = "1"
            [[layout.floors.zones]]
            name = "z"
            aisles = ["A"]
            bays = ["1"]
            {zone_body}
            "#
        )
    }

    #[test]
    fn numeric_ranges_keep_padding_of_from() {
        assert_eq!(expand_range("01", "03").unwrap(), ["01", "02", "03"]);
        assert_eq!(expand_range("9", "11").unwrap(), ["9", "10", "11"]);
    }

    #[test]
    fn letter_ranges() {
        assert_eq!(expand_range("A", "C").unwrap(), ["A", "B", "C"]);
    }

    #[test]
    fn bad_ranges_are_rejected() {
        assert!(expand_range("C", "A").is_err());
        assert!(expand_range("A", "c").is_err());
        assert!(expand_range("AA", "AC").is_err());
        assert!(expand_range("A", "3").is_err());
    }

    #[test]
    fn repo_config_is_valid() {
        let text = include_str!("../../../config/warehouse.toml");
        let config = WarehouseConfig::from_toml(text).unwrap();
        let bins = config.bins().unwrap();

        let in_zone = |zone: &str| bins.iter().filter(|b| b.zone == zone).count();
        assert_eq!(in_zone("shelving"), 2 * 10 * 20 * 5);
        assert_eq!(in_zone("reserve"), 10 * 25 * 3);
        assert_eq!(in_zone("hazmat"), 2 * 20 * 3);

        let hazmat = bins.iter().find(|b| b.zone == "hazmat").unwrap();
        assert!(hazmat.hazmat_allowed && !hazmat.mixed_sku);
        assert!(bins
            .iter()
            .filter(|b| b.zone != "hazmat")
            .all(|b| !b.hazmat_allowed));
    }

    #[test]
    fn location_type_is_resolved_into_each_bin() {
        let cfg = config(&one_zone(
            r#"bay_max_weight_kg = 1500
               shelves = [{ label = "A", type = "pallet", golden_zone = true }]"#,
        ))
        .unwrap();
        let bin = &cfg.bins().unwrap()[0];
        assert_eq!(bin.id, "P1-A1-A");
        assert_eq!(bin.kind, LocationKind::PalletPosition);
        assert_eq!(bin.dimensions_sorted_mm, [1500, 1200, 1000]);
        assert_eq!(bin.usable_volume_mm3, 1_620_000_000); // 1.8 m³ × 0.9
        assert_eq!(bin.max_weight_g, 1_000_000);
        assert_eq!(bin.bay_max_weight_g, Some(1_500_000));
        assert!(!bin.mixed_sku && bin.golden_zone);
        assert_eq!(bin.temperature, Temperature::Ambient);
    }

    #[test]
    fn zones_can_differ_within_and_between_floors() {
        let cfg = config(
            r#"
            [[layout.floors]]
            label = "1"
            [[layout.floors.zones]]
            name = "shelving"
            aisles = ["A", "B"]
            bays = { from = "1", to = "3" }
            shelves = [{ label = "A", type = "bin" }, { label = "B", type = "bin" }]
            [[layout.floors.zones]]
            name = "chilled"
            temperature = "chilled"
            aisles = ["X"]
            bays = { from = "1", to = "2" }
            shelves = [{ label = "P", type = "pallet" }]
            "#,
        )
        .unwrap();
        let bins = cfg.bins().unwrap();
        assert_eq!(bins.len(), 2 * 3 * 2 + 2);
        let chilled = bins.iter().find(|b| b.id == "P1-X2-P").unwrap();
        assert_eq!(chilled.temperature, Temperature::Chilled);
    }

    #[test]
    fn unknown_location_type_is_rejected() {
        let err = config(&one_zone(r#"shelves = [{ label = "A", type = "nope" }]"#)).unwrap_err();
        assert!(err.to_string().contains("unknown location type"), "{err}");
    }

    #[test]
    fn invalid_location_types_are_rejected() {
        let with_type = |fields: &str| {
            format!(
                "[site]\nid = \"T\"\nname = \"T\"\n[location_types.bad]\nkind = \"shelf_bin\"\n{fields}\n[layout]\n{}",
                one_zone(r#"shelves = [{ label = "A", type = "bad" }]"#)
            )
        };
        let dims = "dimensions_mm = { width = 1, depth = 1, height = 1 }";

        assert!(
            WarehouseConfig::from_toml(&with_type(&format!("{dims}\nmax_weight_kg = 1"))).is_ok()
        );
        for bad in [
            format!("{dims}\nmax_weight_kg = 0"),
            format!("{dims}\nmax_weight_kg = 1\nmax_fill_ratio = 1.5"),
            "dimensions_mm = { width = 0, depth = 1, height = 1 }\nmax_weight_kg = 1".to_string(),
        ] {
            assert!(
                WarehouseConfig::from_toml(&with_type(&bad)).is_err(),
                "accepted: {bad}"
            );
        }
    }

    #[test]
    fn duplicate_ids_are_rejected() {
        let floor = |label: &str| {
            format!(
                r#"
                [[layout.floors]]
                label = "{label}"
                [[layout.floors.zones]]
                name = "z"
                aisles = ["A"]
                bays = ["1"]
                shelves = [{{ label = "A", type = "bin" }}]
                "#
            )
        };
        let text = format!("{TYPES}\n{}{}", floor("1"), floor("2")).replace("P{floor}-", "");
        let err = WarehouseConfig::from_toml(&text).unwrap_err();
        assert!(err.to_string().contains("more than once"), "{err}");
    }

    #[test]
    fn unknown_placeholder_is_rejected() {
        let text = format!(
            "{}\n{}",
            TYPES.replace("{shelf}", "{level}"),
            one_zone(r#"shelves = [{ label = "A", type = "bin" }]"#)
        );
        let err = WarehouseConfig::from_toml(&text).unwrap_err();
        assert!(err.to_string().contains("unknown placeholder"), "{err}");
    }
}
