# Warehouse Architecture.

### Exploring how a large warehouse (eg Amazon) processes its products

The purpose of this project is to create an advanced event-driven architecture in Rust. Utilising the Transactional Outbox Pattern using the following technologies:

- Rust
- Apache Kafka
- MongoDB
- React

The project will consist of many services, running independently from each other, to create a fully decoupled system.

### Inbound Service

<img alt="inbound_service" width="640px" src="docs/images/inbound-service.png" />
When products are delivered to the warehouse, these are scanned, which writes them to the database.

This then processes the incoming stock, writes to the outbox table and the inbound table.

Using Mongo Change Streams, we can wait for entries in the Outbox table, which will then create a message to send to the Inbound Shipments Outbox Service.

The inbound shipments outbox service will then send an event in the fulfillment request topic, stating a product is waiting to be checked and fulfilled.

Currently, this runs from a CSV instead of someone calling an API with a new product scan. This will eventually be implemented as a front-end app, where users can scan a QR code that contains all of the info of the product that has been delivered.

### How the outbox works

Every service follows the same shape, provided by the `common-outbox` crate:

1. **Write.** Business state and the events describing it are written in **one MongoDB transaction** (`Outbox::begin` → writes → `UnitOfWork::publish` → `commit`). Either both are stored or neither is.
2. **Relay.** An `OutboxRelay` publishes committed events to Kafka. A change stream wakes it immediately, and it polls every 5 s as a fallback. Each record is claimed with a 30 s lease, so a relay that crashes mid-publish never strands an event. Failed publishes back off exponentially and are marked `failed` after 10 attempts.
3. **Consume.** Consumers handle each event inside a transaction that also records its `event_id` (`Outbox::begin_for_event`), so redelivered events are skipped. Offsets are committed only after success. Messages that keep failing go to `<topic>.dlq`.

Delivery is at-least-once end to end, and processing is effectively-once because consumers deduplicate.

### Repository layout

```
crates/                    shared libraries
  common-events/           event contract: EventEnvelope, DomainEvent, payloads, topic specs
  common-outbox/           transactional outbox, inbox de-duplication, relay
  common-kafka/            producer, consumer (retry, manual commit, dead-letter), topic admin, errors
  common-layout/           site configuration: expands config/warehouse.toml into bins and validates it
  common-runtime/          process plumbing: logging, SIGTERM shutdown, health endpoints
services/                  long-running processes
  catalog-service/         product master data → ProductDetailsChanged
  inbound-relay/           publishes the inbound outbox (ItemsReceived) to Kafka
  stow-service/            ItemsReceived → random stow into a bin that fits → ItemStowed
  inventory-service/       stock movements → balances + append-only ledger → StockLevelChanged
  problem-solve-service/   cases for damaged or unplaceable stock; a person decides what happens
  order-service/           customer orders over HTTP → OrderPlaced; tracks allocation and picking
  pick-service/            allocated orders → pick lists in walking order → ItemPicked, OrderPicked, PickShorted
  icqa-service/            short picks → blind bin counts → BinCounted (inventory corrects its books)
  pack-service/            picked totes → cartons chosen from product sizes → labels → OrderPacked
  ship-service/            packages onto carriers' trailers at the dock doors → departures → OrderShipped
  warehouse-api/           read-only backend for the dashboard; also serves it
tools/
  dock-simulator/          simulates associates scanning deliveries → receipts + ItemsReceived
  order-simulator/         places customer orders over HTTP, like a website's checkout
  pick-simulator/          pickers claiming and walking pick lists (with some short picks), and ICQA counters
  pack-simulator/          packers at pack stations
  warehouse-ops/           CLI: topic status and creation, dead-letter inspection, replay and skip
config/warehouse.toml      the site layout (one file per warehouse)
seed/                      products.csv (catalog feed), inbound-stock.csv (delivery manifest)
deploy/compose/            local MongoDB replica set, Kafka, Schema Registry, Kafka UI, Zipkin
deploy/kind/               local Kubernetes: kind cluster, Kafka (Strimzi), MongoDB (operator), KEDA, up.sh
deploy/helm/warehouse/     Helm chart for the services, setup Jobs and simulators
Dockerfile                 one image containing every service and tool
client/                    dashboard (Vue 3, Vite, shadcn-vue)
docs/                      diagrams
```

| Topic | Producer | Consumers |
|---|---|---|
| `catalog.product-details-changed` | catalog | stow, orders, packing (local product copies) |
| `inbound.items-received` | dock-simulator (via inbound-relay) | stow |
| `stow.item-stowed` | stow | inventory |
| `inventory.stock-level-changed` | inventory | (none yet) |
| `problem-solve.reported` | dock-simulator (via inbound-relay), stow | problem solve |
| `problem-solve.resolved` | problem solve | stow (restows) |
| `orders.order-placed` | orders | inventory (allocation) |
| `inventory.order-allocations` | inventory | orders, picking |
| `picking.item-picked` | picking | inventory (stock out, reservation released), stow (bin space freed) |
| `picking.order-progress` | picking | orders, packing (picked orders join the pack queue) |
| `picking.pick-exceptions` | picking | inventory (re-reserve short units), ICQA (raise a count) |
| `icqa.bin-counts` | ICQA | inventory (hold the bin, then correct the books) |
| `inventory.stock-adjustments` | inventory | stow (bin space corrected), ICQA (record the variance) |
| `packing.order-packed` | packing | shipping (load trailers), orders |
| `shipping.order-shipped` | shipping | orders |

Each service owns its database (`warehouse_catalog`, `warehouse_inbound`, `warehouse_stow`, `warehouse_inventory`, `warehouse_problem_solve`, `warehouse_orders`, `warehouse_picking`, `warehouse_icqa`, `warehouse_packing`, `warehouse_shipping`).

Services never call each other. When one needs another's data, it keeps its own copy built from events. For example, stow keeps a copy of the product catalog. Product events carry the full product and a version number, so the copy stays correct even when events are replayed or arrive out of order.

### Problem Solve

Some stock can't go straight from the dock to a bin. As in an Amazon building, it's taken to **Problem Solve**, where a person decides what happens to it:

- **Damaged on arrival.** When a carton is opened at receive, some units may be damaged. They're recorded on the receipt and reported to Problem Solve. The rest of the scan carries on to stow, all in the same transaction.
- **Nowhere to put it.** Stow puts away what fits and reports the rest: either the suitable bins are full (`no_space`), or no location in the layout could ever take the product (`no_compatible_location`). This also happens in one transaction, so a partly stowed delivery never loses units. Before Problem Solve existed, these deliveries were retried and then dead-lettered.

Each report opens a case in `problem-solve-service`. Cases are resolved from the dashboard's Problem Solve page, or with `POST /api/cases/{id}/resolve`:

| Resolution | What happens to the units |
|---|---|
| Restow | Back to stow (for example, space has been freed, or the item wasn't really damaged). If they still don't fit, they come back as a new case. |
| Return to vendor, Liquidate, Donate, Dispose | They leave the building. |

The dashboard also has a **scan station** (`/problem-solve/scan`), which works like an associate's screen in a Problem Solve area. Scan an item's barcode (its SKU) and it comes up with its product details and open cases. Then choose what happens to the units in hand. Scanning the same item again adds one to the count. A decision can cover only some of a case's units (`"quantity"` in the resolve request). Those units are split off into a resolved case of their own and the rest stay open.

A case can only be resolved once; a second attempt gets `409`. Every unit received is accounted for:

```
received = stowed + open in Problem Solve + resolved out of the building (anything but restow)
```

### Orders and allocation

Outbound starts when a customer places an order. `order-service` accepts it over HTTP (`POST /api/orders`, what a website's checkout would call), checks its SKUs against its own copy of the catalog, and writes the order and `OrderPlaced` in one transaction. The client may supply the `order_id`, so a retried checkout returns the existing order (`200`) instead of creating a second one (`201`).

Inventory then **allocates** it: it reserves the stock in specific bins (most available first, so the order is picked from as few places as possible), which is what picking will work from next. Allocation is all-or-nothing per order:

- **Everything is available:** `OrderAllocated`, listing the bins for each line. `reserved` goes up on those bins and SKUs, and `on_hand - reserved` is what's still available to promise.
- **Anything is short:** `OrderBackordered`, with what was short. Nothing is reserved. Inventory keeps the request, and whenever a SKU is stowed it retries backorders containing that SKU, oldest first, in the same transaction as the stow.

Both answers go on one topic, keyed by order id, so the order service sees them in order. Reservations never promise the same unit twice: two allocations (or an allocation and a stow) for the same SKU write the same `sku_stock` document, so MongoDB rejects one transaction with a write conflict and it's retried against the new balance. Every reserved unit is accounted for:

```
reserved on each SKU = reserved across its bins = units in allocated orders
```

### Picking

`pick-service` turns each allocated order into pick tasks, one per bin, and pickers work them in **pick lists**. A picker asks for work (`POST /api/pick-lists` with their `picker_id`) and gets the oldest waiting orders, as whole orders, up to 8 at a time and about 30 bin visits. Each order goes in its own tote on the picker's cart. The tasks are sorted into one walk through the building: floor by floor, zone by zone, and aisle by aisle in an S shape, up one aisle and back down the next, so the picker never walks an aisle empty-handed. The walk is worked out from the site layout. A picker who already has a list in progress gets it back, so a restarted handheld carries on where it left off.

Confirming a pick (`POST /api/pick-lists/{id}/picks`) publishes `ItemPicked`, and an order's last pick also publishes `OrderPicked`; the tote is then ready for pack. Then:

- **Inventory** lowers `on_hand` and `reserved` together and writes a `pick` ledger entry.
- **Stow** gives the bin back its volume and weight (and its bay's weight). Bins now count units per SKU, so when a SKU's last unit leaves a bin, the SKU leaves the bin's list too, freeing single-SKU locations such as pallets.
- **Orders** move to `picking` when they're put on a pick list, then to `picked`.

Allocation and picking events arrive on different topics, so the order service can see them out of order (for example, picked before allocated when it's catching up). Each event always records its details, and an order's status only ever moves forwards, so the result is the same in any order. Two pickers asking for work at the same moment conflict on the same orders; the loser retries after a short random wait and gets the next ones.

```
picked units = pick movements in inventory's ledger
reserved units = allocated units not yet picked
units of each SKU in each bin: stow = inventory
```

### Short picks and ICQA

Sometimes a picker reaches a bin and it doesn't hold what the books say. They confirm what they did find, from 0 up to one less than the pick asked for (the station's "Can't find all"). That's a **short pick**: the units found go in the tote as usual (`ItemPicked`), and `PickShorted` reports the rest as missing. Then:

- **Inventory** releases the missing units' reservation in that bin and reserves them again for the order, in other bins (`ReplacementAllocated`). If there's no stock to be had, the replacement waits (`ReplacementBackordered`). It's retried whenever stock of the SKU becomes available, ahead of new backorders, because its order is already partly picked.
- **Picking** turns the replacement into new tasks. Once the order's part of the current list is done, the order goes back in the queue and its remaining units are picked into a second tote. The order is only `picked` (and `OrderPicked` lists every tote) when nothing is outstanding.
- **ICQA** (inventory control and quality assurance) opens a count for the bin and SKU (`CountRequested`). Inventory puts the bin on hold, so nothing new is reserved there. Another short in the same place joins the open count. A counter claims it (`POST /api/counts/claim`), goes to the bin and counts **blind**: the count station never says how many to expect, so the count can't be biased. Submitting (`BinCounted`) makes inventory correct the bin's books to the count with an `adjustment` ledger entry, release the hold and retry anything waiting for the SKU. `StockAdjusted` then corrects stow's bin space, and ICQA records the variance (counted minus what the books said) and its accuracy.

The hold is a counter rather than a flag. A hold and its release travel on the same topic with the bin as key, so they're applied in order, and two counts of the same bin each hold it until they're done.

```
units picked (short picks included) = pick movements in inventory's ledger
adjustments in the ledger = the sum of count variances
units short = units re-reserved = units short across counts
bins on hold = open counts
an order short-picked and then completed: every ordered unit in a tote, in 2+ totes
```

The simulator models no real shelves: when a picker shorts, the missing units are taken to be lost, so a simulated counter finds the books less the units reported short.

### Packing and shipping

When an order's last unit is picked, `OrderPicked` lists what's in each of its totes, and `pack-service` queues the order. A packer claims the next order (`POST /api/pack-jobs/claim`), brings its totes to the bench and scans each one (the Pack station rejects a tote that isn't this order's). Pack recommends the cartons, using its own copy of the catalog:

- **Cartonization** is first-fit decreasing. Units go in largest first, each into the first package that can take it, moving that package up to a bigger carton if needed, or else into a new package in the smallest carton that fits. A carton fits when every unit fits inside it in some orientation, the units fill at most 80% of its volume, and the total stays under its weight limit (23 kg, a one-person lift). Cartons run from a padded envelope (never for fragile items) through boxes A to E. Anything too big or heavy for box E ships in its own container (SIOC), one per package.
- **Labels.** Each package gets a carrier: postal (envelopes and small boxes up to 2 kg, no hazmat), parcel, or freight (SIOC items over 23 kg or over 1 m long). It also gets a tracking number in that carrier's format. Packages with fragile items are marked for padding, and those with dangerous goods for a hazmat label.

`POST /api/pack-jobs/{order}/pack` stores the packages and publishes `OrderPacked` in one transaction. `ship-service` then loads each package onto the trailer at its carrier's door (one loading trailer per carrier, enforced by a unique index; the first package after a departure opens a new one). A trailer leaves when it's full (`TRAILER_CAPACITY`, default 150 packages), when it has been at the door for `TRAILER_DEPARTURE_SECS` (default 300), or when someone dispatches it from the Shipping page. When an order's last package leaves, `OrderShipped` goes out with every package's trailer, and the order is `shipped`. Every load onto a trailer updates that trailer's document, so concurrent loads conflict and are retried. Counts stay exact, and a trailer never goes over capacity.

```
units in totes = units in packages, per SKU, for every packed order
packages at the dock = packages labelled at pack, with the same tracking numbers
a trailer's package count = the packages on it ≤ its capacity
an order is shipped ⇔ all its packages have left
```

An order's lifecycle is now placed → (backordered) → allocated → picking → picked → packed → shipped.

Returns, and delivery tracking after the trailer leaves, aren't modelled yet.

### Kafka topics

Topics are declared in [`crates/common-events/src/topics.rs`](crates/common-events/src/topics.rs). The broker doesn't auto-create topics, so a mistyped topic name fails instead of silently creating a new topic. Each service's `setup` command creates the topics it uses.

| Topic | Partitions | Retention |
|---|---|---|
| `catalog.product-details-changed` | 3 | compacted: the latest version of each product is kept forever, so a new service can rebuild its copy from the start of the topic |
| `inbound.items-received`, `stow.item-stowed`, `inventory.stock-level-changed` | 6 | 7 days |
| `problem-solve.reported`, `problem-solve.resolved` | 3 | 7 days |
| `orders.order-placed`, `inventory.order-allocations` | 6 | 7 days |
| `picking.item-picked`, `picking.order-progress` | 6 | 7 days |
| `picking.pick-exceptions`, `icqa.bin-counts`, `inventory.stock-adjustments` | 3 | 7 days |
| `packing.order-packed`, `shipping.order-shipped` | 6 | 7 days |
| `<topic>.dlq` | 1 | 30 days |

With 6 partitions, up to 6 instances of a service can share the work, and 1, 2, 3 or 6 instances split it evenly. Partitions are never added automatically, because adding them changes which partition each key maps to and breaks per-key ordering. Each service uses a single Kafka producer, shared by its outbox relay and its consumers' dead-lettering.

```sh
cargo run -p warehouse-ops -- topics            # declared topics vs the broker (--apply creates missing ones)
cargo run -p warehouse-ops -- dlq list          # dead-letter topics: total / pending
cargo run -p warehouse-ops -- dlq show inbound.items-received
cargo run -p warehouse-ops -- dlq replay inbound.items-received [--up-to N] [--dry-run]
cargo run -p warehouse-ops -- dlq skip inbound.items-received [--up-to N]
```

When a message is dead-lettered, its original headers are kept and the failure details are added (where it came from, which consumer group, the error, and when). `replay` puts pending messages back on the topic they came from, and `skip` marks them as handled without replaying. The tool records how far it has got with its own consumer group (`warehouse-ops.dlq`), so nothing is replayed twice by accident. A replayed message that fails again comes back as a new pending message, marked with where it was replayed from.

### Running locally

```sh
docker compose -f deploy/compose/docker-compose.yml up -d

# One-off setup: indexes, topics, and syncing bins with the layout. Safe to re-run.
cargo run -p catalog-service -- setup
cargo run -p inbound-relay -- setup
cargo run -p stow-service -- setup        # re-run whenever config/warehouse.toml changes
cargo run -p inventory-service -- setup
cargo run -p problem-solve-service -- setup
cargo run -p order-service -- setup
cargo run -p pick-service -- setup
cargo run -p icqa-service -- setup
cargo run -p pack-service -- setup
cargo run -p ship-service -- setup
cargo run -p catalog-service -- import    # load seed/products.csv (or --csv <file>)

# Each in its own terminal (`run` is the default subcommand)
cargo run -p catalog-service
cargo run -p stow-service
cargo run -p inventory-service
cargo run -p inbound-relay
cargo run -p problem-solve-service
cargo run -p order-service
cargo run -p pick-service
cargo run -p icqa-service
cargo run -p pack-service
TRAILER_CAPACITY=25 TRAILER_DEPARTURE_SECS=60 cargo run -p ship-service   # small, frequent trailers

# Then simulate a shift at the dock (omit SCAN_DELAY_MS for realistic pacing;
# DAMAGE_RATE is the share of scans with damaged units, default 0.02)
SCAN_DELAY_MS=0 cargo run -p dock-simulator

# Place customer orders (ORDERS=0 keeps going until stopped)
ORDERS=500 RATE=20 cargo run -p order-simulator

# Send pickers out (they go home after IDLE_EXIT_SECS with nothing to pick).
# SHORT_RATE is the share of picks that come up short (default 0.03); COUNTERS ICQA
# counters (default 1) count the flagged bins and go home after the pickers.
PICKERS=6 PICK_SECS=0.2 SHORT_RATE=0.05 COUNTERS=2 cargo run -p pick-simulator

# Pack what's been picked (ship-service loads and dispatches trailers by itself)
PACKERS=3 PACK_SECS=0.5 cargo run -p pack-simulator

# Watch a topic
cargo run -p common-kafka --example print_topic -- stow.item-stowed
```

### Dashboard

```sh
cargo run -p warehouse-api              # http://localhost:8090 (API)
cd client && bun install && bun run dev # http://localhost:5173 (proxies /api to :8090)
```

The dashboard shows service health and outbox backlogs, the event pipeline (consumer lag and dead letters per topic), how full each floor and zone is, stock by SKU with recent movements, receiving activity, and the catalog. It refreshes every 3 seconds.

It reads everything through `warehouse-api`, which never writes anything:

- `GET /api/overview` combines every service's `/readyz` and outbox backlog with Kafka topic, consumer-lag and dead-letter positions.
- `GET /api/services/{service}/{path}` passes through to that service's own read-only `/api/{path}`. Each service serves these on its health port, alongside `/healthz` and `/readyz`, so each service still owns its data.

`bun run build` and `STATIC_DIR=client/dist cargo run -p warehouse-api` serve the built dashboard from `warehouse-api` itself, the same way the container image does.

### Running in a container platform

Everything runs locally, but the services follow the conventions Kubernetes (or any orchestrator) expects, so moving them is a deployment change rather than a code change:

- **Start-up work runs as a separate step.** `setup` and `import` are one-off commands (Kubernetes Jobs). They are not run by every replica at start-up, so replicas can't race each other, for example over syncing the layout. `run` refuses to start if setup hasn't happened.
- **Graceful shutdown.** On SIGTERM or Ctrl-C, consumers finish the message they're handling, commit their offsets, and leave the consumer group, so the remaining replicas take over those partitions within seconds instead of waiting for a session timeout. The outbox relays flush the producer before they stop. A message that is waiting to be retried is left uncommitted, and another replica picks it up. If any part of a service stops unexpectedly, the whole process exits with an error, so the orchestrator restarts it.
- **Health endpoints.** Each service serves `GET /healthz` (liveness: the process is responding) and `GET /readyz` (readiness: started, not shutting down, and MongoDB and Kafka checks passing in the last 30 s, including that the service's topics exist). `/readyz` returns 503 with a JSON body that names the failing check. Only readiness depends on MongoDB and Kafka, so an outage takes replicas out of rotation without restarting them all.

  | Service | Default port (`HEALTH_PORT`) |
  |---|---|
  | catalog-service | 8091 |
  | inbound-relay | 8092 |
  | stow-service | 8093 |
  | inventory-service | 8094 |
  | problem-solve-service | 8095 |
  | order-service | 8096 |
  | pick-service | 8097 |
  | icqa-service | 8098 |
  | pack-service | 8099 |
  | ship-service | 8100 |

- **Structured logs.** `LOG_FORMAT=json` writes one JSON object per line, for Loki, Elasticsearch or CloudWatch. Filter with `RUST_LOG` (default `info`).
- **Configuration through environment variables:** `MONGODB_URI`, `KAFKA_BROKERS`, `KAFKA_REPLICATION_FACTOR`, `WAREHOUSE_CONFIG`, `CATALOG_CSV`.

### Running on Kubernetes (kind)

```sh
deploy/kind/up.sh                     # cluster, operators (Strimzi, MongoDB, KEDA), Kafka, MongoDB, image, chart
kubectl -n warehouse get pods

# Simulate a shift at the dock (raise docks/shifts to generate load and watch stow scale)
helm upgrade warehouse deploy/helm/warehouse -n warehouse --reuse-values \
  --set dockSimulator.enabled=true --set dockSimulator.docks=4 --set dockSimulator.shifts=20
kubectl -n warehouse get hpa -w
kubectl -n warehouse logs job/dock-simulator-<revision> -f

# Place a burst of customer orders
helm upgrade warehouse deploy/helm/warehouse -n warehouse --reuse-values \
  --set orderSimulator.enabled=true --set orderSimulator.orders=1000 --set orderSimulator.rate=20

# And a shift of pickers, with ICQA counters for their short picks
helm upgrade warehouse deploy/helm/warehouse -n warehouse --reuse-values \
  --set pickSimulator.enabled=true --set pickSimulator.pickers=8 \
  --set pickSimulator.shortRate=0.05 --set pickSimulator.counters=2

# Then packers (trailers leave on their own: services.ship-service.env sets capacity and timing)
helm upgrade warehouse deploy/helm/warehouse -n warehouse --reuse-values \
  --set packSimulator.enabled=true --set packSimulator.packers=4

kubectl --context kind-warehouse -n warehouse port-forward svc/warehouse-api 8090   # dashboard: http://localhost:8090
kubectl -n warehouse exec deploy/stow-service -- warehouse-ops dlq list
kind delete cluster --name warehouse  # tear down
```

`up.sh` builds the image and loads it straight into the kind node; nothing is pushed to a registry. Re-running it rebuilds the image and rolls out the services. To use Podman instead of Docker for both the image and the kind node, run `CONTAINER_CLI=podman deploy/kind/up.sh`. The kind node needs a few CPUs: the operators, Kafka, MongoDB and up to 12 autoscaled pods don't fit in 2.

- **Kafka** runs on [Strimzi](https://strimzi.io) (plain Apache Kafka in KRaft mode, no Confluent components): one node locally, defined in [`deploy/kind/kafka.yaml`](deploy/kind/kafka.yaml).
- **MongoDB** runs on the MongoDB Controllers for Kubernetes operator: a one-member replica set locally (the services need a replica set for transactions and change streams). The password is generated into a Secret on first run, and the operator writes the connection string to the `warehouse-mongodb-uri` Secret, which the chart passes to the services as `MONGODB_URI`.
- **The chart** runs each service's `setup` and then `catalog-service import` as Jobs before every install and upgrade (Helm hooks), and only then rolls out the Deployments. A failed Job fails the release. The Deployments use the liveness and readiness endpoints and roll out one new pod at a time, waiting for it to be ready before stopping an old one. Containers run as a non-root user with a read-only root filesystem. `values.yaml` holds the defaults for a production-sized cluster (3 stow replicas, replication factor 3); [`values-local.yaml`](deploy/helm/warehouse/values-local.yaml) scales them down for kind.
- **Autoscaling** uses [KEDA](https://keda.sh) on Kafka consumer lag: stow and inventory get `replicas = ceil(lag / lagThreshold)`, from 1 up to 6 (one per partition; more would sit idle). They scale down one pod at a time after the lag has stayed low, because each removal is a graceful shutdown and a consumer-group rebalance. Stow never scales to zero, because the same pod also runs its outbox relay and catalog consumer.
- **Site configuration** is passed in with `--set-file site.config=<warehouse.toml>` (and `catalog.productsCsv`); without it, the copies built into the image are used.

### Configuring a site

Nothing about a particular building is compiled in. To run the services for a different building, point `WAREHOUSE_CONFIG` at another file. [`config/warehouse.toml`](config/warehouse.toml) describes:

- **Location types**, defined once: internal dimensions, maximum weight, a realistic fill ratio, and whether different SKUs can share the location.
- **Zones**: temperature class, whether dangerous goods are allowed, and the structural weight limit of each racking bay.
- **Floors → zones → aisles × bays × shelves**: each shelf refers to a location type and can be flagged as golden zone.

Stow only puts a product where all of these hold:

- the zone's temperature matches the product's;
- hazmat goes only into hazmat zones, and nothing else does;
- the product fits the bin's dimensions in some orientation;
- the bin's remaining volume and weight allow it, and so does its bay's weight limit;
- single-SKU locations take only one product.

A product that could never fit anywhere goes straight to the dead-letter topic with the reason. A product that fits somewhere but finds everything full is retried.

On start-up, stow-service reconciles its bins with the layout:

- new bins are added;
- changed labels and capacities are updated;
- bins removed from the layout are deactivated, never deleted, and a warning is logged if they still hold stock.

An invalid layout (bad ranges, duplicate bin IDs, unknown placeholders, zero capacity) stops the service at start-up.

Products come from [`seed/products.csv`](seed/products.csv), or set `CATALOG_CSV`. Restarting the catalog registers new products and publishes a new version of any that changed.

Building needs `cmake` (`brew install cmake`) for librdkafka. Services connect to `mongodb://localhost:27017/?directConnection=true` and `localhost:9092` by default. Override these with `MONGODB_URI` and `KAFKA_BROKERS`.
