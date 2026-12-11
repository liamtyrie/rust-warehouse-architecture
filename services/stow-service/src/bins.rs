//! Bin management: keeping MongoDB in step with the configured layout, and choosing where to
//! put stock.
//!
//! ## Put-away rules
//!
//! A unit of a product may go into a bin only if all of these hold:
//!
//! 1. **Active**: the bin is still in the layout.
//! 2. **Temperature**: the zone's temperature class matches the product's.
//! 3. **Dangerous goods**: hazmat products go only to hazmat zones, and nothing else does.
//! 4. **Fit**: the product fits the bin's dimensions in *some* orientation (both sets of sides
//!    compared largest-first).
//! 5. **Volume**: the bin's remaining usable volume (dimensions × fill ratio) covers the units.
//! 6. **Weight**: both the bin's own limit and its racking bay's structural limit are respected.
//! 7. **Mixing**: single-SKU locations (pallets) only take a product they're empty of or already
//!    hold.
//! 8. **Large-item space**: locations kept for large items (`large_items_only`) take only
//!    products too big or heavy for one person (over 23 kg or longer than 1 m).
//!
//! Among bins that qualify, the choice is random ("random stow", as Amazon does): spreading each
//! product around the building shortens average pick walks and uses space evenly. A bin that can
//! take the whole quantity is preferred; otherwise the quantity is split across several.
//!
//! Whatever can't be placed (the qualifying bins are full, or no bin could ever take it) is
//! reported back as a [`Shortfall`], and the stower takes those units to Problem Solve.

use common_events::Sku;
use std::collections::{HashMap, HashSet};

use common_events::problem_solve::ProblemReason;
use common_layout::BinSpec;
use futures_util::TryStreamExt;
use mongodb::{
    bson::{doc, from_document, to_bson, Document},
    ClientSession, Collection, IndexModel,
};

use crate::model::{Bay, Bin, Item};

/// Safety valve so a pathological case can't loop forever inside a transaction.
const MAX_PLACEMENT_ATTEMPTS: usize = 50;

/// Units that couldn't be put away, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortfall {
    pub units: u32,
    pub reason: ProblemReason,
    pub detail: String,
}

/// The outcome of stowing a quantity: where units went, and any left over.
#[derive(Debug, Default)]
pub struct Allocation {
    /// `(bin_id, units)`.
    pub placements: Vec<(String, u32)>,
    pub shortfall: Option<Shortfall>,
}

#[derive(Debug, Default)]
pub struct SyncReport {
    pub added: usize,
    pub updated: usize,
    pub deactivated: usize,
    pub unchanged: usize,
    pub bays: usize,
}

/// Bring `bins` and `bays` in line with the configured layout. Safe to run on every start.
///
/// - Bins in the layout but not the database are created empty.
/// - Bins whose spec changed are updated in place; their contents are untouched.
/// - Bins in the database but no longer in the layout are **deactivated, never deleted**: stow
///   stops choosing them, but anything already in them is still physically there.
pub async fn sync_layout(
    bins: &Collection<Bin>,
    bays: &Collection<Bay>,
    layout: &[BinSpec],
) -> mongodb::error::Result<SyncReport> {
    let raw = bins.clone_with_type::<Document>();
    let existing: HashMap<String, Document> = raw
        .find(doc! {})
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .filter_map(|d| Some((d.get_str("_id").ok()?.to_string(), d)))
        .collect();

    let mut report = SyncReport::default();
    let mut new_bins = Vec::new();

    for spec in layout {
        let wanted_spec = to_bson(spec)?;
        match existing.get(&spec.id) {
            None => new_bins.push(Bin::from_spec(spec)),
            Some(current)
                if current.get("spec") == Some(&wanted_spec)
                    && current.get_bool("active") == Ok(true) =>
            {
                report.unchanged += 1
            }
            Some(current) => {
                warn_if_over_capacity(&spec.id, current, spec);
                // A pipeline update so bins created by older versions of the service get their
                // runtime fields initialised, and their old fields removed, in the same step.
                raw.update_one(
                    doc! { "_id": &spec.id },
                    vec![
                        doc! { "$set": {
                            "spec": wanted_spec,
                            "active": true,
                            "used_volume_mm3": { "$ifNull": ["$used_volume_mm3", 0_i64] },
                            "used_weight_g": { "$ifNull": ["$used_weight_g", 0_i64] },
                            "skus": { "$ifNull": ["$skus", []] },
                        }},
                        doc! { "$unset": [
                            "floor", "zone", "aisle", "bay", "shelf",
                            "capacity_units", "used_units",
                        ]},
                    ],
                )
                .await?;
                report.updated += 1;
            }
        }
    }

    report.added = new_bins.len();
    if !new_bins.is_empty() {
        bins.insert_many(new_bins).await?;
    }

    let wanted: HashSet<&str> = layout.iter().map(|b| b.id.as_str()).collect();
    let removed: Vec<&str> = existing
        .iter()
        .filter(|(id, d)| !wanted.contains(id.as_str()) && d.get_bool("active").unwrap_or(true))
        .map(|(id, _)| id.as_str())
        .collect();

    if !removed.is_empty() {
        for id in &removed {
            let doc = &existing[*id];
            let holds_stock = doc.get_i64("used_volume_mm3").unwrap_or(0) > 0
                || doc.get_i64("used_units").unwrap_or(0) > 0;
            if holds_stock {
                tracing::warn!(
                    bin_id = id,
                    "Bin removed from layout but still holds stock; deactivated, move its stock out"
                );
            }
        }
        let result = raw
            .update_many(
                doc! { "_id": { "$in": &removed } },
                doc! { "$set": { "active": false } },
            )
            .await?;
        report.deactivated = result.modified_count as usize;
    }

    report.bays = sync_bays(bays, layout).await?;
    Ok(report)
}

fn warn_if_over_capacity(id: &str, current: &Document, spec: &BinSpec) {
    let used_volume = current.get_i64("used_volume_mm3").unwrap_or(0);
    let used_weight = current.get_i64("used_weight_g").unwrap_or(0);
    if used_volume > spec.usable_volume_mm3 || used_weight > spec.max_weight_g {
        tracing::warn!(
            bin_id = id,
            used_volume,
            used_weight,
            "Bin now holds more than its configured limits; it won't receive stock until emptied below them"
        );
    }
}

/// Create or update the load record for every bay with a structural limit.
async fn sync_bays(bays: &Collection<Bay>, layout: &[BinSpec]) -> mongodb::error::Result<usize> {
    let limits: HashMap<&str, i64> = layout
        .iter()
        .filter_map(|b| Some((b.bay_id.as_str(), b.bay_max_weight_g?)))
        .collect();

    let existing: HashMap<String, Bay> = bays
        .find(doc! {})
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|b| (b.id.clone(), b))
        .collect();

    let mut new_bays = Vec::new();
    for (id, max) in &limits {
        match existing.get(*id) {
            None => new_bays.push(Bay {
                id: id.to_string(),
                max_weight_g: *max,
                used_weight_g: 0,
            }),
            Some(bay) if bay.max_weight_g == *max => {}
            Some(bay) => {
                if bay.used_weight_g > *max {
                    tracing::warn!(bay_id = id, "Bay now holds more than its load limit");
                }
                bays.update_one(doc! { "_id": id }, doc! { "$set": { "max_weight_g": max } })
                    .await?;
            }
        }
    }
    if !new_bays.is_empty() {
        bays.insert_many(new_bays).await?;
    }
    Ok(limits.len())
}

/// Rules 1–4 and 8, plus "an empty bin could take at least one unit": everything about a bin that
/// doesn't depend on what's currently in it.
fn compatible(item: &Item) -> Document {
    let [d0, d1, d2] = item.dimensions_sorted_mm;
    let mut filter = doc! {
        "active": true,
        "spec.temperature": item.temperature.as_str(),
        "spec.hazmat_allowed": item.hazmat,
        "spec.dimensions_sorted_mm.0": { "$gte": d0 },
        "spec.dimensions_sorted_mm.1": { "$gte": d1 },
        "spec.dimensions_sorted_mm.2": { "$gte": d2 },
        "spec.usable_volume_mm3": { "$gte": item.volume_mm3 },
        "spec.max_weight_g": { "$gte": item.weight_g },
    };
    if !item.large {
        filter.insert("spec.large_items_only", doc! { "$ne": true });
    }
    filter
}

/// Compatible bins with room for `units` right now (rules 5–7, bin side).
fn available(item: &Item, units: i64, excluded_bays: &[String]) -> Document {
    let mut filter = compatible(item);
    filter.insert(
        "$or",
        vec![
            doc! { "spec.mixed_sku": true },
            doc! { "skus": { "$size": 0 } },
            doc! { "skus": [item.sku] },
        ],
    );
    filter.insert(
        "$expr",
        doc! { "$and": [
            { "$gte": [
                { "$subtract": ["$spec.usable_volume_mm3", "$used_volume_mm3"] },
                item.volume_mm3 * units,
            ]},
            { "$gte": [
                { "$subtract": ["$spec.max_weight_g", "$used_weight_g"] },
                item.weight_g * units,
            ]},
        ]},
    );
    if !excluded_bays.is_empty() {
        filter.insert("spec.bay_id", doc! { "$nin": excluded_bays });
    }
    filter
}

/// Reserve space for up to `quantity` units of `item` in at most `max_bins` bins. Units that
/// can't be placed come back as the allocation's shortfall rather than an error, so the rest can
/// still be put away. Units left over only because `max_bins` was reached are neither placed
/// nor a shortfall: the caller asks again for them later.
///
/// Runs inside the caller's transaction, so if anything later fails every reservation is rolled
/// back with it. Concurrent stows touching the same bin cause a write conflict, which aborts one
/// transaction to be retried; the conditional updates below are a second line of defence.
pub async fn allocate(
    bins: &Collection<Bin>,
    bays: &Collection<Bay>,
    session: &mut ClientSession,
    item: &Item,
    quantity: u32,
    max_bins: usize,
) -> mongodb::error::Result<Allocation> {
    let mut remaining = i64::from(quantity);
    let mut placements = Vec::new();
    // Bays found to be at their load limit during this allocation.
    let mut full_bays: Vec<String> = Vec::new();

    for _ in 0..MAX_PLACEMENT_ATTEMPTS {
        if remaining == 0 || placements.len() >= max_bins {
            break;
        }

        // Prefer one bin for everything; otherwise anything with room for at least one unit.
        let bin = match random_bin(bins, session, available(item, remaining, &full_bays)).await? {
            Some(bin) => bin,
            None => match random_bin(bins, session, available(item, 1, &full_bays)).await? {
                Some(bin) => bin,
                None => {
                    return Ok(Allocation {
                        shortfall: Some(
                            no_space_or_incompatible(bins, session, item, remaining).await?,
                        ),
                        placements,
                    })
                }
            },
        };

        let mut take = remaining.min(bin.units_that_fit(item));

        // Respect the racking bay's structural limit.
        let mut bay_used = None;
        if bin.spec.bay_max_weight_g.is_some() {
            match bays
                .find_one(doc! { "_id": &bin.spec.bay_id })
                .session(&mut *session)
                .await?
            {
                Some(bay) => {
                    take = take.min((bay.max_weight_g - bay.used_weight_g).max(0) / item.weight_g);
                    bay_used = Some(bay.used_weight_g);
                }
                None => tracing::warn!(
                    bay_id = bin.spec.bay_id,
                    "Bay has a limit but no load record"
                ),
            }
        }
        if take == 0 {
            full_bays.push(bin.spec.bay_id.clone());
            continue;
        }

        let reserved = bins
            .update_one(
                doc! {
                    "_id": &bin.id,
                    "used_volume_mm3": bin.used_volume_mm3,
                    "used_weight_g": bin.used_weight_g,
                },
                {
                    let mut inc = doc! {
                        "used_volume_mm3": item.volume_mm3 * take,
                        "used_weight_g": item.weight_g * take,
                    };
                    inc.insert(contents_key(item.sku), take);
                    inc.insert(
                        format!("{}.volume_mm3", space_key(item.sku)),
                        item.volume_mm3 * take,
                    );
                    inc.insert(
                        format!("{}.weight_g", space_key(item.sku)),
                        item.weight_g * take,
                    );
                    doc! { "$inc": inc, "$addToSet": { "skus": item.sku } }
                },
            )
            .session(&mut *session)
            .await?;
        if reserved.modified_count == 0 {
            continue;
        }

        if let Some(used) = bay_used {
            bays.update_one(
                doc! { "_id": &bin.spec.bay_id, "used_weight_g": used },
                doc! { "$inc": { "used_weight_g": item.weight_g * take } },
            )
            .session(&mut *session)
            .await?;
        }

        placements.push((bin.id, take as u32));
        remaining -= take;
    }

    // Only a shortfall if the attempt limit ran out (many bins each taking a few units).
    let shortfall = (remaining > 0 && placements.len() < max_bins).then(|| Shortfall {
        units: remaining as u32,
        reason: ProblemReason::NoSpace,
        detail: format!("no free space for {remaining} remaining units"),
    });
    Ok(Allocation {
        placements,
        shortfall,
    })
}

/// Tell "full right now" apart from "could never fit".
async fn no_space_or_incompatible(
    bins: &Collection<Bin>,
    session: &mut ClientSession,
    item: &Item,
    remaining: i64,
) -> mongodb::error::Result<Shortfall> {
    let compatible_bins = bins
        .count_documents(compatible(item))
        .session(&mut *session)
        .await?;

    Ok(if compatible_bins == 0 {
        Shortfall {
            units: remaining as u32,
            reason: ProblemReason::NoCompatibleLocation,
            detail: format!(
                "no location in the layout can hold sku {} ({}{}, sides {:?} mm, {} g)",
                item.sku,
                item.temperature.as_str(),
                if item.hazmat { ", hazmat" } else { "" },
                item.dimensions_sorted_mm,
                item.weight_g,
            ),
        }
    } else {
        Shortfall {
            units: remaining as u32,
            reason: ProblemReason::NoSpace,
            detail: format!("compatible bins are full; no space for {remaining} units"),
        }
    })
}

async fn random_bin(
    bins: &Collection<Bin>,
    session: &mut ClientSession,
    filter: Document,
) -> mongodb::error::Result<Option<Bin>> {
    let mut cursor = bins
        .aggregate([doc! { "$match": filter }, doc! { "$sample": { "size": 1 } }])
        .session(&mut *session)
        .await?;

    match cursor.next(session).await.transpose()? {
        Some(document) => Ok(Some(
            from_document(document).map_err(mongodb::error::Error::from)?,
        )),
        None => Ok(None),
    }
}

/// Index for the put-away query's equality filters.
pub fn indexes() -> Vec<IndexModel> {
    vec![IndexModel::builder()
        .keys(doc! {
            "active": 1,
            "spec.temperature": 1,
            "spec.hazmat_allowed": 1,
            "spec.dimensions_sorted_mm.0": 1,
        })
        .build()]
}

/// The field holding a SKU's unit count in a bin's `contents`.
pub fn contents_key(sku: Sku) -> String {
    format!("contents.{sku}")
}

/// The field holding the space a SKU's units take up in a bin.
pub fn space_key(sku: Sku) -> String {
    format!("space.{sku}")
}

/// Give bins from before per-SKU counts existed their `contents`, rebuilt from the stow
/// history. Only touches bins without the field, so it's safe to re-run.
///
/// Run by `setup`. Anything stowed by an older stow-service between this and the rollout isn't
/// counted; the worst case is a SKU leaving a bin's `skus` list early.
pub async fn backfill_contents(
    bins: &Collection<Bin>,
    stowed_items: &Collection<Document>,
) -> mongodb::error::Result<usize> {
    let raw: Collection<Document> = bins.clone_with_type();
    let missing: Vec<String> = raw
        .distinct("_id", doc! { "contents": { "$exists": false } })
        .await?
        .into_iter()
        .filter_map(|id| id.as_str().map(String::from))
        .collect();
    if missing.is_empty() {
        return Ok(0);
    }

    let mut contents: HashMap<String, Document> = HashMap::new();
    let mut cursor = stowed_items
        .aggregate([
            doc! { "$match": { "bin_id": { "$in": &missing } } },
            doc! { "$group": {
                "_id": { "bin": "$bin_id", "sku": "$sku" },
                "units": { "$sum": { "$toLong": "$quantity" } },
            } },
        ])
        .await?;
    while let Some(d) = futures_util::TryStreamExt::try_next(&mut cursor).await? {
        let Ok(id) = d.get_document("_id") else {
            continue;
        };
        let (Ok(bin), Some(sku)) = (id.get_str("bin"), id.get("sku")) else {
            continue;
        };
        let sku = match sku {
            mongodb::bson::Bson::Int64(n) => n.to_string(),
            mongodb::bson::Bson::Int32(n) => n.to_string(),
            other => other.to_string(),
        };
        contents
            .entry(bin.to_string())
            .or_default()
            .insert(sku, d.get_i64("units").unwrap_or(0));
    }

    for id in &missing {
        raw.update_one(
            doc! { "_id": id, "contents": { "$exists": false } },
            doc! { "$set": { "contents": contents.remove(id).unwrap_or_default() } },
        )
        .await?;
    }
    Ok(missing.len())
}
