<script setup lang="ts">
import { ScanLine } from '@lucide/vue'
import { useIntervalFn } from '@vueuse/core'
import { ref } from 'vue'
import { RouterLink } from 'vue-router'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import StatTile from '@/components/StatTile.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Progress } from '@/components/ui/progress'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { usePickingSummary, usePickLists, useProductNames, useRecentPicks } from '@/composables/queries'
import { dateTime, duration, fmt, pct, time } from '@/lib/format'
import { shortId } from '@/lib/orders'

const summary = usePickingSummary()
const active = usePickLists('active', 50)
const completed = usePickLists('completed', 10)
const recent = useRecentPicks(20)
const { names } = useProductNames()

// Keep ages ticking between polls.
const now = ref(Date.now())
useIntervalFn(() => (now.value = Date.now()), 5000)
const age = (iso: string) => duration(Math.max(0, (now.value - new Date(iso).getTime()) / 1000))
</script>

<template>
  <PageHeader
    title="Picking"
    description="Allocated orders are batched into pick lists: one walk through the building, one tote per order."
  >
    <Button as-child>
      <RouterLink to="/picking/station"><ScanLine /> Pick station</RouterLink>
    </Button>
  </PageHeader>

  <ErrorBanner v-if="summary.error.value" :error="summary.error.value" title="Picking unavailable" />

  <div class="grid grid-cols-2 gap-3 lg:grid-cols-5">
    <StatTile
      label="Waiting orders"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.waiting_orders)"
      hint="Allocated, not on a pick list yet"
      :warn="(summary.data.value?.waiting_orders ?? 0) > 0 && (summary.data.value?.active_pickers ?? 0) === 0"
    />
    <StatTile label="Waiting units" :loading="summary.isPending.value" :value="fmt(summary.data.value?.waiting_units)" />
    <StatTile label="Active pickers" :loading="summary.isPending.value" :value="fmt(summary.data.value?.active_pickers)" />
    <StatTile
      label="Units / min"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.units_picked_last_minute)"
      :hint="summary.data.value ? `${fmt(summary.data.value.orders_picked_last_minute)} orders / min` : undefined"
    />
    <StatTile
      label="Oldest waiting"
      :loading="summary.isPending.value"
      :value="summary.data.value?.oldest_waiting_secs == null ? 'none' : duration(summary.data.value.oldest_waiting_secs)"
    />
  </div>

  <div class="grid grid-cols-2 gap-3 lg:grid-cols-3">
    <StatTile
      label="Short orders"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.short_orders)"
      hint="Short-picked, replacement not allocated yet"
      :warn="(summary.data.value?.short_orders ?? 0) > 0"
    />
    <StatTile
      label="Awaiting stock"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.awaiting_stock)"
      hint="Short orders with no stock anywhere"
      :alert="(summary.data.value?.awaiting_stock ?? 0) > 0"
    />
    <StatTile
      label="Shorts / hour"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.shorts_last_hour)"
      :hint="summary.data.value ? `${fmt(summary.data.value.units_short_last_hour)} units short in the last hour` : undefined"
      :warn="(summary.data.value?.shorts_last_hour ?? 0) > 0"
    />
  </div>

  <div class="grid gap-4 lg:grid-cols-2">
    <!-- Active lists -->
    <Card class="gap-3">
      <CardHeader>
        <CardTitle>Active pick lists</CardTitle>
        <CardDescription>Pickers out on the floor, oldest list first.</CardDescription>
      </CardHeader>
      <CardContent class="space-y-3">
        <ErrorBanner v-if="active.error.value" :error="active.error.value" />
        <p v-else-if="active.data.value && !active.data.value.length" class="text-muted-foreground text-sm">
          Nobody is picking right now.
        </p>
        <div v-for="list in active.data.value" :key="list.pick_list_id" class="space-y-1.5 rounded-lg border p-3">
          <div class="flex items-center justify-between gap-2 text-sm">
            <span>
              <span class="font-mono font-medium">{{ list.picker_id }}</span>
              <span class="text-muted-foreground"> · {{ fmt(list.orders.length) }} tote(s) · started {{ age(list.created_at) }} ago</span>
            </span>
            <span class="font-mono text-xs tabular-nums">
              {{ fmt(list.tasks_picked) }} / {{ fmt(list.tasks_total) }} picks
              <span v-if="list.tasks_short" class="text-amber-600 dark:text-amber-400">· {{ fmt(list.tasks_short) }} short</span>
            </span>
          </div>
          <Progress :model-value="pct(list.tasks_picked, list.tasks_total)" class="h-1.5" />
          <div class="flex flex-wrap gap-1">
            <Badge
              v-for="o in list.orders"
              :key="o.order_id"
              variant="outline"
              class="font-mono text-[11px]"
              :class="
                o.units_short > 0
                  ? 'border-amber-500/50 text-amber-700 dark:text-amber-400'
                  : o.tasks_picked === o.tasks
                    ? 'border-teal-500/50 text-teal-700 dark:text-teal-300'
                    : ''
              "
              :title="`Order ${o.order_id}`"
            >
              {{ o.tote_id }} · {{ fmt(o.tasks_picked) }}/{{ fmt(o.tasks) }}
              <template v-if="o.units_short"> · {{ fmt(o.units_short) }} short</template>
            </Badge>
          </div>
        </div>
      </CardContent>
    </Card>

    <!-- Completed lists -->
    <Card class="gap-3">
      <CardHeader>
        <CardTitle>Recently completed</CardTitle>
        <CardDescription>Most recent first.</CardDescription>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="completed.error.value" :error="completed.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Completed</TableHead>
              <TableHead>Picker</TableHead>
              <TableHead class="text-right">Totes</TableHead>
              <TableHead class="text-right">Units</TableHead>
              <TableHead class="text-right">Short</TableHead>
              <TableHead class="text-right">Took</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="list in completed.data.value" :key="list.pick_list_id">
              <TableCell class="text-muted-foreground text-xs" :title="dateTime(list.completed_at)">{{ time(list.completed_at) }}</TableCell>
              <TableCell class="font-mono text-xs">{{ list.picker_id }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(list.orders.length) }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(list.units_picked) }}</TableCell>
              <TableCell
                class="text-right font-mono tabular-nums"
                :class="list.units_short ? 'text-amber-600 dark:text-amber-400' : 'text-muted-foreground'"
              >
                {{ fmt(list.units_short) }}
              </TableCell>
              <TableCell class="text-right font-mono text-xs tabular-nums">
                {{
                  list.completed_at
                    ? duration((new Date(list.completed_at).getTime() - new Date(list.created_at).getTime()) / 1000)
                    : '–'
                }}
              </TableCell>
            </TableRow>
            <TableRow v-if="completed.data.value && !completed.data.value.length">
              <TableCell colspan="6" class="text-muted-foreground py-6 text-center">No completed pick lists yet.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>
  </div>

  <!-- Recent picks -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Recent picks</CardTitle>
      <CardDescription>
        Each one takes the units out of a bin and puts them in an order's tote. A short pick found fewer than asked: the
        rest are re-picked elsewhere and the bin is counted.
      </CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="recent.error.value" :error="recent.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Time</TableHead>
            <TableHead>Picker</TableHead>
            <TableHead>Bin</TableHead>
            <TableHead>SKU</TableHead>
            <TableHead>Product</TableHead>
            <TableHead class="text-right">Qty</TableHead>
            <TableHead>Status</TableHead>
            <TableHead>Tote</TableHead>
            <TableHead>Order</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="p in recent.data.value" :key="p.task_id" :class="p.status === 'short' ? 'bg-amber-500/5' : ''">
            <TableCell class="text-muted-foreground text-xs" :title="dateTime(p.picked_at)">{{ time(p.picked_at) }}</TableCell>
            <TableCell class="font-mono text-xs">{{ p.picker_id }}</TableCell>
            <TableCell class="font-mono text-xs">{{ p.bin_id }}</TableCell>
            <TableCell class="font-mono text-xs">{{ p.sku }}</TableCell>
            <TableCell class="max-w-48 truncate">{{ names.get(p.sku) ?? '–' }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">
              <template v-if="p.status === 'short'">
                <span class="text-amber-600 dark:text-amber-400">{{ fmt(p.found ?? 0) }}</span>/{{ fmt(p.quantity) }}
              </template>
              <template v-else>{{ fmt(p.quantity) }}</template>
            </TableCell>
            <TableCell>
              <Badge v-if="p.status === 'short'" variant="secondary" class="bg-amber-500/15 text-amber-700 dark:text-amber-400">
                Short · {{ fmt(p.found ?? 0) }} found
              </Badge>
              <Badge v-else variant="secondary" class="bg-teal-500/15 text-teal-700 dark:text-teal-300">Picked</Badge>
            </TableCell>
            <TableCell class="font-mono text-xs">{{ p.tote_id }}</TableCell>
            <TableCell class="font-mono text-xs" :title="p.order_id">{{ shortId(p.order_id) }}</TableCell>
          </TableRow>
          <TableRow v-if="recent.data.value && !recent.data.value.length">
            <TableCell colspan="9" class="text-muted-foreground py-6 text-center">Nothing picked yet.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>
</template>
