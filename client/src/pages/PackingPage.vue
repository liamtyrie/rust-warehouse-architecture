<script setup lang="ts">
import { PackageCheck } from '@lucide/vue'
import { useIntervalFn } from '@vueuse/core'
import { computed, ref } from 'vue'
import { RouterLink } from 'vue-router'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import StatTile from '@/components/StatTile.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { usePackingSummary, usePackJobs, useRecentPackages } from '@/composables/queries'
import { dateTime, duration, fmt, pct, time } from '@/lib/format'
import { shortId } from '@/lib/orders'
import {
  cartonLabel,
  cartons,
  carrierLabel,
  carrierRule,
  carrierTone,
  dimensions,
  fragileTone,
  hazmatTone,
  weight,
} from '@/lib/outbound'

const summary = usePackingSummary()
const waiting = usePackJobs('waiting', 50)
const packing = usePackJobs('packing', 50)
const recent = useRecentPackages(20)

/** Packages per carton in the last hour, smallest carton first, scaled to the busiest. */
const cartonUse = computed(() => {
  const used = summary.data.value?.cartons_last_hour ?? {}
  const rows = cartons.map((code) => ({ code, count: used[code] ?? 0 }))
  const max = Math.max(0, ...rows.map((r) => r.count))
  const total = rows.reduce((n, r) => n + r.count, 0)
  return { rows, max, total }
})

// Keep ages ticking between polls.
const now = ref(Date.now())
useIntervalFn(() => (now.value = Date.now()), 5000)
const age = (iso: string | null) => (iso ? duration(Math.max(0, (now.value - new Date(iso).getTime()) / 1000)) : '–')
</script>

<template>
  <PageHeader
    title="Packing"
    description="Fully picked orders queue for pack: a packer brings the order's totes, packs the recommended cartons and prints the labels."
  >
    <Button as-child>
      <RouterLink to="/packing/station"><PackageCheck /> Pack station</RouterLink>
    </Button>
  </PageHeader>

  <ErrorBanner v-if="summary.error.value" :error="summary.error.value" title="Packing unavailable" />

  <div class="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
    <StatTile
      label="Waiting orders"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.waiting_orders)"
      hint="Picked, not claimed by a packer"
      :warn="(summary.data.value?.waiting_orders ?? 0) > 0 && (summary.data.value?.active_packers ?? 0) === 0"
    />
    <StatTile label="Waiting units" :loading="summary.isPending.value" :value="fmt(summary.data.value?.waiting_units)" />
    <StatTile
      label="Packing"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.packing)"
      hint="Orders at a pack station"
    />
    <StatTile label="Active packers" :loading="summary.isPending.value" :value="fmt(summary.data.value?.active_packers)" />
    <StatTile
      label="Packed / min"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.orders_packed_last_minute)"
      :hint="summary.data.value ? `${fmt(summary.data.value.packages_last_minute)} packages / min` : undefined"
    />
    <StatTile
      label="Oldest waiting"
      :loading="summary.isPending.value"
      :value="summary.data.value?.oldest_waiting_secs == null ? 'none' : duration(summary.data.value.oldest_waiting_secs)"
    />
  </div>

  <div class="grid gap-4 lg:grid-cols-2">
    <!-- Being packed -->
    <Card class="gap-3">
      <CardHeader>
        <CardTitle>Being packed</CardTitle>
        <CardDescription>Orders claimed by a packer, oldest first.</CardDescription>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="packing.error.value" :error="packing.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Packer</TableHead>
              <TableHead>Order</TableHead>
              <TableHead>Totes</TableHead>
              <TableHead class="text-right">Units</TableHead>
              <TableHead class="text-right">For</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="job in packing.data.value ?? []" :key="job.order_id">
              <TableCell>
                <Badge variant="secondary" class="bg-sky-500/15 font-mono text-sky-600 dark:text-sky-400">
                  {{ job.packer_id ?? '–' }}
                </Badge>
              </TableCell>
              <TableCell class="font-mono text-xs" :title="job.order_id">{{ shortId(job.order_id) }}</TableCell>
              <TableCell>
                <div class="flex flex-wrap gap-1">
                  <Badge v-for="tote in job.totes" :key="tote" variant="outline" class="font-mono text-[11px]">{{ tote }}</Badge>
                </div>
              </TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(job.units) }}</TableCell>
              <TableCell class="text-right font-mono text-xs tabular-nums" :title="dateTime(job.claimed_at)">
                {{ age(job.claimed_at) }}
              </TableCell>
            </TableRow>
            <TableRow v-if="packing.data.value && !packing.data.value.length">
              <TableCell colspan="5" class="text-muted-foreground py-6 text-center">Nobody is packing right now.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>

    <!-- Cartons -->
    <Card class="gap-3">
      <CardHeader>
        <CardTitle>Cartons used</CardTitle>
        <CardDescription>
          Packages in the last hour by carton: the smallest that fits by size, volume and weight.
          <span v-if="summary.data.value" class="font-mono">{{ fmt(cartonUse.total) }}</span>
          <template v-if="summary.data.value"> in total.</template>
        </CardDescription>
      </CardHeader>
      <CardContent class="space-y-2">
        <div v-for="row in cartonUse.rows" :key="row.code" class="flex items-center gap-3 text-sm">
          <span class="w-28 shrink-0">
            <span class="font-mono font-medium">{{ row.code }}</span>
            <span class="text-muted-foreground text-xs"> {{ row.code === 'SIOC' ? 'own box' : cartonLabel[row.code] }}</span>
          </span>
          <div class="bg-muted h-2 flex-1 overflow-hidden rounded-full">
            <div
              class="h-full rounded-full bg-indigo-500 transition-all"
              :style="{ width: `${pct(row.count, cartonUse.max)}%` }"
            />
          </div>
          <span class="w-10 text-right font-mono tabular-nums" :class="row.count ? '' : 'text-muted-foreground'">
            {{ fmt(row.count) }}
          </span>
        </div>
      </CardContent>
    </Card>
  </div>

  <!-- Queue -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Waiting to pack</CardTitle>
      <CardDescription>Fully picked orders, oldest first. Every tote has to come to the pack station.</CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="waiting.error.value" :error="waiting.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Order</TableHead>
            <TableHead>Totes</TableHead>
            <TableHead class="text-right">Units</TableHead>
            <TableHead>Picked</TableHead>
            <TableHead class="text-right">Waiting for</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="job in waiting.data.value ?? []" :key="job.order_id">
            <TableCell class="font-mono text-xs" :title="job.order_id">{{ shortId(job.order_id) }}</TableCell>
            <TableCell>
              <div class="flex flex-wrap gap-1">
                <Badge v-for="tote in job.totes" :key="tote" variant="outline" class="font-mono text-[11px]">{{ tote }}</Badge>
              </div>
            </TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(job.units) }}</TableCell>
            <TableCell class="text-muted-foreground text-xs" :title="dateTime(job.picked_at)">{{ time(job.picked_at) }}</TableCell>
            <TableCell class="text-right font-mono text-xs tabular-nums">{{ age(job.picked_at) }}</TableCell>
          </TableRow>
          <TableRow v-if="waiting.data.value && !waiting.data.value.length">
            <TableCell colspan="5" class="text-muted-foreground py-6 text-center">Nothing waiting to pack.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>

  <!-- Recent packages -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Recently packed</CardTitle>
      <CardDescription>
        Each package gets a carrier and a tracking number on its label, then goes to its carrier's trailer.
        {{ carrierRule }}
      </CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="recent.error.value" :error="recent.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Packed</TableHead>
            <TableHead>Packer</TableHead>
            <TableHead>Order</TableHead>
            <TableHead>Carton</TableHead>
            <TableHead>Carrier</TableHead>
            <TableHead>Tracking</TableHead>
            <TableHead class="text-right">Items</TableHead>
            <TableHead class="text-right">Weight</TableHead>
            <TableHead />
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="p in recent.data.value ?? []" :key="p.package_id ?? `${p.order_id}-${p.tracking_number}`">
            <TableCell class="text-muted-foreground text-xs" :title="dateTime(p.packed_at)">{{ time(p.packed_at) }}</TableCell>
            <TableCell class="font-mono text-xs">{{ p.packer_id }}</TableCell>
            <TableCell class="font-mono text-xs" :title="p.order_id">{{ shortId(p.order_id) }}</TableCell>
            <TableCell class="text-xs" :title="dimensions(p)">
              <span class="font-mono font-medium">{{ p.carton }}</span>
            </TableCell>
            <TableCell>
              <Badge variant="secondary" :class="carrierTone[p.carrier]">{{ carrierLabel[p.carrier] }}</Badge>
            </TableCell>
            <TableCell class="font-mono text-xs">{{ p.tracking_number ?? '–' }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">
              {{ fmt(p.items.reduce((n, i) => n + i.quantity, 0)) }}
            </TableCell>
            <TableCell class="text-right font-mono text-xs tabular-nums">{{ weight(p.weight_g) }}</TableCell>
            <TableCell>
              <div class="flex gap-1">
                <Badge v-if="p.fragile" variant="secondary" :class="fragileTone">Fragile</Badge>
                <Badge v-if="p.hazmat" variant="secondary" :class="hazmatTone">Hazmat</Badge>
              </div>
            </TableCell>
          </TableRow>
          <TableRow v-if="recent.data.value && !recent.data.value.length">
            <TableCell colspan="9" class="text-muted-foreground py-6 text-center">Nothing packed yet.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>
</template>
