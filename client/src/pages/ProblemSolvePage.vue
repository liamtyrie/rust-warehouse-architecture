<script setup lang="ts">
import { ChevronDown, ScanBarcode } from '@lucide/vue'
import { RouterLink } from 'vue-router'
import { useIntervalFn } from '@vueuse/core'
import { computed, ref } from 'vue'
import type { ProblemCase, Resolution } from '@/api/types'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import ResolveDialog from '@/components/ResolveDialog.vue'
import StatTile from '@/components/StatTile.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip'
import { useProblemCases, useProblemSummary, useProductNames } from '@/composables/queries'
import { dateTime, duration, fmt, pct } from '@/lib/format'
import {
  reasonBar,
  reasonLabel,
  reasons,
  reasonTone,
  resolutionHint,
  resolutionLabel,
  resolutions,
  resolutionTone,
  sourceLabel,
} from '@/lib/problem'

const summary = useProblemSummary()
const open = useProblemCases('open', 100)
const resolved = useProblemCases('resolved', 25)
const { names } = useProductNames()

const resolvedLast24h = computed(() =>
  Object.values(summary.data.value?.resolved_last_24h ?? {}).reduce((sum, n) => sum + n, 0),
)

// Keep ages ticking between polls.
const now = ref(Date.now())
useIntervalFn(() => (now.value = Date.now()), 5000)
const ageSecs = (iso: string) => Math.max(0, (now.value - new Date(iso).getTime()) / 1000)

const shortId = (id: string) => id.slice(0, 8)

const target = ref<{ problem: ProblemCase; resolution: Resolution; productName?: string } | null>(null)
function choose(problem: ProblemCase, resolution: Resolution) {
  target.value = { problem, resolution, productName: names.value.get(problem.sku) }
}
</script>

<template>
  <PageHeader
    title="Problem Solve"
    description="Stock that couldn't go straight to a bin: damaged at the dock, or nowhere suitable to put it."
  >
    <Button as-child>
      <RouterLink to="/problem-solve/scan"><ScanBarcode /> Scan station</RouterLink>
    </Button>
  </PageHeader>

  <ErrorBanner v-if="summary.error.value" :error="summary.error.value" title="Problem Solve unavailable" />

  <div class="grid grid-cols-2 gap-3 lg:grid-cols-4">
    <StatTile
      label="Open cases"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.open_cases)"
      :alert="(summary.data.value?.open_cases ?? 0) > 0"
    />
    <StatTile label="Open units" :loading="summary.isPending.value" :value="fmt(summary.data.value?.open_units)" />
    <StatTile
      label="Oldest open case"
      :loading="summary.isPending.value"
      :value="summary.data.value?.oldest_open_secs == null ? 'none' : duration(summary.data.value.oldest_open_secs)"
    />
    <StatTile label="Resolved (24 h)" :loading="summary.isPending.value" :value="fmt(resolvedLast24h)" />
  </div>

  <!-- Open by reason -->
  <Card v-if="summary.data.value" class="gap-3 py-4">
    <CardContent class="space-y-2 px-4">
      <div class="text-muted-foreground text-xs font-medium tracking-wide uppercase">Open by reason</div>
      <div class="bg-muted flex h-2 overflow-hidden rounded-full">
        <div
          v-for="reason in reasons"
          :key="reason"
          class="h-full transition-all"
          :class="reasonBar[reason]"
          :style="{ width: `${pct(summary.data.value.open_by_reason[reason] ?? 0, summary.data.value.open_cases)}%` }"
        />
      </div>
      <div class="flex flex-wrap gap-2">
        <Badge v-for="reason in reasons" :key="reason" variant="secondary" :class="reasonTone[reason]">
          {{ reasonLabel[reason] }} · {{ fmt(summary.data.value.open_by_reason[reason] ?? 0) }}
        </Badge>
      </div>
    </CardContent>
  </Card>

  <!-- Open cases -->
  <Card>
    <CardHeader>
      <CardTitle>Open cases</CardTitle>
      <CardDescription>
        Oldest first. Restow sends the units back to stow; if they still don't fit they come back here as a new case.
      </CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="open.error.value" :error="open.error.value" />
      <TooltipProvider v-else>
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Age</TableHead>
              <TableHead>Reason</TableHead>
              <TableHead>Source</TableHead>
              <TableHead>SKU</TableHead>
              <TableHead>Product</TableHead>
              <TableHead class="text-right">Qty</TableHead>
              <TableHead>Detail</TableHead>
              <TableHead>Receipt</TableHead>
              <TableHead class="text-right">Action</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="c in open.data.value ?? []" :key="c.problem_id">
              <TableCell class="font-mono text-xs tabular-nums" :title="dateTime(c.reported_at)">
                {{ duration(ageSecs(c.reported_at)) }}
              </TableCell>
              <TableCell>
                <Badge variant="secondary" :class="reasonTone[c.reason]">{{ reasonLabel[c.reason] }}</Badge>
              </TableCell>
              <TableCell class="text-xs">{{ sourceLabel[c.source] }}</TableCell>
              <TableCell class="font-mono">{{ c.sku }}</TableCell>
              <TableCell class="max-w-40 truncate">{{ names.get(c.sku) ?? '–' }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(c.quantity) }}</TableCell>
              <TableCell class="max-w-56">
                <Tooltip>
                  <TooltipTrigger as-child>
                    <span class="text-muted-foreground block truncate text-xs">{{ c.detail }}</span>
                  </TooltipTrigger>
                  <TooltipContent class="max-w-sm">{{ c.detail }}</TooltipContent>
                </Tooltip>
              </TableCell>
              <TableCell class="font-mono text-xs" :title="c.receipt_id">{{ shortId(c.receipt_id) }}</TableCell>
              <TableCell class="text-right">
                <DropdownMenu>
                  <DropdownMenuTrigger as-child>
                    <Button variant="outline" size="sm" class="h-7">
                      Resolve <ChevronDown class="size-3.5" />
                    </Button>
                  </DropdownMenuTrigger>
                  <DropdownMenuContent align="end" class="w-56">
                    <DropdownMenuLabel>Resolve as…</DropdownMenuLabel>
                    <DropdownMenuSeparator />
                    <DropdownMenuItem
                      v-for="r in resolutions"
                      :key="r"
                      class="flex-col items-start gap-0"
                      @select="choose(c, r)"
                    >
                      <span>{{ resolutionLabel[r] }}</span>
                      <span class="text-muted-foreground text-xs">{{ resolutionHint[r] }}</span>
                    </DropdownMenuItem>
                  </DropdownMenuContent>
                </DropdownMenu>
              </TableCell>
            </TableRow>
            <TableRow v-if="open.data.value && !open.data.value.length">
              <TableCell colspan="9" class="text-muted-foreground py-6 text-center">No open cases. 🎉</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </TooltipProvider>
    </CardContent>
  </Card>

  <!-- Recently resolved -->
  <Card>
    <CardHeader>
      <CardTitle>Recently resolved</CardTitle>
      <CardDescription>Most recent first.</CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="resolved.error.value" :error="resolved.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Resolved</TableHead>
            <TableHead>Resolution</TableHead>
            <TableHead>SKU</TableHead>
            <TableHead>Product</TableHead>
            <TableHead class="text-right">Qty</TableHead>
            <TableHead>Reason</TableHead>
            <TableHead>Notes</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="c in resolved.data.value ?? []" :key="c.problem_id">
            <TableCell class="text-muted-foreground text-xs">{{ dateTime(c.resolved_at) }}</TableCell>
            <TableCell>
              <Badge v-if="c.resolution" variant="secondary" :class="resolutionTone[c.resolution]">
                {{ resolutionLabel[c.resolution] }}
              </Badge>
            </TableCell>
            <TableCell class="font-mono">{{ c.sku }}</TableCell>
            <TableCell class="max-w-40 truncate">{{ names.get(c.sku) ?? '–' }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(c.quantity) }}</TableCell>
            <TableCell>
              <Badge variant="secondary" :class="reasonTone[c.reason]">{{ reasonLabel[c.reason] }}</Badge>
            </TableCell>
            <TableCell class="text-muted-foreground max-w-64 truncate text-xs" :title="c.notes ?? undefined">
              {{ c.notes ?? '–' }}
            </TableCell>
          </TableRow>
          <TableRow v-if="resolved.data.value && !resolved.data.value.length">
            <TableCell colspan="7" class="text-muted-foreground py-6 text-center">Nothing resolved yet.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>

  <ResolveDialog :target="target" @close="target = null" />
</template>
