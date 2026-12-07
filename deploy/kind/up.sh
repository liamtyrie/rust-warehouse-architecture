#!/usr/bin/env bash
# Brings up the whole warehouse on a local kind cluster. Safe to re-run: each step only changes
# what's missing or different, and re-running rebuilds and rolls out the services.
#
#   deploy/kind/up.sh                 # everything
#   SKIP_BUILD=1 deploy/kind/up.sh    # reuse the last image (e.g. after editing values only)
#   CONTAINER_CLI=podman deploy/kind/up.sh   # use podman for the image and the kind node
#
# Needs: docker (or podman), kind, helm, kubectl. Nothing is pushed to a registry: the image is loaded
# straight into the kind node.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CLUSTER=warehouse
NS=warehouse
STRIMZI_VERSION=1.3.1
MONGODB_OPERATOR_VERSION=1.17.0
KEDA_VERSION=2.21.1

CLI="${CONTAINER_CLI:-docker}"
# kind's own switch for its node runtime; follow CONTAINER_CLI unless set explicitly.
if [[ "$CLI" == podman ]]; then
  export KIND_EXPERIMENTAL_PROVIDER="${KIND_EXPERIMENTAL_PROVIDER:-podman}"
fi

step() { printf '\n==> %s\n' "$*"; }

# Every kubectl/helm call names the kind cluster's context explicitly, so this script can never
# act on another cluster in your kubeconfig, whatever the current context is.
CONTEXT="kind-$CLUSTER"
k() { kubectl --context "$CONTEXT" "$@"; }
h() { helm --kube-context "$CONTEXT" "$@"; }

step "Cluster"
if ! kind get clusters | grep -qx "$CLUSTER"; then
  kind create cluster --config "$ROOT/deploy/kind/cluster.yaml"
fi
k create namespace "$NS" --dry-run=client -o yaml | k apply -f - >/dev/null

# CPU requests below are kept small so everything fits on a laptop-sized kind node; they're
# reservations for scheduling, not limits.
step "Operators: Strimzi (Kafka), MongoDB, KEDA (autoscaling)"
h upgrade --install strimzi oci://quay.io/strimzi-helm/strimzi-kafka-operator \
  --version "$STRIMZI_VERSION" --namespace strimzi --create-namespace \
  --set "watchNamespaces={$NS}" \
  --set resources.requests.cpu=50m --set resources.requests.memory=256Mi \
  --wait
helm repo add mongodb https://mongodb.github.io/helm-charts --force-update >/dev/null
h upgrade --install mongodb-operator mongodb/mongodb-kubernetes \
  --version "$MONGODB_OPERATOR_VERSION" --namespace "$NS" \
  --set "operator.watchedResources={mongodbcommunity}" \
  --set operator.resources.requests.cpu=50m --set operator.resources.requests.memory=128Mi \
  --wait

helm repo add kedacore https://kedacore.github.io/charts --force-update >/dev/null
h upgrade --install keda kedacore/keda \
  --version "$KEDA_VERSION" --namespace keda --create-namespace \
  --set resources.operator.requests.cpu=20m \
  --set resources.metricServer.requests.cpu=20m \
  --set resources.webhooks.requests.cpu=20m \
  --wait

step "Kafka and MongoDB"
# Generated once and kept in the cluster only.
if ! k -n "$NS" get secret warehouse-mongodb-password >/dev/null 2>&1; then
  k -n "$NS" create secret generic warehouse-mongodb-password \
    --from-literal=password="$(openssl rand -hex 24)" >/dev/null
fi
k apply -f "$ROOT/deploy/kind/kafka.yaml" -f "$ROOT/deploy/kind/mongodb.yaml"
echo "Waiting for Kafka..."
k -n "$NS" wait kafka/warehouse --for=condition=Ready --timeout=10m
echo "Waiting for MongoDB..."
k -n "$NS" wait mongodbcommunity/warehouse-mongodb \
  --for=jsonpath='{.status.phase}'=Running --timeout=10m
until k -n "$NS" get secret warehouse-mongodb-uri >/dev/null 2>&1; do sleep 2; done

TAG="dev-$(date +%Y%m%d%H%M%S)"
if [[ -n "${SKIP_BUILD:-}" ]]; then
  TAG="$(k -n "$NS" get deploy stow-service -o jsonpath='{.spec.template.spec.containers[0].image}' | cut -d: -f2)"
  step "Reusing image warehouse:$TAG"
else
  step "Image warehouse:$TAG"
  "$CLI" build -t "localhost/warehouse:$TAG" "$ROOT"
  # Load via an archive, so the image can be built by a different engine than the one running
  # the kind node.
  ARCHIVE="$(mktemp -t warehouse-image).tar"
  trap 'rm -f "$ARCHIVE"' EXIT
  "$CLI" save -o "$ARCHIVE" "localhost/warehouse:$TAG"
  kind load image-archive "$ARCHIVE" --name "$CLUSTER"
fi

step "Warehouse chart"
# Setup and import run as Jobs before the services start (Helm hooks); a failed Job fails
# the release.
h upgrade --install warehouse "$ROOT/deploy/helm/warehouse" \
  --namespace "$NS" \
  -f "$ROOT/deploy/helm/warehouse/values-local.yaml" \
  --set image.tag="$TAG" \
  --set-file site.config="$ROOT/config/warehouse.toml" \
  --set-file catalog.productsCsv="$ROOT/seed/products.csv" \
  --wait --timeout 10m

k -n "$NS" get pods
