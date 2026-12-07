<script setup lang="ts">
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import StatTile from '@/components/StatTile.vue'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { useProductNames, useReceiptSummary, useRecentReceipts, useRecentStows } from '@/composables/queries'
import { fmt, time } from '@/lib/format'

const summary = useReceiptSummary()
const receipts = useRecentReceipts(25)
const stows = useRecentStows(25)
const { names } = useProductNames()
</script>

<template>
  <PageHeader title="Receiving" description="Scans at the dock, and where stow put the stock." />

  <ErrorBanner v-if="summary.error.value" :error="summary.error.value" />

  <div class="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-5">
    <StatTile label="Receipts" :loading="summary.isPending.value" :value="fmt(summary.data.value?.receipts)" />
    <StatTile label="Units received" :loading="summary.isPending.value" :value="fmt(summary.data.value?.units)" />
    <StatTile label="Receipts (last hour)" :loading="summary.isPending.value" :value="fmt(summary.data.value?.last_hour_receipts)" />
    <StatTile label="Units (last hour)" :loading="summary.isPending.value" :value="fmt(summary.data.value?.last_hour_units)" />
    <StatTile
      label="Damaged units"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.damaged_units)"
      hint="Sent to Problem Solve at the dock"
      :alert="(summary.data.value?.damaged_units ?? 0) > 0"
    />
  </div>

  <div class="grid gap-4 xl:grid-cols-2">
    <Card>
      <CardHeader>
        <CardTitle>Recent scans</CardTitle>
        <CardDescription>Each scan is a receipt plus an ItemsReceived event, written together.</CardDescription>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="receipts.error.value" :error="receipts.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Time</TableHead>
              <TableHead>Shipment</TableHead>
              <TableHead>SKU</TableHead>
              <TableHead>Product</TableHead>
              <TableHead class="text-right">Qty</TableHead>
              <TableHead class="text-right">Damaged</TableHead>
              <TableHead class="text-right">Associate</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="r in receipts.data.value ?? []" :key="r.receipt_id">
              <TableCell class="text-muted-foreground text-xs">{{ time(r.received_at) }}</TableCell>
              <TableCell class="font-mono">{{ r.shipment_id }}</TableCell>
              <TableCell class="font-mono">{{ r.sku }}</TableCell>
              <TableCell class="max-w-40 truncate">{{ names.get(r.sku) ?? '–' }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(r.quantity) }}</TableCell>
              <TableCell
                class="text-right font-mono tabular-nums"
                :class="(r.damaged ?? 0) > 0 ? 'font-semibold text-red-600 dark:text-red-400' : 'text-muted-foreground'"
              >
                {{ fmt(r.damaged ?? 0) }}
              </TableCell>
              <TableCell class="text-right font-mono">{{ r.received_by }}</TableCell>
            </TableRow>
            <TableRow v-if="receipts.data.value && !receipts.data.value.length">
              <TableCell colspan="7" class="text-muted-foreground py-6 text-center">Nothing received yet.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>

    <Card>
      <CardHeader>
        <CardTitle>Recent stows</CardTitle>
        <CardDescription>Put-aways chosen by stow. One receipt can be split across bins.</CardDescription>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="stows.error.value" :error="stows.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Time</TableHead>
              <TableHead>SKU</TableHead>
              <TableHead>Product</TableHead>
              <TableHead>Bin</TableHead>
              <TableHead class="text-right">Qty</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="s in stows.data.value ?? []" :key="s.stow_id">
              <TableCell class="text-muted-foreground text-xs">{{ time(s.stowed_at) }}</TableCell>
              <TableCell class="font-mono">{{ s.sku }}</TableCell>
              <TableCell class="max-w-40 truncate">{{ names.get(s.sku) ?? '–' }}</TableCell>
              <TableCell class="font-mono text-xs">{{ s.bin_id }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(s.quantity) }}</TableCell>
            </TableRow>
            <TableRow v-if="stows.data.value && !stows.data.value.length">
              <TableCell colspan="5" class="text-muted-foreground py-6 text-center">Nothing stowed yet.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>
  </div>
</template>
