use common_events::catalog::{Dimensions, ProductDetailsChanged};
use common_events::packing::Package;
use common_events::picking::ToteItem;
use common_events::Sku;
use mongodb::bson::DateTime;
use serde::{Deserialize, Serialize};

use crate::cartons::Unit;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// Picked, waiting for a packer.
    Waiting,
    Packing,
    Packed,
}

/// A picked order to pack. `_id` is the order id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackJob {
    #[serde(rename = "_id")]
    pub order_id: String,
    pub status: JobStatus,
    pub totes: Vec<String>,
    pub items: Vec<ToteItem>,
    pub units: u32,
    pub picked_at: DateTime,
    pub correlation_id: String,
    pub picked_event_id: String,
    pub packer_id: Option<String>,
    pub claimed_at: Option<DateTime>,
    pub packed_at: Option<DateTime>,
    /// The labelled packages, once packed.
    #[serde(default)]
    pub packages: Vec<Package>,
}

/// Pack's copy of the catalog: what it needs to choose cartons. Version-guarded like stow's.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Product {
    #[serde(rename = "_id")]
    pub sku: Sku,
    pub version: u64,
    pub name: String,
    pub dimensions: Dimensions,
    pub weight_g: u32,
    pub hazmat_class: Option<String>,
    pub fragile: bool,
}

impl From<ProductDetailsChanged> for Product {
    fn from(p: ProductDetailsChanged) -> Self {
        Self {
            sku: p.sku,
            version: p.version,
            name: p.name,
            dimensions: p.dimensions,
            weight_g: p.weight_g,
            hazmat_class: p.hazmat_class,
            fragile: p.fragile,
        }
    }
}

impl Product {
    pub fn unit(&self) -> Unit {
        Unit {
            sku: self.sku,
            sides_mm: self.dimensions.sorted_desc(),
            weight_g: i64::from(self.weight_g).max(1),
            fragile: self.fragile,
            hazmat: self.hazmat_class.is_some(),
        }
    }
}
