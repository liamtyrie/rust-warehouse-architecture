// Contract between the dashboard and warehouse-api. All times are RFC 3339 strings.
// Every path below is relative to /api on warehouse-api (dev: Vite proxies /api to http://localhost:8090).

// ── GET /api/overview ───────────────────────────────────────────────────────────────────────
export interface Overview {
  generated_at: string
  services: ServiceStatus[]
  /** The event flow, in order: catalog, inbound, stow, inventory topics. */
  topics: TopicStatus[]
}

export type ServiceState = "ready" | "not ready" | "starting" | "stopping" | "unreachable"

export interface ServiceStatus {
  name: string // "catalog-service" | "inbound-relay" | "stow-service" | "inventory-service" | "problem-solve-service" | "order-service" | "pick-service" | "icqa-service" | "pack-service" | "ship-service"
  status: ServiceState
  /** Dependency checks from the service's /readyz (empty when unreachable). */
  checks: Record<string, { ok: boolean; detail: string; age_ms: number | null }>
  /** null if the service has no outbox or couldn't be reached. */
  outbox: OutboxStats | null
}

export interface OutboxStats {
  pending: number
  processing: number
  failed: number
  sent_last_minute: number
  /** Age of the oldest unsent event; null when nothing is waiting. */
  oldest_pending_secs: number | null
}

export interface TopicStatus {
  name: string // e.g. "inbound.items-received"
  partitions: number
  /** Messages currently retained across all partitions. */
  messages: number
  /** Sum of end offsets: total ever written (until retention). */
  end_offset: number
  /** Service(s) that publish it; several are comma-separated ("inbound-relay, stow-service"). */
  producer: string
  consumers: ConsumerLag[]
  dead_letters: { topic: string; total: number; pending: number }
  /** null if the topic is missing on the broker. */
  error: string | null
}

export interface ConsumerLag {
  group: string
  lag: number
  partitions: { partition: number; committed: number | null; end: number; lag: number }[]
}

// ── Service pass-through: GET /api/services/{service}/{path} → that service's /api/{path} ──

// GET /api/services/stow-service/storage
export interface Storage {
  totals: Utilisation
  floors: { floor: string; totals: Utilisation; zones: ZoneUtilisation[] }[]
}
export interface Utilisation {
  bins: number
  occupied_bins: number
  used_volume_m3: number
  usable_volume_m3: number
  used_weight_kg: number
  max_weight_kg: number
}
export interface ZoneUtilisation extends Utilisation {
  zone: string
  location_types: string[]
}

// GET /api/services/stow-service/stowed/recent?limit=20
export interface StowedItem {
  stow_id: string
  receipt_id: string
  sku: string
  quantity: number
  bin_id: string
  stowed_at: string
  /** Who scanned it into the bin (null for older, automatic put-aways). */
  stower_id: string | null
  /** The tote it came out of (null for older data). */
  tote_id: string | null
}

// GET /api/services/inventory-service/stock/summary
export interface StockSummary {
  skus: number
  units: number
  bins_occupied: number
  movements_last_minute: number
  /** Units promised to allocated orders but not yet picked. */
  reserved_units: number
  backordered_orders: number
  /** Bin/SKU pairs held while a count is open (nothing new is allocated from them). */
  bins_on_hold: number
  /** Short-picked units with no stock anywhere to re-reserve. */
  replacements_waiting: number
}

// GET /api/services/inventory-service/stock?q=<sku prefix>&limit=50   (sorted by on_hand desc)
export interface SkuStock {
  sku: string
  on_hand: number
  reserved: number
  bins: number
  updated_at: string
}

// GET /api/services/inventory-service/movements/recent?limit=20
//   reason "adjustment": a count corrected the books (delta can be + or -).
export interface Movement {
  movement_id: string
  sku: string
  bin_id: string
  delta: number
  reason: "stow" | "pick" | "adjustment"
  sku_on_hand_after: number
  occurred_at: string
}

// GET /api/services/inventory-service/replacements?limit=50   (waiting ones, oldest first)
/** Short-picked units waiting for stock somewhere to re-reserve them for the order. */
export interface WaitingReplacement {
  replacement_id: string
  order_id: string
  sku: string
  quantity: number
  /** The bin the units were short in. */
  short_bin_id: string
  requested_at: string
}

// GET /api/services/inventory-service/bins/{bin_id}/stock
//   Never shown on the count station: counts are blind.
export interface BinStockRow {
  sku: string
  on_hand: number
  reserved: number
  /** > 0 while a count is open for this bin + SKU. */
  holds: number
}

// GET /api/services/inbound-relay/receipts/summary
export interface ReceiptSummary {
  receipts: number
  units: number
  /** Units found damaged at the dock and sent to Problem Solve. */
  damaged_units: number
  last_hour_receipts: number
  last_hour_units: number
}

// GET /api/services/inbound-relay/receipts/recent?limit=20
export interface Receipt {
  receipt_id: string
  shipment_id: number
  sku: string
  quantity: number
  /** Units of this scan sent to Problem Solve as damaged (0 for older data). */
  damaged: number
  received_by: number
  received_at: string
  /** The case it came out of and the tote its units went into (null for older data). */
  case_id: string | null
  tote_id: string | null
}

// GET /api/services/catalog-service/products?q=<name or sku>&limit=50
export interface ProductPage {
  total: number
  items: Product[]
}
export interface Product {
  sku: string
  version: number
  /** Full display name, e.g. "Apple iPhone 17 Pro 256GB Silver". */
  name: string
  brand: string | null
  model: string | null
  /** Storage, colour or size. */
  variant: string | null
  /** EAN-13 barcode. */
  ean: string | null
  dimensions: { length_mm: number; width_mm: number; height_mm: number }
  weight_g: number
  temperature: "ambient" | "chilled" | "frozen" | string
  hazmat_class: string | null
  /** e.g. "large_appliance" (only those can have delivery services booked); null if uncategorised. */
  category: string | null
  fragile: boolean
}

// ── Problem Solve ──────────────────────────────────────────────────────────────────────────

export type ProblemReason = "damaged" | "no_space" | "no_compatible_location" | "unknown_product"
export type ProblemSource = "receive" | "stow"
export type Resolution = "restow" | "return_to_vendor" | "liquidate" | "donate" | "dispose"

// GET /api/services/problem-solve-service/cases/summary
export interface ProblemSummary {
  open_cases: number
  open_units: number
  /** Open cases per reason (every reason present, 0 if none). */
  open_by_reason: Record<ProblemReason, number>
  /** Cases resolved in the last 24 h, per resolution (every resolution present). */
  resolved_last_24h: Record<Resolution, number>
  /** Age of the oldest open case; null when none are open. */
  oldest_open_secs: number | null
}

// GET /api/services/problem-solve-service/cases?status=open|resolved&limit=50
//   open: oldest first; resolved: most recently resolved first.
export interface ProblemCase {
  problem_id: string
  status: "open" | "resolved"
  source: ProblemSource
  reason: ProblemReason
  detail: string
  receipt_id: string
  sku: string
  quantity: number
  reported_at: string
  resolution: Resolution | null
  notes: string | null
  resolved_at: string | null
  /** On a case created by resolving part of another: the open case it was split from. */
  split_from: string | null
}

// POST /api/services/problem-solve-service/cases/{problem_id}/resolve
//   body: { resolution: Resolution, notes?: string }
//   200 → ProblemCase (now resolved); 409 {error} if it was already resolved; 404 if unknown.
export interface ResolveRequest {
  resolution: Resolution
  notes?: string
  /** Units this decision covers; all of the case's open units if omitted. */
  quantity?: number
}

// ── Orders and allocation ──────────────────────────────────────────────────────────────────

export type OrderStatus = "placed" | "backordered" | "allocated" | "picking" | "picked" | "packed" | "shipped"

export interface OrderLine {
  sku: string
  quantity: number
  /** Product name at the time of ordering. */
  name: string
  /** Delivery services booked for this line (large appliances only; usually empty). */
  services: DeliveryService[]
}

export interface BinAllocation {
  bin_id: string
  quantity: number
}

export interface AllocatedLine {
  sku: string
  quantity: number
  bins: BinAllocation[]
}

export interface Shortage {
  sku: string
  requested: number
  /** Units available to promise when the order was checked. */
  available: number
}

/** Units re-reserved elsewhere after a short pick. */
export interface OrderReplacement {
  replacement_id: string
  sku: string
  quantity: number
  /** "backordered" = no stock anywhere yet; "allocated" = re-reserved in `bins`. */
  status: "allocated" | "backordered"
  bins: BinAllocation[] | null
  updated_at: string
}

// GET /api/services/order-service/orders?status=<OrderStatus>&limit=50   (newest first; no status = all)
// GET /api/services/order-service/orders/{order_id}
export interface Order {
  order_id: string
  customer_id: string
  status: OrderStatus
  lines: OrderLine[]
  placed_at: string
  /** Set once allocated: which bins each line will be picked from. */
  allocation: AllocatedLine[] | null
  allocated_at: string | null
  /** Set while backordered: what was short. */
  shortages: Shortage[] | null
  /** Set once picking starts: who is picking it, and into which tote. */
  picker_id: string | null
  tote_id: string | null
  picked_at: string | null
  /** Every tote the order was picked into (usually 1; 2+ after a short pick). */
  totes: string[]
  /** Re-picks for short-picked units, oldest first; empty if no short picks.
   *  (An order with a short pick stays "picking" until it's done.) */
  replacements: OrderReplacement[]
  /** Labelled packages (empty until packed). */
  packages: OrderPackage[]
  packer_id: string | null
  packed_at: string | null
  /** Set once every package has left on a trailer. */
  shipped_at: string | null
  /** Where the order is going; null on orders placed before addresses existed. */
  delivery_address: Address | null
}

/** One of an order's labelled packages. */
export interface OrderPackage {
  package_id: string
  carton: CartonCode
  carrier: Carrier
  tracking_number: string
  weight_g: number
  /** Set once its trailer has left. */
  trailer_id: string | null
}

// GET /api/services/order-service/orders/summary
export interface OrderSummary {
  total: number
  by_status: Record<OrderStatus, number>
  placed_last_minute: number
  allocated_last_minute: number
  /** Age of the oldest order still waiting (placed or backordered); null if none. */
  oldest_waiting_secs: number | null
}

// GET /api/services/inventory-service/backorders?limit=50   (oldest first)
export interface Backorder {
  order_id: string
  lines: { sku: string; quantity: number }[]
  placed_at: string
}

// ── Picking ────────────────────────────────────────────────────────────────────────────────
// Service: "pick-service" (port 8097).

export type PickListStatus = "active" | "completed"
export type PickTaskStatus = "assigned" | "picked" | "short"

export interface PickTask {
  task_id: string
  order_id: string
  /** The tote on the picker's cart that this order's items go into. */
  tote_id: string
  sku: string
  bin_id: string
  /** Units the pick asked for. */
  quantity: number
  status: PickTaskStatus
  /** Units actually found and picked, on short picks only (0..quantity-1); null otherwise. */
  found: number | null
  /** Set when this task re-picks units that were short somewhere else. */
  replacement_id: string | null
  picked_at: string | null
  /** Position in the walk: tasks are already sorted by this. */
  sequence: number
}

export interface PickListOrder {
  order_id: string
  tote_id: string
  tasks: number
  /** Tasks closed on this list, picked or short. */
  tasks_picked: number
  units: number
  units_short: number
}

// GET  /api/services/pick-service/pick-lists?status=active|completed&limit=50
//      active: oldest first; completed: most recently completed first. Tasks NOT included (tasks: []).
// GET  /api/services/pick-service/pick-lists/{pick_list_id}      (tasks included, in walk order)
export interface PickList {
  pick_list_id: string
  picker_id: string
  status: PickListStatus
  orders: PickListOrder[]
  tasks_total: number
  /** Closed tasks, picked or short. */
  tasks_picked: number
  tasks_short: number
  units_total: number
  /** Units actually in totes. */
  units_picked: number
  units_short: number
  created_at: string
  completed_at: string | null
  tasks: PickTask[]
}

// POST /api/services/pick-service/pick-lists        body: { picker_id: string, max_orders?: number }
//   → 201 PickList (new, tasks included) | 200 PickList (the picker's existing active list, resumed)
//   → 204 no content: nothing waiting to be picked
//   → 400 { error } (missing picker_id)
//
// POST /api/services/pick-service/pick-lists/{pick_list_id}/picks   body: { task_id: string, quantity: number }
//   quantity == task quantity → normal pick; quantity < task quantity → SHORT pick (0 = bin empty).
//   quantity > task quantity → 422 { error }
//   → 200 PickResult | 404 unknown task/list | 409 already picked/short
export interface PickResult {
  task: PickTask
  /** True if this was a short pick. */
  short: boolean
  /** True if the order is now completely picked (all totes). */
  order_complete: boolean
  /** True if this pick finished the whole list. */
  list_complete: boolean
}

// GET /api/services/pick-service/picking/summary
export interface PickingSummary {
  /** Allocated orders not yet on a pick list. */
  waiting_orders: number
  waiting_units: number
  active_lists: number
  /** Distinct pickers with an active list. */
  active_pickers: number
  units_picked_last_minute: number
  orders_picked_last_minute: number
  /** Age of the oldest order waiting for a pick list; null if none. */
  oldest_waiting_secs: number | null
  /** Orders with a short pick whose replacement isn't allocated yet. */
  short_orders: number
  /** Of those, how many have no stock anywhere (replacement backordered). */
  awaiting_stock: number
  shorts_last_hour: number
  units_short_last_hour: number
}

// GET /api/services/pick-service/picks/recent?limit=20   (most recent first)
export interface RecentPick {
  task_id: string
  pick_list_id: string
  picker_id: string
  order_id: string
  tote_id: string
  sku: string
  bin_id: string
  quantity: number
  status: "picked" | "short"
  /** Units found, on short picks only. */
  found: number | null
  picked_at: string
}

// ── ICQA (inventory counts) ────────────────────────────────────────────────────────────────
// Service: "icqa-service" (port 8098). A short pick opens a count for that bin + SKU; inventory
// holds the bin until a counter counts it BLIND (the count station never shows the expected
// quantity), then corrects its books to the count and releases the hold.

export type CountStatus = "open" | "assigned" | "completed"

export interface CountTask {
  count_id: string
  sku: string
  bin_id: string
  /** Why the count was raised. Only "short_pick" today. */
  reason: "short_pick"
  status: CountStatus
  /** Short picks this count covers (a second short in the same bin joins the open count). */
  shorts: number
  units_short: number
  created_at: string
  counter_id: string | null
  assigned_at: string | null
  /** What the counter found. */
  counted: number | null
  counted_at: string | null
  /** Filled in a moment after the count, once inventory has applied it. */
  books_before: number | null
  /** counted - books_before: negative = units lost, positive = units found. */
  variance: number | null
  adjusted_at: string | null
}

// GET  /api/services/icqa-service/counts?status=open|assigned|completed&limit=50
//      open/assigned: oldest first; completed: most recently counted first.
//      No status → open and assigned together, oldest first.
// GET  /api/services/icqa-service/counts/{count_id}   → CountTask | 404
//
// POST /api/services/icqa-service/counts/claim   body: { counter_id: string }
//      → 201 CountTask (new) | 200 CountTask (counter's assigned one, resumed) | 204 nothing open
//      → 400 { error }
//
// POST /api/services/icqa-service/counts/{count_id}/submit   body: { counter_id: string, counted: number }
//      counted: integer 0..100000
//      → 200 CountTask (completed; books_before/variance null until inventory applies it)
//      → 400 | 404 | 409 { error } already counted

// GET /api/services/icqa-service/icqa/summary
export interface IcqaSummary {
  open: number
  assigned: number
  completed_last_hour: number
  /** Completed counts in the last hour that found a difference. */
  variances_last_hour: number
  units_adjusted_down_last_hour: number
  units_adjusted_up_last_hour: number
  /** Share of last hour's applied counts with no variance (0..1); null if none. */
  accuracy_last_hour: number | null
  oldest_open_secs: number | null
}

// ── Packing and shipping ───────────────────────────────────────────────────────────────────
// Once an order is fully picked (all its totes) it queues for pack. A packer claims it, brings
// and scans every tote, packs the items into the recommended cartons ("cartonization": smallest
// box that fits; items too big for any box ship in their own container, "SIOC"), and presses
// "Packed", which prints a label per package. Packages are then loaded onto their carrier's
// trailer at its dock door; a trailer departs when full, on schedule, or on "Dispatch now". An
// order is "shipped" once every one of its packages has left.

/** amazon: Amazon Logistics, Amazon's own delivery network (every boxed package and any single item
 *  one driver can carry; tracking "TBA" + 12 digits) · two_person: a specialist large-item partner
 *  whose two-person crews deliver items over 23 kg or longer than 1 m to the room of choice, and can
 *  install the appliance and take the old one away (tracking "TP" + 10 digits). */
export type Carrier = "amazon" | "two_person"

/** Extras a two-person crew can do for a large appliance: install it, and take the old one away for recycling. */
export type DeliveryService = "installation" | "recycling"

/** ENV 350×250×50 · A 250×200×100 · B 350×250×150 · C 450×350×250 · D 600×400×400 · E 700×500×500
 *  · SIOC ships in its own container (the item's own size). */
export type CartonCode = "ENV" | "A" | "B" | "C" | "D" | "E" | "SIOC"

// Service: "pack-service" (port 8099).

export type PackJobStatus = "waiting" | "packing" | "packed"

export interface ToteItem {
  sku: string
  /** Product name ("" if unknown). */
  name: string
  quantity: number
  /** Which tote it's in. */
  tote_id: string
}

export interface PackedItem {
  sku: string
  name: string
  quantity: number
}

/** A recommended package (before packing) or a labelled one (after). */
export interface Package {
  /** null in a recommendation; set once packed. */
  package_id: string | null
  carton: CartonCode
  /** Inner size of the carton (for SIOC, the item's own size), mm. */
  length_mm: number
  width_mm: number
  height_mm: number
  /** Items plus the carton. */
  weight_g: number
  items: PackedItem[]
  /** Contains fragile items: add padding. */
  fragile: boolean
  /** Contains dangerous goods: apply the hazmat label. */
  hazmat: boolean
  carrier: Carrier
  /** null in a recommendation; set once packed (the label). */
  tracking_number: string | null
}

export interface PackJob {
  order_id: string
  status: PackJobStatus
  totes: string[]
  items: ToteItem[]
  units: number
  picked_at: string
  packer_id: string | null
  claimed_at: string | null
  packed_at: string | null
  /** Recommendation while waiting/packing; the actual labelled packages once packed.
   *  Empty in list responses. */
  packages: Package[]
}

// GET  /api/services/pack-service/pack-jobs?status=waiting|packing|packed&limit=50
//      waiting/packing oldest first; packed most recently packed first. `packages` is [] here.
// GET  /api/services/pack-service/pack-jobs/{order_id}            → PackJob (with packages) | 404
// POST /api/services/pack-service/pack-jobs/claim  body: { packer_id: string }
//      → 201 PackJob (new) | 200 PackJob (packer's current one, resumed) | 204 nothing to pack | 400
// POST /api/services/pack-service/pack-jobs/{order_id}/pack  body: { packer_id: string }
//      → 200 PackJob (status "packed", packages with package_id + tracking_number)
//      → 404 | 409 { error } already packed | 422 { error } (can't plan cartons, e.g. product unknown)

// GET /api/services/pack-service/packing/summary
export interface PackingSummary {
  waiting_orders: number
  waiting_units: number
  /** Orders claimed by a packer. */
  packing: number
  active_packers: number
  orders_packed_last_minute: number
  packages_last_minute: number
  oldest_waiting_secs: number | null
  /** Packages packed in the last hour by carton code. */
  cartons_last_hour: Partial<Record<CartonCode, number>>
}

// GET /api/services/pack-service/packages/recent?limit=20  (most recent first)
export interface RecentPackage extends Package {
  order_id: string
  packer_id: string
  packed_at: string
}

// Service: "ship-service" (port 8100).

export type TrailerStatus = "loading" | "departed"
export type DepartureReason = "full" | "scheduled" | "dispatched"

export interface Trailer {
  trailer_id: string
  carrier: Carrier
  /** e.g. "DOOR-01" */
  door: string
  status: TrailerStatus
  packages: number
  /** Packages; it departs when full. */
  capacity: number
  weight_g: number
  opened_at: string
  /** When it's scheduled to leave if it doesn't fill up first (loading only). */
  departs_at: string | null
  departed_at: string | null
  /** Why it left; null while loading. */
  departure_reason: DepartureReason | null
  /** Packages on this trailer with installation booked. */
  installations: number
  /** Packages on this trailer with recycling (old appliance collection) booked. */
  recycling: number
}

// GET /api/services/ship-service/doors
//   One per carrier, in door order (DOOR-01 amazon, DOOR-02 two_person), each with the trailer
//   currently loading (null if none yet: a trailer is opened when the first package for that
//   carrier arrives).
export interface Door {
  door: string
  carrier: Carrier
  trailer: Trailer | null
}

// GET  /api/services/ship-service/trailers?status=loading|departed&limit=50
//      loading: oldest first; departed: most recently departed first
// GET  /api/services/ship-service/trailers/{trailer_id}   → TrailerDetail | 404
export interface TrailerPackage {
  package_id: string
  order_id: string
  tracking_number: string
  carton: CartonCode
  weight_g: number
  loaded_at: string
  /** Delivery services booked for this package. */
  services: DeliveryService[]
}

export interface TrailerDetail extends Trailer {
  /** Most recently loaded first (max 500). */
  package_list: TrailerPackage[]
}

// POST /api/services/ship-service/trailers/{trailer_id}/depart   (body: {})
//      → 200 Trailer (departed, reason "dispatched") | 404 | 409 { error } already departed or empty

// GET /api/services/ship-service/shipping/summary
export interface ShippingSummary {
  /** On trailers still at the doors. */
  packages_loading: number
  trailers_loading: number
  /** Packed orders with some packages not yet departed. */
  orders_waiting_for_trailers: number
  orders_shipped_last_hour: number
  packages_shipped_last_hour: number
  departures_last_hour: number
  installations_shipped_last_hour: number
  recycling_shipped_last_hour: number
  /** Trailer settings, for display: packages per Amazon Logistics trailer… */
  trailer_capacity: number
  /** …and large items per two-person partner trailer. */
  two_person_capacity: number
  departure_interval_secs: number
  /** Local times ("HH:MM") the trunk to the partner's hub leaves; a partner trailer waits for the next one. */
  two_person_departs: string[]
}

// ── inbound-relay: the receiving dock ──────────────────────────────────────────────────────
// Trucks arrive with a manifest of cases (cartons of one product each). A truck backs onto a
// free inbound door (IN-01..IN-04) or waits in the yard. Unloaders pull cases onto the dock;
// when the last case is off, the truck leaves and the next one in the yard takes its door.
// Receivers take the case that has waited longest on the dock, scan its units into a tote,
// set aside damaged units (to Problem Solve) and confirm: that publishes ItemsReceived and the
// tote goes to stow.

export type TruckStatus = "yard" | "unloading" | "departed"

export interface Truck {
  /** e.g. "TRK-1A2B3C4D" */
  truck_id: string
  shipment_id: number
  status: TruckStatus
  /** e.g. "IN-02" while unloading (and kept after departing); null in the yard. */
  door: string | null
  cases: number
  units: number
  cases_unloaded: number
  cases_received: number
  arrived_at: string
  docked_at: string | null
  departed_at: string | null
}

// GET  /api/services/inbound-relay/trucks?status=yard|unloading|departed&limit=50
//      yard/unloading oldest first; departed most recently departed first. Default unloading.
// GET  /api/services/inbound-relay/trucks/{truck_id}  → Truck | 404
// POST /api/services/inbound-relay/trucks  body { truck_id?, shipment_id, cases: { sku, quantity }[] }
// POST /api/services/inbound-relay/trucks/{truck_id}/unload  body { associate_id }
//      → 200 Case (now on_dock) | 204 truck already empty | 404 | 409 { error }

// GET /api/services/inbound-relay/dock/doors   one row per door, in order
export interface InboundDoor {
  /** e.g. "IN-01" */
  door: string
  truck: Truck | null
}

export type CaseStatus = "on_truck" | "on_dock" | "receiving" | "received"

/** A case (carton of one product). No product names: look them up from catalog-service. */
export interface InboundCase {
  /** e.g. "CASE-1A2B3C4D" */
  case_id: string
  truck_id: string
  shipment_id: number
  sku: string
  /** Units in the case. */
  quantity: number
  status: CaseStatus
  /** Unloader id, e.g. "UL-01". */
  unloaded_by: string | null
  unloaded_at: string | null
  /** The receiver's badge number. */
  receiver_id: number | null
  claimed_at: string | null
  received_at: string | null
  /** The tote the units went into. */
  tote_id: string | null
  receipt_id: string | null
  damaged: number
}

// GET  /api/services/inbound-relay/cases?status=on_dock|receiving|received|on_truck&truck_id=&limit=50
//      on_dock/receiving oldest-unloaded first; received most recent first; on_truck in unload order.
// GET  /api/services/inbound-relay/cases/{case_id}  → InboundCase | 404
// POST /api/services/inbound-relay/cases/claim  body { receiver_id: number }
//      → 201 (new, receiving) | 200 (receiver's current one, resumed) | 204 dock empty
// POST /api/services/inbound-relay/cases/{case_id}/receive  body { receiver_id, tote_id, damaged? }
//      → 200 InboundCase (received) | 404 | 409 { error } | 422 { error } (damaged > quantity) | 400

// GET /api/services/inbound-relay/dock/summary
export interface DockSummary {
  doors: number
  trucks_unloading: number
  trucks_in_yard: number
  trucks_departed_last_hour: number
  cases_on_trucks: number
  cases_on_dock: number
  cases_receiving: number
  active_receivers: number
  cases_received_last_hour: number
  units_received_last_hour: number
  oldest_on_dock_secs: number | null
}

// ── stow-service: stow stations ────────────────────────────────────────────────────────────
// A stower takes the tote that has waited longest. Stow suggests a bin for the next item (it
// reserves the space); the stower scans the bin then the item, and only then is the put-away
// recorded and ItemStowed published. Units no bin can take are listed as problems on the tote.

export type ToteStatus = "waiting" | "stowing" | "done"
/** restow: units Problem Solve sent back (tote id "PS-…"). */
export type ToteSource = "receive" | "restow"

export interface StowToteItem {
  sku: string
  name: string
  receipt_id: string
  /** Units put in the tote. */
  received: number
  /** Still in the tote. */
  remaining: number
  stowed: number
  to_problem_solve: number
}

export interface BinLocation {
  floor: string
  zone: string
  aisle: string
  bay: string
  shelf: string
  location_type: string
}

export interface StowSuggestion {
  sku: string
  name: string
  /** The bin to scan. */
  bin_id: string
  /** Units to put there. */
  quantity: number
  /** Where the bin is (null only if the bin vanished). */
  location: BinLocation | null
}

export interface StowProblem {
  problem_id: string
  sku: string
  name: string
  quantity: number
  reason: ProblemReason
  detail: string
}

export interface StowTote {
  /** One trip of a physical tote through stow (use this in URLs). */
  trip_id: string
  /** The tote's barcode. */
  tote_id: string
  status: ToteStatus
  source: ToteSource
  stower_id: string | null
  units: number
  remaining: number
  stowed: number
  to_problem_solve: number
  items: StowToteItem[]
  /** Set while stowing; null once done. */
  suggestion: StowSuggestion | null
  /** Units the stower must take to Problem Solve. */
  problems: StowProblem[]
  created_at: string
  claimed_at: string | null
  completed_at: string | null
}

// GET  /api/services/stow-service/stow-totes?status=waiting|stowing|done&limit=50
//      waiting/stowing oldest first; done most recently finished first. Default waiting.
// GET  /api/services/stow-service/stow-totes/{trip_id}  → StowTote | 404
// POST /api/services/stow-service/stow-totes/claim  body { stower_id }
//      → 201 (new) | 200 (stower's current tote, resumed) | 204 nothing to stow | 503 { error } (retry)
//      May come back already "done" if nothing could be placed: then only `problems` matter.
// POST /api/services/stow-service/stow-totes/{trip_id}/stow  body { stower_id, bin_id, sku }
//      → 200 StowTote (next suggestion, or "done") | 404 | 409 { error } | 503

// GET /api/services/stow-service/stowing/summary
export interface StowingSummary {
  totes_waiting: number
  units_waiting: number
  totes_stowing: number
  active_stowers: number
  units_stowed_last_minute: number
  units_stowed_last_hour: number
  totes_done_last_hour: number
  units_to_problem_solve_last_hour: number
  oldest_waiting_secs: number | null
}

// ── Two-person delivery (delivery-service) ─────────────────────────────────────────────────
// Two-person trailers go by linehaul to the partner's hub in Teesside. Each morning the hub plans
// one route per van (8 vans, one per North East area), filled by postcode district, oldest parcels
// first, while they fit by volume, weight and stop count. Amazon plans the stop order. Crews
// report each stop delivered or failed; a failed parcel goes back to the hub, and after 3 failed
// attempts it goes to exception.
//
// Service: "delivery-service". Errors are { error }: 404 not found, 409 conflict, 422 invalid.

export interface Address {
  name: string
  line1: string
  town: string
  postcode: string
}

export type ParcelStatus = "in_transit" | "at_depot" | "planned" | "out_for_delivery" | "delivered" | "exception"
export type RouteStatus = "planned" | "out" | "complete"
export type StopStatus = "pending" | "delivered" | "failed"
export type LinehaulStatus = "in_transit" | "arrived"
export type HeldReason = "van_busy" | "van_full" | "too_big" | "unknown_area"

// GET /api/services/delivery-service/depot/summary
export interface DepotSummary {
  depot: string
  /** Local "HH:MM": when the hub plans the next day's routes, and the first drop of the day. */
  plan_at: string
  first_drop: string
  /** The next scheduled plan (ISO). */
  next_plan_at: string | null
  /** The most recent day planned. */
  last_plan: {
    delivery_date: string
    planned_at: string | null
    routes: number
    stops: number
    held: number
  } | null
  parcels: Record<ParcelStatus, number>
  /** Parcels that didn't make a route (at the hub or on their way). */
  held: number
  linehaul_in_transit: number
  routes_planned: number
  routes_out: number
  routes_completed_last_24h: number
  delivered_last_24h: number
  failed_last_24h: number
  installed_last_24h: number
  recycled_last_24h: number
}

export interface RouteStop {
  /** 1..N, the order Amazon planned. */
  seq: number
  address: Address
  /** The area the address is in: another van's when this van took its overflow. */
  area: string | null
  lat: number
  lon: number
  orders: string[]
  packages: string[]
  tracking_numbers: string[]
  services: DeliveryService[]
  leg_km: number
  drive_mins: number
  service_mins: number
  /** When the plan has the crew arriving, and the window the customer was given (ISO). */
  eta: string | null
  window_start: string | null
  window_end: string | null
  status: StopStatus
  completed_at: string | null
  installed: boolean
  recycled: boolean
  /** Why it failed. */
  reason: string | null
}

// GET /api/services/delivery-service/routes?status=&van=&date=YYYY-MM-DD&limit=   (newest first)
// GET /api/services/delivery-service/routes/{route_id}
export interface RouteRow {
  route_id: string
  van: string
  area: string
  /** The day it's for, "YYYY-MM-DD" (a van has one route a day). */
  delivery_date: string
  /** When the crew leaves the hub to reach stop 1 at the first drop (ISO). */
  depart_at: string | null
  status: RouteStatus
  crew: string | null
  stops_total: number
  stops_done: number
  delivered: number
  failed: number
  /** Seq of the next pending stop; null when none are left. */
  next_stop: number | null
  installations: number
  recycling: number
  distance_km: number
  /** Last stop back to the hub (included in distance_km). */
  return_km: number
  planned_mins: number
  volume_m3: number
  weight_kg: number
  planned_at: string
  started_at: string | null
  completed_at: string | null
  stops: RouteStop[]
}

// GET /api/services/delivery-service/vans
export interface VanFleet {
  usable_m3: number
  max_weight_kg: number
  max_stops: number
  vans: Van[]
}
export interface Van {
  van: string
  area: string
  districts: { code: string; town: string }[]
  /** Parcels at the hub for this area, not on a route. */
  waiting: number
  /** The earliest route not yet complete (today's, or tomorrow's once today's is done), else the last one. */
  route: RouteRow | null
}

// GET /api/services/delivery-service/linehaul?status=&limit=
export interface Linehaul {
  trailer_id: string
  door: string
  packages: number
  status: LinehaulStatus
  departed_at: string
  arrived_at: string | null
  exceptions: number
}

// GET /api/services/delivery-service/parcels?status=&van=&held=true&q=&limit=
export interface Parcel {
  package_id: string
  order_id: string
  tracking_number: string
  trailer_id: string
  carton: CartonCode
  length_mm: number
  width_mm: number
  height_mm: number
  weight_g: number
  services: DeliveryService[]
  address: Address | null
  van: string | null
  area: string | null
  status: ParcelStatus
  attempts: number
  route_id: string | null
  stop: number | null
  waiting_since: string | null
  /** Unloaded at the hub (a parcel on tonight's trunk can be planned before it arrives). */
  at_hub: boolean
  delivery_date: string | null
  window_start: string | null
  window_end: string | null
  delivered_at: string | null
  installed: boolean
  recycled: boolean
  note: string | null
  updated_at: string
}

// POST /api/services/delivery-service/routes/plan?date=YYYY-MM-DD  body {}
//   Plans that day (default tomorrow; today before the first drop). Routes for the day that
//   haven't left are planned again with everything else. The hub also does this itself at plan_at.
export interface PlanResult {
  delivery_date: string
  routes: RouteRow[]
  held: { package_id: string; reason: HeldReason }[]
}

// POST /api/services/delivery-service/routes/{route_id}/stops/{seq}/complete
//   Only the next pending stop (409 otherwise). installed/recycled only if the stop ordered them.
export interface CompleteStop {
  outcome: "delivered" | "failed"
  installed?: boolean
  recycled?: boolean
  reason?: string
}

// GET /api/services/delivery-service/tracking/{tracking number | order id | package id}  (404 if nothing)
export interface Tracking {
  query: string
  parcels: TrackedParcel[]
}
export interface TrackedParcel {
  package_id: string
  tracking_number: string
  order_id: string
  status: ParcelStatus
  services: DeliveryService[]
  town: string | null
  postcode: string | null
  van: string | null
  area: string | null
  attempts: number
  route_id: string | null
  route_status: RouteStatus | null
  stop: number | null
  stops_total: number | null
  /** The stop the crew is on (route out only). */
  now_serving: number | null
  /** Pending stops before this one (planned or out for delivery). */
  stops_ahead: number | null
  /** At the plan's pace, from where the crew is now (route out only). */
  minutes_away: number | null
  /** The day it's booked for, the customer's window and the planned arrival (ISO). */
  delivery_date: string | null
  window_start: string | null
  window_end: string | null
  planned_eta: string | null
  delivered_at: string | null
  installed: boolean
  recycled: boolean
  note: string | null
  history: { at: string; status: ParcelStatus; note: string | null }[]
}
