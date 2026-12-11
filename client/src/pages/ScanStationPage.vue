<script setup lang="ts">
import { AlertTriangle, Minus, PackageSearch, Plus, ScanBarcode, Shuffle, Snowflake, X } from '@lucide/vue'
import { computed, nextTick, onMounted, ref, watch } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { toast } from 'vue-sonner'
import { actionError } from '@/api/client'
import type { ProblemCase, Resolution } from '@/api/types'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import { Textarea } from '@/components/ui/textarea'
import { useOpenCasesForSku, useProblemCases, useProduct, useResolveCase } from '@/composables/queries'
import { duration, fmt, time } from '@/lib/format'
import {
  reasonLabel,
  reasonTone,
  resolutionHint,
  resolutionLabel,
  resolutions,
  resolutionTone,
  sourceLabel,
} from '@/lib/problem'

// ── Scanning ────────────────────────────────────────────────────────────────────────────────
// A handheld scanner types the barcode and presses Enter, so the scan box is just an input that
// keeps focus. Here the barcode is the SKU.

const scanInput = ref<HTMLInputElement | null>(null)
const scanText = ref('')
const scanError = ref<string | null>(null)
const sku = ref<string | null>(null)

const product = useProduct(sku)
const cases = useOpenCasesForSku(sku)
const queue = useProblemCases('open', 100)

const selectedId = ref<string | null>(null)
const quantity = ref(1)
const resolution = ref<Resolution | null>(null)
const notes = ref('')

const selected = computed<ProblemCase | null>(
  () => cases.data.value?.find((c) => c.problem_id === selectedId.value) ?? null,
)

function focusScan() {
  nextTick(() => scanInput.value?.focus())
}
const route = useRoute()
onMounted(() => {
  // `?sku=` scans on arrival, so a scan can be linked to.
  if (typeof route.query.sku === 'string') scan(route.query.sku)
  focusScan()
})

function scan(code: string) {
  const text = code.trim()
  scanText.value = ''
  scanError.value = null
  if (!text) return
  if (!/^[0-9A-Z]{10}$/i.test(text)) {
    scanError.value = `“${text}” isn’t a product barcode`
    return
  }
  const scanned = text.toUpperCase()
  if (scanned === sku.value && selected.value) {
    // Same item scanned again: one more unit in hand.
    quantity.value = Math.min(quantity.value + 1, selected.value.quantity)
  } else {
    sku.value = scanned
    selectedId.value = null
    quantity.value = 1
    resolution.value = null
    notes.value = ''
  }
  focusScan()
}

/** For a demo without a scanner: scan an item that's waiting in Problem Solve. */
function simulateScan() {
  const open = queue.data.value ?? []
  if (!open.length) {
    toast.info('Nothing is waiting in Problem Solve')
    return
  }
  scan(String(open[Math.floor(Math.random() * open.length)]!.sku))
}

function clear() {
  sku.value = null
  selectedId.value = null
  resolution.value = null
  notes.value = ''
  scanError.value = null
  focusScan()
}

// Default to the oldest open case for the item; drop the selection if that case goes away.
watch(
  () => cases.data.value,
  (list) => {
    if (!list) return
    if (!list.some((c) => c.problem_id === selectedId.value)) {
      selectedId.value = list[0]?.problem_id ?? null
      quantity.value = 1
    } else if (selected.value && quantity.value > selected.value.quantity) {
      quantity.value = selected.value.quantity
    }
  },
)

function selectCase(id: string) {
  if (id === selectedId.value) return
  selectedId.value = id
  quantity.value = 1
}

function step(by: number) {
  if (!selected.value) return
  quantity.value = Math.max(1, Math.min(selected.value.quantity, quantity.value + by))
}

// ── Resolving ───────────────────────────────────────────────────────────────────────────────

const resolve = useResolveCase()

interface Done {
  at: string
  sku: string
  name: string
  quantity: number
  resolution: Resolution
}
/** What this station has done since the page was opened. */
const history = ref<Done[]>([])

/** Why a restow would come straight back here, if it would. */
const restowWarning = computed(() => {
  if (resolution.value !== 'restow') return null
  if (selected.value?.reason === 'no_compatible_location')
    return 'No location in the layout can take this product, so a restow will come straight back here unless the layout has changed.'
  if (selected.value?.reason === 'unknown_product')
    return 'Stow has no catalog record for this product, so a restow will come straight back here until the catalog has it.'
  return null
})

function confirm() {
  const problem = selected.value
  const choice = resolution.value
  if (!problem || !choice) return
  const units = quantity.value
  const name = product.data.value?.name ?? `SKU ${problem.sku}`
  resolve.mutate(
    {
      problemId: problem.problem_id,
      request: {
        resolution: choice,
        quantity: units,
        ...(notes.value.trim() ? { notes: notes.value.trim() } : {}),
      },
    },
    {
      onSuccess: () => {
        toast.success(`${resolutionLabel[choice]}: ${fmt(units)} × ${name}`, {
          description:
            units < problem.quantity
              ? `${fmt(problem.quantity - units)} still open on this case.`
              : choice === 'restow'
                ? 'Sent back to stow.'
                : 'Case closed.',
        })
        history.value.unshift({ at: new Date().toISOString(), sku: problem.sku, name, quantity: units, resolution: choice })
        history.value.splice(10)
        // Done with what's in hand. If nothing else is open for the item, ready for the next scan.
        const remaining = (cases.data.value ?? []).reduce((n, c) => n + c.quantity, 0) - units
        if (remaining <= 0) clear()
        else {
          resolution.value = null
          notes.value = ''
          quantity.value = 1
          focusScan()
        }
      },
      onError: (error) => {
        toast.error('Couldn’t resolve', { description: actionError(error) })
        focusScan()
      },
    },
  )
}

const ageSecs = (iso: string) => Math.max(0, (Date.now() - new Date(iso).getTime()) / 1000)
const dims = computed(() => {
  const d = product.data.value?.dimensions
  return d ? `${d.length_mm} × ${d.width_mm} × ${d.height_mm} mm` : null
})
</script>

<template>
  <PageHeader
    title="Scan station"
    description="Scan an item from the Problem Solve area, check what's wrong with it, and decide where it goes."
  >
    <Button variant="outline" as-child>
      <RouterLink to="/problem-solve">Case queue</RouterLink>
    </Button>
  </PageHeader>

  <!-- Scan box -->
  <Card class="py-4">
    <CardContent class="flex flex-wrap items-center gap-3 px-4">
      <ScanBarcode class="text-muted-foreground size-6 shrink-0" />
      <form class="min-w-60 flex-1" @submit.prevent="scan(scanText)">
        <input
          ref="scanInput"
          v-model="scanText"
          inputmode="numeric"
          autocomplete="off"
          placeholder="Scan or type a barcode (SKU), then Enter"
          aria-label="Barcode"
          class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-12 w-full rounded-md border px-4 font-mono text-lg outline-none focus-visible:ring-[3px]"
        />
      </form>
      <Button variant="secondary" size="lg" :disabled="queue.isPending.value" @click="simulateScan">
        <Shuffle /> Simulate scan
      </Button>
      <Button v-if="sku !== null" variant="ghost" size="lg" @click="clear"><X /> Clear</Button>
      <p v-if="scanError" class="text-destructive w-full text-sm">{{ scanError }}</p>
    </CardContent>
  </Card>

  <ErrorBanner v-if="cases.error.value" :error="cases.error.value" title="Problem Solve unavailable" />

  <!-- Nothing scanned yet -->
  <div
    v-if="sku === null"
    class="text-muted-foreground flex flex-col items-center gap-2 rounded-xl border border-dashed py-16 text-center"
  >
    <PackageSearch class="size-10" />
    <p class="text-sm">Scan an item to bring it up here.</p>
    <p class="text-xs">{{ fmt(queue.data.value?.length) }} case(s) waiting in the queue.</p>
  </div>

  <div v-else class="grid gap-4 lg:grid-cols-[minmax(0,2fr)_minmax(0,3fr)]">
    <!-- The item -->
    <div class="space-y-4">
      <Card class="gap-3">
        <CardHeader>
          <CardDescription class="font-mono">SKU {{ sku }}</CardDescription>
          <Skeleton v-if="product.isPending.value" class="h-7 w-48" />
          <CardTitle v-else-if="product.data.value" class="text-2xl">{{ product.data.value.name }}</CardTitle>
          <CardTitle v-else class="text-destructive">Not in the catalog</CardTitle>
        </CardHeader>
        <CardContent v-if="product.data.value" class="space-y-3">
          <dl class="grid grid-cols-2 gap-x-4 gap-y-2 text-sm">
            <dt class="text-muted-foreground">Size</dt>
            <dd class="font-mono">{{ dims }}</dd>
            <dt class="text-muted-foreground">Weight</dt>
            <dd class="font-mono">{{ fmt(product.data.value.weight_g) }} g</dd>
            <dt class="text-muted-foreground">Storage</dt>
            <dd class="capitalize">{{ product.data.value.temperature }}</dd>
          </dl>
          <div class="flex flex-wrap gap-2">
            <Badge v-if="product.data.value.fragile" variant="secondary" class="bg-amber-500/15 text-amber-600 dark:text-amber-400">
              Fragile
            </Badge>
            <Badge v-if="product.data.value.hazmat_class" variant="secondary" class="bg-red-500/15 text-red-600 dark:text-red-400">
              <AlertTriangle /> Hazmat {{ product.data.value.hazmat_class }}
            </Badge>
            <Badge v-if="product.data.value.temperature !== 'ambient'" variant="secondary" class="bg-sky-500/15 text-sky-600 dark:text-sky-400">
              <Snowflake /> {{ product.data.value.temperature }}
            </Badge>
          </div>
        </CardContent>
      </Card>

      <!-- Its open cases -->
      <Card class="gap-3">
        <CardHeader>
          <CardTitle>Open cases</CardTitle>
          <CardDescription>Oldest first. Pick the one the item in your hand belongs to.</CardDescription>
        </CardHeader>
        <CardContent class="space-y-2">
          <Skeleton v-if="cases.isPending.value" class="h-16 w-full" />
          <p v-else-if="!cases.data.value?.length" class="text-muted-foreground text-sm">
            Nothing open for this item in Problem Solve.
          </p>
          <button
            v-for="c in cases.data.value"
            v-else
            :key="c.problem_id"
            type="button"
            class="hover:bg-muted/50 w-full rounded-lg border p-3 text-left transition-colors"
            :class="c.problem_id === selectedId ? 'border-primary ring-primary/30 ring-2' : ''"
            @click="selectCase(c.problem_id)"
          >
            <div class="flex items-center justify-between gap-2">
              <Badge variant="secondary" :class="reasonTone[c.reason]">{{ reasonLabel[c.reason] }}</Badge>
              <span class="font-mono text-sm">{{ fmt(c.quantity) }} open</span>
            </div>
            <p class="mt-1.5 text-sm">{{ c.detail }}</p>
            <p class="text-muted-foreground mt-1 text-xs">
              From {{ sourceLabel[c.source].toLowerCase() }} · waiting {{ duration(ageSecs(c.reported_at)) }} ·
              <span class="font-mono">{{ c.problem_id.slice(0, 8) }}</span>
            </p>
          </button>
        </CardContent>
      </Card>
    </div>

    <!-- The decision -->
    <Card v-if="selected" class="gap-4">
      <CardHeader>
        <CardTitle>What happens to it?</CardTitle>
        <CardDescription>Scanning the same item again adds one to the count.</CardDescription>
      </CardHeader>
      <CardContent class="space-y-5">
        <div class="space-y-2">
          <Label>Units</Label>
          <div class="flex items-center gap-2">
            <Button variant="outline" size="icon" aria-label="One fewer" :disabled="quantity <= 1" @click="step(-1)">
              <Minus />
            </Button>
            <span class="w-16 text-center font-mono text-2xl tabular-nums">{{ quantity }}</span>
            <Button variant="outline" size="icon" aria-label="One more" :disabled="quantity >= selected.quantity" @click="step(1)">
              <Plus />
            </Button>
            <span class="text-muted-foreground text-sm">of {{ fmt(selected.quantity) }}</span>
            <Button
              variant="ghost"
              size="sm"
              :disabled="quantity === selected.quantity"
              @click="quantity = selected.quantity"
            >
              All
            </Button>
          </div>
        </div>

        <div class="grid gap-2 sm:grid-cols-2">
          <button
            v-for="r in resolutions"
            :key="r"
            type="button"
            class="hover:bg-muted/50 rounded-lg border p-3 text-left transition-colors"
            :class="r === resolution ? 'border-primary ring-primary/30 ring-2' : ''"
            @click="resolution = r"
          >
            <Badge variant="secondary" :class="resolutionTone[r]">{{ resolutionLabel[r] }}</Badge>
            <p class="text-muted-foreground mt-1.5 text-sm">{{ resolutionHint[r] }}</p>
          </button>
        </div>

        <p v-if="restowWarning" class="flex gap-2 rounded-md bg-amber-500/10 p-3 text-sm text-amber-700 dark:text-amber-400">
          <AlertTriangle class="mt-0.5 size-4 shrink-0" />
          {{ restowWarning }}
        </p>

        <div class="grid gap-2">
          <Label for="scan-notes">Notes (optional)</Label>
          <Textarea id="scan-notes" v-model="notes" rows="2" maxlength="500" placeholder="e.g. crushed outer carton, RMA 1234" />
        </div>

        <Button size="lg" class="w-full" :disabled="!resolution || resolve.isPending.value" @click="confirm">
          <template v-if="resolve.isPending.value">Resolving…</template>
          <template v-else-if="resolution">{{ resolutionLabel[resolution] }} {{ fmt(quantity) }} × {{ product.data.value?.name ?? `SKU ${sku}` }}</template>
          <template v-else>Choose what happens to it</template>
        </Button>
      </CardContent>
    </Card>
  </div>

  <!-- This station's recent work -->
  <Card v-if="history.length" class="gap-3">
    <CardHeader>
      <CardTitle>This session</CardTitle>
    </CardHeader>
    <CardContent class="space-y-1.5">
      <div v-for="(h, i) in history" :key="i" class="flex items-center gap-3 text-sm">
        <span class="text-muted-foreground w-16 font-mono text-xs">{{ time(h.at) }}</span>
        <Badge variant="secondary" :class="resolutionTone[h.resolution]">{{ resolutionLabel[h.resolution] }}</Badge>
        <span class="font-mono">{{ fmt(h.quantity) }} ×</span>
        <span class="truncate">{{ h.name }}</span>
      </div>
    </CardContent>
  </Card>
</template>
