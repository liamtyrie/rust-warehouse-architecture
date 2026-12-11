# Warehouse Architecture.

### Exploring how a large warehouse (eg Amazon) processes its products

The purpose of this project is to create an advanced event-driven architecture in Rust. Utilising the Transactional Outbox Pattern using the following technologies:

- Rust
- Apache Kafka
- MongoDB
- Vue 3 (the dashboard: Vite, Tailwind CSS, shadcn-vue)

The project will consist of many services, running independently from each other, to create a fully decoupled system.

### How it fits together

Each service owns one part of the building and its own MongoDB database. Services never call each other: they publish events to Kafka, and whoever cares subscribes. People work through the dashboard. The simulated staff and customers of `warehouse-sim` use the same HTTP APIs.

```mermaid
flowchart LR
    people(["People at the dashboard<br/>stations and pages"])
    sim(["warehouse-sim<br/>staff, trucks, customers, van crews"])
    api["warehouse-api<br/>dashboard + gateway<br/>/api/services/{service}/..."]

    subgraph services["Services (Rust)"]
        direction TB
        catalog[catalog-service]
        inbound[inbound-relay]
        stow[stow-service]
        inventory[inventory-service]
        problem[problem-solve-service]
        order[order-service]
        pick[pick-service]
        icqa[icqa-service]
        pack[pack-service]
        ship[ship-service]
        delivery[delivery-service]
    end

    kafka[("Kafka<br/>one topic per kind of event")]
    mongo[("MongoDB<br/>one database per service,<br/>each with its outbox")]

    people --> api --> services
    sim -- HTTP --> services
    services -- publish events --> kafka
    kafka -- subscribed events --> services
    services <--> mongo
```

**Receiving and stock.** Products come from the catalog; trucks are received, units stowed into bins, and inventory keeps the books. Anything that can't carry on goes to Problem Solve.

```mermaid
flowchart LR
    catalog[catalog-service] --> T1{{"catalog.product-details-changed"}}
    T1 --> stow[stow-service]
    T1 --> order[order-service]
    T1 --> pack[pack-service]

    inbound[inbound-relay] --> T2{{"inbound.items-received"}} --> stow
    inbound --> T3{{"problem-solve.reported"}}
    stow --> T3
    T3 --> problem[problem-solve-service] --> T4{{"problem-solve.resolved"}} --> stow

    stow --> T5{{"stow.item-stowed"}} --> inventory[inventory-service]
    inventory --> T6{{"inventory.stock-level-changed"}} --> stow
```

**Orders out of the door.** An order is allocated stock, picked, packed and shipped. Large items go on to the two-person partner's hub. Short picks send ICQA to count the bin, and inventory corrects its books.

```mermaid
flowchart LR
    order[order-service] --> O1{{"orders.order-placed"}}
    O1 --> inventory[inventory-service]
    O1 --> ship[ship-service]

    inventory --> O2{{"inventory.order-allocations"}}
    O2 --> order
    O2 --> pick[pick-service]

    pick --> O3{{"picking.item-picked"}}
    O3 --> inventory
    pick --> O4{{"picking.order-progress"}}
    O4 --> order
    O4 --> pack[pack-service]
    pick --> O5{{"picking.pick-exceptions"}}
    O5 --> inventory
    O5 --> icqa[icqa-service]

    icqa --> O6{{"icqa.bin-counts"}} --> inventory
    inventory --> O7{{"inventory.stock-adjustments"}}
    O7 --> icqa

    pack --> O8{{"packing.order-packed"}}
    O8 --> order
    O8 --> ship
    ship --> O9{{"shipping.order-shipped"}} --> order
    ship --> O10{{"shipping.trailer-departed"}} --> delivery[delivery-service]
```

**One order, start to finish.** A large appliance, from checkout to the customer's kitchen:

```mermaid
sequenceDiagram
    autonumber
    actor Customer
    participant Order as order-service
    participant Inv as inventory-service
    participant Pick as pick-service
    participant Pack as pack-service
    participant Ship as ship-service
    participant Hub as delivery-service
    actor Crew as Van crew

    Customer->>Order: POST /api/orders (with address, installation)
    Order-->>Inv: OrderPlaced
    Order-->>Ship: OrderPlaced (delivery services, address)
    Inv-->>Order: OrderAllocated (bins reserved)
    Inv-->>Pick: OrderAllocated
    Note over Pick: A picker walks the pick list
    Pick-->>Inv: ItemPicked (stock leaves the bin)
    Pick-->>Pack: OrderPicking: picked
    Note over Pack: A packer labels it for the two-person partner
    Pack-->>Ship: OrderPacked
    Note over Ship: Loaded on the partner's trailer at DOOR-02,<br/>which leaves at 20:00
    Ship-->>Order: OrderShipped
    Ship-->>Hub: TrailerDeparted (the manifest)
    Note over Hub: 20:30: next day's routes planned,<br/>customer gets a 4-hour window
    Hub->>Crew: Route for the van (stop 1 at 10:00)
    Crew->>Hub: Stop delivered, installed, old one recycled
```

### How the outbox works

Every service follows the same shape, provided by the `common-outbox` crate:

1. **Write.** Business state and the events describing it are written in **one MongoDB transaction** (`Outbox::begin` → writes → `UnitOfWork::publish` → `commit`). Either both are stored or neither is.
2. **Relay.** An `OutboxRelay` publishes committed events to Kafka. A change stream wakes it immediately, and it polls every 5 s as a fallback. Each record is claimed with a 30 s lease, so a relay that crashes mid-publish never strands an event. Failed publishes back off exponentially (up to 5 minutes between tries) and are never given up on: an event committed during a Kafka outage goes out when Kafka is back. Events with the same topic and key are published in the order they were written. The relay won't publish one while an earlier one for that key is still unsent, and it stops a pass at the first failure rather than skipping ahead. A record that has failed 10 times is counted as stuck in the outbox stats, so it shows on the dashboard.
3. **Consume.** Consumers handle each event inside a transaction that also records its `event_id` (`Outbox::begin_for_event`), so redelivered events are skipped. Offsets are committed only after success. A handler error (MongoDB unreachable, say) is retried with backoff for up to `KAFKA_RETRY_MINUTES` (default 15), so a short outage delays messages instead of dead-lettering them. Receive errors while Kafka itself is down are summarised in the log rather than paused on, so consumers catch up within seconds once it's back. Messages that are malformed or rejected outright, or still failing after that, go to `<topic>.dlq`.

Delivery is at-least-once end to end, and processing is effectively-once because consumers deduplicate.

```mermaid
sequenceDiagram
    participant H as Service (HTTP or handler)
    participant DB as Its MongoDB
    participant R as OutboxRelay
    participant K as Kafka
    participant C as Consuming service

    H->>DB: Begin transaction
    H->>DB: Write business state
    H->>DB: Write the event to the outbox
    H->>DB: Commit (both or neither)
    DB-->>R: Change stream wakes the relay (or a 5 s poll)
    R->>DB: Claim the record (30 s lease)
    R->>K: Publish
    R->>DB: Mark it sent
    K-->>C: Deliver (at least once)
    C->>C: Transaction: skip if its event_id is already recorded,<br/>else handle it and record the event_id
    C->>K: Commit the offset
    Note over C,K: Still failing after 15 minutes of retries? It goes to topic.dlq
```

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
  inbound-relay/           receiving: trucks at doors, cases onto the dock, cases into totes → ItemsReceived
  stow-service/            totes from receive → a stower is sent to a random bin that fits → ItemStowed
  inventory-service/       stock movements → balances + append-only ledger → StockLevelChanged
  problem-solve-service/   cases for damaged or unplaceable stock; a person decides what happens
  order-service/           customer orders over HTTP → OrderPlaced; tracks allocation and picking
  pick-service/            allocated orders → pick lists in walking order → ItemPicked, OrderPicked, PickShorted
  icqa-service/            short picks → blind bin counts → BinCounted (inventory corrects its books)
  pack-service/            picked totes → cartons chosen from product sizes → labels → OrderPacked
  ship-service/            packages onto carriers' trailers at the dock doors → departures → OrderShipped, TrailerDeparted
  delivery-service/        the two-person partner's hub: linehaul in, van routes by area, crews' stops, tracking
  warehouse-api/           backend and gateway for the dashboard; also serves it
tools/
  warehouse-sim/           the whole building around the clock: trucks, staff on shifts, customers, vans
  warehouse-ops/           CLI: topic status and creation, dead-letter inspection, replay and skip
config/warehouse.toml      the site layout (one file per warehouse)
config/warehouse-sim.toml  the simulation: clock, truck and order curves, shifts, breaks, task durations
config/delivery.toml       large-item delivery: the hub, van capacity, and the areas' postcode districts
seed/                      products.csv (catalog feed)
deploy/compose/            local MongoDB replica set, Kafka, Kafka UI
deploy/kind/               local Kubernetes: kind cluster, Kafka (Strimzi), MongoDB (operator), KEDA, up.sh
deploy/helm/warehouse/     Helm chart for the services, setup Jobs and the simulation
Dockerfile                 one image containing every service and tool
client/                    dashboard (Vue 3, Vite, shadcn-vue)
docs/                      diagrams
```

| Topic | Producer | Consumers |
|---|---|---|
| `catalog.product-details-changed` | catalog | stow, orders, packing (local product copies) |
| `inbound.items-received` | inbound-relay (receive) | stow |
| `stow.item-stowed` | stow | inventory |
| `inventory.stock-level-changed` | inventory | stow (bin space freed by picks, corrected by counts) |
| `problem-solve.reported` | inbound-relay (receive), stow | problem solve |
| `problem-solve.resolved` | problem solve | stow (restows) |
| `orders.order-placed` | orders | inventory (allocation), shipping (delivery services and address) |
| `inventory.order-allocations` | inventory | orders, picking |
| `picking.item-picked` | picking | inventory (stock out, reservation released) |
| `picking.order-progress` | picking | orders, packing (picked orders join the pack queue) |
| `picking.pick-exceptions` | picking | inventory (re-reserve short units), ICQA (raise a count) |
| `icqa.bin-counts` | ICQA | inventory (hold the bin, then correct the books) |
| `inventory.stock-adjustments` | inventory | ICQA (record the variance) |
| `packing.order-packed` | packing | shipping (load trailers), orders |
| `shipping.order-shipped` | shipping | orders |
| `shipping.trailer-departed` | shipping | delivery (two-person trailers' manifests) |

Each service owns its database (`warehouse_catalog`, `warehouse_inbound`, `warehouse_stow`, `warehouse_inventory`, `warehouse_problem_solve`, `warehouse_orders`, `warehouse_picking`, `warehouse_icqa`, `warehouse_packing`, `warehouse_shipping`, `warehouse_delivery`).

Services never call each other. When one needs another's data, it keeps its own copy built from events. For example, stow keeps a copy of the product catalog. Product events carry the full product and a version number, so the copy stays correct even when events are replayed or arrive out of order.

### Receiving and stow

Stock reaches a bin in four steps, each done by a person (at a dashboard station, or simulated):

1. **A truck arrives** with a manifest of cases (`POST /api/trucks` on inbound-relay). It backs onto a free inbound door (`IN-01`…, `INBOUND_DOORS`, default 4) or waits in the **yard** until one frees up. A unique index on the door keeps two trucks from taking the same one. The truck and its cases are written in one transaction, so a retried arrival (same `truck_id`) finds the truck already there and never adds its cases twice.
2. **Unloaders** pull its cases off one at a time onto the dock floor (`POST /api/trucks/{id}/unload`). When the last case is off, the truck leaves and the longest-waiting truck in the yard takes the door.
3. **Receivers** take the case that's waited longest on the dock (`POST /api/cases/claim`), open it, scan its units into a **tote**, and set aside any damaged ones (`POST /api/cases/{id}/receive` with the tote's barcode and the damaged count). The receipt, `ItemsReceived` (naming the tote) and, for damaged units, `ProblemReported` are written in one transaction.
4. **Stowers** take the tote that's waited longest (`POST /api/stow-totes/claim` on stow-service). Stow suggests a bin for the next item, chosen by the [put-away rules](#configuring-a-site), and **reserves the space** so two stowers are never sent to the same last bit of room. The stower walks there and scans the bin, then the item (`POST /api/stow-totes/{trip}/stow`). Only then is the put-away recorded and `ItemStowed` published, so inventory can sell it. A wrong bin or item is refused with what was expected. Then comes the next suggestion, until the tote is empty. Units no bin can take are reported to Problem Solve as they come up, and the station lists them as "take to Problem Solve".

Physical totes are reused, so stow tracks each **trip** of a tote (filled at receive, emptied by a stower) separately. Only one trip per tote is open at a time. Units Problem Solve sends back for restow arrive in a tote of their own (`PS-…`) and go through the same stations.

**Claimed work.** Receivers, stowers, packers and counters each claim one job at a time (a case, a tote, an order, a count). Only the person who claimed it can finish it (`409` for anyone else), and asking again returns the job they already have. A job claimed over 45 minutes ago and not finished is offered to the next person who asks, since whoever had it has gone (it's longer than any break). For a tote, that frees the bin space set aside for it. Pick lists aren't handed on: their totes are on the picker's cart.

### Problem Solve

Some stock can't go straight from the dock to a bin. As in an Amazon building, it's taken to **Problem Solve**, where a person decides what happens to it:

- **Damaged on arrival.** When a receiver opens a case, some units may be damaged. They're recorded on the receipt and reported to Problem Solve. The rest go into the tote for stow, all in the same transaction.
- **Nowhere to put it.** When a stower reaches units that no bin can take, stow reports them: either the suitable bins are full (`no_space`), or no location in the layout could ever take the product (`no_compatible_location`). Units of a SKU stow has no product details for (`unknown_product`) are reported too, rather than blocking the stower's tote. The report and the tote's update happen in one transaction, so no units are lost.

Each report opens a case in `problem-solve-service`. Cases are resolved from the dashboard's Problem Solve page, or with `POST /api/cases/{id}/resolve`:

| Resolution | What happens to the units |
|---|---|
| Restow | Back to stow (for example, space has been freed, or the item wasn't really damaged). If they still don't fit, they come back as a new case. |
| Return to vendor, Liquidate, Donate, Dispose | They leave the building. |

The dashboard also has a **scan station** (`/problem-solve/scan`), which works like an associate's screen in a Problem Solve area. Scan an item's barcode (its SKU) and it comes up with its product details and open cases. Then choose what happens to the units in hand. Scanning the same item again adds one to the count. A decision can cover only some of a case's units (`"quantity"` in the resolve request). Those units are split off into a resolved case of their own and the rest stay open.

A case can only be resolved once; a second attempt gets `409`. Every unit received is accounted for:

```
received = stowed + waiting in totes + open in Problem Solve + resolved out of the building (anything but restow)
```

### Orders and allocation

Outbound starts when a customer places an order. `order-service` accepts it over HTTP (`POST /api/orders`, what a website's checkout would call), checks its SKUs against its own copy of the catalog, and writes the order and `OrderPlaced` in one transaction. An order has at most 50 lines and 1,000 units of any SKU, counting every line for that SKU together. The client may supply the `order_id`, so a retried checkout returns the existing order (`200`) instead of creating a second one (`201`).

Inventory then **allocates** it: it reserves the stock in specific bins (most available first, so the order is picked from as few places as possible), which is what picking will work from next. Allocation is all-or-nothing per order:

- **Everything is available:** `OrderAllocated`, listing the bins for each line. `reserved` goes up on those bins and SKUs, and `on_hand - reserved` is what's still available to promise.
- **Anything is short:** `OrderBackordered`, with what was short. Nothing is reserved. Inventory keeps the request, and whenever a SKU is stowed it retries backorders containing that SKU, oldest first, in the same transaction as the stow. It works down the whole queue, so an older order that still can't be filled doesn't hide the newer ones behind it, and stops once the SKU has none left to promise (or after 500 tries, to keep the transaction bounded).

Both answers go on one topic, keyed by order id, so the order service sees them in order. Reservations never promise the same unit twice: two allocations (or an allocation and a stow) for the same SKU write the same `sku_stock` document, so MongoDB rejects one transaction with a write conflict and it's retried against the new balance. Every reserved unit is accounted for:

```
reserved on each SKU = reserved across its bins = units in allocated orders
```

### Picking

`pick-service` turns each allocated order into pick tasks, one per bin, and pickers work them in **pick lists**. A picker asks for work (`POST /api/pick-lists` with their `picker_id`) and gets the oldest waiting orders, as whole orders, up to 8 at a time and about 30 bin visits. Each order goes in its own tote on the picker's cart. The tasks are sorted into one walk through the building: floor by floor, zone by zone, and aisle by aisle in an S shape, up one aisle and back down the next, so the picker never walks an aisle empty-handed. The walk is worked out from the site layout. A picker who already has a list in progress gets it back, so a restarted handheld carries on where it left off.

Confirming a pick (`POST /api/pick-lists/{id}/picks`) publishes `ItemPicked`, and an order's last pick also publishes `OrderPicked`; the tote is then ready for pack. Then:

- **Inventory** lowers `on_hand` and `reserved` together and writes a `pick` ledger entry.
- **Stow** gives the bin back its volume and weight (and its bay's weight), following inventory's `StockLevelChanged` for the pick. Each bin records the space each SKU's units took when they were stowed, and a pick gives back its share of that, so changing a product's size in the catalog can't make the bin's totals drift. Bins now count units per SKU, so when a SKU's last unit leaves a bin, the SKU leaves the bin's list too, freeing single-SKU locations such as pallets.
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
- **ICQA** (inventory control and quality assurance) opens a count for the bin and SKU (`CountRequested`). Inventory puts the bin on hold, so nothing new is reserved there. Another short in the same place joins the open count. A counter claims it (`POST /api/counts/claim`), goes to the bin and counts **blind**: the count station never says how many to expect, so the count can't be biased. Submitting (`BinCounted`) makes inventory correct the bin's books to the count with an `adjustment` ledger entry, release the hold and retry anything waiting for the SKU. Stow corrects its bin space from the same movement, and ICQA records the variance (counted minus what the books said) and its accuracy from `StockAdjusted`.

  Picks and counts arrive on different topics, so inventory can hear of them in either order. It goes by when each happened in the building: a pick made before the count is already in the count, so if it turns up afterwards it only releases its reservation; a pick made after the count but recorded first stays off the books when the count is applied. A count older than the bin's last count changes nothing.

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
- **Labels.** As at Amazon, nearly every package goes with **Amazon Logistics**, the company's own delivery network: every box, and any item in its own container that one driver can carry. Tracking numbers start `TBA`. Items over 23 kg or longer than 1 m (fridge freezers, washing machines, garden benches) go to a **two-person large-item partner** (the role SBL plays in the UK). Its crews deliver to the room of choice. Their tracking numbers start `TP`. Packages with fragile items are marked for padding, and those with dangerous goods for a hazmat label.

**Installation and recycling.** Large appliances (catalog category `large_appliance`) can be ordered with the crew **installing** the new one and **taking the old one away for recycling**, as UK WEEE rules require retailers to offer. The customer chooses at checkout: `"services": ["installation", "recycling"]` on an order line. order-service refuses services on anything that isn't a large appliance (`422`). `OrderPlaced` carries the choices. ship-service keeps them and marks each large item's package with what the crew is to do at the address, so the Shipping page shows each partner trailer's installs and collections.

`POST /api/pack-jobs/{order}/pack` stores the packages and publishes `OrderPacked` in one transaction. `ship-service` then loads each package onto the trailer at its carrier's door: `DOOR-01` for Amazon Logistics and `DOOR-02` for the two-person partner. A unique index keeps one loading trailer per carrier, and the first package after a departure opens a new one. A trailer leaves when it's full (`TRAILER_CAPACITY`, default 150 packages for Amazon; `TWO_PERSON_CAPACITY`, default 150 large items for the partner; on a busy day a full one goes early and another follows), or when someone dispatches it from the Shipping page. Otherwise an Amazon Logistics trailer leaves once it has been at the door for `TRAILER_DEPARTURE_SECS` (default 300), and the partner's trailer is the **nightly trunk** to their hub: it leaves at the next of `TWO_PERSON_DEPARTS` (default `20:00`, UK time; `SITE_TIMEZONE` for elsewhere). When an order's last package leaves, `OrderShipped` goes out with every package's trailer, and the order is `shipped`. Every load onto a trailer updates that trailer's document, so concurrent loads conflict and are retried. Counts stay exact, and a trailer never goes over capacity.

```
units in totes = units in packages, per SKU, for every packed order
packages at the dock = packages labelled at pack, with the same tracking numbers
a trailer's package count = the packages on it ≤ its capacity
an order is shipped ⇔ all its packages have left
```

An order's lifecycle is now placed → (backordered) → allocated → picking → picked → packed → shipped.

What happens to large items after their trailer leaves is under [Large-item delivery](#large-item-delivery). Returns aren't modelled yet.

### Large-item delivery

Amazon Logistics packages leave the model at the dock. Large items go one step further, the way they do with a partner like SBL. The day's large items go on the nightly trunk to the partner's hub. That evening the hub sorts them into vans by area for the next day, plans each van's route, and tells every customer their delivery window. The trailer is unloaded overnight. In the morning each crew loads its van and leaves so as to reach its first stop at 10:00 (nobody wants a fitter at 6am). It does its one route, and comes back when every stop is done.

The hub's day is `[schedule]` in [`config/delivery.toml`](config/delivery.toml), in UK local time:

| | Default | |
|---|---|---|
| Trunk leaves the building | 20:00 | ship-service's `TWO_PERSON_DEPARTS` |
| Next day's routes planned | `plan_at` 20:30 | from the trunk's manifest and what's already at the hub; customers get their window |
| First drop | `first_drop` 10:00 | each route's `depart_at` is this, less the drive to stop 1 |
| Customer windows | `window_hours` 4, every `window_step_hours` 2 | 10:00–14:00, 12:00–16:00, ... |

- **Addresses.** Orders take an optional delivery address: `"address": {"name", "line1", "town", "postcode"}`. order-service tidies it and checks that the postcode looks like a UK one (`400` if not). `OrderPlaced` carries it, and ship-service keeps it with the order's delivery services.
- **The manifest.** When a trailer leaves, ship-service publishes `TrailerDeparted` (topic `shipping.trailer-departed`) in the same transaction as the departure. It lists every package on board with its tracking number, carton, size, weight, services and address: the carrier's paperwork. `delivery-service` books in the two-person trailers and ignores Amazon Logistics ones. Each parcel goes in as **in transit** to the hub.
- **Linehaul.** `POST /api/linehaul/{trailer}/arrive` marks the trailer unloaded at the hub. A parcel whose postcode district is in one of the areas is now **at the hub** (or, if it was already planned from the manifest, stays on its route, now marked as at the hub). One with no address, or a postcode outside the areas, goes to **exception** for a person to sort out.
- **Areas and vans.** [`config/delivery.toml`](config/delivery.toml) gives the hub (Teesside), the vans' capacity, and eight North East areas, one van each, as lists of real postcode districts:

  | Van | Area | Districts |
  |---|---|---|
  | VAN-01 | Middlesbrough | TS1–TS5, TS7, TS8 |
  | VAN-02 | Stockton, Thornaby & Billingham | TS17–TS21, TS23 |
  | VAN-03 | Hartlepool & Peterlee | TS24–TS26, SR8 |
  | VAN-04 | Redcar & Cleveland, and Whitby | TS6, TS10–TS12, TS14, YO21 |
  | VAN-05 | Darlington, Yarm & North Yorkshire | DL1, DL3, DL6, DL7, TS9, TS15 |
  | VAN-06 | Durham & Bishop Auckland | DH1, DH2, DH6, DL5, DL14, DL16 |
  | VAN-07 | Sunderland | SR1–SR5 |
  | VAN-08 | Newcastle & Gateshead | NE1, NE3, NE4, NE6, NE8, NE9 |
  | ADHOC-01, ADHOC-02 | Ad hoc | overflow from any area |

- **Planning.** delivery-service plans by itself at `plan_at` each evening, for the next day. If it was down then, it catches up when it's back, as long as that's before the first drop. `POST /api/routes/plan[?date=YYYY-MM-DD]` plans on demand: tomorrow by default, or today before the first drop. The parcels considered are those at the hub and those on a trailer on its way. Routes for that day that haven't left are planned again along with everything else (customers get their updated window), and a van whose route has left is busy. Each day planned is recorded (`plans`), which the dashboard shows. If parcels for tomorrow turn up after the evening plan (a late trailer), the scheduler plans again that evening, so they're not left for the day after. Planned routes from a day that has passed are released, and their parcels go back into the queue. The planner is a pure function, unit-tested in [`planner.rs`](services/delivery-service/src/planner.rs):
  1. Each parcel's postcode district gives its area, and so its van.
  2. Parcels for the same address (postcode and first line) are **one stop**, even across orders.
  3. The van takes its area's stops **oldest first while they fit**. The vans are 3.5-tonne Lutons, which carry appliances and the furniture too big for Amazon's own vans (wardrobes, bed frames, mattresses, sofas). A van fits by volume (20 m³ box, 80% usable), weight (1,200 kg), stops (30) and the length of the crew's day (`vans.max_route_hours`, 10: driving there and back plus the time at every door).
  4. **Overflow.** Stops that don't fit go, oldest first, to the nearest other vans with room (`overflow.neighbours`, 2, by distance between the areas' centres). On the route they show as "from Middlesbrough". What's still left goes on **ad hoc vans** (`overflow.adhoc_vans`, 2, named `ADHOC-01`…), each starting from the oldest stop left and taking the nearest stops that fit. Anything after that is **held** for the next plan, first in line, with the reason on the parcel (van full, van already out, too big for a van).
  5. The stops are put in order: nearest neighbour from the hub, then **2-opt**, which reverses any stretch of the round trip that makes it shorter, so a route never crosses itself. A stop's position is its district's centre plus a fixed offset derived from the full postcode, so the same address always plots in the same place.
  6. Each stop gets its road distance from the last one (straight line × 1.3), its driving time (45 km/h), and its time at the door: 10 minutes, plus 30 to install and 10 to disconnect and load the old appliance, when ordered.
  7. **Times.** Counting from the departure, each stop gets a planned arrival, and the customer a window: the earliest 4-hour window that holds the arrival with at least an hour to spare. The parcel's history says "Delivery booked for Thu 10 Dec between 12:00 and 16:00 (VAN-03, stop 5 of 22)".
- **Routes.** A route is for one day (`delivery_date`), and a unique index gives each van one route a day. It is **planned**, then **out** (`POST /api/routes/{id}/start {"crew"}`), then **complete**. It can only start on its day, or while any of its parcels still hasn't reached the hub (`409`, saying how many). The crew reports each stop in order: `POST /api/routes/{id}/stops/{seq}/complete` with `{"outcome": "delivered", "installed": true, "recycled": true}` or `{"outcome": "failed", "reason": "no one home"}`. Only the next pending stop can be completed (`409` otherwise), and installed or recycled must have been ordered at that stop (`422`). A failed parcel goes back to the hub for the next plan, keeping its place in the queue ahead of newer arrivals. After three failed attempts (`timing.max_attempts`) it goes to exception, to be returned.
- **Tracking.** `GET /api/tracking/{tracking number or order id}` gives each parcel's status, its delivery day and window, its van, and its stop: "stop 23 of 31; the crew is on stop 19, 4 stops away, about 70 minutes". It also has the full scan history (left the building, arrived at the hub, on VAN-01's route as stop 3 of 12, out for delivery, delivered and installed). It shows the town and postcode only, never the full address. Minutes are worked out at the plan's pace, so they stay right whatever speed the simulation runs at.

A parcel's life at the hub:

```mermaid
stateDiagram-v2
    [*] --> in_transit: On the trunk's manifest
    in_transit --> planned: Planned from the manifest (20:30)
    in_transit --> at_depot: Unloaded at the hub, not planned yet
    in_transit --> exception: No address, or outside the areas
    at_depot --> planned: Next plan
    planned --> at_depot: Re-planned off a route
    planned --> out_for_delivery: Crew sets off (every parcel at the hub)
    out_for_delivery --> delivered: Delivered (installed, recycled)
    out_for_delivery --> at_depot: Failed attempt, back for the next plan
    out_for_delivery --> exception: Third failed attempt
    delivered --> [*]
    exception --> [*]: A person sorts it out
```

Each action (arrival, planning, start, a stop) is one MongoDB transaction, so a parcel's status always matches the route it's on: planning only claims parcels not yet on a route. Other reads: `GET /api/depot/summary`, `/api/vans` (each van, its area, parcels waiting, and its route), `/api/routes`, `/api/routes/{id}`, `/api/linehaul`, and `/api/parcels?status=&van=&held=true&q=`.

```
parcels booked in for a trailer = packages on its manifest
a parcel planned or out for delivery = on that route's stop, and nowhere else
stops are completed in order; a van has at most one active route
installed / recycled only where the customer ordered it
```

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
| `shipping.trailer-departed` | 3 | 7 days |
| `<topic>.dlq` | 1 | 30 days |

With 6 partitions, up to 6 instances of a service can share the work, and 1, 2, 3 or 6 instances split it evenly. Partitions are never added automatically, because adding them changes which partition each key maps to and breaks per-key ordering. Each service uses a single Kafka producer, shared by its outbox relay and its consumers' dead-lettering.

```sh
cargo run -p warehouse-ops -- topics            # declared topics vs the broker (--apply creates missing ones)
cargo run -p warehouse-ops -- dlq list          # dead-letter topics: total / pending
cargo run -p warehouse-ops -- dlq show inbound.items-received
cargo run -p warehouse-ops -- dlq replay inbound.items-received [--up-to N] [--dry-run]
cargo run -p warehouse-ops -- dlq skip inbound.items-received [--up-to N]
cargo run -p warehouse-ops -- reset [--yes]     # empty the warehouse (see "Starting over")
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
cargo run -p delivery-service -- setup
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
cargo run -p delivery-service                                              # reads config/delivery.toml (DELIVERY_CONFIG)

# Stock the empty building, each product with 4 to 10 days of its demand, straight into bins
# (needs the services running). Run once, after setup and import.
cargo run -p warehouse-sim -- restock

# Then open the building: trucks, staff on shifts and customers, on the real clock
# (see "The simulation" below). Leave it running.
cargo run -p warehouse-sim
SIM_SPEED=60 SIM_START=06:00 SIM_HOURS=4 cargo run -p warehouse-sim   # four busy hours, quickly

# Watch a topic
cargo run -p common-kafka --example print_topic -- stow.item-stowed
```

**Tests.** `cargo test --workspace` runs the unit tests, which need nothing running. A few tests check behaviour that only shows against a real database (backorders beyond the first page, bin space after a product is resized, picks and counts arriving in either order). They're marked `#[ignore]` and need the compose MongoDB: `cargo test --workspace -- --ignored`. Each uses a `warehouse_test_*` database of its own and drops it afterwards. [CI](.github/workflows/ci.yml) runs formatting, clippy (warnings as errors) and every test including these, against a one-member MongoDB replica set, then type-checks and builds the dashboard and lints the Helm chart.

**Starting over.** `warehouse-ops reset` lists every `warehouse_*` database, the warehouse's topics and its consumer groups; `--yes` removes them all (other groups on the broker are left alone). Stop the services first, then run the setup commands, the catalog import and `warehouse-sim restock` again.

```sh
cargo run -p warehouse-ops -- reset          # what would be removed
cargo run -p warehouse-ops -- reset --yes    # remove it
```

### The simulation

`warehouse-sim` runs the whole building, 24 hours a day, from one file, [`config/warehouse-sim.toml`](config/warehouse-sim.toml). Nothing is dumped in at once: every task takes realistic time, and the building follows the day.

- **Real time.** By default the simulation runs on the actual UK clock (`clock.speed = 1`, `clock.start = "now"`). It agrees with the times the services stamp, and follows the clocks going forward and back. Waits are measured as time passed, so the night the clocks go back the building carries on rather than pausing for the repeated hour. Durations are real ones (15 s to pull a case off a truck, 30 s to walk to the next pick, 40 s plus 6 s a unit to pack an order), and each task varies by ±30%. For a quick look, a higher speed runs from a start time (`SIM_SPEED=60 SIM_START=06:00` runs a day in 24 minutes). The building flows the same, but the services' own schedules (the 20:00 trunk, the 20:30 route plan) still follow the real clock. `clock.hours` stops it after that many hours.
- **The day's rhythm.** Customers order at a rate for each hour (`orders.per_hour`), quiet overnight and peaking in the evening, with a few best sellers and a long tail. Large items (over 23 kg or 1 m: appliances, wardrobes, beds, mattresses, sofas, benches) are ordered on their own, about `orders.large_items_per_day` (150) a day, which keeps the two-person partner's eight vans at around 10 to 30 drops each. Arrivals are random (Poisson), so they bunch up and thin out the way real ones do.
- **Suppliers send what's selling.** Each product's demand (units a day) comes from the order model. A product is **reordered** when its stock (on the shelves, less what's reserved and what customers are waiting for, plus what's already on its way: cases not yet received and units waiting in totes, read from the services each time, so a restarted simulation doesn't order again what's coming) falls below `inbound.reorder_days` (4) of demand, and topped up to `inbound.target_days` (10). Supplier trucks arrive at a rate for each hour (`inbound.trucks_per_hour`: mostly through the day and evening, a few at night), each bringing the products most in need, up to `max_cases_per_truck`. Each ordinary product comes in its own case size; large items come one per carton. So there's usually something on the dock to unbox and stow, and the building neither runs dry nor silts up.
- **Opening stock.** `warehouse-sim restock` stocks an empty building as if it had been running a while: each product gets a random cover between its reorder level and its target (4 to 10 days of demand), so reorders start straight away and keep coming. It goes straight into bins, through stow-service's `POST /api/opening-stock` (which reserves the space and publishes `ItemStowed`, so inventory books it, the same as a stower's put-away).
- **Staff on shifts.** `[[shifts]]` say how many unloaders, receivers, stowers, pickers, counters, packers and Problem Solve staff work each shift: Days 06:00–14:00, Lates 14:00–22:00 and Nights 22:00–06:00, so the building is never empty. When a shift ends, its extra workers finish the task in hand and go home, so queues build and drain as staffing changes.
- **Breaks.** `[breaks]`: 15 minutes two hours into a shift, half an hour after four, 15 minutes after six. Staff go in three groups 20 minutes apart, so a station is never emptied (except where a role has only one person on the shift).
- **Problem Solve.** Each shift's problem solvers work through the open cases, about 5 minutes each (`work.problem_case`). Stock that didn't fit goes back to stow, unless the same product bounced back from a restow in the last two hours, when it goes back to the supplier. Stock no location in the building could ever take goes straight back to the supplier. Damaged stock is returned to the supplier, liquidated, donated or disposed of.
- **Things go wrong.** `work.damage_rate` of units are damaged when a case is opened, and `work.short_pick_rate` of picks come up short and send a counter to the bin.
- **Large-item delivery** (`[delivery]`):
  - Customers get addresses in the delivery areas, weighted by each district's share in `config/delivery.toml`.
  - A linehaul driver takes each two-person trailer to the hub (`linehaul_hours`, 2.5 by default) and unloads it, so the 20:00 trunk is in by about 22:30.
  - The hub plans the next day's routes by itself (delivery-service, at 20:30).
  - Each van's crew clocks in at `crew_start` (08:30) and loads the van (`load_van_mins`, 60). They leave at the route's departure time, to reach stop 1 at 10:00, and drive each leg at the planned pace, spending each stop's planned time at the door. Then they drive back, and that's their day: one route. If the route's parcels still aren't at the hub by `crew_end` (13:00), it doesn't go out.
  - `failed_rate` (5%) of stops find nobody in.
  - Leave the section out to skip all of this. Orders then carry no address.

A day in the building (UK time):

```mermaid
gantt
    title A day at the fulfilment centre and the partner's hub
    dateFormat YYYY-MM-DD HH:mm
    axisFormat %H:%M

    section Shifts
    Nights            :2026-01-01 00:00, 6h
    Days              :2026-01-01 06:00, 8h
    Lates             :2026-01-01 14:00, 8h
    Nights            :2026-01-01 22:00, 8h

    section Large items
    Packed and loaded at DOOR-02       :2026-01-01 00:00, 20h
    Trunk leaves                       :milestone, 2026-01-01 20:00, 0m
    Linehaul to the hub                :2026-01-01 20:00, 150m
    Next day's routes, windows sent    :milestone, 2026-01-01 20:30, 0m

    section Van crews
    Clock in and load                  :2026-01-01 08:30, 60m
    Out on the route (one a day)       :2026-01-01 09:40, 9h
```

Each shift takes 15 minutes after two hours, half an hour after four, and 15 minutes after six, in three groups 20 minutes apart.

The simulated staff use the same HTTP APIs as the dashboard's stations, so you can work at a station alongside them. Every simulated hour it logs running totals (trucks, cases, units stowed, orders, picks, packages). Environment variables override the file: `SIM_SPEED`, `SIM_START`, `SIM_HOURS`, `CATALOG_CSV`, `DELIVERY_CONFIG`, and each service's base URL (`INBOUND_API`, `STOW_API`, `ORDER_API`, `PICK_API`, `PACK_API`, `ICQA_API`, `INVENTORY_API`, `DELIVERY_API`, `PROBLEM_SOLVE_API`). A file path given as the first argument, or `SIM_CONFIG`, chooses another config.

Shipping needs no simulated staff: ship-service loads trailers and sends them off by itself, on the real clock.

### Dashboard

```sh
cargo run -p warehouse-api              # http://localhost:8090 (API)
cd client && bun install && bun run dev # http://localhost:5173 (proxies /api to :8090)
```

`bun run build` and `STATIC_DIR=client/dist cargo run -p warehouse-api` serve the built dashboard from `warehouse-api` itself, the same way the container image does.

The dashboard talks only to `warehouse-api`:

- `GET /api/overview` combines every service's `/readyz` and outbox backlog with Kafka topic, consumer-lag and dead-letter positions.
- `/api/services/{service}/{path}` passes `GET`s and `POST`s through to that service's own `/api/{path}`. Each service serves these on its health port, alongside `/healthz` and `/readyz`, so each service still owns its data. The gateway holds no state: the stations' actions (claiming work, confirming a pick, submitting a count) go straight to the service that owns them. POSTs must be `application/json`. Each path segment is passed on as one segment, so an encoded `..` or `?` can't reach anything outside the service's `/api`.

### Using the dashboard

The dashboard has two kinds of page:

- **Overview pages**, for supervisors: what's happening in each area right now.
- **Stations**, for one person doing one job: a handheld or a bench screen.

The sidebar lists them in the order work flows through the building, each station after its area's overview page.

#### Everywhere

- **Live data.** Pages refresh every 3 seconds; the top bar shows when they last did. There's a light and a dark theme (the sun icon).
- **Stations are built for a barcode scanner.** The scan box always has focus. A handheld scanner "types" the barcode and presses Enter, which is all a scan is here. Every scan has a button next to it that does the same thing, for when a label won't scan (or you're using a mouse).
- **Wrong scans are caught before anything changes.** Scanning the wrong bin, tote or item says what you scanned and what was expected ("That's bin P9-WRONG-Z; this pick is from bin P1-K20-C."). Nothing is sent to the service.
- **Operator ids.** Each station asks who you are (receiver badge, stower, picker, counter, packer) and remembers it in that browser. Work you've claimed stays yours: closing the tab, or a crashed handheld, loses nothing. Claiming again with the same id hands back the same work. **Sign out** only clears the id from the browser.
- **"Nothing to do"** is a normal answer. When there's no work waiting, a station says so and you can try again later.
- **This session.** Each station keeps a running list of what you've done since opening it.

#### One order's journey, screen by screen

1. **Stock arrives.** A truck backs onto an inbound door and its cases are unloaded onto the dock; **Receiving** shows the doors, the yard and the cases waiting. A receiver opens a case at the **Receive station** and scans its units into a tote. **Stowing** shows the totes waiting, and a stower empties each one at the **Stow station**, into the bins stow suggests. Damaged units and items with nowhere to go appear in **Problem Solve**.
2. **A customer orders.** Orders come in over the API (`warehouse-sim`'s customers, or anything that `POST`s to `/api/orders`, like a website's checkout). **Orders** shows each one as inventory either reserves stock in specific bins (*allocated*) or can't yet (*backordered*, filled automatically when stock arrives).
3. **A picker picks it** at the **Pick station**, walking the bins in order and putting each order's items in its own tote. A bin that's short sends the bin to **ICQA**, where a counter counts it at the **Count station**.
4. **A packer packs it** at the **Pack station**: scan the totes, pack the recommended boxes, print the labels.
5. **It leaves on a trailer.** **Shipping** shows each carrier's trailer filling up at its door and leaving. **Orders** then shows the order as *shipped*, with each package's tracking number and trailer.

#### Overview

The home page. Tiles show units received, units in stock, how full storage is, orders, open Problem Solve cases, and **dead letters pending** (messages a service gave up on; anything above zero needs a look, see `warehouse-ops dlq`).

Below that:

- **Services:** one card per service, showing its health checks (MongoDB, Kafka, topics) and its outbox backlog.
- **Event pipeline:** every topic in flow order, who publishes it, and each consumer group's lag. A group falling behind is highlighted.

#### Receiving and the Receive station

**Receiving** is the inbound dock:

- **Tiles:** trucks at doors and in the yard, cases on trucks and on the dock, receivers working, units received in the last hour, damaged units, and how long the oldest case has waited.
- **One card per inbound door**, with the truck there and two progress bars: cases unloaded, and cases received. A door with no truck says so.
- **The yard:** trucks waiting for a door, and for how long.
- **On the dock:** cases unloaded and waiting for a receiver, oldest first, with their age.
- **Recent receipts:** each case received, with its tote and any damaged units.

The **Receive station** (`/receiving/station`) is a receiver's bench:

1. Enter your badge number and press **Get next case**. You get the case that's waited longest on the dock (or the one you already have open). It shows the product, how many units the case should hold, and which truck and shipment it came on.
2. Scan the tote you're putting the units into.
3. Enter any damaged units (they go to Problem Solve), and press **Received**. The tote goes to stow.

#### Stowing and the Stow station

**Stowing** shows totes waiting for a stower (what's in them and how long they've waited), totes being stowed (who has them, how far they've got, and the bin they're heading to), recently finished totes (including any units sent to Problem Solve), and recent put-aways: which bin each item went into, from which tote, and who put it there.

The **Stow station** (`/stow/station`) is a stower's handheld:

1. Enter your stower id and press **Get next tote**.
2. The screen shows the next item and the bin to put it in: bin id, floor, zone, aisle, bay and shelf, and how many units go there.
3. Walk there and **scan the bin**, then **scan the item**. The wrong bin or item is caught before anything changes. The right item records the put-away, and the screen moves on to the next one.
4. Units no bin could take are listed under **Take to Problem Solve**. When the tote is empty, get the next one.

#### Problem Solve and the Scan station

**Problem Solve** is the queue of stock that couldn't go straight to a bin: damaged at the dock, or nothing suitable to put it in. It shows open cases (oldest first) and recently resolved ones. A supervisor can resolve a case from the table: choose what happens to the units and add a note (an RMA number, say). The choices are:

- **Restow** sends the units back to stow.
- **Return to vendor, liquidate, donate** and **dispose** take them out of the building.

The **Scan station** is the same job done at the bench, item in hand:

1. **Scan the item** (or press **Simulate scan** to pick one). The product's details appear (size, weight, handling) with the open cases for that SKU.
2. **Choose how many units** with the stepper, then **choose what happens to them**. A partial quantity splits the case: the rest stays open.
3. If the item came here because no bin could take it, **Restow** warns that it may come straight back.
4. **Confirm.** The case closes and the units are on their way; the result is added to the session list.

Linking to `/problem-solve/scan?sku=<sku>` opens the station with that item already scanned.

#### Storage

How full the building is, from stow's point of view: bins in use, and volume and weight used. Below that, every floor and zone with bins occupied and volume and weight fill bars, so you can see which zones are close to full.

#### Inventory

- **Stock tiles:** units on hand and reserved (promised to orders, not yet picked), SKUs stocked, bins occupied, and movements per minute.
- **Exception tiles:**
  - **Backordered orders:** orders waiting for stock.
  - **Bins on hold:** bins waiting for a count; nothing new is reserved from them.
  - **Replacements waiting:** short-picked units with no stock anywhere to re-pick from.
- **Stock by SKU:** searchable by SKU prefix.
- **Recent movements:** the ledger. Each change to stock in a bin says why it happened (stow, pick, or an adjustment from a count) and what the SKU's total was afterwards.
- **Backorders:** waiting orders, oldest first.

#### Orders

- **Tiles:** totals by status, orders placed per minute, and the oldest order still waiting for stock.
- **Status tabs:** placed, backordered, allocated, picking, picked, packed, shipped.
- **Expanding an order** shows its whole story:
  - the lines ordered, with product names, and any installation or recycling booked;
  - what was short, if it was backordered;
  - which bins each line was reserved in;
  - the picker and every tote it went into;
  - any short picks being re-picked from other bins (marked with a *Short pick* badge on the row);
  - its packages: box, carrier, tracking number, weight, and the trailer it left on.

#### Picking and the Pick station

**Picking** is the supervisor's view:

- **Tiles:** orders and units waiting to be picked, how long the oldest has waited, pickers on the floor, units picked per minute, and short picks (orders waiting for replacement stock, and how many have none anywhere).
- **Active pick lists:** each picker's progress, tote by tote.
- **Completed lists and recent picks.** A short pick shows how many were found ("Short · 1 found").

The **Pick station** is a picker's handheld:

1. **Get pick list.** You get up to 8 whole orders, each in its own tote on your cart, with every bin visit sorted into one walk through the building.
2. **Go to the bin** shown in large type. The screen shows the product and SKU, how many to pick, and which tote to put them in.
3. **Scan the bin or the item** (or press **Picked**). The pick is confirmed and the next bin appears. **Next on the route** shows what's coming, and the **Cart** panel shows each tote filling up.
4. **If the bin doesn't have enough**, press **Can't find all**. Either enter how many you did find and press **Report N found**, or press **Bin empty (0)** if there were none. A banner confirms that the missing units will be re-picked from another bin and this bin will be counted. The task shows in amber as "1/3 found".
5. **Pick list complete** shows a summary, including any units short. Then **Get next pick list**.

#### ICQA and the Count station

**ICQA** (inventory control and quality assurance) is where the books are kept honest:

- **Tiles:** counts to do and in progress, counts done in the last hour, accuracy (the share of counts that matched the books), and units written off or found.
- **Counts to do:** each bin and SKU waiting to be counted, how many short picks it covers and how long it has waited. The bin stays on hold until it's counted.
- **Recently counted:** what was counted against what the books said, and the variance (red for units lost, green for units found).
- **Re-picks waiting for stock:** orders whose short-picked units can't be re-picked anywhere yet.

The **Count station** is a counter's handheld:

1. **Get count.** You get the oldest count waiting.
2. **Go to the bin** and confirm you're there: scan the bin label, or press **I'm at the bin**. A wrong bin is caught.
3. **Count every unit of the item** and enter the number (or press **Bin empty (0)**). The count is **blind**: the station never shows how many the books expect, so the count can't be nudged towards the expected answer. The box starts empty, so you can't submit by accident.
4. **Submit count.** A moment later the station shows what inventory did with it: "Inventory corrected by −2" or "Count matched the books". The bin is released, and orders waiting for that item are retried.
5. **Get next count.**

#### Packing and the Pack station

**Packing** shows the queue:

- **Tiles:** orders and units waiting to be packed, packers working, orders and packages per minute, and how long the oldest order has waited.
- **Which boxes have been used in the last hour.**
- **Orders being packed, and who has them.**
- **The waiting queue, and recent packages:** box, carrier, tracking number, weight, and fragile or hazmat flags.

The **Pack station** is a packer's bench:

1. **Get next order.** You get the oldest picked order.
2. **Bring the totes.** Every tote the order was picked into is listed with its items (two or more if part of it was re-picked after a short pick). Scan each tote, or press **Here** next to it. A tote from another order is caught.
3. **Pack.** Once every tote is in, the station shows the boxes to use. For example, "Package 1 of 2: Box C (450×350×250 mm)", with exactly what goes in it, its estimated weight and carrier. A **Fragile: add padding** or **Hazmat label** note appears where needed.
4. **Packed — print labels.** A label appears for each package: carrier, tracking number, order, weight and box. The packages go on the conveyor to shipping.
5. **Get next order.**

#### Shipping

The dock:

- **Tiles:** packages and trailers at the doors, packed orders still waiting for a trailer, and orders, packages and trailers that left in the last hour.
- **One card per dock door** (Amazon Logistics, and the two-person large-item partner) with the trailer loading there. The partner's card also counts the installations and old-appliance collections booked on its trailer. Each card shows how full it is (packages out of capacity), its weight, and a countdown to when it leaves.
  - **Dispatch now** sends a trailer off early, for example when the carrier arrives.
  - A trailer also leaves by itself when it's full, or when its time at the door is up.
- **Recent departures:** each trailer with its door, packages, weight and why it left (full, scheduled or dispatched). Click a trailer to see every package on it.

#### Catalog

Every product: SKU and barcode, brand, model and variant, category, size, weight, storage temperature, handling (fragile, hazmat) and the version of its details. Searchable by brand, model, name, SKU or barcode. An import that lists a SKU twice uses the first row and skips the rest with a warning; otherwise both would become the same new version and the services' copies could disagree with the catalog.

#### Kafka

Every topic and partition: how far each consumer group has got and how far behind it is (lag = latest offset − committed offset). Use it to see which service is falling behind and on which partition.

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
  | delivery-service | 8101 |

- **Local only by default.** Nothing here has logins, so every service listens on `127.0.0.1` (`BIND_ADDRESS`; the container image sets `0.0.0.0`), and the compose file publishes MongoDB, Kafka and the tools on `127.0.0.1` only. Every HTTP server refuses requests that would change something when the browser says they come from another site (`Sec-Fetch-Site`, or `Origin` against `Host`), so a page elsewhere can't use your browser to act on the warehouse. Reads, and clients that aren't browsers (curl, the simulation), are unaffected.
- **Structured logs.** `LOG_FORMAT=json` writes one JSON object per line, for Loki, Elasticsearch or CloudWatch. Filter with `RUST_LOG` (default `info`).
- **Configuration through environment variables:** `MONGODB_URI`, `KAFKA_BROKERS`, `KAFKA_REPLICATION_FACTOR`, `KAFKA_RETRY_MINUTES`, `BIND_ADDRESS`, `WAREHOUSE_CONFIG`, `CATALOG_CSV`. On Kubernetes, the site config is a ConfigMap mounted into the setup Jobs and every Deployment.

### Running on Kubernetes (kind)

```sh
deploy/kind/up.sh                     # cluster, operators (Strimzi, MongoDB, KEDA), Kafka, MongoDB, image, chart
kubectl -n warehouse get pods

# The building runs all the time (the warehouse-sim Deployment, on the real clock)
kubectl -n warehouse logs deploy/warehouse-sim -f
# A quick look instead: a day in 24 minutes from 06:00 (warehouseSim.speed, .start, .hours)
helm upgrade warehouse deploy/helm/warehouse -n warehouse --reuse-values \
  --set warehouseSim.speed=60 --set warehouseSim.start=06:00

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
- single-SKU locations take only one product;
- locations kept for large items (`large_items_only`, such as the 180 floor lanes for appliances and furniture) take only products over 23 kg or longer than 1 m, so random stow doesn't fill them with small things.

Units that could never fit anywhere, or that find every suitable location full, go to Problem Solve.

`stow-service setup` reconciles its bins with the layout (re-run it whenever the layout changes):

- new bins are added;
- changed labels and capacities are updated;
- bins removed from the layout are deactivated, never deleted, and a warning is logged if they still hold stock.

An invalid layout (bad ranges, duplicate bin IDs, unknown placeholders, zero capacity) fails `setup` before anything is changed, and pick-service (which reads the layout for its walking routes) won't start with one.

Products come from [`seed/products.csv`](seed/products.csv), or set `CATALOG_CSV`. `catalog-service import` registers new products and publishes a new version of any that changed.

The seed catalog is about 300 consumer-tech products of the kind a UK fulfilment centre ships: phones, tablets, laptops, TVs, audio, wearables, gaming, cameras, smart home, accessories, small appliances, and installable large appliances (fridge-freezers, washing machines, dishwashers, cookers). Each row has:

| Column | Meaning |
|---|---|
| `sku` | ASIN-style ID: 10 digits or upper-case letters, e.g. `B0E4ADGGE5`. Every service, event and API uses this as the product's ID. |
| `brand`, `model`, `variant` | Make, model and variant (storage, colour or size). |
| `ean` | EAN-13 barcode. The import refuses a row with a wrong check digit. |
| `name` | Full display name. |
| `length_mm`, `width_mm`, `height_mm`, `weight_g` | Size and weight of the retail box. |
| `temperature`, `hazmat_class`, `fragile`, `category` | Handling. `UN3480` marks loose lithium batteries and power banks; `UN3481` marks battery-first equipment such as power stations. Both go to the dangerous-goods cage. |

The models are real products, but the ASINs and EANs are made up. The EANs use GS1's 200–299 range, which is reserved for internal use, so they can't clash with a real barcode. The order of the rows is the sales rank: `warehouse-sim` orders the first rows most often.

Building needs `cmake` (`brew install cmake`) for librdkafka. Services connect to `mongodb://localhost:27017/?directConnection=true` and `localhost:9092` by default. Override these with `MONGODB_URI` and `KAFKA_BROKERS`.
