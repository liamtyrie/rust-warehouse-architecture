<script setup lang="ts">
import { CheckCircle2, Circle, LifeBuoy, MapPin, MapPinCheck, RotateCw, ScanLine, TriangleAlert } from '@lucide/vue'
import { useLocalStorage } from '@vueuse/core'
import { computed, nextTick, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { toast } from 'vue-sonner'
import { actionError, ApiError } from '@/api/client'
import type { StowSuggestion, StowTote } from '@/api/types'
import PageHeader from '@/components/PageHeader.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Label } from '@/components/ui/label'
import { Progress } from '@/components/ui/progress'
import { useClaimStowTote, useProductNames, useStowItem } from '@/composables/queries'
import { fmt, pct, time } from '@/lib/format'
import { reasonLabel, reasonTone } from '@/lib/problem'

// A stow station: take the tote that has waited longest, then for each suggestion walk to the
// bin, scan the bin, scan the item, and put the units away. Units no bin can take are listed
// to bring to Problem Solve.

const { names } = useProductNames()
const nameOf = (item: { sku: number; name: string }) => item.name || names.value.get(item.sku) || `SKU ${item.sku}`

// ── Stower and tote ─────────────────────────────────────────────────────────────────────────

const stowerId = useLocalStorage('warehouse.stowerId', `ST-${String(Math.floor(Math.random() * 100)).padStart(2, '0')}`)

const tote = ref<StowTote | null>(null)
const nothingToStow = ref(false)
/** Why the last claim failed in a way worth retrying (503: stow is still catching up). */
const claimProblem = ref<string | null>(null)

const claim = useClaimStowTote()
const stow = useStowItem()

const suggestion = computed<StowSuggestion | null>(() => (tote.value?.status === 'stowing' ? tote.value.suggestion : null))
const handled = computed(() => (tote.value ? tote.value.stowed + tote.value.to_problem_solve : 0))

function getTote() {
  const id = stowerId.value.trim()
  if (!id) return
  nothingToStow.value = false
  claimProblem.value = null
  claim.mutate(
    { stower_id: id },
    {
      onSuccess: (claimed) => {
        resetScans()
        if (!claimed) {
          tote.value = null
          nothingToStow.value = true
          return
        }
        tote.value = claimed
        focusBin()
      },
      onError: (error) => {
        if (error instanceof ApiError && error.status === 503) {
          claimProblem.value = error.message
        } else {
          toast.error('Couldn’t get a tote', {
            description: error instanceof ApiError && error.status === 409 ? error.message : actionError(error),
          })
        }
      },
    },
  )
}

function leave() {
  tote.value = null
  nothingToStow.value = false
  claimProblem.value = null
  resetScans()
}

// ── Scans: bin, then item ───────────────────────────────────────────────────────────────────

const binInput = ref<HTMLInputElement | null>(null)
const itemInput = ref<HTMLInputElement | null>(null)
const binText = ref('')
const itemText = ref('')
/** The suggested bin, once scanned. */
const binScanned = ref<string | null>(null)
const scanError = ref<string | null>(null)
/** The server refused the put-away (409), or stow was briefly unavailable (503). */
const stowError = ref<{ message: string; retry: boolean } | null>(null)

function resetScans() {
  binText.value = ''
  itemText.value = ''
  binScanned.value = null
  scanError.value = null
  stowError.value = null
}

function focusBin() {
  nextTick(() => binInput.value?.focus())
}
function focusItem() {
  nextTick(() => itemInput.value?.focus())
}

// A new suggestion starts again from the bin scan.
watch(
  () => (suggestion.value ? `${suggestion.value.bin_id}|${suggestion.value.sku}|${suggestion.value.quantity}` : null),
  () => {
    binText.value = ''
    itemText.value = ''
    binScanned.value = null
    scanError.value = null
  },
)

function scanBin(code: string) {
  const text = code.trim()
  binText.value = ''
  scanError.value = null
  stowError.value = null
  const s = suggestion.value
  if (!text || !s) return
  if (text.toUpperCase() !== s.bin_id.toUpperCase()) {
    scanError.value = `That's not the suggested bin: you scanned ${text.toUpperCase()}, stow into ${s.bin_id}.`
    focusBin()
    return
  }
  binScanned.value = s.bin_id
  focusItem()
}

function scanItem(code: string) {
  const text = code.trim()
  itemText.value = ''
  scanError.value = null
  stowError.value = null
  const s = suggestion.value
  if (!text || !s || !binScanned.value) return
  const sku = Number(text.replace(/^SKU[\s-]*/i, ''))
  if (!Number.isInteger(sku) || sku !== s.sku) {
    scanError.value = `That's not the item: you scanned ${text}, the next item is SKU ${s.sku} (${nameOf(s)}).`
    focusItem()
    return
  }
  stowIt()
}

function stowIt() {
  const t = tote.value
  const s = suggestion.value
  if (!t || !s || !binScanned.value || stow.isPending.value) return
  stowError.value = null
  const placed = { ...s }
  stow.mutate(
    { tripId: t.trip_id, stower_id: stowerId.value.trim(), bin_id: binScanned.value, sku: s.sku },
    {
      onSuccess: (next) => {
        record(placed, t.tote_id)
        tote.value = next
        resetScans()
        if (next.status === 'stowing') focusBin()
      },
      onError: (error) => {
        if (error instanceof ApiError && error.status === 409) {
          stowError.value = { message: error.message, retry: false }
          // Start this suggestion again from the bin.
          binScanned.value = null
          focusBin()
        } else if (error instanceof ApiError && error.status === 503) {
          stowError.value = { message: error.message, retry: true }
        } else if (error instanceof ApiError && error.status === 404) {
          toast.error('This tote is no longer being stowed', { description: 'Get the next tote.' })
          leave()
        } else {
          stowError.value = { message: actionError(error), retry: true }
        }
      },
    },
  )
}

// ── This session ────────────────────────────────────────────────────────────────────────────

interface Done {
  key: string
  at: string
  tote_id: string
  sku: number
  name: string
  bin_id: string
  quantity: number
}
/** Put-aways from this station since the page was opened. */
const history = ref<Done[]>([])

function record(s: StowSuggestion, toteId: string) {
  const at = new Date().toISOString()
  history.value.unshift({ key: `${at}-${s.bin_id}-${s.sku}`, at, tote_id: toteId, sku: s.sku, name: nameOf(s), bin_id: s.bin_id, quantity: s.quantity })
  history.value.splice(15)
}
</script>

<template>
  <PageHeader
    title="Stow station"
    description="A stower's cart: take the next tote, walk to each suggested bin, scan the bin then the item, and put the units away."
  >
    <Button variant="outline" as-child>
      <RouterLink to="/stow">Stowing overview</RouterLink>
    </Button>
  </PageHeader>

  <!-- Sign in / claim -->
  <Card v-if="!tote" class="py-4">
    <CardContent class="flex flex-wrap items-end gap-3 px-4">
      <div class="grid gap-1.5">
        <Label for="stower-id">Stower</Label>
        <input
          id="stower-id"
          v-model="stowerId"
          autocomplete="off"
          maxlength="32"
          class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-10 w-44 rounded-md border px-3 font-mono outline-none focus-visible:ring-[3px]"
          @keydown.enter="getTote"
        />
      </div>
      <Button size="lg" :disabled="!stowerId.trim() || claim.isPending.value" @click="getTote">
        <MapPinCheck /> {{ claim.isPending.value ? 'Getting a tote…' : 'Get next tote' }}
      </Button>
      <p class="text-muted-foreground w-full text-xs">
        If this stower already has a tote in progress, you'll pick up where you left off.
      </p>
    </CardContent>
  </Card>

  <div
    v-if="!tote && claimProblem"
    role="alert"
    class="flex flex-wrap items-start gap-3 rounded-xl border border-amber-500/40 bg-amber-500/10 p-4 text-sm"
  >
    <TriangleAlert class="mt-0.5 size-5 shrink-0 text-amber-600 dark:text-amber-400" />
    <div class="min-w-0 flex-1">
      <p class="font-medium">Stow isn't ready for the next tote yet</p>
      <p class="text-muted-foreground">{{ claimProblem }}</p>
    </div>
    <Button variant="outline" :disabled="claim.isPending.value" @click="getTote"><RotateCw /> Try again</Button>
  </div>

  <div
    v-if="!tote && nothingToStow"
    class="text-muted-foreground flex flex-col items-center gap-2 rounded-xl border border-dashed py-16 text-center"
  >
    <MapPinCheck class="size-10" />
    <p class="text-sm">No totes waiting.</p>
    <p class="text-xs">Totes show up here once a receiver has filled one at the dock.</p>
  </div>

  <template v-if="tote">
    <!-- Who and which tote -->
    <Card class="py-4">
      <CardContent class="space-y-2 px-4">
        <div class="flex flex-wrap items-center justify-between gap-2 text-sm">
          <span>
            <span class="font-mono font-medium">{{ stowerId }}</span>
            <span class="text-muted-foreground">
              · tote <span class="font-mono text-foreground font-medium">{{ tote.tote_id }}</span> · {{ fmt(tote.units) }} units
            </span>
            <Badge v-if="tote.source === 'restow'" variant="secondary" class="ml-2 bg-violet-500/15 text-violet-600 dark:text-violet-400">
              Restow
            </Badge>
          </span>
          <span class="flex items-center gap-3">
            <span class="font-mono tabular-nums">
              {{ fmt(tote.stowed) }} stowed<template v-if="tote.to_problem_solve">, {{ fmt(tote.to_problem_solve) }} to Problem Solve</template>
              · {{ fmt(tote.remaining) }} left
            </span>
            <Button v-if="tote.status !== 'done'" variant="ghost" size="sm" @click="leave">Sign out</Button>
          </span>
        </div>
        <Progress :model-value="pct(handled, tote.units)" class="h-2" />
      </CardContent>
    </Card>

    <div class="grid gap-4 lg:grid-cols-[1fr_minmax(0,22rem)]">
      <div class="space-y-4">
        <!-- The current suggestion -->
        <Card v-if="suggestion" class="gap-4 border-sky-500/40">
          <CardHeader>
            <CardDescription>
              {{ binScanned ? 'Step 2 of 2: scan the item' : 'Step 1 of 2: go to the bin and scan it' }}
            </CardDescription>
            <CardTitle class="flex items-center gap-2 text-3xl">
              <MapPin class="size-7 shrink-0 text-sky-600 dark:text-sky-400" />
              <span>Stow into bin <span class="font-mono">{{ suggestion.bin_id }}</span></span>
            </CardTitle>
          </CardHeader>
          <CardContent class="space-y-5">
            <dl v-if="suggestion.location" class="grid grid-cols-3 gap-2 sm:grid-cols-6">
              <div v-for="(value, label) in { Floor: suggestion.location.floor, Zone: suggestion.location.zone, Aisle: suggestion.location.aisle, Bay: suggestion.location.bay, Shelf: suggestion.location.shelf }" :key="label" class="rounded-lg border p-2 text-center">
                <dt class="text-muted-foreground text-[10px] font-medium uppercase">{{ label }}</dt>
                <dd class="font-mono text-xl font-semibold">{{ value }}</dd>
              </div>
              <div class="rounded-lg border p-2 text-center">
                <dt class="text-muted-foreground text-[10px] font-medium uppercase">Type</dt>
                <dd class="truncate font-mono text-sm font-medium leading-7" :title="suggestion.location.location_type">
                  {{ suggestion.location.location_type }}
                </dd>
              </div>
            </dl>
            <p v-else class="text-muted-foreground text-sm">The bin's location isn't known any more; scan it if you can find it.</p>

            <div class="flex flex-wrap items-center gap-6">
              <div>
                <div class="text-muted-foreground text-xs font-medium uppercase">Put away</div>
                <div class="font-mono text-4xl font-semibold tabular-nums">{{ fmt(suggestion.quantity) }}</div>
              </div>
              <div class="min-w-0">
                <div class="text-xl font-medium">{{ nameOf(suggestion) }}</div>
                <div class="text-muted-foreground font-mono text-sm">SKU {{ suggestion.sku }}</div>
              </div>
            </div>

            <!-- Step indicator -->
            <div class="flex flex-wrap gap-4 text-sm">
              <span class="flex items-center gap-1.5" :class="binScanned ? 'text-teal-700 dark:text-teal-300' : ''">
                <CheckCircle2 v-if="binScanned" class="size-4" /><Circle v-else class="size-4" /> Bin scanned
              </span>
              <span class="flex items-center gap-1.5 text-muted-foreground">
                <Circle class="size-4" /> Item scanned
              </span>
            </div>

            <form v-if="!binScanned" class="flex flex-wrap items-center gap-3" @submit.prevent="scanBin(binText)">
              <ScanLine class="text-muted-foreground size-6 shrink-0" />
              <input
                ref="binInput"
                v-model="binText"
                autocomplete="off"
                placeholder="Scan the bin, then Enter"
                aria-label="Scan bin"
                class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-12 min-w-56 flex-1 rounded-md border px-4 font-mono text-lg outline-none focus-visible:ring-[3px]"
              />
            </form>
            <form v-else class="flex flex-wrap items-center gap-3" @submit.prevent="scanItem(itemText)">
              <ScanLine class="text-muted-foreground size-6 shrink-0" />
              <input
                ref="itemInput"
                v-model="itemText"
                autocomplete="off"
                inputmode="numeric"
                placeholder="Scan the item (SKU), then Enter"
                aria-label="Scan item"
                :disabled="stow.isPending.value"
                class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-12 min-w-56 flex-1 rounded-md border px-4 font-mono text-lg outline-none focus-visible:ring-[3px]"
              />
              <Button type="button" size="lg" variant="ghost" :disabled="stow.isPending.value" @click="binScanned = null; focusBin()">
                Rescan bin
              </Button>
            </form>
            <p v-if="stow.isPending.value" class="text-muted-foreground text-sm">Stowing…</p>
            <p v-if="scanError" class="text-destructive text-sm">{{ scanError }}</p>

            <div
              v-if="stowError"
              role="alert"
              class="flex flex-wrap items-start gap-3 rounded-xl border border-red-500/40 bg-red-500/10 p-4 text-sm"
            >
              <TriangleAlert class="mt-0.5 size-5 shrink-0 text-red-600 dark:text-red-400" />
              <div class="min-w-0 flex-1">
                <p class="font-medium">Not stowed</p>
                <p class="text-muted-foreground">{{ stowError.message }}</p>
              </div>
              <Button v-if="stowError.retry && binScanned" variant="outline" :disabled="stow.isPending.value" @click="stowIt">
                <RotateCw /> Try again
              </Button>
            </div>
          </CardContent>
        </Card>

        <!-- Done -->
        <Card v-else-if="tote.status === 'done'" class="gap-4 border-teal-500/40">
          <CardHeader>
            <CardDescription>
              Tote <span class="font-mono">{{ tote.tote_id }}</span> finished
              <template v-if="tote.completed_at">at {{ time(tote.completed_at) }}</template>
            </CardDescription>
            <CardTitle class="flex items-center gap-2 text-2xl">
              <CheckCircle2 class="size-6 text-teal-600 dark:text-teal-400" />
              {{ tote.stowed ? `Tote empty: ${fmt(tote.stowed)} units stowed` : 'Nothing in this tote could be stowed' }}
            </CardTitle>
          </CardHeader>
          <CardContent class="space-y-4">
            <p v-if="tote.problems.length" class="text-sm font-medium text-amber-700 dark:text-amber-400">
              Take the {{ fmt(tote.to_problem_solve) }} unit(s) listed below to Problem Solve before the next tote.
            </p>
            <p v-else class="text-muted-foreground text-sm">Return the empty tote to the dock.</p>
            <div class="flex gap-2">
              <Button size="lg" :disabled="claim.isPending.value" @click="getTote">
                <MapPinCheck /> {{ claim.isPending.value ? 'Getting a tote…' : 'Get next tote' }}
              </Button>
              <Button size="lg" variant="ghost" @click="leave">Sign out</Button>
            </div>
          </CardContent>
        </Card>

        <!-- Shouldn't happen: stowing with no suggestion -->
        <Card v-else class="gap-3">
          <CardContent class="text-muted-foreground text-sm">
            No suggestion for this tote right now.
            <Button variant="link" class="px-1" :disabled="claim.isPending.value" @click="getTote">Refresh</Button>
          </CardContent>
        </Card>

        <!-- Problem Solve -->
        <Card v-if="tote.problems.length" class="gap-3 border-amber-500/50">
          <CardHeader>
            <CardTitle class="flex items-center gap-2 text-amber-700 dark:text-amber-400">
              <LifeBuoy class="size-5" /> Take to Problem Solve
            </CardTitle>
            <CardDescription>No bin can take these units. Keep them out of the bins and bring them to the Problem Solve desk.</CardDescription>
          </CardHeader>
          <CardContent>
            <ul class="space-y-2">
              <li v-for="p in tote.problems" :key="p.problem_id" class="flex flex-wrap items-center gap-3 rounded-lg border p-2.5 text-sm">
                <span class="font-mono text-lg font-semibold tabular-nums">{{ fmt(p.quantity) }} ×</span>
                <span class="min-w-0 flex-1">
                  <span class="font-medium">{{ nameOf(p) }}</span>
                  <span class="text-muted-foreground font-mono text-xs"> SKU {{ p.sku }}</span>
                  <span v-if="p.detail" class="text-muted-foreground block text-xs">{{ p.detail }}</span>
                </span>
                <Badge variant="secondary" :class="reasonTone[p.reason]">{{ reasonLabel[p.reason] }}</Badge>
                <span class="text-muted-foreground font-mono text-[11px]">{{ p.problem_id }}</span>
              </li>
            </ul>
          </CardContent>
        </Card>
      </div>

      <!-- The tote's contents -->
      <Card class="gap-3 self-start">
        <CardHeader>
          <CardTitle class="font-mono">{{ tote.tote_id }}</CardTitle>
          <CardDescription>What's in the tote.</CardDescription>
        </CardHeader>
        <CardContent class="space-y-2">
          <div
            v-for="item in tote.items"
            :key="`${item.receipt_id}-${item.sku}`"
            class="rounded-lg border p-2.5"
            :class="[
              item.remaining === 0 ? 'border-teal-500/40 bg-teal-500/5' : '',
              suggestion && suggestion.sku === item.sku && item.remaining > 0 ? 'ring-2 ring-sky-500/40' : '',
            ]"
          >
            <div class="flex items-center justify-between gap-2 text-sm">
              <span class="min-w-0 flex-1 truncate font-medium">{{ nameOf(item) }}</span>
              <CheckCircle2 v-if="item.remaining === 0" class="size-4 shrink-0 text-teal-600 dark:text-teal-400" />
            </div>
            <div class="text-muted-foreground text-xs">
              SKU <span class="font-mono">{{ item.sku }}</span> · {{ fmt(item.remaining) }} of {{ fmt(item.received) }} left
              · {{ fmt(item.stowed) }} stowed
              <span v-if="item.to_problem_solve" class="text-amber-600 dark:text-amber-400">
                · {{ fmt(item.to_problem_solve) }} to Problem Solve
              </span>
            </div>
            <Progress :model-value="pct(item.stowed + item.to_problem_solve, item.received)" class="mt-1.5 h-1" />
          </div>
          <p v-if="!tote.items.length" class="text-muted-foreground text-sm">The tote is empty.</p>
        </CardContent>
      </Card>
    </div>
  </template>

  <!-- This station's recent work -->
  <Card v-if="history.length" class="gap-3">
    <CardHeader>
      <CardTitle>This session</CardTitle>
    </CardHeader>
    <CardContent class="space-y-1.5">
      <div v-for="h in history" :key="h.key" class="flex items-center gap-3 text-sm">
        <span class="text-muted-foreground w-16 font-mono text-xs">{{ time(h.at) }}</span>
        <span class="w-28 shrink-0 font-mono text-xs">{{ h.bin_id }}</span>
        <span class="min-w-0 flex-1 truncate">{{ h.name }}</span>
        <span class="font-mono tabular-nums">× {{ fmt(h.quantity) }}</span>
        <span class="text-muted-foreground font-mono text-xs">{{ h.tote_id }}</span>
      </div>
    </CardContent>
  </Card>
</template>
