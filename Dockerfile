# One image holding every service and tool. Each Kubernetes object chooses the binary and
# subcommand it runs (e.g. `stow-service setup` as a Job, `stow-service run` as a Deployment), so
# there's a single image to build, scan and promote.
#
#   docker build -t warehouse:dev .   (or podman build)

# The dashboard (client/), served by warehouse-api.
FROM docker.io/oven/bun:1 AS ui
WORKDIR /ui
COPY client/package.json client/bun.lock ./
RUN bun install --frozen-lockfile
COPY client/ ./
RUN bun run build

FROM rust:1.100-trixie AS build
# librdkafka is compiled from source (cmake-build) with SSL and SASL support.
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake libssl-dev libsasl2-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY . .
# Cache mounts keep the registry and compiled dependencies between builds, so a code change
# doesn't rebuild librdkafka and the MongoDB driver from scratch.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked \
        -p catalog-service -p inbound-relay -p stow-service -p inventory-service \
        -p problem-solve-service -p order-service -p pick-service -p icqa-service \
        -p pack-service -p ship-service -p delivery-service \
        -p warehouse-api -p warehouse-sim -p warehouse-ops \
    && mkdir /out \
    && cp target/release/catalog-service target/release/inbound-relay \
          target/release/stow-service target/release/inventory-service \
          target/release/problem-solve-service target/release/order-service \
          target/release/pick-service target/release/icqa-service \
          target/release/pack-service target/release/ship-service \
          target/release/delivery-service \
          target/release/warehouse-api target/release/warehouse-sim \
          target/release/warehouse-ops /out/

FROM debian:trixie-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libssl3t64 libsasl2-2 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home warehouse
COPY --from=build /out/ /usr/local/bin/
COPY --from=ui /ui/dist/ /usr/share/warehouse/dashboard/
# Defaults baked in; Kubernetes mounts its own versions over these from ConfigMaps.
COPY config/warehouse.toml /etc/warehouse/warehouse.toml
COPY config/warehouse-sim.toml /etc/warehouse/warehouse-sim.toml
COPY config/delivery.toml /etc/warehouse/delivery.toml
COPY seed/ /etc/warehouse/seed/
ENV WAREHOUSE_CONFIG=/etc/warehouse/warehouse.toml \
    SIM_CONFIG=/etc/warehouse/warehouse-sim.toml \
    DELIVERY_CONFIG=/etc/warehouse/delivery.toml \
    CATALOG_CSV=/etc/warehouse/seed/products.csv \
    INBOUND_CSV=/etc/warehouse/seed/inbound-stock.csv \
    LOG_FORMAT=json
USER 10001
