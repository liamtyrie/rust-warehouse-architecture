//! Loading packages onto trailers, and trailers leaving.
//!
//! Every package loaded onto a carrier's trailer updates that trailer's document, so two
//! loads racing for the same trailer conflict and one is retried: counts are exact, and a
//! trailer never takes more than its capacity. Departing a trailer marks its packages shipped
//! and, for each order whose last package that was, publishes `OrderShipped`; it also publishes
//! the trailer's manifest (`TrailerDeparted`) for the carrier. All in the caller's transaction.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use chrono::Utc;
use common_events::packing::{OrderPacked, Package};
use common_events::shipping::{
    ManifestPackage, OrderShipped, ShippedPackage, TrailerDeparted,
};
use common_events::EventEnvelope;
use common_outbox::{Outbox, OutboxError, UnitOfWork};
use futures_util::TryStreamExt;
use mongodb::bson::{doc, to_bson, DateTime};
use mongodb::options::ReturnDocument;
use mongodb::Collection;

use common_events::packing::Carrier;

use crate::model::{
    door, DepartureReason, LoadedPackage, OrderServices, PackageStatus, Shipment, ShipmentStatus,
    Trailer, TrailerStatus,
};

#[derive(Debug, Clone)]
pub struct Settings {
    /// Packages per Amazon Logistics trailer; a full trailer leaves at once.
    pub capacity: u32,
    /// Large items per trailer to the two-person partner's hub.
    pub two_person_capacity: u32,
    /// How long an Amazon Logistics trailer waits at the door before it leaves anyway.
    pub departure_after: Duration,
    /// Local times of day the trunk to the partner's hub leaves (sorted). A partner trailer
    /// waits for the next one unless it fills first.
    pub two_person_departs: Vec<chrono::NaiveTime>,
}

#[derive(Clone)]
pub struct Dock {
    pub outbox: Outbox,
    pub settings: Settings,
    pub trailers: Collection<Trailer>,
    pub packages: Collection<LoadedPackage>,
    pub shipments: Collection<Shipment>,
    pub order_services: Collection<OrderServices>,
}

impl Settings {
    pub fn capacity_for(&self, carrier: Carrier) -> u32 {
        match carrier {
            Carrier::Amazon => self.capacity,
            Carrier::TwoPerson => self.two_person_capacity,
        }
    }

    /// When a trailer opened now for this carrier is due to leave.
    pub fn departs_at(&self, carrier: Carrier, now: chrono::DateTime<Utc>) -> DateTime {
        let at = match carrier {
            Carrier::TwoPerson => common_runtime::site_time::next_at(now, &self.two_person_departs),
            Carrier::Amazon => None,
        }
        .unwrap_or_else(|| now + self.departure_after);
        DateTime::from_millis(at.timestamp_millis())
    }
}

fn bson_error(e: mongodb::bson::ser::Error) -> OutboxError {
    OutboxError::from(mongodb::error::Error::from(e))
}

fn trailer_id() -> String {
    let id = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
    format!("TR-{}", &id[..6])
}

impl Dock {
    pub fn new(outbox: Outbox, settings: Settings) -> Self {
        let db = outbox.database();
        Self {
            trailers: db.collection("trailers"),
            packages: db.collection("packages"),
            shipments: db.collection("shipments"),
            order_services: db.collection("order_services"),
            settings,
            outbox,
        }
    }

    /// An order's packages arrive from pack: each goes onto its carrier's trailer.
    pub async fn load(
        &self,
        uow: &mut UnitOfWork,
        incoming: &EventEnvelope<OrderPacked>,
    ) -> Result<bool, OutboxError> {
        let packed = &incoming.payload;
        if self
            .shipments
            .find_one(doc! { "_id": &packed.order_id })
            .session(uow.session())
            .await?
            .is_some()
        {
            return Ok(false);
        }
        self.shipments
            .insert_one(Shipment {
                order_id: packed.order_id.clone(),
                status: ShipmentStatus::Loading,
                packages: packed.packages.len() as u32,
                packages_shipped: 0,
                correlation_id: incoming.correlation_id.clone(),
                packed_event_id: incoming.event_id.clone(),
                packed_at: DateTime::from_millis(packed.packed_at.timestamp_millis()),
                shipped_at: None,
            })
            .session(uow.session())
            .await?;
        let services = self
            .order_services
            .find_one(doc! { "_id": &packed.order_id })
            .session(uow.session())
            .await?;
        for package in &packed.packages {
            self.load_package(uow, &packed.order_id, package, services.as_ref())
                .await?;
        }
        Ok(true)
    }

    async fn load_package(
        &self,
        uow: &mut UnitOfWork,
        order_id: &str,
        package: &Package,
        services: Option<&OrderServices>,
    ) -> Result<(), OutboxError> {
        let carrier = to_bson(&package.carrier).map_err(bson_error)?;
        let weight = i64::from(package.weight_g);
        let now = DateTime::now();
        let trailer = match self
            .trailers
            .find_one_and_update(
                doc! { "carrier": &carrier, "status": "loading" },
                doc! { "$inc": { "packages": 1, "weight_g": weight } },
            )
            .return_document(ReturnDocument::After)
            .session(uow.session())
            .await?
        {
            Some(trailer) => trailer,
            None => {
                // The unique index on loading trailers per carrier turns a race to open one
                // into a retry that finds the winner's.
                let trailer = Trailer {
                    trailer_id: trailer_id(),
                    carrier: package.carrier,
                    door: door(package.carrier).to_string(),
                    status: TrailerStatus::Loading,
                    packages: 1,
                    capacity: self.settings.capacity_for(package.carrier),
                    weight_g: weight,
                    opened_at: now,
                    departs_at: self.settings.departs_at(package.carrier, Utc::now()),
                    departed_at: None,
                    departure_reason: None,
                };
                self.trailers
                    .insert_one(&trailer)
                    .session(uow.session())
                    .await?;
                tracing::info!(
                    trailer_id = trailer.trailer_id,
                    door = trailer.door,
                    carrier = package.carrier.as_str(),
                    "Trailer opened"
                );
                trailer
            }
        };
        self.packages
            .insert_one(LoadedPackage {
                package_id: package.package_id.clone(),
                order_id: order_id.to_string(),
                carrier: package.carrier,
                tracking_number: package.tracking_number.clone(),
                carton: package.carton.clone(),
                weight_g: weight,
                length_mm: package.length_mm,
                width_mm: package.width_mm,
                height_mm: package.height_mm,
                trailer_id: trailer.trailer_id.clone(),
                status: PackageStatus::Loaded,
                loaded_at: now,
                departed_at: None,
                skus: package.items.iter().map(|i| i.sku).collect(),
                services: services
                    .map(|s| s.for_skus(&package.items.iter().map(|i| i.sku).collect::<Vec<_>>()))
                    .unwrap_or_default(),
            })
            .session(uow.session())
            .await?;
        if trailer.packages >= trailer.capacity {
            self.depart(uow, &trailer.trailer_id, DepartureReason::Full)
                .await?;
        }
        Ok(())
    }

    /// Send a trailer on its way. Returns `None` if it had already gone, else the orders that
    /// are now completely shipped.
    pub async fn depart(
        &self,
        uow: &mut UnitOfWork,
        trailer_id: &str,
        reason: DepartureReason,
    ) -> Result<Option<Vec<String>>, OutboxError> {
        let now = Utc::now();
        let now_bson = DateTime::from_millis(now.timestamp_millis());
        let Some(trailer) = self
            .trailers
            .find_one_and_update(
                doc! { "_id": trailer_id, "status": "loading" },
                doc! { "$set": {
                    "status": "departed",
                    "departed_at": now_bson,
                    "departure_reason": to_bson(&reason).map_err(bson_error)?,
                } },
            )
            .return_document(ReturnDocument::After)
            .session(uow.session())
            .await?
        else {
            return Ok(None);
        };
        self.packages
            .update_many(
                doc! { "trailer_id": trailer_id },
                doc! { "$set": { "status": "shipped", "departed_at": now_bson } },
            )
            .session(uow.session())
            .await?;
        let on_board: Vec<LoadedPackage> = self
            .packages
            .find(doc! { "trailer_id": trailer_id })
            .session(uow.session())
            .await?
            .stream(uow.session())
            .try_collect()
            .await?;
        let mut per_order: BTreeMap<String, u32> = BTreeMap::new();
        for p in &on_board {
            *per_order.entry(p.order_id.clone()).or_default() += 1;
        }
        self.publish_manifest(uow, &trailer, &on_board, &per_order, now)
            .await?;

        let mut shipped = Vec::new();
        for (order_id, count) in per_order {
            let Some(shipment) = self
                .shipments
                .find_one_and_update(
                    doc! { "_id": &order_id },
                    doc! { "$inc": { "packages_shipped": i64::from(count) } },
                )
                .return_document(ReturnDocument::After)
                .session(uow.session())
                .await?
            else {
                continue;
            };
            if shipment.packages_shipped < shipment.packages
                || shipment.status == ShipmentStatus::Shipped
            {
                continue;
            }
            self.shipments
                .update_one(
                    doc! { "_id": &order_id },
                    doc! { "$set": { "status": "shipped", "shipped_at": now_bson } },
                )
                .session(uow.session())
                .await?;
            let packages: Vec<LoadedPackage> = self
                .packages
                .find(doc! { "order_id": &order_id })
                .session(uow.session())
                .await?
                .stream(uow.session())
                .try_collect()
                .await?;
            let mut event = EventEnvelope::new(OrderShipped {
                order_id: order_id.clone(),
                packages: packages
                    .into_iter()
                    .map(|p| ShippedPackage {
                        package_id: p.package_id,
                        tracking_number: p.tracking_number,
                        carrier: p.carrier,
                        trailer_id: p.trailer_id,
                        departed_at: p
                            .departed_at
                            .map(|d| {
                                chrono::DateTime::from_timestamp_millis(d.timestamp_millis())
                                    .unwrap_or(now)
                            })
                            .unwrap_or(now),
                    })
                    .collect(),
                shipped_at: now,
            });
            event.correlation_id = shipment.correlation_id.clone();
            event.causation_id = Some(shipment.packed_event_id.clone());
            uow.publish(&event).await?;
            shipped.push(order_id);
        }
        tracing::info!(
            trailer_id,
            door = trailer.door,
            packages = trailer.packages,
            reason = ?reason,
            orders_shipped = shipped.len(),
            "Trailer departed"
        );
        Ok(Some(shipped))
    }

    /// The carrier's list of what's on the trailer, where each package goes, and what to do
    /// there.
    async fn publish_manifest(
        &self,
        uow: &mut UnitOfWork,
        trailer: &Trailer,
        on_board: &[LoadedPackage],
        orders: &BTreeMap<String, u32>,
        now: chrono::DateTime<Utc>,
    ) -> Result<(), OutboxError> {
        let ids: Vec<&String> = orders.keys().collect();
        let addresses: HashMap<String, OrderServices> = self
            .order_services
            .find(doc! { "_id": { "$in": ids } })
            .session(uow.session())
            .await?
            .stream(uow.session())
            .try_collect::<Vec<_>>()
            .await?
            .into_iter()
            .map(|o| (o.order_id.clone(), o))
            .collect();
        let event = EventEnvelope::new(TrailerDeparted {
            trailer_id: trailer.trailer_id.clone(),
            carrier: trailer.carrier,
            door: trailer.door.clone(),
            packages: on_board
                .iter()
                .map(|p| ManifestPackage {
                    package_id: p.package_id.clone(),
                    order_id: p.order_id.clone(),
                    tracking_number: p.tracking_number.clone(),
                    carton: p.carton.clone(),
                    length_mm: p.length_mm,
                    width_mm: p.width_mm,
                    height_mm: p.height_mm,
                    weight_g: u32::try_from(p.weight_g).unwrap_or(u32::MAX),
                    services: p.services.clone(),
                    address: addresses.get(&p.order_id).and_then(|o| o.address.clone()),
                })
                .collect(),
            departed_at: now,
        });
        uow.publish(&event).await?;
        Ok(())
    }

    /// Depart a trailer in its own transaction, retrying write conflicts.
    pub async fn depart_now(
        &self,
        trailer_id: &str,
        reason: DepartureReason,
    ) -> Result<Option<Vec<String>>, OutboxError> {
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;
            let result = async {
                let mut uow = self.outbox.begin().await?;
                let departed = self.depart(&mut uow, trailer_id, reason).await?;
                if departed.is_some() {
                    uow.commit().await?;
                } else {
                    uow.abort().await;
                }
                Ok::<_, OutboxError>(departed)
            }
            .await;
            match result {
                Err(e) if e.is_transient() && attempt < 5 => {
                    tokio::time::sleep(Duration::from_millis(25 * u64::from(attempt))).await
                }
                other => return other,
            }
        }
    }

    /// Send off every trailer whose departure time has come. Runs until shut down; safe to run
    /// in several replicas (a trailer departs once, whoever gets there first).
    pub async fn run_departures(&self, shutdown: &tokio_util::sync::CancellationToken) {
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_secs(2)) => {}
            }
            let due: Result<Vec<Trailer>, _> = async {
                self.trailers
                    .find(doc! { "status": "loading", "departs_at": { "$lte": DateTime::now() } })
                    .await?
                    .try_collect()
                    .await
            }
            .await;
            let due = match due {
                Ok(due) => due,
                Err(e) => {
                    tracing::warn!("Couldn't check departures: {e}");
                    continue;
                }
            };
            for trailer in due {
                if let Err(e) = self
                    .depart_now(&trailer.trailer_id, DepartureReason::Scheduled)
                    .await
                {
                    tracing::warn!(trailer_id = trailer.trailer_id, "Departure failed: {e}");
                }
            }
        }
    }
}
