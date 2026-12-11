<script setup lang="ts">
import {
  Calculator,
  CheckCircle2,
  ClipboardCheck,
  Loader2,
  MapPin,
  Minus,
  Plus,
  ScanLine,
  TriangleAlert,
} from '@lucide/vue'
import { useLocalStorage } from '@vueuse/core'
import { computed, nextTick, onBeforeUnmount, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { toast } from 'vue-sonner'
import { actionError, ApiError } from '@/api/client'
import type { CountTask } from '@/api/types'
import PageHeader from '@/components/PageHeader.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Label } from '@/components/ui/label'
import { Skeleton } from '@/components/ui/skeleton'
import { useClaimCount, useCount, useProduct, useSubmitCount } from '@/composables/queries'
import { fmt, time } from '@/lib/format'
import { varianceText, varianceTone } from '@/lib/icqa'
import { shortId } from '@/lib/orders'

// A counter's handheld. Counts are BLIND: this page never shows how many units the system
// expects in the bin (nor how many were short), so the counter counts what's really there.

const MAX_COUNT = 100_000

// ── Counter and count ───────────────────────────────────────────────────────────────────────

const counterId = useLocalStorage('warehouse.counterId', `CT-${String(Math.floor(Math.random() * 100)).padStart(2, '0')}`)

/** locate: walk to the bin and prove it; count: enter what's there; result: what inventory made of it. */
type Phase = 'locate' | 'count' | 'result'

const task = ref<CountTask | null>(null)
const phase = ref<Phase>('locate')
const nothingToCount = ref(false)

const claim = useClaimCount()
const submit = useSubmitCount()
const product = useProduct(computed(() => task.value?.sku ?? null))
const productName = computed(() => product.data.value?.name ?? (task.value ? `SKU ${task.value.sku}` : ''))

/** Why a request failed, keeping the service's own words for conflicts. */
const failure = (error: unknown) =>
  error instanceof ApiError && error.status === 409 ? error.message : actionError(error)

function getCount() {
  const id = counterId.value.trim()
  if (!id) return
  nothingToCount.value = false
  claim.mutate(
    { counter_id: id },
    {
      onSuccess: (claimed) => {
        stopPolling()
        submitted.value = null
        scanError.value = null
        counted.value = ''
        if (!claimed) {
          task.value = null
          nothingToCount.value = true
          return
        }
        task.value = claimed
        phase.value = 'locate'
        focusScan()
      },
      onError: (error) => toast.error('Couldn’t get a count', { description: failure(error) }),
    },
  )
}

function leave() {
  stopPolling()
  task.value = null
  submitted.value = null
  nothingToCount.value = false
}

// ── At the bin ──────────────────────────────────────────────────────────────────────────────

const scanInput = ref<HTMLInputElement | null>(null)
const scanText = ref('')
const scanError = ref<string | null>(null)

function focusScan() {
  nextTick(() => scanInput.value?.focus())
}

function scan(code: string) {
  const text = code.trim()
  scanText.value = ''
  scanError.value = null
  const count = task.value
  if (!text || !count) return
  if (text.toUpperCase() === count.bin_id.toUpperCase()) {
    atBin()
    return
  }
  scanError.value =
    text.toUpperCase() === count.sku
      ? `That's the item. Scan the bin label (${count.bin_id}) to start counting.`
      : `That's bin ${text.toUpperCase()}; this count is in bin ${count.bin_id}.`
  focusScan()
}

function atBin() {
  scanError.value = null
  phase.value = 'count'
  nextTick(() => countInput.value?.focus())
}

// ── Counting ────────────────────────────────────────────────────────────────────────────────

const countInput = ref<HTMLInputElement | null>(null)
/** '' until the counter enters something, so an untouched box can't be submitted as 0. */
const counted = ref<number | ''>('')
const validCount = computed(
  () => typeof counted.value === 'number' && Number.isInteger(counted.value) && counted.value >= 0 && counted.value <= MAX_COUNT,
)

function step(by: number) {
  const n = typeof counted.value === 'number' && Number.isFinite(counted.value) ? counted.value : 0
  counted.value = Math.max(0, Math.min(MAX_COUNT, Math.floor(n) + by))
}

/** The submit response; the polled count replaces it once inventory has applied it. */
const submitted = ref<CountTask | null>(null)

function send() {
  const count = task.value
  if (!count || !validCount.value || submit.isPending.value) return
  const value = counted.value as number
  submit.mutate(
    { countId: count.count_id, counterId: counterId.value.trim(), counted: value },
    {
      onSuccess: (done) => {
        submitted.value = done
        showResult()
      },
      onError: (error) => {
        if (error instanceof ApiError && error.status === 409) {
          // Already counted (e.g. submitted twice): show what's recorded.
          toast.info('This count was already submitted', { description: error.message })
          showResult()
        } else if (error instanceof ApiError && error.status === 404) {
          toast.error('This count no longer exists', { description: 'Get the next count.' })
          leave()
        } else {
          toast.error('Couldn’t submit the count', { description: actionError(error) })
        }
      },
    },
  )
}

// ── Result ──────────────────────────────────────────────────────────────────────────────────
// books_before and variance arrive a moment after the submit, once inventory has applied the
// count, so poll quickly for a few seconds.

const POLL_FOR_MS = 10_000
const polling = ref(false)
const waitedOut = ref(false)
let pollTimer: ReturnType<typeof setTimeout> | undefined

const resultId = computed(() => (phase.value === 'result' ? (task.value?.count_id ?? null) : null))
const result = useCount(resultId, () => (polling.value ? 1000 : 3000))

const outcome = computed<CountTask | null>(() => {
  const polled = result.data.value
  if (polled && polled.count_id === resultId.value) return polled
  return submitted.value
})
const applied = computed(() => outcome.value?.variance != null)

function showResult() {
  phase.value = 'result'
  stopPolling()
  polling.value = true
  waitedOut.value = false
  pollTimer = setTimeout(() => {
    polling.value = false
    if (!applied.value) waitedOut.value = true
  }, POLL_FOR_MS)
}

function stopPolling() {
  if (pollTimer) clearTimeout(pollTimer)
  pollTimer = undefined
  polling.value = false
  waitedOut.value = false
}
onBeforeUnmount(stopPolling)

interface Done {
  count_id: string
  at: string
  bin_id: string
  sku: string
  name: string
  counted: number
  variance: number | null
}
/** What this station has counted since the page was opened. */
const history = ref<Done[]>([])

watch(outcome, (count) => {
  if (!count || count.counted == null || phase.value !== 'result') return
  if (count.variance != null) stopPolling()
  const entry: Done = {
    count_id: count.count_id,
    at: count.counted_at ?? new Date().toISOString(),
    bin_id: count.bin_id,
    sku: count.sku,
    name: productName.value,
    counted: count.counted,
    variance: count.variance,
  }
  const i = history.value.findIndex((h) => h.count_id === count.count_id)
  if (i >= 0) history.value[i] = entry
  else {
    history.value.unshift(entry)
    history.value.splice(10)
  }
})
</script>

<template>
  <PageHeader
    title="Count station"
    description="A counter's handheld: claim a count, go to the bin, and count the item without being told how many to expect."
  >
    <Button variant="outline" as-child>
      <RouterLink to="/icqa">ICQA overview</RouterLink>
    </Button>
  </PageHeader>

  <!-- Sign in / claim -->
  <Card v-if="!task" class="py-4">
    <CardContent class="flex flex-wrap items-end gap-3 px-4">
      <div class="grid gap-1.5">
        <Label for="counter-id">Counter</Label>
        <input
          id="counter-id"
          v-model="counterId"
          autocomplete="off"
          maxlength="32"
          class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-10 w-44 rounded-md border px-3 font-mono outline-none focus-visible:ring-[3px]"
          @keydown.enter="getCount"
        />
      </div>
      <Button size="lg" :disabled="!counterId.trim() || claim.isPending.value" @click="getCount">
        <Calculator /> {{ claim.isPending.value ? 'Getting a count…' : 'Get count' }}
      </Button>
      <p class="text-muted-foreground w-full text-xs">
        If this counter already has a count in progress, you'll pick up where you left off.
      </p>
    </CardContent>
  </Card>

  <div
    v-if="!task && nothingToCount"
    class="text-muted-foreground flex flex-col items-center gap-2 rounded-xl border border-dashed py-16 text-center"
  >
    <ClipboardCheck class="size-10" />
    <p class="text-sm">Nothing to count right now.</p>
    <p class="text-xs">Short picks raise counts; they'll show up here.</p>
  </div>

  <template v-if="task">
    <!-- Who and which count -->
    <Card class="py-4">
      <CardContent class="flex flex-wrap items-center justify-between gap-2 px-4 text-sm">
        <span>
          <span class="font-mono font-medium">{{ counterId }}</span>
          <span class="text-muted-foreground"> · count <span class="font-mono">{{ shortId(task.count_id) }}</span></span>
        </span>
        <Button v-if="phase !== 'result'" variant="ghost" size="sm" @click="leave">Sign out</Button>
      </CardContent>
    </Card>

    <!-- The count -->
    <Card v-if="phase !== 'result'" class="gap-4 border-sky-500/40">
      <CardHeader>
        <CardDescription>{{ phase === 'locate' ? 'Step 1 of 2: go to the bin' : 'Step 2 of 2: count' }}</CardDescription>
        <CardTitle class="flex items-center gap-2 text-3xl">
          <MapPin class="size-7 shrink-0 text-sky-600 dark:text-sky-400" />
          <span>Go to bin <span class="font-mono">{{ task.bin_id }}</span></span>
        </CardTitle>
      </CardHeader>
      <CardContent class="space-y-5">
        <div>
          <div class="text-muted-foreground text-xs font-medium uppercase">Count every unit of</div>
          <Skeleton v-if="product.isPending.value" class="mt-1 h-7 w-56" />
          <div v-else class="text-xl font-medium">{{ productName }}</div>
          <div class="text-muted-foreground font-mono text-sm">SKU {{ task.sku }}</div>
        </div>

        <!-- Prove you're at the bin -->
        <template v-if="phase === 'locate'">
          <form class="flex flex-wrap items-center gap-3" @submit.prevent="scan(scanText)">
            <ScanLine class="text-muted-foreground size-6 shrink-0" />
            <input
              ref="scanInput"
              v-model="scanText"
              autocomplete="off"
              placeholder="Scan the bin label, then Enter"
              aria-label="Scan bin"
              class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-12 min-w-56 flex-1 rounded-md border px-4 font-mono text-lg outline-none focus-visible:ring-[3px]"
            />
            <Button type="button" size="lg" @click="atBin">I'm at the bin</Button>
          </form>
          <p v-if="scanError" class="text-destructive text-sm">{{ scanError }}</p>
        </template>

        <!-- Enter the count -->
        <form v-else class="space-y-3" @submit.prevent="send">
          <Label for="counted">Units of this item in the bin</Label>
          <div class="flex flex-wrap items-center gap-2">
            <Button type="button" variant="outline" size="icon" class="size-12" aria-label="One fewer" @click="step(-1)">
              <Minus />
            </Button>
            <input
              id="counted"
              ref="countInput"
              v-model.number="counted"
              type="number"
              inputmode="numeric"
              min="0"
              :max="MAX_COUNT"
              step="1"
              placeholder="?"
              class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-12 w-32 rounded-md border text-center font-mono text-3xl tabular-nums outline-none focus-visible:ring-[3px]"
            />
            <Button type="button" variant="outline" size="icon" class="size-12" aria-label="One more" @click="step(1)">
              <Plus />
            </Button>
            <Button type="button" variant="ghost" @click="counted = 0">Bin empty (0)</Button>
          </div>
          <p class="text-muted-foreground text-xs">
            Count only this item. Inventory will correct its books to whatever you count.
          </p>
          <div class="flex flex-wrap gap-2">
            <Button type="submit" size="lg" :disabled="!validCount || submit.isPending.value">
              <template v-if="submit.isPending.value">Submitting…</template>
              <template v-else-if="validCount">Submit count: {{ fmt(counted as number) }}</template>
              <template v-else>Enter the count</template>
            </Button>
            <Button type="button" size="lg" variant="ghost" :disabled="submit.isPending.value" @click="phase = 'locate'">
              Back
            </Button>
          </div>
        </form>
      </CardContent>
    </Card>

    <!-- Outcome -->
    <Card v-else-if="outcome" class="gap-4" :class="applied ? 'border-teal-500/40' : ''">
      <CardHeader>
        <CardDescription>
          Bin <span class="font-mono">{{ outcome.bin_id }}</span> · {{ productName }} ·
          <span class="font-mono">SKU {{ outcome.sku }}</span>
        </CardDescription>
        <CardTitle class="flex items-center gap-2 text-2xl">
          <template v-if="!applied && !waitedOut">
            <Loader2 class="size-6 animate-spin" /> Count submitted, applying to inventory…
          </template>
          <template v-else-if="!applied">
            <TriangleAlert class="size-6 text-amber-600 dark:text-amber-400" /> Count submitted
          </template>
          <template v-else-if="outcome.variance === 0">
            <CheckCircle2 class="size-6 text-teal-600 dark:text-teal-400" /> Count matched the books
          </template>
          <template v-else>
            <CheckCircle2 class="size-6 text-teal-600 dark:text-teal-400" />
            <span>
              Inventory corrected by
              <span class="font-mono" :class="varianceTone(outcome.variance)">{{ varianceText(outcome.variance) }}</span>
            </span>
          </template>
        </CardTitle>
      </CardHeader>
      <CardContent class="space-y-5">
        <dl class="grid max-w-md grid-cols-3 gap-4">
          <div>
            <dt class="text-muted-foreground text-xs font-medium uppercase">Counted</dt>
            <dd class="font-mono text-3xl font-semibold tabular-nums">{{ fmt(outcome.counted) }}</dd>
          </div>
          <div>
            <dt class="text-muted-foreground text-xs font-medium uppercase">Books before</dt>
            <dd class="font-mono text-3xl font-semibold tabular-nums">
              <template v-if="applied">{{ fmt(outcome.books_before) }}</template>
              <span v-else class="text-muted-foreground">…</span>
            </dd>
          </div>
          <div>
            <dt class="text-muted-foreground text-xs font-medium uppercase">Variance</dt>
            <dd class="font-mono text-3xl font-semibold tabular-nums" :class="varianceTone(outcome.variance)">
              <template v-if="applied">{{ varianceText(outcome.variance) }}</template>
              <span v-else class="text-muted-foreground">…</span>
            </dd>
          </div>
        </dl>
        <p v-if="!applied && waitedOut" class="text-muted-foreground text-sm">
          Inventory hasn't applied it yet. The result will show here and on the ICQA page when it does.
        </p>
        <p v-else-if="applied && outcome.variance !== 0" class="text-muted-foreground text-sm">
          {{ (outcome.variance ?? 0) < 0 ? 'Units the books thought were here have been written off.' : 'Extra units found have been added to stock.' }}
          The bin's hold is released.
        </p>
        <p v-else-if="applied" class="text-muted-foreground text-sm">The bin's hold is released.</p>
        <div class="flex gap-2">
          <Button size="lg" :disabled="claim.isPending.value" @click="getCount">
            <Calculator /> {{ claim.isPending.value ? 'Getting a count…' : 'Get next count' }}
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
      <div v-for="h in history" :key="h.count_id" class="flex items-center gap-3 text-sm">
        <span class="text-muted-foreground w-16 font-mono text-xs">{{ time(h.at) }}</span>
        <span class="w-24 shrink-0 font-mono text-xs">{{ h.bin_id }}</span>
        <span class="min-w-0 flex-1 truncate">{{ h.name }}</span>
        <span class="font-mono tabular-nums">counted {{ fmt(h.counted) }}</span>
        <Badge v-if="h.variance == null" variant="secondary">pending</Badge>
        <Badge v-else variant="secondary" class="font-mono" :class="varianceTone(h.variance)">{{ varianceText(h.variance) }}</Badge>
      </div>
    </CardContent>
  </Card>
</template>
