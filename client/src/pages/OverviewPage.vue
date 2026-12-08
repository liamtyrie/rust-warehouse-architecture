<script setup lang="ts">
import { ArrowRight, CircleCheck, CircleX } from '@lucide/vue'
import { computed } from 'vue'
import { RouterLink } from 'vue-router'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import StatTile from '@/components/StatTile.vue'
import StatusBadge from '@/components/StatusBadge.vue'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from '@/components/ui/tooltip'
import { useOrderSummary, useOverview, useProblemSummary, useReceiptSummary, useStockSummary, useStorage } from '@/composables/queries'
import { duration, fmt, fmt1, pct } from '@/lib/format'

const overview = useOverview()
const receipts = useReceiptSummary()
const stock = useStockSummary()
const storage = useStorage()
const problems = useProblemSummary()
const orders = useOrderSummary()

const dlqPending = computed(() =>
  overview.data.value?.topics.reduce((sum, t) => sum + t.dead_letters.pending, 0),
)
const storageFill = computed(() => {
  const t = storage.data.value?.totals
  return t ? pct(t.used_volume_m3, t.usable_volume_m3) : undefined
})
</script>

<template>
  <PageHeader title="Overview" description="Service health and the flow of events through the warehouse." />

  <ErrorBanner v-if="overview.error.value" :error="overview.error.value" title="Overview unavailable" />

  <div class="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
    <RouterLink to="/receiving" class="focus-visible:ring-ring rounded-xl focus-visible:ring-2 focus-visible:outline-none">
      <StatTile
        label="Units received"
        class="hover:bg-muted/50 h-full transition-colors"
        :loading="receipts.isPending.value"
        :value="fmt(receipts.data.value?.units)"
        :hint="receipts.data.value ? `${fmt(receipts.data.value.last_hour_units)} in the last hour →` : undefined"
      />
    </RouterLink>
    <StatTile
      label="Units in stock"
      :loading="stock.isPending.value"
      :value="fmt(stock.data.value?.units)"
      :hint="stock.data.value ? `${fmt(stock.data.value.skus)} SKUs in ${fmt(stock.data.value.bins_occupied)} bins` : undefined"
    />
    <StatTile
      label="Storage fill"
      :loading="storage.isPending.value"
      :value="storageFill === undefined ? undefined : `${fmt1(storageFill)}%`"
      :hint="storage.data.value ? `${fmt(storage.data.value.totals.occupied_bins)} of ${fmt(storage.data.value.totals.bins)} bins used` : undefined"
      :alert="(storageFill ?? 0) >= 90"
    />
    <StatTile
      label="Dead letters pending"
      :loading="overview.isPending.value"
      :value="fmt(dlqPending)"
      :hint="dlqPending ? 'Inspect with warehouse-ops dlq' : 'Nothing parked'"
      :alert="(dlqPending ?? 0) > 0"
    />
    <RouterLink to="/orders" class="focus-visible:ring-ring rounded-xl focus-visible:ring-2 focus-visible:outline-none">
      <StatTile
        label="Orders"
        class="hover:bg-muted/50 h-full transition-colors"
        :loading="orders.isPending.value && !orders.error.value"
        :value="orders.error.value ? 'unavailable' : fmt(orders.data.value?.total)"
        :hint="orders.data.value ? `${fmt(orders.data.value.by_status.backordered)} backordered →` : 'View orders →'"
        :warn="(orders.data.value?.by_status.backordered ?? 0) > 0"
      />
    </RouterLink>
    <RouterLink to="/problem-solve" class="focus-visible:ring-ring rounded-xl focus-visible:ring-2 focus-visible:outline-none">
      <StatTile
        label="Problem Solve"
        class="hover:bg-muted/50 h-full transition-colors"
        :loading="problems.isPending.value && !problems.error.value"
        :value="problems.error.value ? 'unavailable' : `${fmt(problems.data.value?.open_cases)} open`"
        :hint="problems.data.value ? `${fmt(problems.data.value.open_units)} units waiting →` : 'View cases →'"
        :alert="(problems.data.value?.open_cases ?? 0) > 0"
      />
    </RouterLink>
  </div>

  <!-- Services -->
  <section class="space-y-3">
    <h2 class="text-sm font-semibold">Services</h2>
    <div v-if="overview.isPending.value" class="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
      <Skeleton v-for="i in 4" :key="i" class="h-40" />
    </div>
    <div v-else-if="overview.data.value" class="grid gap-3 md:grid-cols-2 xl:grid-cols-4">
      <Card v-for="svc in overview.data.value.services" :key="svc.name" class="gap-3 py-4">
        <CardHeader class="px-4">
          <div class="flex items-center justify-between gap-2">
            <CardTitle class="font-mono text-sm">{{ svc.name }}</CardTitle>
            <StatusBadge :status="svc.status" />
          </div>
        </CardHeader>
        <CardContent class="space-y-3 px-4 text-xs">
          <ul v-if="Object.keys(svc.checks).length" class="space-y-1">
            <li v-for="(check, name) in svc.checks" :key="name" class="flex items-center gap-1.5">
              <CircleCheck v-if="check.ok" class="size-3.5 shrink-0 text-emerald-500" />
              <CircleX v-else class="size-3.5 shrink-0 text-red-500" />
              <span class="font-medium">{{ name }}</span>
              <span v-if="!check.ok" class="text-muted-foreground truncate" :title="check.detail">{{ check.detail }}</span>
            </li>
          </ul>
          <p v-else class="text-muted-foreground">No health details.</p>

          <div v-if="svc.outbox" class="border-t pt-2">
            <div class="text-muted-foreground mb-1 font-medium">Outbox</div>
            <div class="grid grid-cols-3 gap-1 font-mono tabular-nums">
              <div>
                <div class="text-muted-foreground font-sans">pending</div>
                <span :class="svc.outbox.pending > 0 ? 'text-amber-600 dark:text-amber-400' : ''">{{ fmt(svc.outbox.pending) }}</span>
              </div>
              <div>
                <div class="text-muted-foreground font-sans">failed</div>
                <span :class="svc.outbox.failed > 0 ? 'text-red-600 dark:text-red-400' : ''">{{ fmt(svc.outbox.failed) }}</span>
              </div>
              <div>
                <div class="text-muted-foreground font-sans">sent/min</div>
                {{ fmt(svc.outbox.sent_last_minute) }}
              </div>
            </div>
            <div v-if="svc.outbox.oldest_pending_secs !== null" class="text-muted-foreground mt-1">
              Oldest waiting: {{ duration(svc.outbox.oldest_pending_secs) }}
            </div>
          </div>
        </CardContent>
      </Card>
    </div>
  </section>

  <!-- Event pipeline -->
  <section class="space-y-3">
    <h2 class="text-sm font-semibold">Event pipeline</h2>
    <div v-if="overview.isPending.value" class="space-y-2">
      <Skeleton v-for="i in 4" :key="i" class="h-16" />
    </div>
    <TooltipProvider v-else-if="overview.data.value">
      <div class="space-y-2">
        <Card v-for="topic in overview.data.value.topics" :key="topic.name" class="py-3">
          <CardContent class="flex flex-wrap items-center gap-x-4 gap-y-2 px-4 text-sm">
            <div class="text-muted-foreground flex w-36 shrink-0 flex-col font-mono text-xs">
              <span v-for="p in topic.producer.split(',')" :key="p">{{ p.trim() }}</span>
            </div>
            <ArrowRight class="text-muted-foreground size-4 shrink-0" />

            <div class="min-w-56">
              <div class="font-mono text-sm font-medium">{{ topic.name }}</div>
              <div v-if="topic.error" class="text-xs text-red-600 dark:text-red-400">{{ topic.error }}</div>
              <div v-else class="text-muted-foreground text-xs">
                {{ topic.partitions }} partitions · {{ fmt(topic.messages) }} messages retained
              </div>
            </div>

            <ArrowRight class="text-muted-foreground size-4 shrink-0" />

            <div class="flex flex-1 flex-wrap gap-2">
              <span v-if="!topic.consumers.length" class="text-muted-foreground text-xs italic">no consumers yet</span>
              <Badge
                v-for="c in topic.consumers"
                :key="c.group"
                variant="outline"
                class="font-mono"
                :class="c.lag > 0 ? 'border-amber-500/50 text-amber-600 dark:text-amber-400' : ''"
              >
                {{ c.group }} · lag {{ fmt(c.lag) }}
              </Badge>
            </div>

            <Tooltip>
              <TooltipTrigger as-child>
                <Badge
                  :variant="topic.dead_letters.pending > 0 ? 'destructive' : 'secondary'"
                  class="font-mono"
                >
                  DLQ {{ fmt(topic.dead_letters.pending) }} pending / {{ fmt(topic.dead_letters.total) }}
                </Badge>
              </TooltipTrigger>
              <TooltipContent>
                <template v-if="topic.dead_letters.pending > 0">
                  Inspect and replay with <code>warehouse-ops dlq show {{ topic.name }}</code>
                </template>
                <template v-else>{{ topic.dead_letters.topic }}: nothing waiting</template>
              </TooltipContent>
            </Tooltip>
          </CardContent>
        </Card>
      </div>
    </TooltipProvider>
  </section>
</template>
