<script setup lang="ts">
import { DoorOpen, ScanText, Truck } from '@lucide/vue'
import { useIntervalFn } from '@vueuse/core'
import { ref } from 'vue'
import { RouterLink } from 'vue-router'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import StatTile from '@/components/StatTile.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import {
  useCases,
  useDockSummary,
  useInboundDoors,
  useProductNames,
  useReceiptSummary,
  useRecentReceipts,
  useTrucks,
} from '@/composables/queries'
import { dateTime, duration, fmt, pct, time } from '@/lib/format'

const dock = useDockSummary()
const summary = useReceiptSummary()
const doors = useInboundDoors()
const yard = useTrucks('yard', 50)
const onDock = useCases('on_dock', 50)
const receipts = useRecentReceipts(25)
const { names } = useProductNames()

// Keep ages ticking between polls.
const now = ref(Date.now())
useIntervalFn(() => (now.value = Date.now()), 1000)
const age = (iso: string | null) => (iso ? duration(Math.max(0, (now.value - new Date(iso).getTime()) / 1000)) : '–')
</script>

<template>
  <PageHeader
    title="Receiving"
    description="Trucks back onto the inbound doors, unloaders pull their cases onto the dock, and receivers scan each case's units into a tote for stow."
  >
    <Button as-child>
      <RouterLink to="/receiving/station"><ScanText /> Receive station</RouterLink>
    </Button>
  </PageHeader>

  <ErrorBanner v-if="dock.error.value" :error="dock.error.value" title="Dock unavailable" />

  <div class="grid grid-cols-2 gap-3 md:grid-cols-4">
    <StatTile
      label="Trucks unloading"
      :loading="dock.isPending.value"
      :value="dock.data.value ? `${fmt(dock.data.value.trucks_unloading)} / ${fmt(dock.data.value.doors)}` : undefined"
      hint="At the inbound doors"
    />
    <StatTile
      label="Trucks in the yard"
      :loading="dock.isPending.value"
      :value="fmt(dock.data.value?.trucks_in_yard)"
      :hint="dock.data.value ? `${fmt(dock.data.value.trucks_departed_last_hour)} departed in the last hour` : 'Waiting for a door'"
      :warn="(dock.data.value?.trucks_in_yard ?? 0) > 0"
    />
    <StatTile
      label="Cases on trucks"
      :loading="dock.isPending.value"
      :value="fmt(dock.data.value?.cases_on_trucks)"
      hint="Still to unload"
    />
    <StatTile
      label="Cases on the dock"
      :loading="dock.isPending.value"
      :value="fmt(dock.data.value?.cases_on_dock)"
      :hint="
        dock.data.value
          ? dock.data.value.oldest_on_dock_secs == null
            ? 'Nothing waiting'
            : `Oldest waiting ${duration(dock.data.value.oldest_on_dock_secs)}`
          : undefined
      "
      :warn="(dock.data.value?.cases_on_dock ?? 0) > 0 && (dock.data.value?.active_receivers ?? 0) === 0"
    />
    <StatTile
      label="Being received"
      :loading="dock.isPending.value"
      :value="fmt(dock.data.value?.cases_receiving)"
      :hint="dock.data.value ? `${fmt(dock.data.value.active_receivers)} active receiver(s)` : undefined"
    />
    <StatTile
      label="Received (last hour)"
      :loading="dock.isPending.value"
      :value="fmt(dock.data.value?.cases_received_last_hour)"
      :hint="dock.data.value ? `${fmt(dock.data.value.units_received_last_hour)} units` : 'Cases'"
    />
    <StatTile
      label="Units received"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.units)"
      :hint="summary.data.value ? `${fmt(summary.data.value.receipts)} receipts in total` : undefined"
    />
    <StatTile
      label="Damaged units"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.damaged_units)"
      hint="Sent to Problem Solve at the dock"
      :alert="(summary.data.value?.damaged_units ?? 0) > 0"
    />
  </div>

  <!-- Inbound doors -->
  <ErrorBanner v-if="doors.error.value" :error="doors.error.value" title="Inbound doors unavailable" />
  <div v-else class="grid gap-4 md:grid-cols-2 xl:grid-cols-4">
    <template v-if="doors.isPending.value">
      <Skeleton v-for="i in 4" :key="i" class="h-52 rounded-xl" />
    </template>
    <Card v-for="d in doors.data.value ?? []" :key="d.door" class="gap-3">
      <CardHeader>
        <CardDescription class="flex items-center gap-1.5">
          <DoorOpen class="size-4" /> <span class="font-mono">{{ d.door }}</span>
        </CardDescription>
        <CardTitle class="flex items-center justify-between gap-2">
          <span v-if="d.truck" class="flex items-center gap-1.5 font-mono text-base">
            <Truck class="size-4" /> {{ d.truck.truck_id }}
          </span>
          <span v-else class="text-muted-foreground text-base font-normal">Empty</span>
          <span v-if="d.truck" class="text-muted-foreground text-xs font-normal">
            shipment <span class="font-mono">{{ d.truck.shipment_id }}</span>
          </span>
        </CardTitle>
      </CardHeader>
      <CardContent class="space-y-3">
        <template v-if="d.truck">
          <div class="space-y-1.5">
            <div class="flex items-center justify-between text-xs">
              <span class="text-muted-foreground font-medium uppercase">Unloaded</span>
              <span class="font-mono tabular-nums">{{ fmt(d.truck.cases_unloaded) }} / {{ fmt(d.truck.cases) }} cases</span>
            </div>
            <div class="bg-muted h-2.5 overflow-hidden rounded-full">
              <div
                class="h-full rounded-full bg-sky-500 transition-all"
                :style="{ width: `${pct(d.truck.cases_unloaded, d.truck.cases)}%` }"
              />
            </div>
          </div>
          <div class="space-y-1.5">
            <div class="flex items-center justify-between text-xs">
              <span class="text-muted-foreground font-medium uppercase">Received</span>
              <span class="font-mono tabular-nums">{{ fmt(d.truck.cases_received) }} / {{ fmt(d.truck.cases) }} cases</span>
            </div>
            <div class="bg-muted h-2.5 overflow-hidden rounded-full">
              <div
                class="h-full rounded-full bg-teal-500 transition-all"
                :style="{ width: `${pct(d.truck.cases_received, d.truck.cases)}%` }"
              />
            </div>
          </div>
          <p class="text-muted-foreground text-xs">
            {{ fmt(d.truck.units) }} units · at the door for
            <span :title="dateTime(d.truck.docked_at)">{{ age(d.truck.docked_at) }}</span>
          </p>
        </template>
        <p v-else class="text-muted-foreground text-sm">No truck. The next one in the yard backs on here.</p>
      </CardContent>
    </Card>
    <p
      v-if="doors.data.value && !doors.data.value.length"
      class="text-muted-foreground col-span-full rounded-xl border border-dashed py-10 text-center text-sm"
    >
      No inbound doors configured.
    </p>
  </div>

  <div class="grid gap-4 xl:grid-cols-2">
    <!-- Yard -->
    <Card class="gap-3">
      <CardHeader>
        <CardTitle>In the yard</CardTitle>
        <CardDescription>Trucks waiting for a free door, oldest first.</CardDescription>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="yard.error.value" :error="yard.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Truck</TableHead>
              <TableHead>Shipment</TableHead>
              <TableHead class="text-right">Cases</TableHead>
              <TableHead class="text-right">Units</TableHead>
              <TableHead>Arrived</TableHead>
              <TableHead class="text-right">Waiting for</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="t in yard.data.value ?? []" :key="t.truck_id">
              <TableCell class="font-mono text-xs">{{ t.truck_id }}</TableCell>
              <TableCell class="font-mono">{{ t.shipment_id }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(t.cases) }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(t.units) }}</TableCell>
              <TableCell class="text-muted-foreground text-xs" :title="dateTime(t.arrived_at)">{{ time(t.arrived_at) }}</TableCell>
              <TableCell class="text-right font-mono text-xs tabular-nums">{{ age(t.arrived_at) }}</TableCell>
            </TableRow>
            <TableRow v-if="yard.data.value && !yard.data.value.length">
              <TableCell colspan="6" class="text-muted-foreground py-6 text-center">The yard is empty.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>

    <!-- On the dock -->
    <Card class="gap-3">
      <CardHeader>
        <CardTitle>On the dock</CardTitle>
        <CardDescription>Unloaded cases waiting for a receiver, oldest first. Receivers take the top one.</CardDescription>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="onDock.error.value" :error="onDock.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Case</TableHead>
              <TableHead>SKU</TableHead>
              <TableHead>Product</TableHead>
              <TableHead class="text-right">Qty</TableHead>
              <TableHead>Truck</TableHead>
              <TableHead>Unloader</TableHead>
              <TableHead class="text-right">Waiting for</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="c in onDock.data.value ?? []" :key="c.case_id">
              <TableCell class="font-mono text-xs">{{ c.case_id }}</TableCell>
              <TableCell class="font-mono">{{ c.sku }}</TableCell>
              <TableCell class="max-w-40 truncate">{{ names.get(c.sku) ?? '–' }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(c.quantity) }}</TableCell>
              <TableCell class="font-mono text-xs">{{ c.truck_id }}</TableCell>
              <TableCell class="font-mono text-xs">{{ c.unloaded_by ?? '–' }}</TableCell>
              <TableCell class="text-right font-mono text-xs tabular-nums" :title="dateTime(c.unloaded_at)">
                {{ age(c.unloaded_at) }}
              </TableCell>
            </TableRow>
            <TableRow v-if="onDock.data.value && !onDock.data.value.length">
              <TableCell colspan="7" class="text-muted-foreground py-6 text-center">Nothing waiting on the dock.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>
  </div>

  <!-- Receipts -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Recent receipts</CardTitle>
      <CardDescription>
        Each received case is a receipt plus an ItemsReceived event, written together; its tote then goes to
        <RouterLink to="/stow" class="underline underline-offset-2">stow</RouterLink>.
      </CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="receipts.error.value" :error="receipts.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Time</TableHead>
            <TableHead>Shipment</TableHead>
            <TableHead>Case</TableHead>
            <TableHead>SKU</TableHead>
            <TableHead>Product</TableHead>
            <TableHead class="text-right">Qty</TableHead>
            <TableHead class="text-right">Damaged</TableHead>
            <TableHead>Tote</TableHead>
            <TableHead class="text-right">Receiver</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="r in receipts.data.value ?? []" :key="r.receipt_id">
            <TableCell class="text-muted-foreground text-xs" :title="dateTime(r.received_at)">{{ time(r.received_at) }}</TableCell>
            <TableCell class="font-mono">{{ r.shipment_id }}</TableCell>
            <TableCell class="font-mono text-xs">{{ r.case_id ?? '–' }}</TableCell>
            <TableCell class="font-mono">{{ r.sku }}</TableCell>
            <TableCell class="max-w-40 truncate">{{ names.get(r.sku) ?? '–' }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(r.quantity) }}</TableCell>
            <TableCell
              class="text-right font-mono tabular-nums"
              :class="(r.damaged ?? 0) > 0 ? 'font-semibold text-red-600 dark:text-red-400' : 'text-muted-foreground'"
            >
              {{ fmt(r.damaged ?? 0) }}
            </TableCell>
            <TableCell>
              <Badge v-if="r.tote_id" variant="outline" class="font-mono text-[11px]">{{ r.tote_id }}</Badge>
              <span v-else class="text-muted-foreground text-xs">–</span>
            </TableCell>
            <TableCell class="text-right font-mono">{{ r.received_by }}</TableCell>
          </TableRow>
          <TableRow v-if="receipts.data.value && !receipts.data.value.length">
            <TableCell colspan="9" class="text-muted-foreground py-6 text-center">Nothing received yet.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>
</template>
