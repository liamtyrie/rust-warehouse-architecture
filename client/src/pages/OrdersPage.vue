<script setup lang="ts">
import { ChevronRight, MapPin, PackageSearch } from '@lucide/vue'
import { useIntervalFn } from '@vueuse/core'
import { computed, ref } from 'vue'
import { RouterLink } from 'vue-router'
import type { Order, OrderStatus } from '@/api/types'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import StatTile from '@/components/StatTile.vue'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Tabs, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { useOrders, useOrderSummary, useProductNames } from '@/composables/queries'
import { dateTime, duration, fmt, time } from '@/lib/format'
import { orderStatusLabel, orderStatusTone, shortId, totalUnits } from '@/lib/orders'
import { carrierLabel, carrierTone, serviceLabel, serviceTone, weight } from '@/lib/outbound'

const summary = useOrderSummary()
const { names } = useProductNames()

const filter = ref<'all' | OrderStatus>('all')
const orders = useOrders(computed(() => (filter.value === 'all' ? undefined : filter.value)), 50)

const filters: { value: 'all' | OrderStatus; label: string }[] = [
  { value: 'all', label: 'All' },
  { value: 'placed', label: 'Placed' },
  { value: 'backordered', label: 'Backordered' },
  { value: 'allocated', label: 'Allocated' },
  { value: 'picking', label: 'Picking' },
  { value: 'picked', label: 'Picked' },
  { value: 'packed', label: 'Packed' },
  { value: 'shipped', label: 'Shipped' },
]

// Expanded rows survive polling because they're keyed by order id.
const expanded = ref(new Set<string>())
function toggle(id: string) {
  const next = new Set(expanded.value)
  if (next.has(id)) next.delete(id)
  else next.add(id)
  expanded.value = next
}

const now = ref(Date.now())
useIntervalFn(() => (now.value = Date.now()), 5000)
const age = (iso: string) => duration(Math.max(0, (now.value - new Date(iso).getTime()) / 1000))

/** Two-person parcels are tracked through the partner's hub. */
const twoPerson = (order: Order) => order.packages?.some((p) => p.carrier === 'two_person') ?? false
const trackLink = (order: Order) => ({ path: '/delivery/track', query: { q: order.order_id } })

const nameOf = (order: Order, sku: number) =>
  order.lines.find((l) => l.sku === sku)?.name ?? names.value.get(sku) ?? '–'
</script>

<template>
  <PageHeader
    title="Orders"
    description="Customer orders, and whether inventory could reserve stock for them."
  />

  <ErrorBanner v-if="summary.error.value" :error="summary.error.value" title="Orders unavailable" />

  <div class="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-5">
    <StatTile label="Orders" :loading="summary.isPending.value" :value="fmt(summary.data.value?.total)" />
    <StatTile
      label="Allocated"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.by_status.allocated)"
      :hint="summary.data.value ? `${fmt(summary.data.value.allocated_last_minute)} in the last minute` : undefined"
    />
    <StatTile
      label="Backordered"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.by_status.backordered)"
      :hint="summary.data.value?.by_status.backordered ? 'Waiting for stock' : 'None waiting for stock'"
      :warn="(summary.data.value?.by_status.backordered ?? 0) > 0"
    />
    <StatTile label="Placed / min" :loading="summary.isPending.value" :value="fmt(summary.data.value?.placed_last_minute)" />
    <StatTile
      label="Oldest waiting"
      :loading="summary.isPending.value"
      :value="summary.data.value?.oldest_waiting_secs == null ? 'none' : duration(summary.data.value.oldest_waiting_secs)"
      hint="Placed or backordered"
    />
  </div>

  <Card>
    <CardHeader class="flex flex-row flex-wrap items-center justify-between gap-2">
      <div>
        <CardTitle>Orders</CardTitle>
        <CardDescription>Newest first. Expand a row for its lines, bins or shortages.</CardDescription>
      </div>
      <Tabs v-model="filter">
        <TabsList>
          <TabsTrigger v-for="f in filters" :key="f.value" :value="f.value">
            {{ f.label }}
            <span v-if="f.value !== 'all' && summary.data.value" class="text-muted-foreground ml-1 font-mono text-xs">
              {{ fmt(summary.data.value.by_status[f.value]) }}
            </span>
          </TabsTrigger>
        </TabsList>
      </Tabs>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="orders.error.value" :error="orders.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead class="w-8" />
            <TableHead>Placed</TableHead>
            <TableHead>Order</TableHead>
            <TableHead>Customer</TableHead>
            <TableHead>Deliver to</TableHead>
            <TableHead class="text-right">Lines</TableHead>
            <TableHead class="text-right">Units</TableHead>
            <TableHead>Status</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <template v-for="order in orders.data.value ?? []" :key="order.order_id">
            <TableRow class="cursor-pointer" @click="toggle(order.order_id)">
              <TableCell>
                <button
                  type="button"
                  class="text-muted-foreground hover:text-foreground"
                  :aria-expanded="expanded.has(order.order_id)"
                  :aria-label="expanded.has(order.order_id) ? 'Collapse order' : 'Expand order'"
                  @click.stop="toggle(order.order_id)"
                >
                  <ChevronRight class="size-4 transition-transform" :class="expanded.has(order.order_id) ? 'rotate-90' : ''" />
                </button>
              </TableCell>
              <TableCell class="text-muted-foreground text-xs" :title="dateTime(order.placed_at)">{{ time(order.placed_at) }}</TableCell>
              <TableCell class="font-mono text-xs" :title="order.order_id">{{ shortId(order.order_id) }}</TableCell>
              <TableCell class="font-mono text-xs">{{ order.customer_id }}</TableCell>
              <TableCell class="text-xs">
                <template v-if="order.delivery_address">
                  {{ order.delivery_address.town }} <span class="font-mono">{{ order.delivery_address.postcode }}</span>
                </template>
                <span v-else class="text-muted-foreground">–</span>
              </TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(order.lines.length) }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(totalUnits(order.lines)) }}</TableCell>
              <TableCell>
                <Badge variant="secondary" :class="orderStatusTone[order.status]">{{ orderStatusLabel[order.status] }}</Badge>
                <Badge
                  v-if="order.replacements?.length"
                  variant="outline"
                  class="ml-1 border-amber-500/50 text-amber-700 dark:text-amber-400"
                  :title="`${order.replacements.length} short pick(s) being re-picked`"
                >
                  Short pick
                </Badge>
                <RouterLink
                  v-if="twoPerson(order)"
                  :to="trackLink(order)"
                  class="text-muted-foreground hover:text-foreground ml-2 inline-flex items-center gap-1 text-xs hover:underline"
                  title="Track the two-person delivery"
                  @click.stop
                >
                  <PackageSearch class="size-3.5" /> Track
                </RouterLink>
              </TableCell>
            </TableRow>

            <TableRow v-if="expanded.has(order.order_id)" class="bg-muted/30 hover:bg-muted/30">
              <TableCell />
              <TableCell colspan="7" class="py-3">
                <div class="grid gap-4 lg:grid-cols-2">
                  <!-- Delivery address -->
                  <div v-if="order.delivery_address" class="text-xs lg:col-span-2">
                    <div class="text-muted-foreground mb-1 font-medium uppercase">Deliver to</div>
                    <div class="flex flex-wrap items-center gap-x-4 gap-y-1">
                      <span class="flex items-center gap-1.5">
                        <MapPin class="size-3.5" />
                        {{ order.delivery_address.name }}, {{ order.delivery_address.line1 }}, {{ order.delivery_address.town }}
                        <span class="font-mono">{{ order.delivery_address.postcode }}</span>
                      </span>
                      <RouterLink v-if="twoPerson(order)" :to="trackLink(order)" class="inline-flex items-center gap-1 hover:underline">
                        <PackageSearch class="size-3.5" /> Track the two-person delivery
                      </RouterLink>
                    </div>
                  </div>

                  <!-- Lines -->
                  <div>
                    <div class="text-muted-foreground mb-1 text-xs font-medium uppercase">Lines</div>
                    <table class="w-full text-xs">
                      <tbody>
                        <tr v-for="line in order.lines" :key="line.sku" class="border-b last:border-0">
                          <td class="py-1 pr-2 font-mono">{{ line.sku }}</td>
                          <td class="max-w-56 py-1 pr-2">
                            <span class="block truncate">{{ line.name || names.get(line.sku) || '–' }}</span>
                            <span v-if="line.services?.length" class="mt-0.5 flex flex-wrap gap-1">
                              <Badge v-for="svc in line.services" :key="svc" variant="secondary" :class="serviceTone[svc]">
                                {{ serviceLabel[svc] }}
                              </Badge>
                            </span>
                          </td>
                          <td class="py-1 text-right font-mono tabular-nums">× {{ fmt(line.quantity) }}</td>
                        </tr>
                      </tbody>
                    </table>
                  </div>

                  <!-- Allocation -->
                  <div v-if="['allocated', 'picking', 'picked', 'packed', 'shipped'].includes(order.status) && order.allocation">
                    <div class="text-muted-foreground mb-1 text-xs font-medium uppercase">
                      Pick from
                      <span v-if="order.allocated_at" class="normal-case">· allocated {{ time(order.allocated_at) }}</span>
                    </div>
                    <div v-for="line in order.allocation" :key="line.sku" class="mb-1.5 text-xs">
                      <span class="font-mono">{{ line.sku }}</span>
                      <span class="text-muted-foreground"> {{ nameOf(order, line.sku) }}</span>
                      <div class="mt-0.5 flex flex-wrap gap-1">
                        <Badge v-for="bin in line.bins" :key="bin.bin_id" variant="outline" class="font-mono text-[11px]">
                          {{ bin.bin_id }} × {{ fmt(bin.quantity) }}
                        </Badge>
                      </div>
                    </div>
                  </div>

                  <!-- Shortages -->
                  <div v-else-if="order.status === 'backordered' && order.shortages?.length">
                    <div class="text-muted-foreground mb-1 text-xs font-medium uppercase">Short</div>
                    <table class="w-full text-xs">
                      <thead class="text-muted-foreground">
                        <tr>
                          <th class="pb-1 text-left font-normal">SKU</th>
                          <th class="pb-1 text-left font-normal">Product</th>
                          <th class="pb-1 text-right font-normal">Requested</th>
                          <th class="pb-1 text-right font-normal">Available</th>
                        </tr>
                      </thead>
                      <tbody>
                        <tr v-for="s in order.shortages" :key="s.sku" class="border-t">
                          <td class="py-1 pr-2 font-mono">{{ s.sku }}</td>
                          <td class="max-w-40 truncate py-1 pr-2">{{ nameOf(order, s.sku) }}</td>
                          <td class="py-1 text-right font-mono tabular-nums">{{ fmt(s.requested) }}</td>
                          <td class="py-1 text-right font-mono text-amber-600 tabular-nums dark:text-amber-400">{{ fmt(s.available) }}</td>
                        </tr>
                      </tbody>
                    </table>
                    <p class="text-muted-foreground mt-1 text-xs">Waiting for {{ age(order.placed_at) }}.</p>
                  </div>

                  <p v-else-if="order.status === 'placed'" class="text-muted-foreground text-xs">
                    Waiting for inventory to allocate ({{ age(order.placed_at) }}).
                  </p>

                  <!-- Picking -->
                  <div v-if="order.tote_id || order.totes?.length || order.picker_id || order.picked_at" class="text-xs">
                    <div class="text-muted-foreground mb-1 font-medium uppercase">Picking</div>
                    <div class="flex flex-wrap items-center gap-x-4 gap-y-1">
                      <span v-if="order.picker_id">Picker <span class="font-mono">{{ order.picker_id }}</span></span>
                      <span v-if="order.totes?.length" class="flex flex-wrap items-center gap-1">
                        {{ order.totes.length === 1 ? 'Tote' : 'Totes' }}
                        <Badge v-for="tote in order.totes" :key="tote" variant="outline" class="font-mono text-[11px]">{{ tote }}</Badge>
                      </span>
                      <span v-else-if="order.tote_id">Tote <span class="font-mono">{{ order.tote_id }}</span></span>
                      <span v-if="order.picked_at">Picked {{ time(order.picked_at) }}</span>
                      <span v-else-if="order.status === 'picking'" class="text-muted-foreground">In progress</span>
                    </div>
                  </div>

                  <!-- Packing and shipping -->
                  <div v-if="order.packages?.length || order.packed_at" class="text-xs">
                    <div class="text-muted-foreground mb-1 font-medium uppercase">Packages</div>
                    <div class="mb-1.5 flex flex-wrap items-center gap-x-4 gap-y-1">
                      <span v-if="order.packer_id">Packer <span class="font-mono">{{ order.packer_id }}</span></span>
                      <span v-if="order.packed_at">Packed {{ time(order.packed_at) }}</span>
                      <span v-if="order.shipped_at">Shipped {{ time(order.shipped_at) }}</span>
                      <span v-else-if="order.status === 'packed'" class="text-muted-foreground">Waiting for trailers</span>
                    </div>
                    <table class="w-full">
                      <thead class="text-muted-foreground">
                        <tr>
                          <th class="pb-1 text-left font-normal">Carton</th>
                          <th class="pb-1 text-left font-normal">Carrier</th>
                          <th class="pb-1 text-left font-normal">Tracking</th>
                          <th class="pb-1 text-right font-normal">Weight</th>
                          <th class="pb-1 pl-2 text-left font-normal">Trailer</th>
                        </tr>
                      </thead>
                      <tbody>
                        <tr v-for="p in order.packages" :key="p.package_id" class="border-t">
                          <td class="py-1 pr-2 font-mono">{{ p.carton }}</td>
                          <td class="py-1 pr-2">
                            <Badge variant="secondary" :class="carrierTone[p.carrier]">{{ carrierLabel[p.carrier] }}</Badge>
                          </td>
                          <td class="py-1 pr-2 font-mono">{{ p.tracking_number }}</td>
                          <td class="py-1 text-right font-mono tabular-nums">{{ weight(p.weight_g) }}</td>
                          <td class="py-1 pl-2 font-mono">
                            <span v-if="p.trailer_id" :title="p.trailer_id">{{ shortId(p.trailer_id) }}</span>
                            <span v-else class="text-muted-foreground font-sans">At the dock</span>
                          </td>
                        </tr>
                      </tbody>
                    </table>
                  </div>

                  <!-- Replacements for short picks -->
                  <div v-if="order.replacements?.length" class="text-xs">
                    <div class="text-muted-foreground mb-1 font-medium uppercase">Re-picks after a short pick</div>
                    <table class="w-full">
                      <thead class="text-muted-foreground">
                        <tr>
                          <th class="pb-1 text-left font-normal">SKU</th>
                          <th class="pb-1 text-left font-normal">Product</th>
                          <th class="pb-1 text-right font-normal">Units</th>
                          <th class="pb-1 pl-2 text-left font-normal">Status</th>
                          <th class="pb-1 text-left font-normal">From</th>
                        </tr>
                      </thead>
                      <tbody>
                        <tr v-for="r in order.replacements" :key="r.replacement_id" class="border-t">
                          <td class="py-1 pr-2 font-mono">{{ r.sku }}</td>
                          <td class="max-w-40 truncate py-1 pr-2">{{ nameOf(order, r.sku) }}</td>
                          <td class="py-1 text-right font-mono tabular-nums">{{ fmt(r.quantity) }}</td>
                          <td class="py-1 pl-2">
                            <Badge
                              variant="secondary"
                              :class="
                                r.status === 'allocated'
                                  ? 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400'
                                  : 'bg-amber-500/15 text-amber-600 dark:text-amber-400'
                              "
                              :title="`Updated ${time(r.updated_at)}`"
                            >
                              {{ r.status === 'allocated' ? 'Allocated' : 'Backordered' }}
                            </Badge>
                          </td>
                          <td class="py-1">
                            <div v-if="r.bins?.length" class="flex flex-wrap gap-1">
                              <Badge v-for="bin in r.bins" :key="bin.bin_id" variant="outline" class="font-mono text-[11px]">
                                {{ bin.bin_id }} × {{ fmt(bin.quantity) }}
                              </Badge>
                            </div>
                            <span v-else class="text-muted-foreground">Waiting for stock</span>
                          </td>
                        </tr>
                      </tbody>
                    </table>
                  </div>
                </div>
              </TableCell>
            </TableRow>
          </template>
          <TableRow v-if="orders.data.value && !orders.data.value.length">
            <TableCell colspan="8" class="text-muted-foreground py-6 text-center">
              No {{ filter === 'all' ? '' : orderStatusLabel[filter].toLowerCase() + ' ' }}orders.
            </TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>
</template>
