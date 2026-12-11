//! Outbound: customers ordering, pickers, ICQA counters and packers.

use common_events::Sku;
use std::collections::HashSet;
use std::sync::Arc;

use rand::RngExt;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;

use crate::delivery::Areas;
use crate::inbound::until_next;
use crate::sim::{between, setback, vary, Ctx, Reply, Role, Stats};

#[derive(Deserialize)]
struct Product {
    sku: Sku,
    length_mm: i64,
    width_mm: i64,
    height_mm: i64,
    weight_g: i64,
    #[serde(default)]
    category: Option<String>,
}

/// Products picked by popularity rank: the n-th is chosen about 1/n^exponent as often as
/// the first.
struct Ranked {
    skus: Vec<Sku>,
    cumulative: Vec<f64>,
}

impl Ranked {
    fn new(skus: Vec<Sku>, exponent: f64) -> Self {
        let mut total = 0.0;
        let cumulative = (1..=skus.len())
            .map(|rank| {
                total += 1.0 / (rank as f64).powf(exponent);
                total
            })
            .collect();
        Self { skus, cumulative }
    }

    fn pick(&self, rng: &mut impl rand::Rng) -> Option<Sku> {
        let total = *self.cumulative.last()?;
        let target = rng.random_range(0.0..total);
        let i = self.cumulative.partition_point(|c| *c < target);
        self.skus.get(i.min(self.skus.len() - 1)).copied()
    }

    /// Each product's share of picks.
    fn shares(&self) -> impl Iterator<Item = (Sku, f64)> + '_ {
        let total = self.cumulative.last().copied().unwrap_or(1.0);
        let mut previous = 0.0;
        self.skus.iter().zip(&self.cumulative).map(move |(sku, c)| {
            let share = (c - previous) / total;
            previous = *c;
            (*sku, share)
        })
    }
}

/// The catalog as customers and suppliers see it. Ordinary products are picked by rank (the
/// n-th about 1/n as often as the first). Large items (too big or heavy for one person:
/// appliances, furniture) are ordered on their own, about `orders.large_items_per_day` a day,
/// more evenly spread across the range.
pub struct Popularity {
    ordinary: Ranked,
    large: Ranked,
    /// Chance an order is for a large item.
    large_share: f64,
    /// Fridge freezers, washing machines...: offered with installation and recycling.
    appliances: HashSet<Sku>,
    large_skus: HashSet<Sku>,
    /// Expected units a day, per product.
    demand: Vec<(Sku, f64)>,
}

impl Popularity {
    pub fn load(path: &str, orders: &crate::config::OrderConfig) -> Result<Self, String> {
        let products: Vec<Product> = csv::Reader::from_path(path)
            .map_err(|e| format!("can't read {path}: {e}"))?
            .deserialize::<Product>()
            .collect::<Result<_, _>>()
            .map_err(|e| format!("{path}: {e}"))?;
        let is_large = |p: &Product| {
            let longest = p.length_mm.max(p.width_mm).max(p.height_mm);
            p.weight_g > 23_000 || longest > 1_000
        };
        let appliances = products
            .iter()
            .filter(|p| p.category.as_deref() == Some("large_appliance"))
            .map(|p| p.sku)
            .collect();
        let large_skus: HashSet<Sku> = products
            .iter()
            .filter(|p| is_large(p))
            .map(|p| p.sku)
            .collect();
        let ordinary = Ranked::new(
            products
                .iter()
                .filter(|p| !is_large(p))
                .map(|p| p.sku)
                .collect(),
            1.0,
        );
        let large = Ranked::new(
            products
                .iter()
                .filter(|p| is_large(p))
                .map(|p| p.sku)
                .collect(),
            0.5,
        );
        if ordinary.skus.is_empty() {
            return Err(format!("no ordinary products in {path}"));
        }
        let per_day: f64 = orders.per_hour.iter().sum();
        let large_share = if large.skus.is_empty() || per_day <= 0.0 {
            0.0
        } else {
            (orders.large_items_per_day / per_day).clamp(0.0, 1.0)
        };
        let mean = |[lo, hi]: [u32; 2]| f64::from(lo + hi) / 2.0;
        let ordinary_units =
            per_day * (1.0 - large_share) * mean(orders.lines) * mean(orders.units_per_line);
        let large_units = per_day * large_share;
        let demand = ordinary
            .shares()
            .map(|(sku, share)| (sku, share * ordinary_units))
            .chain(
                large
                    .shares()
                    .map(|(sku, share)| (sku, share * large_units)),
            )
            .collect();
        Ok(Self {
            ordinary,
            large,
            large_share,
            appliances,
            large_skus,
            demand,
        })
    }

    pub fn is_large(&self, sku: Sku) -> bool {
        self.large_skus.contains(&sku)
    }

    /// Expected units sold a day, per product.
    pub fn demand(&self) -> &[(Sku, f64)] {
        &self.demand
    }
}

/// Customers checking out on the website, following the day's order curve.
pub async fn customers(ctx: Ctx, popularity: Arc<Popularity>, areas: Option<Arc<Areas>>) {
    let orders = &ctx.config.orders;
    let url = format!("{}/api/orders", ctx.config.apis.order);
    while until_next(&ctx, &orders.per_hour).await {
        let body = {
            let mut rng = rand::rng();
            let lines: Vec<serde_json::Value> = if rng.random_bool(popularity.large_share) {
                // One large item; an appliance often with the crew fitting it and taking the
                // old one away.
                let Some(sku) = popularity.large.pick(&mut rng) else {
                    continue;
                };
                let mut services = Vec::new();
                if popularity.appliances.contains(&sku) {
                    if rng.random_bool(orders.installation_rate) {
                        services.push("installation");
                    }
                    if rng.random_bool(orders.recycling_rate) {
                        services.push("recycling");
                    }
                }
                vec![json!({ "sku": sku, "quantity": 1, "services": services })]
            } else {
                (0..between(orders.lines))
                    .filter_map(|_| popularity.ordinary.pick(&mut rng))
                    .map(|sku| json!({ "sku": sku, "quantity": between(orders.units_per_line) }))
                    .collect()
            };
            let mut body = json!({
                "order_id": uuid::Uuid::new_v4().to_string(),
                "customer_id": format!("C{:06}", rng.random_range(0..100_000)),
                "lines": lines,
            });
            if let Some(areas) = &areas {
                body["address"] = areas.address(&mut rng);
            }
            body
        };
        // Placed in the background so a slow checkout doesn't hold up the next customer. The
        // order id is fixed, so a retry can't place it twice.
        let ctx = ctx.clone();
        let url = url.clone();
        tokio::spawn(async move {
            for _ in 0..5 {
                match ctx.api.post::<serde_json::Value>(&url, &body).await {
                    Reply::Ok(_) | Reply::Nothing => {
                        Stats::add(&ctx.stats.orders_placed, 1);
                        return;
                    }
                    Reply::Refused(status, message)
                        if status.is_client_error() && status != StatusCode::CONFLICT =>
                    {
                        tracing::warn!(%status, "Order refused: {message}");
                        Stats::add(&ctx.stats.orders_refused, 1);
                        return;
                    }
                    other => {
                        if !setback(&ctx, "customer", "Couldn't place an order", other).await {
                            return;
                        }
                    }
                }
            }
        });
    }
}

#[derive(Deserialize)]
struct PickList {
    pick_list_id: String,
    tasks: Vec<PickTask>,
}

#[derive(Deserialize)]
struct PickTask {
    task_id: String,
    bin_id: String,
    quantity: u32,
    status: String,
}

/// Walks pick lists bin by bin. Now and then a bin holds fewer units than the books say, and
/// the picker reports a short pick.
pub async fn picker(ctx: Ctx, n: u32) {
    let me = Role::Picker.worker_id(n);
    let api = &ctx.config.apis.pick;
    let work = &ctx.config.work;
    while ctx.clock_in(Role::Picker, n).await {
        let list: PickList = match ctx
            .api
            .post(
                &format!("{api}/api/pick-lists"),
                &json!({ "picker_id": me, "max_orders": work.orders_per_pick_list }),
            )
            .await
        {
            Reply::Ok(list) => list,
            Reply::Nothing => {
                if !ctx.clock.idle().await {
                    return;
                }
                continue;
            }
            other => {
                if !setback(&ctx, &me, "Couldn't get a pick list", other).await {
                    return;
                }
                continue;
            }
        };
        for task in list.tasks.iter().filter(|t| t.status == "assigned") {
            let took = vary(work.pick_walk + work.pick_unit * f64::from(task.quantity));
            if !ctx.clock.wait(took).await {
                return;
            }
            let found = {
                let mut rng = rand::rng();
                if rng.random_bool(work.short_pick_rate) {
                    rng.random_range(0..task.quantity)
                } else {
                    task.quantity
                }
            };
            match ctx
                .api
                .post::<serde_json::Value>(
                    &format!("{api}/api/pick-lists/{}/picks", list.pick_list_id),
                    &json!({ "task_id": task.task_id, "quantity": found }),
                )
                .await
            {
                Reply::Ok(_) => {
                    Stats::add(&ctx.stats.picks, 1);
                    Stats::add(&ctx.stats.units_picked, u64::from(found));
                    if found < task.quantity {
                        Stats::add(&ctx.stats.short_picks, 1);
                        tracing::info!(
                            picker = me,
                            bin_id = task.bin_id,
                            expected = task.quantity,
                            found,
                            "Short pick"
                        );
                    }
                }
                Reply::Refused(StatusCode::CONFLICT, _) => {}
                other => {
                    // Claiming again resumes the list where it stands.
                    if !setback(&ctx, &me, "Couldn't confirm a pick", other).await {
                        return;
                    }
                    break;
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct Count {
    count_id: String,
    sku: Sku,
    bin_id: String,
    units_short: i64,
}

#[derive(Deserialize)]
struct BinStock {
    sku: Sku,
    on_hand: i64,
}

/// Counts the bins short picks flagged. The simulation has no real shelves, so a counter
/// "finds" what inventory's books say less the units reported missing.
pub async fn counter(ctx: Ctx, n: u32) {
    let me = Role::Counter.worker_id(n);
    let apis = &ctx.config.apis;
    while ctx.clock_in(Role::Counter, n).await {
        let count: Count = match ctx
            .api
            .post(
                &format!("{}/api/counts/claim", apis.icqa),
                &json!({ "counter_id": me }),
            )
            .await
        {
            Reply::Ok(count) => count,
            Reply::Nothing => {
                if !ctx.clock.idle().await {
                    return;
                }
                continue;
            }
            other => {
                if !setback(&ctx, &me, "Couldn't get a count", other).await {
                    return;
                }
                continue;
            }
        };
        if !ctx.clock.wait(vary(ctx.config.work.count_bin)).await {
            return;
        }
        let books = match ctx
            .api
            .get::<Vec<BinStock>>(&format!(
                "{}/api/bins/{}/stock",
                apis.inventory, count.bin_id
            ))
            .await
        {
            Reply::Ok(rows) => rows
                .into_iter()
                .find(|b| b.sku == count.sku)
                .map_or(0, |b| b.on_hand),
            other => {
                if !setback(&ctx, &me, "Couldn't read the books", other).await {
                    return;
                }
                continue;
            }
        };
        let counted = (books - count.units_short).max(0);
        match ctx
            .api
            .post::<serde_json::Value>(
                &format!("{}/api/counts/{}/submit", apis.icqa, count.count_id),
                &json!({ "counter_id": me, "counted": counted }),
            )
            .await
        {
            Reply::Ok(_) => Stats::add(&ctx.stats.counts, 1),
            // Already counted, or someone else has it now: on to the next.
            Reply::Refused(StatusCode::CONFLICT, _) => {}
            other => {
                if !setback(&ctx, &me, "Couldn't submit a count", other).await {
                    return;
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct PackJob {
    order_id: String,
    units: u32,
}

#[derive(Deserialize)]
struct Packed {
    packages: Vec<serde_json::Value>,
}

/// Packs picked orders at a pack station.
pub async fn packer(ctx: Ctx, n: u32) {
    let me = Role::Packer.worker_id(n);
    let api = &ctx.config.apis.pack;
    let work = &ctx.config.work;
    while ctx.clock_in(Role::Packer, n).await {
        let job: PackJob = match ctx
            .api
            .post(
                &format!("{api}/api/pack-jobs/claim"),
                &json!({ "packer_id": me }),
            )
            .await
        {
            Reply::Ok(job) => job,
            Reply::Nothing => {
                if !ctx.clock.idle().await {
                    return;
                }
                continue;
            }
            other => {
                if !setback(&ctx, &me, "Couldn't get an order to pack", other).await {
                    return;
                }
                continue;
            }
        };
        let took = vary(work.pack_order + work.pack_unit * f64::from(job.units));
        if !ctx.clock.wait(took).await {
            return;
        }
        match ctx
            .api
            .post::<Packed>(
                &format!("{api}/api/pack-jobs/{}/pack", job.order_id),
                &json!({ "packer_id": me }),
            )
            .await
        {
            Reply::Ok(packed) => {
                Stats::add(&ctx.stats.orders_packed, 1);
                Stats::add(&ctx.stats.packages, packed.packages.len() as u64);
            }
            Reply::Refused(StatusCode::CONFLICT, _) => {}
            other => {
                if !setback(&ctx, &me, "Couldn't pack", other).await {
                    return;
                }
            }
        }
    }
}
