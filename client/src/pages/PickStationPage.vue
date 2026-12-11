<script setup lang="ts">
import {
  AlertTriangle,
  ArrowRight,
  CheckCircle2,
  Hand,
  MapPin,
  Minus,
  PackageCheck,
  PackageX,
  Plus,
  ScanLine,
  ShoppingBasket,
} from '@lucide/vue'
import { useLocalStorage } from '@vueuse/core'
import { computed, nextTick, ref, watch } from 'vue'
import { RouterLink } from 'vue-router'
import { toast } from 'vue-sonner'
import { actionError, ApiError } from '@/api/client'
import type { PickTask } from '@/api/types'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Label } from '@/components/ui/label'
import { Progress } from '@/components/ui/progress'
import { useClaimPickList, useConfirmPick, usePickList, useProductNames } from '@/composables/queries'
import { fmt, pct } from '@/lib/format'
import { shortId } from '@/lib/orders'

const { names } = useProductNames()
const nameOf = (sku: string) => names.value.get(sku) ?? `SKU ${sku}`

// ── Picker and list ─────────────────────────────────────────────────────────────────────────

const pickerId = useLocalStorage('warehouse.pickerId', `PK-${String(Math.floor(Math.random() * 100)).padStart(2, '0')}`)
const listId = ref<string | null>(null)
const nothingToPick = ref(false)

const claim = useClaimPickList()
const list = usePickList(listId)
const confirm = useConfirmPick()

function getPickList() {
  const id = pickerId.value.trim()
  if (!id) return
  nothingToPick.value = false
  claim.mutate(
    { picker_id: id },
    {
      onSuccess: (claimed) => {
        if (!claimed) {
          nothingToPick.value = true
          listId.value = null
          return
        }
        listId.value = claimed.pick_list_id
        closed.value = new Map()
        lastShort.value = null
        focusScan()
      },
      onError: (error) => toast.error('Couldn’t get a pick list', { description: actionError(error) }),
    },
  )
}

/** Tasks closed here (picked or short) but maybe not yet reflected in the polled list. */
const closed = ref(new Map<string, PickTask>())

/** The list's tasks in walk order, with anything closed here overlaid until the poll catches up. */
const tasks = computed(() =>
  [...(list.data.value?.tasks ?? [])]
    .sort((a, b) => a.sequence - b.sequence)
    .map((t) => (t.status === 'assigned' ? (closed.value.get(t.task_id) ?? t) : t)),
)
// Picked and short tasks are both closed: the route moves on either way.
const remaining = computed(() => tasks.value.filter((t) => t.status === 'assigned'))
const finished = computed(() =>
  tasks.value
    .filter((t) => t.status !== 'assigned')
    .sort((a, b) => (b.picked_at ?? '').localeCompare(a.picked_at ?? '') || b.sequence - a.sequence),
)
const current = computed<PickTask | null>(() => remaining.value[0] ?? null)
const upcoming = computed(() => remaining.value.slice(1))
const pickedCount = computed(() => tasks.value.length - remaining.value.length)
const complete = computed(
  () => list.data.value != null && (list.data.value.status === 'completed' || (tasks.value.length > 0 && !current.value)),
)

/** Units that went into totes, and units that couldn't be found. */
const unitsFound = (t: PickTask) => (t.status === 'short' ? (t.found ?? 0) : t.status === 'picked' ? t.quantity : 0)
const unitsMissing = (t: PickTask) => (t.status === 'short' ? t.quantity - (t.found ?? 0) : 0)
const unitsInTotes = computed(() => tasks.value.reduce((n, t) => n + unitsFound(t), 0))
const unitsShort = computed(() => tasks.value.reduce((n, t) => n + unitsMissing(t), 0))

/** Per-tote progress, counting picks confirmed here that the poll hasn't caught up with. */
const totes = computed(() =>
  (list.data.value?.orders ?? []).map((o) => {
    const mine = tasks.value.filter((t) => t.order_id === o.order_id)
    const picked = mine.filter((t) => t.status !== 'assigned').length
    const short = mine.reduce((n, t) => n + unitsMissing(t), 0)
    return { ...o, picked, short, full: picked >= o.tasks }
  }),
)

// ── Scanning ────────────────────────────────────────────────────────────────────────────────
// The picker scans the bin label or the item's barcode (its SKU) to prove they're at the right
// place with the right thing.

const scanInput = ref<HTMLInputElement | null>(null)
const scanText = ref('')
const scanError = ref<string | null>(null)

function focusScan() {
  nextTick(() => scanInput.value?.focus())
}
watch(current, () => focusScan())

function scan(code: string) {
  const text = code.trim()
  scanText.value = ''
  scanError.value = null
  const task = current.value
  if (!text || !task) return
  if (text.toUpperCase() === task.bin_id.toUpperCase() || text.toUpperCase() === task.sku) {
    pick(task)
    return
  }
  scanError.value = /^[0-9A-Z]{10}$/i.test(text)
    ? `That's SKU ${text}; this pick is SKU ${task.sku} (${nameOf(task.sku)}).`
    : `That's bin ${text.toUpperCase()}; this pick is from bin ${task.bin_id}.`
  focusScan()
}

function markClosed(task: PickTask) {
  closed.value = new Map(closed.value).set(task.task_id, task)
}

/** Confirm the current task. `quantity` below the task's is a short pick (0 = bin empty). */
function pick(task: PickTask, quantity = task.quantity) {
  const pickListId = listId.value
  if (!pickListId || confirm.isPending.value) return
  scanError.value = null
  lastShort.value = null
  confirm.mutate(
    { pickListId, taskId: task.task_id, quantity },
    {
      onSuccess: (result) => {
        markClosed(result.task)
        shortTask.value = null
        if (result.short) {
          lastShort.value = { ...result.task, found: result.task.found ?? quantity }
        }
        if (result.order_complete) {
          toast.success(`Order ${shortId(task.order_id)} complete in tote ${task.tote_id}`, {
            description: 'Ready for pack.',
          })
        }
        if (result.list_complete) toast.success('Pick list complete')
        focusScan()
      },
      onError: (error) => {
        if (error instanceof ApiError && error.status === 409) {
          // Already picked or short (e.g. confirmed twice): move on; the poll brings the real outcome.
          markClosed({ ...task, status: 'picked' })
          shortTask.value = null
          list.refetch()
        } else {
          toast.error('Couldn’t confirm the pick', { description: actionError(error) })
        }
        focusScan()
      },
    },
  )
}

// ── Short picks ─────────────────────────────────────────────────────────────────────────────
// The bin has fewer than the pick asks for. The picker says how many they actually found
// (possibly none); the rest are re-picked from another bin and this bin gets counted.

const shortTask = ref<PickTask | null>(null)
const found = ref(0)
/** The last short pick reported here, shown until the next pick. */
const lastShort = ref<PickTask | null>(null)

function openShort(task: PickTask) {
  shortTask.value = task
  found.value = Math.max(0, task.quantity - 1)
}

function stepFound(by: number) {
  const task = shortTask.value
  if (!task) return
  found.value = Math.max(0, Math.min(task.quantity - 1, found.value + by))
}

function reportShort(quantity: number) {
  const task = shortTask.value
  if (!task) return
  pick(task, Math.max(0, Math.min(task.quantity - 1, Math.floor(quantity))))
}

function closeShort() {
  if (confirm.isPending.value) return
  shortTask.value = null
  focusScan()
}

function leave() {
  listId.value = null
  nothingToPick.value = false
  closed.value = new Map()
  lastShort.value = null
}
</script>

<template>
  <PageHeader
    title="Pick station"
    description="A picker's handheld: claim a pick list, walk the route, and scan each bin or item as you pick it."
  >
    <Button variant="outline" as-child>
      <RouterLink to="/picking">Picking overview</RouterLink>
    </Button>
  </PageHeader>

  <!-- Sign in / claim -->
  <Card v-if="!listId" class="py-4">
    <CardContent class="flex flex-wrap items-end gap-3 px-4">
      <div class="grid gap-1.5">
        <Label for="picker-id">Picker</Label>
        <input
          id="picker-id"
          v-model="pickerId"
          autocomplete="off"
          maxlength="32"
          class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-10 w-44 rounded-md border px-3 font-mono outline-none focus-visible:ring-[3px]"
          @keydown.enter="getPickList"
        />
      </div>
      <Button size="lg" :disabled="!pickerId.trim() || claim.isPending.value" @click="getPickList">
        <Hand /> {{ claim.isPending.value ? 'Getting a list…' : 'Get pick list' }}
      </Button>
      <p class="text-muted-foreground w-full text-xs">
        If this picker already has a list in progress, you'll pick up where you left off.
      </p>
    </CardContent>
  </Card>

  <div
    v-if="!listId && nothingToPick"
    class="text-muted-foreground flex flex-col items-center gap-2 rounded-xl border border-dashed py-16 text-center"
  >
    <PackageCheck class="size-10" />
    <p class="text-sm">Nothing to pick right now.</p>
    <p class="text-xs">Allocated orders will show up here as they come in.</p>
  </div>

  <template v-if="listId">
    <ErrorBanner v-if="list.error.value" :error="list.error.value" title="Pick list unavailable" />

    <!-- Header: who, which list, progress -->
    <Card v-if="list.data.value" class="py-4">
      <CardContent class="space-y-2 px-4">
        <div class="flex flex-wrap items-center justify-between gap-2 text-sm">
          <span>
            <span class="font-mono font-medium">{{ list.data.value.picker_id }}</span>
            <span class="text-muted-foreground"> · list <span class="font-mono">{{ shortId(list.data.value.pick_list_id) }}</span></span>
          </span>
          <span class="font-mono tabular-nums">
            {{ fmt(pickedCount) }} of {{ fmt(tasks.length) }} picks
            <span v-if="unitsShort" class="text-amber-600 dark:text-amber-400">· {{ fmt(unitsShort) }} unit(s) short</span>
          </span>
        </div>
        <Progress :model-value="pct(pickedCount, tasks.length)" class="h-2" />
      </CardContent>
    </Card>

    <!-- Short pick confirmation -->
    <div
      v-if="lastShort"
      role="status"
      class="flex gap-3 rounded-xl border border-amber-500/40 bg-amber-500/10 p-4 text-sm"
    >
      <AlertTriangle class="mt-0.5 size-5 shrink-0 text-amber-600 dark:text-amber-400" />
      <div>
        <p class="font-medium">
          Short pick reported: {{ fmt(lastShort.found) }} of {{ fmt(lastShort.quantity) }} found
          <span class="text-muted-foreground font-normal">
            · bin <span class="font-mono">{{ lastShort.bin_id }}</span> · {{ nameOf(lastShort.sku) }}
          </span>
        </p>
        <p class="text-muted-foreground">
          The missing {{ lastShort.quantity - (lastShort.found ?? 0) === 1 ? 'unit' : 'units' }} will be re-picked from
          another bin and the bin will be counted.
        </p>
      </div>
      <Button variant="ghost" size="sm" class="ml-auto self-start" @click="lastShort = null">Dismiss</Button>
    </div>

    <!-- Done -->
    <div
      v-if="complete"
      class="flex flex-col items-center gap-3 rounded-xl border border-teal-500/40 bg-teal-500/5 py-12 text-center"
    >
      <CheckCircle2 class="size-10 text-teal-600 dark:text-teal-400" />
      <p class="font-medium">Pick list complete</p>
      <p class="text-muted-foreground text-sm">
        {{ fmt(totes.length) }} tote(s) ready for pack · {{ fmt(unitsInTotes) }} units
        <span v-if="unitsShort" class="text-amber-600 dark:text-amber-400">
          · {{ fmt(unitsShort) }} short, to be re-picked
        </span>
      </p>
      <div class="flex gap-2">
        <Button size="lg" :disabled="claim.isPending.value" @click="getPickList"><Hand /> Get next pick list</Button>
        <Button size="lg" variant="ghost" @click="leave">Sign out</Button>
      </div>
    </div>

    <div v-else-if="current" class="grid gap-4 lg:grid-cols-[minmax(0,3fr)_minmax(0,2fr)]">
      <!-- The current pick -->
      <div class="space-y-4">
        <Card class="gap-4 border-sky-500/40">
          <CardHeader>
            <CardDescription>Pick {{ fmt(pickedCount + 1) }} of {{ fmt(tasks.length) }}</CardDescription>
            <CardTitle class="flex items-center gap-2 text-3xl">
              <MapPin class="size-7 shrink-0 text-sky-600 dark:text-sky-400" />
              <span>Go to bin <span class="font-mono">{{ current.bin_id }}</span></span>
            </CardTitle>
          </CardHeader>
          <CardContent class="space-y-4">
            <div>
              <div class="text-xl font-medium">{{ nameOf(current.sku) }}</div>
              <div class="text-muted-foreground font-mono text-sm">SKU {{ current.sku }}</div>
            </div>
            <div class="flex flex-wrap items-center gap-6">
              <div>
                <div class="text-muted-foreground text-xs font-medium uppercase">Pick</div>
                <div class="font-mono text-4xl font-semibold tabular-nums">{{ fmt(current.quantity) }}</div>
              </div>
              <ArrowRight class="text-muted-foreground size-6" />
              <div>
                <div class="text-muted-foreground text-xs font-medium uppercase">Put in tote</div>
                <div class="font-mono text-2xl font-semibold">{{ current.tote_id }}</div>
                <div class="text-muted-foreground text-xs">order {{ shortId(current.order_id) }}</div>
              </div>
            </div>

            <form class="flex flex-wrap items-center gap-3" @submit.prevent="scan(scanText)">
              <ScanLine class="text-muted-foreground size-6 shrink-0" />
              <input
                ref="scanInput"
                v-model="scanText"
                autocomplete="off"
                placeholder="Scan the bin or the item, then Enter"
                aria-label="Scan bin or item"
                class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-12 min-w-56 flex-1 rounded-md border px-4 font-mono text-lg outline-none focus-visible:ring-[3px]"
              />
              <Button type="button" size="lg" :disabled="confirm.isPending.value" @click="pick(current)">
                {{ confirm.isPending.value ? 'Confirming…' : 'Picked' }}
              </Button>
              <Button
                type="button"
                size="lg"
                variant="outline"
                class="border-amber-500/50 text-amber-700 hover:bg-amber-500/10 dark:text-amber-400"
                :disabled="confirm.isPending.value"
                @click="openShort(current)"
              >
                <PackageX /> Can't find all
              </Button>
            </form>
            <p v-if="scanError" class="text-destructive text-sm">{{ scanError }}</p>
          </CardContent>
        </Card>

        <!-- Upcoming -->
        <Card class="gap-3">
          <CardHeader>
            <CardTitle>Next on the route</CardTitle>
            <CardDescription>In walking order.</CardDescription>
          </CardHeader>
          <CardContent>
            <p v-if="!upcoming.length" class="text-muted-foreground text-sm">This is the last pick.</p>
            <ol class="space-y-1.5">
              <li v-for="t in upcoming" :key="t.task_id" class="flex items-center gap-3 text-sm">
                <span class="w-24 shrink-0 font-mono text-xs">{{ t.bin_id }}</span>
                <span class="min-w-0 flex-1 truncate">{{ nameOf(t.sku) }}</span>
                <span class="font-mono tabular-nums">× {{ fmt(t.quantity) }}</span>
                <Badge variant="outline" class="font-mono text-[11px]">{{ t.tote_id }}</Badge>
              </li>
            </ol>

            <template v-if="finished.length">
              <div class="text-muted-foreground mt-4 mb-1.5 text-xs font-medium uppercase">Done</div>
              <ol class="space-y-1.5">
                <li
                  v-for="t in finished"
                  :key="t.task_id"
                  class="flex items-center gap-3 text-sm"
                  :class="t.status === 'short' ? 'text-amber-700 dark:text-amber-400' : 'text-muted-foreground'"
                >
                  <span class="w-24 shrink-0 font-mono text-xs">{{ t.bin_id }}</span>
                  <span class="min-w-0 flex-1 truncate">{{ nameOf(t.sku) }}</span>
                  <template v-if="t.status === 'short'">
                    <span class="font-mono tabular-nums">{{ fmt(t.found ?? 0) }}/{{ fmt(t.quantity) }} found</span>
                    <Badge variant="secondary" class="bg-amber-500/15 text-amber-700 dark:text-amber-400">Short</Badge>
                  </template>
                  <template v-else>
                    <span class="font-mono tabular-nums">× {{ fmt(t.quantity) }}</span>
                    <CheckCircle2 class="size-4 text-teal-600 dark:text-teal-400" />
                  </template>
                </li>
              </ol>
            </template>
          </CardContent>
        </Card>
      </div>

      <!-- The cart -->
      <Card class="gap-3 self-start">
        <CardHeader>
          <CardTitle class="flex items-center gap-2"><ShoppingBasket class="size-5" /> Cart</CardTitle>
          <CardDescription>One tote per order.</CardDescription>
        </CardHeader>
        <CardContent class="space-y-2">
          <div
            v-for="t in totes"
            :key="t.order_id"
            class="rounded-lg border p-2.5"
            :class="[
              t.full ? 'border-teal-500/40 bg-teal-500/5' : '',
              current.order_id === t.order_id ? 'ring-2 ring-sky-500/40' : '',
            ]"
          >
            <div class="flex items-center justify-between text-sm">
              <span class="font-mono font-medium">{{ t.tote_id }}</span>
              <span class="font-mono text-xs tabular-nums">
                <CheckCircle2 v-if="t.full" class="inline size-3.5 text-teal-600 dark:text-teal-400" />
                {{ fmt(t.picked) }}/{{ fmt(t.tasks) }}
              </span>
            </div>
            <div class="text-muted-foreground text-xs">
              order {{ shortId(t.order_id) }} · {{ fmt(t.units) }} units
              <span v-if="t.short" class="text-amber-600 dark:text-amber-400">· {{ fmt(t.short) }} short</span>
            </div>
            <Progress :model-value="pct(t.picked, t.tasks)" class="mt-1.5 h-1" />
          </div>
        </CardContent>
      </Card>
    </div>
  </template>

  <!-- Short pick: how many were actually there? -->
  <Dialog :open="shortTask !== null" @update:open="(open) => !open && closeShort()">
    <DialogContent v-if="shortTask" class="sm:max-w-md">
      <DialogHeader>
        <DialogTitle>Can't find all {{ fmt(shortTask.quantity) }}?</DialogTitle>
        <DialogDescription>
          Bin <span class="font-mono">{{ shortTask.bin_id }}</span> · {{ nameOf(shortTask.sku) }}. Put what you found in
          tote <span class="font-mono">{{ shortTask.tote_id }}</span>, then say how many that was.
        </DialogDescription>
      </DialogHeader>

      <div class="space-y-2">
        <Label for="short-found">Found</Label>
        <div class="flex items-center gap-2">
          <Button variant="outline" size="icon" aria-label="One fewer" :disabled="found <= 0" @click="stepFound(-1)">
            <Minus />
          </Button>
          <input
            id="short-found"
            v-model.number="found"
            type="number"
            inputmode="numeric"
            min="0"
            :max="shortTask.quantity - 1"
            class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-10 w-20 rounded-md border text-center font-mono text-2xl tabular-nums outline-none focus-visible:ring-[3px]"
            @keydown.enter.prevent="reportShort(found)"
          />
          <Button
            variant="outline"
            size="icon"
            aria-label="One more"
            :disabled="found >= shortTask.quantity - 1"
            @click="stepFound(1)"
          >
            <Plus />
          </Button>
          <span class="text-muted-foreground text-sm">of {{ fmt(shortTask.quantity) }}</span>
        </div>
        <p class="text-muted-foreground text-xs">
          The missing units are re-picked from another bin, and this bin is sent for a count.
        </p>
      </div>

      <DialogFooter class="gap-2 sm:justify-between">
        <Button variant="outline" :disabled="confirm.isPending.value" @click="reportShort(0)">
          <PackageX /> Bin empty (0)
        </Button>
        <div class="flex gap-2">
          <Button variant="ghost" :disabled="confirm.isPending.value" @click="closeShort">Cancel</Button>
          <Button
            :disabled="confirm.isPending.value || !Number.isInteger(found) || found < 0 || found >= shortTask.quantity"
            @click="reportShort(found)"
          >
            {{ confirm.isPending.value ? 'Reporting…' : `Report ${fmt(found)} found` }}
          </Button>
        </div>
      </DialogFooter>
    </DialogContent>
  </Dialog>
</template>
