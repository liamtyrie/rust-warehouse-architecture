<script setup lang="ts">
import { MapPinCheck } from '@lucide/vue'
import { useIntervalFn } from '@vueuse/core'
import { ref } from 'vue'
import { RouterLink } from 'vue-router'
import type { StowTote, ToteSource } from '@/api/types'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import StatTile from '@/components/StatTile.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { useProductNames, useRecentStows, useStowingSummary, useStowTotes } from '@/composables/queries'
import { dateTime, duration, fmt, pct, time } from '@/lib/format'
import { reasonLabel, reasonTone } from '@/lib/problem'

const summary = useStowingSummary()
const waiting = useStowTotes('waiting', 50)
const stowing = useStowTotes('stowing', 50)
const finished = useStowTotes('done', 20)
const stows = useRecentStows(25)
const { names } = useProductNames()

const sourceLabel: Record<ToteSource, string> = { receive: 'Receive', restow: 'Restow' }
const sourceTone: Record<ToteSource, string> = {
  receive: '',
  restow: 'bg-violet-500/15 text-violet-600 dark:text-violet-400',
}

/** "2 SKUs" or the one product's name. */
function contents(t: StowTote) {
  const skus = new Set(t.items.map((i) => i.sku))
  if (skus.size === 1) {
    const item = t.items[0]!
    return item.name || names.value.get(item.sku) || `SKU ${item.sku}`
  }
  return `${fmt(skus.size)} SKUs`
}

// Keep ages ticking between polls.
const now = ref(Date.now())
useIntervalFn(() => (now.value = Date.now()), 1000)
const age = (iso: string | null) => (iso ? duration(Math.max(0, (now.value - new Date(iso).getTime()) / 1000)) : '–')
</script>

<template>
  <PageHeader
    title="Stowing"
    description="Received totes queue for stow: a stower takes the oldest, walks to each suggested bin, and scans the bin then the item to put it away."
  >
    <Button as-child>
      <RouterLink to="/stow/station"><MapPinCheck /> Stow station</RouterLink>
    </Button>
  </PageHeader>

  <ErrorBanner v-if="summary.error.value" :error="summary.error.value" title="Stowing unavailable" />

  <div class="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
    <StatTile
      label="Totes waiting"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.totes_waiting)"
      :hint="summary.data.value ? `${fmt(summary.data.value.units_waiting)} units` : undefined"
      :warn="(summary.data.value?.totes_waiting ?? 0) > 0 && (summary.data.value?.active_stowers ?? 0) === 0"
    />
    <StatTile
      label="Being stowed"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.totes_stowing)"
      :hint="summary.data.value ? `${fmt(summary.data.value.active_stowers)} active stower(s)` : undefined"
    />
    <StatTile
      label="Stowed / min"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.units_stowed_last_minute)"
      :hint="summary.data.value ? `${fmt(summary.data.value.units_stowed_last_hour)} units in the last hour` : 'Units'"
    />
    <StatTile
      label="Totes done"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.totes_done_last_hour)"
      hint="Last hour"
    />
    <StatTile
      label="To Problem Solve"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.units_to_problem_solve_last_hour)"
      hint="Units no bin could take, last hour"
      :warn="(summary.data.value?.units_to_problem_solve_last_hour ?? 0) > 0"
    />
    <StatTile
      label="Oldest waiting"
      :loading="summary.isPending.value"
      :value="summary.data.value?.oldest_waiting_secs == null ? 'none' : duration(summary.data.value.oldest_waiting_secs)"
    />
  </div>

  <!-- Being stowed -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Being stowed</CardTitle>
      <CardDescription>Totes claimed by a stower, oldest first, with the bin each is heading to.</CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="stowing.error.value" :error="stowing.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Stower</TableHead>
            <TableHead>Tote</TableHead>
            <TableHead class="w-48">Progress</TableHead>
            <TableHead>Next bin</TableHead>
            <TableHead>Next item</TableHead>
            <TableHead class="text-right">For</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="t in stowing.data.value ?? []" :key="t.trip_id">
            <TableCell>
              <Badge variant="secondary" class="bg-sky-500/15 font-mono text-sky-600 dark:text-sky-400">
                {{ t.stower_id ?? '–' }}
              </Badge>
            </TableCell>
            <TableCell class="font-mono text-xs">{{ t.tote_id }}</TableCell>
            <TableCell>
              <div class="flex items-center gap-2">
                <div class="bg-muted h-2 flex-1 overflow-hidden rounded-full">
                  <div class="h-full rounded-full bg-sky-500 transition-all" :style="{ width: `${pct(t.stowed, t.units)}%` }" />
                </div>
                <span class="font-mono text-xs tabular-nums">{{ fmt(t.stowed) }}/{{ fmt(t.units) }}</span>
              </div>
              <div v-if="t.to_problem_solve" class="mt-0.5 text-xs text-amber-600 dark:text-amber-400">
                {{ fmt(t.to_problem_solve) }} to Problem Solve
              </div>
            </TableCell>
            <TableCell class="font-mono text-xs">{{ t.suggestion?.bin_id ?? '–' }}</TableCell>
            <TableCell class="max-w-48 truncate text-sm">
              <template v-if="t.suggestion">
                {{ t.suggestion.name || names.get(t.suggestion.sku) || `SKU ${t.suggestion.sku}` }}
                <span class="text-muted-foreground font-mono text-xs">× {{ fmt(t.suggestion.quantity) }}</span>
              </template>
              <span v-else class="text-muted-foreground text-xs">–</span>
            </TableCell>
            <TableCell class="text-right font-mono text-xs tabular-nums" :title="dateTime(t.claimed_at)">
              {{ age(t.claimed_at) }}
            </TableCell>
          </TableRow>
          <TableRow v-if="stowing.data.value && !stowing.data.value.length">
            <TableCell colspan="6" class="text-muted-foreground py-6 text-center">Nobody is stowing right now.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>

  <!-- Queue -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Waiting to stow</CardTitle>
      <CardDescription>
        Totes from the receive stations (and restows from Problem Solve), oldest first. Stowers take the top one.
      </CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="waiting.error.value" :error="waiting.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Tote</TableHead>
            <TableHead>Source</TableHead>
            <TableHead>Contents</TableHead>
            <TableHead class="text-right">Units</TableHead>
            <TableHead>Arrived</TableHead>
            <TableHead class="text-right">Waiting for</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="t in waiting.data.value ?? []" :key="t.trip_id">
            <TableCell class="font-mono text-xs">{{ t.tote_id }}</TableCell>
            <TableCell>
              <Badge variant="secondary" :class="sourceTone[t.source]">{{ sourceLabel[t.source] }}</Badge>
            </TableCell>
            <TableCell class="max-w-56 truncate">{{ contents(t) }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(t.units) }}</TableCell>
            <TableCell class="text-muted-foreground text-xs" :title="dateTime(t.created_at)">{{ time(t.created_at) }}</TableCell>
            <TableCell class="text-right font-mono text-xs tabular-nums">{{ age(t.created_at) }}</TableCell>
          </TableRow>
          <TableRow v-if="waiting.data.value && !waiting.data.value.length">
            <TableCell colspan="6" class="text-muted-foreground py-6 text-center">Nothing waiting to stow.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>

  <div class="grid gap-4">
    <!-- Finished -->
    <Card class="gap-3">
      <CardHeader>
        <CardTitle>Recently finished</CardTitle>
        <CardDescription>Empty totes, most recent first. Units no bin could take went to Problem Solve.</CardDescription>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="finished.error.value" :error="finished.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Finished</TableHead>
              <TableHead>Tote</TableHead>
              <TableHead>Stower</TableHead>
              <TableHead class="text-right">Stowed</TableHead>
              <TableHead>To Problem Solve</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="t in finished.data.value ?? []" :key="t.trip_id">
              <TableCell class="text-muted-foreground text-xs" :title="dateTime(t.completed_at)">{{ time(t.completed_at) }}</TableCell>
              <TableCell class="font-mono text-xs">{{ t.tote_id }}</TableCell>
              <TableCell class="font-mono text-xs">{{ t.stower_id ?? '–' }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">
                {{ fmt(t.stowed) }}<span class="text-muted-foreground"> / {{ fmt(t.units) }}</span>
              </TableCell>
              <TableCell>
                <div v-if="t.problems.length" class="flex flex-wrap gap-1">
                  <Badge
                    v-for="p in t.problems"
                    :key="p.problem_id"
                    variant="secondary"
                    :class="reasonTone[p.reason]"
                    :title="`${p.name || names.get(p.sku) || `SKU ${p.sku}`}: ${p.detail}`"
                  >
                    {{ fmt(p.quantity) }} × {{ p.sku }} · {{ reasonLabel[p.reason] }}
                  </Badge>
                </div>
                <span v-else-if="t.to_problem_solve" class="font-mono text-xs text-amber-600 dark:text-amber-400">
                  {{ fmt(t.to_problem_solve) }} units
                </span>
                <span v-else class="text-muted-foreground text-xs">–</span>
              </TableCell>
            </TableRow>
            <TableRow v-if="finished.data.value && !finished.data.value.length">
              <TableCell colspan="5" class="text-muted-foreground py-6 text-center">No totes finished yet.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>

    <!-- Put-aways -->
    <Card class="gap-3">
      <CardHeader>
        <CardTitle>Recent put-aways</CardTitle>
        <CardDescription>Each one is recorded, and ItemStowed published, once the stower scans the bin and the item.</CardDescription>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="stows.error.value" :error="stows.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Time</TableHead>
              <TableHead>Stower</TableHead>
              <TableHead>Tote</TableHead>
              <TableHead>SKU</TableHead>
              <TableHead>Product</TableHead>
              <TableHead>Bin</TableHead>
              <TableHead class="text-right">Qty</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="s in stows.data.value ?? []" :key="s.stow_id">
              <TableCell class="text-muted-foreground text-xs" :title="dateTime(s.stowed_at)">{{ time(s.stowed_at) }}</TableCell>
              <TableCell class="font-mono text-xs">{{ s.stower_id ?? '–' }}</TableCell>
              <TableCell class="font-mono text-xs">{{ s.tote_id ?? '–' }}</TableCell>
              <TableCell class="font-mono">{{ s.sku }}</TableCell>
              <TableCell class="max-w-40 truncate">{{ names.get(s.sku) ?? '–' }}</TableCell>
              <TableCell class="font-mono text-xs">{{ s.bin_id }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(s.quantity) }}</TableCell>
            </TableRow>
            <TableRow v-if="stows.data.value && !stows.data.value.length">
              <TableCell colspan="7" class="text-muted-foreground py-6 text-center">Nothing stowed yet.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>
  </div>
</template>
