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
  name: string // "catalog-service" | "inbound-relay" | "stow-service" | "inventory-service"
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
  producer: string // service name that publishes it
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
  last_hour_receipts: number
  last_hour_units: number
}

// GET /api/services/inbound-relay/receipts/recent?limit=20
export interface Receipt {
  receipt_id: string
  shipment_id: number
  sku: number
  quantity: number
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
