<script setup lang="ts">
import { Calculator } from '@lucide/vue'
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
import { useCounts, useIcqaSummary, useProductNames, useWaitingReplacements } from '@/composables/queries'
import { dateTime, duration, fmt, time } from '@/lib/format'
import { varianceText, varianceTone } from '@/lib/icqa'
import { shortId } from '@/lib/orders'

const summary = useIcqaSummary()
const outstanding = useCounts(undefined, 100)
const completed = useCounts('completed', 25)
const replacements = useWaitingReplacements(20)
const { names } = useProductNames()

const accuracy = computed(() => {
  const a = summary.data.value?.accuracy_last_hour
  return a == null ? '–' : `${Math.round(a * 100)}%`
})

// Keep ages ticking between polls.
const now = ref(Date.now())
useIntervalFn(() => (now.value = Date.now()), 5000)
const age = (iso: string) => duration(Math.max(0, (now.value - new Date(iso).getTime()) / 1000))
</script>

<template>
  <PageHeader
    title="ICQA"
    description="Inventory control: every short pick puts its bin on hold for a blind count, and the count corrects the books."
  >
    <Button as-child>
      <RouterLink to="/icqa/station"><Calculator /> Count station</RouterLink>
    </Button>
  </PageHeader>

  <ErrorBanner v-if="summary.error.value" :error="summary.error.value" title="ICQA unavailable" />

  <div class="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
    <StatTile
      label="Open counts"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.open)"
      :hint="summary.data.value?.oldest_open_secs == null ? 'None waiting' : `Oldest ${duration(summary.data.value.oldest_open_secs)}`"
      :warn="(summary.data.value?.open ?? 0) > 0"
    />
    <StatTile
      label="In progress"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.assigned)"
      hint="Claimed by a counter"
    />
    <StatTile
      label="Counted / hour"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.completed_last_hour)"
      :hint="summary.data.value ? `${fmt(summary.data.value.variances_last_hour)} found a difference` : undefined"
    />
    <StatTile label="Accuracy" :loading="summary.isPending.value" :value="accuracy" hint="Counts matching the books, last hour" />
    <StatTile
      label="Adjusted down"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.units_adjusted_down_last_hour)"
      hint="Units written off, last hour"
      :alert="(summary.data.value?.units_adjusted_down_last_hour ?? 0) > 0"
    />
    <StatTile
      label="Adjusted up"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.units_adjusted_up_last_hour)"
      hint="Units found, last hour"
    />
  </div>

  <!-- Open and assigned counts -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Counts to do</CardTitle>
      <CardDescription>Oldest first. The bin stays on hold (nothing new is allocated from it) until it's counted.</CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="outstanding.error.value" :error="outstanding.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Count</TableHead>
            <TableHead>Bin</TableHead>
            <TableHead>SKU</TableHead>
            <TableHead>Product</TableHead>
            <TableHead class="text-right">Shorts</TableHead>
            <TableHead class="text-right">Units short</TableHead>
            <TableHead class="text-right">Age</TableHead>
            <TableHead>Counter</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="c in outstanding.data.value ?? []" :key="c.count_id">
            <TableCell class="font-mono text-xs" :title="c.count_id">{{ shortId(c.count_id) }}</TableCell>
            <TableCell class="font-mono text-xs">{{ c.bin_id }}</TableCell>
            <TableCell class="font-mono text-xs">{{ c.sku }}</TableCell>
            <TableCell class="max-w-48 truncate">{{ names.get(c.sku) ?? '–' }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(c.shorts) }}</TableCell>
            <TableCell class="text-right font-mono text-amber-600 tabular-nums dark:text-amber-400">{{ fmt(c.units_short) }}</TableCell>
            <TableCell class="text-right font-mono text-xs tabular-nums" :title="dateTime(c.created_at)">{{ age(c.created_at) }}</TableCell>
            <TableCell>
              <Badge
                v-if="c.status === 'assigned'"
                variant="secondary"
                class="bg-sky-500/15 font-mono text-sky-600 dark:text-sky-400"
                :title="c.assigned_at ? `Claimed ${time(c.assigned_at)}` : undefined"
              >
                {{ c.counter_id ?? 'assigned' }}
              </Badge>
              <span v-else class="text-muted-foreground text-xs">open</span>
            </TableCell>
          </TableRow>
          <TableRow v-if="outstanding.data.value && !outstanding.data.value.length">
            <TableCell colspan="8" class="text-muted-foreground py-6 text-center">No counts waiting.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>

  <!-- Completed counts -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Recently counted</CardTitle>
      <CardDescription>
        Most recent first. Variance is counted minus what the books said; inventory corrects itself to the count.
      </CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="completed.error.value" :error="completed.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Counted</TableHead>
            <TableHead>Count</TableHead>
            <TableHead>Bin</TableHead>
            <TableHead>SKU</TableHead>
            <TableHead>Product</TableHead>
            <TableHead>Counter</TableHead>
            <TableHead class="text-right">Units short</TableHead>
            <TableHead class="text-right">Counted</TableHead>
            <TableHead class="text-right">Books before</TableHead>
            <TableHead class="text-right">Variance</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="c in completed.data.value ?? []" :key="c.count_id">
            <TableCell class="text-muted-foreground text-xs" :title="dateTime(c.counted_at)">{{ time(c.counted_at) }}</TableCell>
            <TableCell class="font-mono text-xs" :title="c.count_id">{{ shortId(c.count_id) }}</TableCell>
            <TableCell class="font-mono text-xs">{{ c.bin_id }}</TableCell>
            <TableCell class="font-mono text-xs">{{ c.sku }}</TableCell>
            <TableCell class="max-w-48 truncate">{{ names.get(c.sku) ?? '–' }}</TableCell>
            <TableCell class="font-mono text-xs">{{ c.counter_id ?? '–' }}</TableCell>
            <TableCell class="text-muted-foreground text-right font-mono tabular-nums">{{ fmt(c.units_short) }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(c.counted) }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(c.books_before) }}</TableCell>
            <TableCell class="text-right font-mono font-medium tabular-nums" :class="varianceTone(c.variance)">
              <span v-if="c.variance == null" class="text-muted-foreground text-xs font-normal">pending</span>
              <template v-else>{{ varianceText(c.variance) }}</template>
            </TableCell>
          </TableRow>
          <TableRow v-if="completed.data.value && !completed.data.value.length">
            <TableCell colspan="10" class="text-muted-foreground py-6 text-center">Nothing counted yet.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>

  <!-- Replacements waiting for stock -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Re-picks waiting for stock</CardTitle>
      <CardDescription>
        Short-picked units that couldn't be re-reserved anywhere, oldest first. Retried when stock arrives or a count finds
        more.
      </CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="replacements.error.value" :error="replacements.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Waiting</TableHead>
            <TableHead>Order</TableHead>
            <TableHead>SKU</TableHead>
            <TableHead>Product</TableHead>
            <TableHead class="text-right">Units</TableHead>
            <TableHead>Short in bin</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="r in replacements.data.value ?? []" :key="r.replacement_id">
            <TableCell class="font-mono text-xs text-amber-600 tabular-nums dark:text-amber-400" :title="dateTime(r.requested_at)">
              {{ age(r.requested_at) }}
            </TableCell>
            <TableCell class="font-mono text-xs" :title="r.order_id">{{ shortId(r.order_id) }}</TableCell>
            <TableCell class="font-mono text-xs">{{ r.sku }}</TableCell>
            <TableCell class="max-w-48 truncate">{{ names.get(r.sku) ?? '–' }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(r.quantity) }}</TableCell>
            <TableCell class="font-mono text-xs">{{ r.short_bin_id }}</TableCell>
          </TableRow>
          <TableRow v-if="replacements.data.value && !replacements.data.value.length">
            <TableCell colspan="6" class="text-muted-foreground py-6 text-center">Nothing waiting for stock.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>
</template>
