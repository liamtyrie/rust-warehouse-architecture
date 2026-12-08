<script setup lang="ts">
import { Search } from '@lucide/vue'
import { refDebounced, useIntervalFn } from '@vueuse/core'
import { ref } from 'vue'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import StatTile from '@/components/StatTile.vue'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { useBackorders, useMovements, useProductNames, useStock, useStockSummary } from '@/composables/queries'
import { duration, fmt, time } from '@/lib/format'
import { shortId } from '@/lib/orders'

const search = ref('')
const q = refDebounced(search, 300)

const summary = useStockSummary()
const stock = useStock(q)
const movements = useMovements(25)
const { names } = useProductNames()
const backorders = useBackorders(10)

const now = ref(Date.now())
useIntervalFn(() => (now.value = Date.now()), 5000)
const age = (iso: string) => duration(Math.max(0, (now.value - new Date(iso).getTime()) / 1000))
</script>

<template>
  <PageHeader title="Inventory" description="Stock on hand by SKU, and every movement in the ledger." />

  <ErrorBanner v-if="summary.error.value" :error="summary.error.value" />

  <div class="grid grid-cols-2 gap-3 md:grid-cols-4">
    <StatTile label="Units on hand" :loading="summary.isPending.value" :value="fmt(summary.data.value?.units)" />
    <StatTile label="SKUs stocked" :loading="summary.isPending.value" :value="fmt(summary.data.value?.skus)" />
    <StatTile label="Bins occupied" :loading="summary.isPending.value" :value="fmt(summary.data.value?.bins_occupied)" />
    <StatTile
      label="Reserved units"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.reserved_units)"
      hint="Promised to allocated orders"
    />
    <StatTile
      label="Backordered orders"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.backordered_orders)"
      :warn="(summary.data.value?.backordered_orders ?? 0) > 0"
    />
    <StatTile
      label="Bins on hold"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.bins_on_hold)"
      hint="Bin/SKU pairs waiting for a count"
      :warn="(summary.data.value?.bins_on_hold ?? 0) > 0"
    />
    <StatTile
      label="Replacements waiting"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.replacements_waiting)"
      hint="Short-picked units with no stock to re-pick"
      :alert="(summary.data.value?.replacements_waiting ?? 0) > 0"
    />
    <StatTile
      label="Movements / min"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.movements_last_minute)"
    />
  </div>

  <div class="grid gap-4 xl:grid-cols-5">
    <Card class="xl:col-span-3">
      <CardHeader class="flex flex-row items-center justify-between gap-2">
        <CardTitle>Stock by SKU</CardTitle>
        <div class="relative w-48">
          <Search class="text-muted-foreground absolute top-1/2 left-2 size-4 -translate-y-1/2" />
          <Input v-model="search" placeholder="SKU starts with…" class="h-8 pl-8" inputmode="numeric" />
        </div>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="stock.error.value" :error="stock.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>SKU</TableHead>
              <TableHead>Product</TableHead>
              <TableHead class="text-right">On hand</TableHead>
              <TableHead class="text-right">Reserved</TableHead>
              <TableHead class="text-right">Available</TableHead>
              <TableHead class="text-right">Bins</TableHead>
              <TableHead class="text-right">Updated</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="row in stock.data.value ?? []" :key="row.sku">
              <TableCell class="font-mono">{{ row.sku }}</TableCell>
              <TableCell class="max-w-56 truncate">{{ names.get(row.sku) ?? '–' }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(row.on_hand) }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums" :class="row.reserved > 0 ? '' : 'text-muted-foreground'">{{ fmt(row.reserved) }}</TableCell>
              <TableCell
                class="text-right font-mono font-medium tabular-nums"
                :class="row.on_hand - row.reserved <= 0 ? 'text-amber-600 dark:text-amber-400' : ''"
              >
                {{ fmt(row.on_hand - row.reserved) }}
              </TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(row.bins) }}</TableCell>
              <TableCell class="text-muted-foreground text-right text-xs">{{ time(row.updated_at) }}</TableCell>
            </TableRow>
            <TableRow v-if="stock.data.value && !stock.data.value.length">
              <TableCell colspan="7" class="text-muted-foreground py-6 text-center">No stock{{ q ? ' matching that SKU' : ' yet' }}.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>

    <Card class="xl:col-span-2">
      <CardHeader><CardTitle>Recent movements</CardTitle></CardHeader>
      <CardContent>
        <ErrorBanner v-if="movements.error.value" :error="movements.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Time</TableHead>
              <TableHead>SKU</TableHead>
              <TableHead>Bin</TableHead>
              <TableHead class="text-right">Δ</TableHead>
              <TableHead>Reason</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="m in movements.data.value ?? []" :key="m.movement_id">
              <TableCell class="text-muted-foreground text-xs">{{ time(m.occurred_at) }}</TableCell>
              <TableCell class="font-mono" :title="names.get(m.sku)">{{ m.sku }}</TableCell>
              <TableCell class="font-mono text-xs">{{ m.bin_id }}</TableCell>
              <TableCell
                class="text-right font-mono tabular-nums"
                :class="m.delta >= 0 ? 'text-emerald-600 dark:text-emerald-400' : 'text-red-600 dark:text-red-400'"
              >
                {{ m.delta > 0 ? '+' : '' }}{{ fmt(m.delta) }}
              </TableCell>
              <TableCell><Badge variant="secondary">{{ m.reason }}</Badge></TableCell>
            </TableRow>
            <TableRow v-if="movements.data.value && !movements.data.value.length">
              <TableCell colspan="5" class="text-muted-foreground py-6 text-center">No movements yet.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>
  </div>

  <Card>
    <CardHeader>
      <CardTitle>Backorders</CardTitle>
      <CardDescription>Oldest first. Allocated automatically as stock arrives.</CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="backorders.error.value" :error="backorders.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Waiting</TableHead>
            <TableHead>Order</TableHead>
            <TableHead>Lines</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="b in backorders.data.value ?? []" :key="b.order_id">
            <TableCell class="font-mono text-xs text-amber-600 tabular-nums dark:text-amber-400" :title="time(b.placed_at)">
              {{ age(b.placed_at) }}
            </TableCell>
            <TableCell class="font-mono text-xs" :title="b.order_id">{{ shortId(b.order_id) }}</TableCell>
            <TableCell class="text-xs">
              <span v-for="(line, i) in b.lines" :key="line.sku">
                <span v-if="i" class="text-muted-foreground">, </span>
                <span class="font-mono">{{ fmt(line.quantity) }}×</span>
                {{ names.get(line.sku) ?? line.sku }}
              </span>
            </TableCell>
          </TableRow>
          <TableRow v-if="backorders.data.value && !backorders.data.value.length">
            <TableCell colspan="3" class="text-muted-foreground py-6 text-center">No backorders.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>
</template>
