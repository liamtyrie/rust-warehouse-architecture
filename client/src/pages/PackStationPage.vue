<script setup lang="ts">
import {
  CheckCircle2,
  Circle,
  PackageCheck,
  Printer,
  ScanLine,
  ShieldAlert,
  TriangleAlert,
} from '@lucide/vue'
import { useLocalStorage } from '@vueuse/core'
import { computed, nextTick, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { toast } from 'vue-sonner'
import { actionError, ApiError } from '@/api/client'
import type { PackJob, ToteItem } from '@/api/types'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Label } from '@/components/ui/label'
import { Progress } from '@/components/ui/progress'
import { useClaimPackJob, usePackJob, usePackOrder, useProductNames } from '@/composables/queries'
import { fmt, pct, time } from '@/lib/format'
import { shortId } from '@/lib/orders'
import {
  cartonLabel,
  carrierLabel,
  carrierRule,
  carrierTone,
  dimensions,
  fragileTone,
  hazmatTone,
  weight,
} from '@/lib/outbound'

// A pack station: claim a fully picked order, bring and scan each of its totes, pack the
// recommended cartons, then print a shipping label per package.

const { names } = useProductNames()
const nameOf = (item: { sku: number; name: string }) => item.name || names.value.get(item.sku) || `SKU ${item.sku}`

// ── Packer and order ────────────────────────────────────────────────────────────────────────

const packerId = useLocalStorage('warehouse.packerId', `PA-${String(Math.floor(Math.random() * 100)).padStart(2, '0')}`)

/** totes: bring and scan every tote; pack: pack the recommended cartons; labels: what was printed. */
type Phase = 'totes' | 'pack' | 'labels'

const job = ref<PackJob | null>(null)
const phase = ref<Phase>('totes')
const nothingToPack = ref(false)
/** Why the last "Packed" was refused (422: the cartons couldn't be planned). */
const packProblem = ref<string | null>(null)

const claim = useClaimPackJob()
const pack = usePackOrder()

// While packing, keep the order fresh (e.g. a recommendation that changes with the catalog).
const liveId = computed(() => (job.value && phase.value !== 'labels' ? job.value.order_id : null))
const live = usePackJob(liveId)
const current = computed<PackJob | null>(() => {
  const polled = live.data.value
  if (polled && job.value && polled.order_id === job.value.order_id && phase.value !== 'labels') return polled
  return job.value
})

/** Why a request failed, keeping the service's own words for conflicts. */
const failure = (error: unknown) =>
  error instanceof ApiError && error.status === 409 ? error.message : actionError(error)

function getOrder() {
  const id = packerId.value.trim()
  if (!id) return
  nothingToPack.value = false
  claim.mutate(
    { packer_id: id },
    {
      onSuccess: (claimed) => {
        scanError.value = null
        scanText.value = ''
        packProblem.value = null
        scanned.value = new Set()
        if (!claimed) {
          job.value = null
          nothingToPack.value = true
          return
        }
        job.value = claimed
        if (claimed.status === 'packed') {
          showLabels(claimed)
          return
        }
        phase.value = 'totes'
        focusScan()
      },
      onError: (error) => toast.error('Couldn’t get an order', { description: failure(error) }),
    },
  )
}

function leave() {
  job.value = null
  nothingToPack.value = false
  packProblem.value = null
  scanned.value = new Set()
}

// ── Totes ───────────────────────────────────────────────────────────────────────────────────
// The packer brings every tote the order was picked into and scans each one, so nothing is
// left behind and no other order's tote gets packed by mistake.

const scanInput = ref<HTMLInputElement | null>(null)
const scanText = ref('')
const scanError = ref<string | null>(null)
const scanned = ref(new Set<string>())

const totes = computed(() => current.value?.totes ?? [])
const allScanned = computed(() => totes.value.length > 0 && totes.value.every((t) => scanned.value.has(t)))

/** The order's items, grouped by the tote they're in, in the order's tote order. */
const itemsByTote = computed(() => {
  const groups = new Map<string, ToteItem[]>()
  for (const tote of totes.value) groups.set(tote, [])
  for (const item of current.value?.items ?? []) {
    if (!groups.has(item.tote_id)) groups.set(item.tote_id, [])
    groups.get(item.tote_id)!.push(item)
  }
  return [...groups].map(([tote, items]) => ({
    tote,
    items,
    units: items.reduce((n, i) => n + i.quantity, 0),
  }))
})

function focusScan() {
  nextTick(() => scanInput.value?.focus())
}

function scan(code: string) {
  const text = code.trim()
  scanText.value = ''
  scanError.value = null
  if (!text || !current.value) return
  const tote = totes.value.find((t) => t.toUpperCase() === text.toUpperCase())
  if (!tote) {
    scanError.value = `That's tote ${text.toUpperCase()}; this order is in ${totes.value.join(', ')}.`
    focusScan()
    return
  }
  if (scanned.value.has(tote)) {
    scanError.value = `Tote ${tote} is already here.`
    focusScan()
    return
  }
  toteHere(tote)
}

function toteHere(tote: string) {
  scanError.value = null
  scanned.value = new Set(scanned.value).add(tote)
  focusScan()
}

watch(allScanned, (done) => {
  if (done && phase.value === 'totes') phase.value = 'pack'
})

// ── Pack ────────────────────────────────────────────────────────────────────────────────────

const packages = computed(() => current.value?.packages ?? [])
const totalWeight = computed(() => packages.value.reduce((n, p) => n + p.weight_g, 0))

function packed() {
  const order = current.value
  if (!order || pack.isPending.value) return
  packProblem.value = null
  pack.mutate(
    { orderId: order.order_id, packerId: packerId.value.trim() },
    {
      onSuccess: (done) => showLabels(done),
      onError: async (error) => {
        if (error instanceof ApiError && error.status === 409) {
          // Already packed (e.g. pressed twice, or on another station): show what was printed.
          const fresh = await live.refetch()
          if (fresh.data?.status === 'packed') {
            toast.info('This order was already packed', { description: error.message })
            showLabels(fresh.data)
          } else {
            toast.error('Couldn’t pack the order', { description: error.message })
          }
        } else if (error instanceof ApiError && error.status === 422) {
          packProblem.value = error.message
        } else if (error instanceof ApiError && error.status === 404) {
          toast.error('This order is no longer waiting to pack', { description: 'Get the next order.' })
          leave()
        } else {
          toast.error('Couldn’t pack the order', { description: actionError(error) })
        }
      },
    },
  )
}

// ── Labels ──────────────────────────────────────────────────────────────────────────────────

function showLabels(done: PackJob) {
  job.value = done
  phase.value = 'labels'
  packProblem.value = null
  record(done)
}

interface Done {
  order_id: string
  at: string
  totes: number
  units: number
  packages: number
  weight_g: number
  carriers: string[]
}
/** What this station has packed since the page was opened. */
const history = ref<Done[]>([])

function record(done: PackJob) {
  if (history.value.some((h) => h.order_id === done.order_id)) return
  history.value.unshift({
    order_id: done.order_id,
    at: done.packed_at ?? new Date().toISOString(),
    totes: done.totes.length,
    units: done.units,
    packages: done.packages.length,
    weight_g: done.packages.reduce((n, p) => n + p.weight_g, 0),
    carriers: [...new Set(done.packages.map((p) => carrierLabel[p.carrier]))],
  })
  history.value.splice(10)
}
</script>

<template>
  <PageHeader
    title="Pack station"
    description="A packer's bench: claim a picked order, scan each of its totes, pack the recommended cartons and print the labels."
  >
    <Button variant="outline" as-child>
      <RouterLink to="/packing">Packing overview</RouterLink>
    </Button>
  </PageHeader>

  <!-- Sign in / claim -->
  <Card v-if="!job" class="py-4">
    <CardContent class="flex flex-wrap items-end gap-3 px-4">
      <div class="grid gap-1.5">
        <Label for="packer-id">Packer</Label>
        <input
          id="packer-id"
          v-model="packerId"
          autocomplete="off"
          maxlength="32"
          class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-10 w-44 rounded-md border px-3 font-mono outline-none focus-visible:ring-[3px]"
          @keydown.enter="getOrder"
        />
      </div>
      <Button size="lg" :disabled="!packerId.trim() || claim.isPending.value" @click="getOrder">
        <PackageCheck /> {{ claim.isPending.value ? 'Getting an order…' : 'Get next order' }}
      </Button>
      <p class="text-muted-foreground w-full text-xs">
        If this packer already has an order in progress, you'll pick up where you left off.
      </p>
    </CardContent>
  </Card>

  <div
    v-if="!job && nothingToPack"
    class="text-muted-foreground flex flex-col items-center gap-2 rounded-xl border border-dashed py-16 text-center"
  >
    <PackageCheck class="size-10" />
    <p class="text-sm">Nothing to pack right now.</p>
    <p class="text-xs">Orders show up here once every one of their totes is picked.</p>
  </div>

  <template v-if="job && current">
    <!-- Who and which order -->
    <Card class="py-4">
      <CardContent class="space-y-2 px-4">
        <div class="flex flex-wrap items-center justify-between gap-2 text-sm">
          <span>
            <span class="font-mono font-medium">{{ packerId }}</span>
            <span class="text-muted-foreground">
              · order <span class="font-mono" :title="current.order_id">{{ shortId(current.order_id) }}</span> ·
              {{ fmt(current.units) }} units
            </span>
          </span>
          <span class="flex items-center gap-3">
            <span v-if="phase === 'totes'" class="font-mono tabular-nums">
              {{ fmt(scanned.size) }} of {{ fmt(totes.length) }} totes
            </span>
            <span v-else-if="phase === 'pack'" class="font-mono tabular-nums">{{ fmt(packages.length) }} package(s)</span>
            <Button v-if="phase !== 'labels'" variant="ghost" size="sm" @click="leave">Sign out</Button>
          </span>
        </div>
        <Progress v-if="phase === 'totes'" :model-value="pct(scanned.size, totes.length)" class="h-2" />
      </CardContent>
    </Card>

    <ErrorBanner v-if="live.error.value && phase !== 'labels'" :error="live.error.value" title="Order unavailable" />

    <!-- Step 1: bring the totes -->
    <Card v-if="phase === 'totes'" class="gap-4 border-sky-500/40">
      <CardHeader>
        <CardDescription>Step 1 of 2: bring the totes</CardDescription>
        <CardTitle class="text-3xl">Bring {{ totes.length === 1 ? 'this tote' : `these ${totes.length} totes` }}</CardTitle>
      </CardHeader>
      <CardContent class="space-y-4">
        <form class="flex flex-wrap items-center gap-3" @submit.prevent="scan(scanText)">
          <ScanLine class="text-muted-foreground size-6 shrink-0" />
          <input
            ref="scanInput"
            v-model="scanText"
            autocomplete="off"
            placeholder="Scan a tote, then Enter"
            aria-label="Scan tote"
            class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-12 min-w-56 flex-1 rounded-md border px-4 font-mono text-lg outline-none focus-visible:ring-[3px]"
          />
        </form>
        <p v-if="scanError" class="text-destructive text-sm">{{ scanError }}</p>

        <div class="grid gap-3 md:grid-cols-2">
          <div
            v-for="group in itemsByTote"
            :key="group.tote"
            class="rounded-lg border p-3"
            :class="scanned.has(group.tote) ? 'border-teal-500/40 bg-teal-500/5' : ''"
          >
            <div class="flex items-center justify-between gap-2">
              <span class="flex items-center gap-2">
                <CheckCircle2 v-if="scanned.has(group.tote)" class="size-5 text-teal-600 dark:text-teal-400" />
                <Circle v-else class="text-muted-foreground size-5" />
                <span class="font-mono text-xl font-semibold">{{ group.tote }}</span>
              </span>
              <Button
                v-if="!scanned.has(group.tote)"
                type="button"
                size="sm"
                variant="outline"
                @click="toteHere(group.tote)"
              >
                Tote here
              </Button>
              <span v-else class="text-xs text-teal-700 dark:text-teal-300">Here</span>
            </div>
            <div class="text-muted-foreground mt-0.5 text-xs">{{ fmt(group.units) }} units</div>
            <ul class="mt-2 space-y-1">
              <li v-for="item in group.items" :key="`${item.tote_id}-${item.sku}`" class="flex items-center gap-3 text-sm">
                <span class="min-w-0 flex-1 truncate">{{ nameOf(item) }}</span>
                <span class="text-muted-foreground font-mono text-xs">{{ item.sku }}</span>
                <span class="font-mono tabular-nums">× {{ fmt(item.quantity) }}</span>
              </li>
            </ul>
          </div>
        </div>
      </CardContent>
    </Card>

    <!-- Step 2: pack -->
    <Card v-else-if="phase === 'pack'" class="gap-4 border-sky-500/40">
      <CardHeader>
        <CardDescription>Step 2 of 2: pack</CardDescription>
        <CardTitle class="text-3xl">
          Pack {{ packages.length === 1 ? '1 package' : `${fmt(packages.length)} packages` }}
        </CardTitle>
      </CardHeader>
      <CardContent class="space-y-4">
        <div
          v-if="packProblem"
          role="alert"
          class="flex gap-3 rounded-xl border border-red-500/40 bg-red-500/10 p-4 text-sm"
        >
          <TriangleAlert class="mt-0.5 size-5 shrink-0 text-red-600 dark:text-red-400" />
          <div>
            <p class="font-medium">Can't plan the cartons for this order</p>
            <p class="text-muted-foreground">{{ packProblem }}</p>
          </div>
        </div>

        <p v-if="!packages.length && !packProblem" class="text-muted-foreground text-sm">
          No recommendation for this order yet.
        </p>

        <div class="grid gap-3 md:grid-cols-2">
          <div v-for="(p, i) in packages" :key="i" class="space-y-2 rounded-lg border p-3">
            <div>
              <div class="text-muted-foreground text-xs font-medium uppercase">
                Package {{ i + 1 }} of {{ packages.length }}
              </div>
              <div class="text-lg font-semibold">
                {{ cartonLabel[p.carton] }}
                <span class="text-muted-foreground font-mono text-sm font-normal">({{ dimensions(p) }})</span>
              </div>
            </div>
            <div class="flex flex-wrap items-center gap-1.5">
              <Badge variant="secondary" :class="carrierTone[p.carrier]">{{ carrierLabel[p.carrier] }}</Badge>
              <Badge variant="outline" class="font-mono">~{{ weight(p.weight_g) }}</Badge>
              <Badge v-if="p.fragile" variant="secondary" :class="fragileTone">Fragile: add padding</Badge>
              <Badge v-if="p.hazmat" variant="secondary" :class="hazmatTone"><ShieldAlert /> Hazmat label</Badge>
            </div>
            <ul class="space-y-1">
              <li v-for="item in p.items" :key="item.sku" class="flex items-center gap-3 text-sm">
                <span class="min-w-0 flex-1 truncate">{{ nameOf(item) }}</span>
                <span class="text-muted-foreground font-mono text-xs">{{ item.sku }}</span>
                <span class="font-mono tabular-nums">× {{ fmt(item.quantity) }}</span>
              </li>
            </ul>
          </div>
        </div>

        <div class="flex flex-wrap items-center gap-3">
          <Button size="lg" :disabled="pack.isPending.value || !packages.length" @click="packed">
            <Printer /> {{ pack.isPending.value ? 'Printing…' : 'Packed — print labels' }}
          </Button>
          <span class="text-muted-foreground text-sm">Estimated total {{ weight(totalWeight) }}</span>
          <span class="text-muted-foreground w-full text-xs">{{ carrierRule }}</span>
        </div>
      </CardContent>
    </Card>

    <!-- Step 3: labels -->
    <Card v-else class="gap-4 border-teal-500/40">
      <CardHeader>
        <CardDescription>
          Order <span class="font-mono">{{ shortId(current.order_id) }}</span> packed
          <template v-if="current.packed_at">at {{ time(current.packed_at) }}</template>
        </CardDescription>
        <CardTitle class="flex items-center gap-2 text-2xl">
          <CheckCircle2 class="size-6 text-teal-600 dark:text-teal-400" />
          {{ packages.length === 1 ? 'Label printed' : `${fmt(packages.length)} labels printed` }}
        </CardTitle>
      </CardHeader>
      <CardContent class="space-y-5">
        <div class="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
          <div
            v-for="(p, i) in packages"
            :key="p.package_id ?? i"
            class="space-y-3 rounded-md border-2 border-dashed border-zinc-400 bg-white p-4 text-zinc-900 shadow-sm"
          >
            <div class="flex items-center justify-between border-b border-zinc-300 pb-2">
              <span class="text-lg font-bold tracking-wide uppercase">{{ carrierLabel[p.carrier] }}</span>
              <span class="text-xs text-zinc-500">{{ i + 1 }} / {{ packages.length }}</span>
            </div>
            <div>
              <div class="text-[10px] font-medium tracking-wider text-zinc-500 uppercase">Tracking number</div>
              <div class="font-mono text-2xl font-bold tracking-wider break-all">{{ p.tracking_number ?? '–' }}</div>
            </div>
            <dl class="grid grid-cols-3 gap-2 text-xs">
              <div>
                <dt class="text-zinc-500">Order</dt>
                <dd class="font-mono font-medium" :title="current.order_id">{{ shortId(current.order_id) }}</dd>
              </div>
              <div>
                <dt class="text-zinc-500">Weight</dt>
                <dd class="font-mono font-medium">{{ weight(p.weight_g) }}</dd>
              </div>
              <div>
                <dt class="text-zinc-500">Carton</dt>
                <dd class="font-mono font-medium" :title="dimensions(p)">{{ p.carton }}</dd>
              </div>
            </dl>
            <div v-if="p.fragile || p.hazmat" class="flex gap-1.5">
              <span v-if="p.fragile" class="rounded border border-zinc-900 px-1.5 py-0.5 text-[11px] font-bold uppercase">
                Fragile
              </span>
              <span v-if="p.hazmat" class="rounded bg-red-600 px-1.5 py-0.5 text-[11px] font-bold text-white uppercase">
                Hazmat
              </span>
            </div>
          </div>
        </div>
        <p class="text-muted-foreground text-sm">Put each package on the conveyor; it's loaded onto its carrier's trailer.</p>
        <div class="flex gap-2">
          <Button size="lg" :disabled="claim.isPending.value" @click="getOrder">
            <PackageCheck /> {{ claim.isPending.value ? 'Getting an order…' : 'Get next order' }}
          </Button>
          <Button size="lg" variant="ghost" @click="leave">Sign out</Button>
        </div>
      </CardContent>
    </Card>
  </template>

  <!-- This station's recent work -->
  <Card v-if="history.length" class="gap-3">
    <CardHeader>
      <CardTitle>This session</CardTitle>
    </CardHeader>
    <CardContent class="space-y-1.5">
      <div v-for="h in history" :key="h.order_id" class="flex items-center gap-3 text-sm">
        <span class="text-muted-foreground w-16 font-mono text-xs">{{ time(h.at) }}</span>
        <span class="w-20 shrink-0 font-mono text-xs" :title="h.order_id">{{ shortId(h.order_id) }}</span>
        <span class="min-w-0 flex-1 truncate">
          {{ fmt(h.units) }} units from {{ fmt(h.totes) }} tote(s) → {{ fmt(h.packages) }} package(s)
        </span>
        <span class="text-muted-foreground text-xs">{{ h.carriers.join(', ') }}</span>
        <span class="font-mono text-xs tabular-nums">{{ weight(h.weight_g) }}</span>
      </div>
    </CardContent>
  </Card>
</template>
