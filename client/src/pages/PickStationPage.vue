<script setup lang="ts">
import { ArrowRight, CheckCircle2, Hand, MapPin, PackageCheck, ScanLine, ShoppingBasket } from '@lucide/vue'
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
import { Label } from '@/components/ui/label'
import { Progress } from '@/components/ui/progress'
import { useClaimPickList, useConfirmPick, usePickList, useProductNames } from '@/composables/queries'
import { fmt, pct } from '@/lib/format'
import { shortId } from '@/lib/orders'

const { names } = useProductNames()
const nameOf = (sku: number) => names.value.get(sku) ?? `SKU ${sku}`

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
        done.value = new Set()
        focusScan()
      },
      onError: (error) => toast.error('Couldn’t get a pick list', { description: actionError(error) }),
    },
  )
}

/** Tasks confirmed here but maybe not yet reflected in the polled list. */
const done = ref(new Set<string>())

const tasks = computed(() => [...(list.data.value?.tasks ?? [])].sort((a, b) => a.sequence - b.sequence))
const remaining = computed(() => tasks.value.filter((t) => t.status !== 'picked' && !done.value.has(t.task_id)))
const current = computed<PickTask | null>(() => remaining.value[0] ?? null)
const upcoming = computed(() => remaining.value.slice(1))
const pickedCount = computed(() => tasks.value.length - remaining.value.length)
const complete = computed(
  () => list.data.value != null && (list.data.value.status === 'completed' || (tasks.value.length > 0 && !current.value)),
)

/** Per-tote progress, counting picks confirmed here that the poll hasn't caught up with. */
const totes = computed(() =>
  (list.data.value?.orders ?? []).map((o) => {
    const picked = tasks.value.filter(
      (t) => t.order_id === o.order_id && (t.status === 'picked' || done.value.has(t.task_id)),
    ).length
    return { ...o, picked, full: picked >= o.tasks }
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
  if (text.toUpperCase() === task.bin_id.toUpperCase() || text === String(task.sku)) {
    pick(task)
    return
  }
  scanError.value = /^\d+$/.test(text)
    ? `That's SKU ${text}; this pick is SKU ${task.sku} (${nameOf(task.sku)}).`
    : `That's bin ${text.toUpperCase()}; this pick is from bin ${task.bin_id}.`
  focusScan()
}

function pick(task: PickTask) {
  const pickListId = listId.value
  if (!pickListId || confirm.isPending.value) return
  scanError.value = null
  confirm.mutate(
    { pickListId, taskId: task.task_id, quantity: task.quantity },
    {
      onSuccess: (result) => {
        done.value = new Set(done.value).add(task.task_id)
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
          // Already picked (e.g. confirmed twice): just move on.
          done.value = new Set(done.value).add(task.task_id)
          list.refetch()
        } else {
          toast.error('Couldn’t confirm the pick', { description: actionError(error) })
        }
        focusScan()
      },
    },
  )
}

function leave() {
  listId.value = null
  nothingToPick.value = false
  done.value = new Set()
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
          <span class="font-mono tabular-nums">{{ fmt(pickedCount) }} of {{ fmt(tasks.length) }} picks</span>
        </div>
        <Progress :model-value="pct(pickedCount, tasks.length)" class="h-2" />
      </CardContent>
    </Card>

    <!-- Done -->
    <div
      v-if="complete"
      class="flex flex-col items-center gap-3 rounded-xl border border-teal-500/40 bg-teal-500/5 py-12 text-center"
    >
      <CheckCircle2 class="size-10 text-teal-600 dark:text-teal-400" />
      <p class="font-medium">Pick list complete</p>
      <p class="text-muted-foreground text-sm">
        {{ fmt(totes.length) }} tote(s) ready for pack · {{ fmt(list.data.value?.units_total) }} units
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
            <div class="text-muted-foreground text-xs">order {{ shortId(t.order_id) }} · {{ fmt(t.units) }} units</div>
            <Progress :model-value="pct(t.picked, t.tasks)" class="mt-1.5 h-1" />
          </div>
        </CardContent>
      </Card>
    </div>
  </template>
</template>
