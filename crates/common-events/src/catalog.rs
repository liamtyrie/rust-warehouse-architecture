use serde::{Deserialize, Serialize};

use crate::{topics, DomainEvent, Sku};

/// Storage temperature class. Shared by products (what they need) and zones (what they provide).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Temperature {
    #[default]
    Ambient,
    Chilled,
    Frozen,
}

impl Temperature {
    pub fn as_str(self) -> &'static str {
        match self {
            Temperature::Ambient => "ambient",
            Temperature::Chilled => "chilled",
            Temperature::Frozen => "frozen",
        }
    }
}

/// Outer dimensions of one sellable unit, in millimetres.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dimensions {
    pub length_mm: u32,
    pub width_mm: u32,
    pub height_mm: u32,
}

impl Dimensions {
    pub fn volume_mm3(&self) -> i64 {
        i64::from(self.length_mm) * i64::from(self.width_mm) * i64::from(self.height_mm)
    }

    /// Largest side first. Comparing sorted sides against a space's sorted sides tells you
    /// whether the item fits in *some* orientation.
    pub fn sorted_desc(&self) -> [i64; 3] {
        let mut sides = [
            i64::from(self.length_mm),
            i64::from(self.width_mm),
            i64::from(self.height_mm),
        ];
        sides.sort_unstable_by(|a, b| b.cmp(a));
        sides
    }
}

/// The full, current description of a product. Published whenever a product is created or any
/// of its details change ("event-carried state transfer"), so consumers can keep a complete
/// local copy without ever calling the catalog.
///
/// `version` increases with every change; consumers ignore anything older than what they hold,
/// which makes the copy correct even if events are redelivered or arrive out of order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProductDetailsChanged {
    pub sku: Sku,
    pub version: u64,
    /// Full display name, e.g. "Apple iPhone 16 Pro 256GB Desert Titanium".
    pub name: String,
    /// Make, model and variant, e.g. "Apple", "iPhone 16 Pro", "256GB Desert Titanium".
    /// Absent in events from before they were recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// The barcode on the box (EAN-13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ean: Option<String>,
    pub dimensions: Dimensions,
    pub weight_g: u32,
    pub temperature: Temperature,
    /// UN number for dangerous goods, e.g. `UN3481` (lithium-ion batteries in equipment).
    pub hazmat_class: Option<String>,
    pub fragile: bool,
    /// e.g. [`LARGE_APPLIANCE`]. Absent for products without one (and in events from before
    /// categories existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

/// Fridge freezers, washing machines, cookers...: the products customers can have installed,
/// and their old one taken away for recycling, by the two-person delivery crew.
pub const LARGE_APPLIANCE: &str = "large_appliance";

impl DomainEvent for ProductDetailsChanged {
    const EVENT_TYPE: &'static str = "ProductDetailsChanged";
    const TOPIC: &'static str = topics::PRODUCT_DETAILS_CHANGED;

    fn aggregate_id(&self) -> String {
        self.sku.to_string()
    }

    fn partition_key(&self) -> String {
        self.sku.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorted_dimensions_and_volume() {
        let d = Dimensions {
            length_mm: 100,
            width_mm: 300,
            height_mm: 200,
        };
        assert_eq!(d.sorted_desc(), [300, 200, 100]);
        assert_eq!(d.volume_mm3(), 6_000_000);
    }
}
