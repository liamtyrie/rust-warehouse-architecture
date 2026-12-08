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
  name: string // "catalog-service" | "inbound-relay" | "stow-service" | "inventory-service" | "problem-solve-service" | "order-service"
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
  sku: number
  quantity: number
  bin_id: string
  stowed_at: string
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
}

// GET /api/services/inventory-service/stock?q=<sku prefix>&limit=50   (sorted by on_hand desc)
export interface SkuStock {
  sku: number
  on_hand: number
  reserved: number
  bins: number
  updated_at: string
}

// GET /api/services/inventory-service/movements/recent?limit=20
export interface Movement {
  movement_id: string
  sku: number
  bin_id: string
  delta: number
  reason: "stow" | "pick" | "adjustment"
  sku_on_hand_after: number
  occurred_at: string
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
  sku: number
  quantity: number
  /** Units of this scan sent to Problem Solve as damaged (0 for older data). */
  damaged: number
  received_by: number
  received_at: string
}

// GET /api/services/catalog-service/products?q=<name or sku>&limit=50
export interface ProductPage {
  total: number
  items: Product[]
}
export interface Product {
  sku: number
  version: number
  name: string
  dimensions: { length_mm: number; width_mm: number; height_mm: number }
  weight_g: number
  temperature: "ambient" | "chilled" | "frozen" | string
  hazmat_class: string | null
  fragile: boolean
}

// ── Problem Solve ──────────────────────────────────────────────────────────────────────────

export type ProblemReason = "damaged" | "no_space" | "no_compatible_location"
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
  sku: number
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

export type OrderStatus = "placed" | "backordered" | "allocated" | "picking" | "picked"

export interface OrderLine {
  sku: number
  quantity: number
  /** Product name at the time of ordering. */
  name: string
}

export interface BinAllocation {
  bin_id: string
  quantity: number
}

export interface AllocatedLine {
  sku: number
  quantity: number
  bins: BinAllocation[]
}

export interface Shortage {
  sku: number
  requested: number
  /** Units available to promise when the order was checked. */
  available: number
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
  lines: { sku: number; quantity: number }[]
  placed_at: string
}

// ── Picking ────────────────────────────────────────────────────────────────────────────────
// Service: "pick-service" (port 8097).

export type PickListStatus = "active" | "completed"
export type PickTaskStatus = "assigned" | "picked"

export interface PickTask {
  task_id: string
  order_id: string
  /** The tote on the picker's cart that this order's items go into. */
  tote_id: string
  sku: number
  bin_id: string
  quantity: number
  status: PickTaskStatus
  picked_at: string | null
  /** Position in the walk: tasks are already sorted by this. */
  sequence: number
}

export interface PickListOrder {
  order_id: string
  tote_id: string
  tasks: number
  tasks_picked: number
  units: number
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
  tasks_picked: number
  units_total: number
  units_picked: number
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
//   quantity must equal the task's quantity (short picks come later: 422 { error } otherwise)
//   → 200 PickResult | 404 unknown task/list | 409 already picked
export interface PickResult {
  task: PickTask
  /** True if this pick finished its order (the tote is complete). */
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
}

// GET /api/services/pick-service/picks/recent?limit=20   (most recent first)
export interface RecentPick {
  task_id: string
  pick_list_id: string
  picker_id: string
  order_id: string
  tote_id: string
  sku: number
  bin_id: string
  quantity: number
  picked_at: string
}
