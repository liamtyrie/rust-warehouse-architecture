<script setup lang="ts">
import { CheckCircle2, PackageOpen, ScanLine, TriangleAlert } from '@lucide/vue'
import { useLocalStorage } from '@vueuse/core'
import { computed, nextTick, ref } from 'vue'
import { RouterLink } from 'vue-router'
import { toast } from 'vue-sonner'
import { actionError, ApiError } from '@/api/client'
import type { InboundCase } from '@/api/types'
import PageHeader from '@/components/PageHeader.vue'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Label } from '@/components/ui/label'
import { useClaimCase, useProduct, useProductNames, useReceiveCase } from '@/composables/queries'
import { fmt, time } from '@/lib/format'

// A receive station: take the case that has waited longest on the dock, open it, scan its units
// into a tote, set aside anything damaged, and confirm. The tote then goes to stow.

const { names } = useProductNames()

// ── Receiver and case ───────────────────────────────────────────────────────────────────────

const receiverId = useLocalStorage('warehouse.receiverId', String(100 + Math.floor(Math.random() * 900)))
const badge = computed(() => {
  const n = Number(receiverId.value.trim())
  return receiverId.value.trim() && Number.isInteger(n) && n > 0 ? n : null
})

const job = ref<InboundCase | null>(null)
/** The case just received, shown until the next one is claimed. */
const done = ref<InboundCase | null>(null)
const nothingOnDock = ref(false)

const claim = useClaimCase()
const receive = useReceiveCase()

const sku = computed(() => job.value?.sku ?? done.value?.sku ?? null)
const product = useProduct(sku)
const productName = computed(() => {
  if (sku.value == null) return ''
  return product.data.value?.name ?? names.value.get(sku.value) ?? `SKU ${sku.value}`
})

/** Why a request failed, keeping the service's own words where it has them. */
const failure = (error: unknown) =>
  error instanceof ApiError && error.status !== null && error.status >= 400 && error.status < 500
    ? error.message
    : actionError(error)

function getCase() {
  if (badge.value == null) return
  nothingOnDock.value = false
  claim.mutate(
    { receiver_id: badge.value },
    {
      onSuccess: (claimed) => {
        reset()
        done.value = null
        if (!claimed) {
          job.value = null
          nothingOnDock.value = true
          return
        }
        job.value = claimed
        focusTote()
      },
      onError: (error) => toast.error('Couldn’t get a case', { description: failure(error) }),
    },
  )
}

function reset() {
  tote.value = null
  toteText.value = ''
  toteError.value = null
  damaged.value = 0
  receiveError.value = null
}

function leave() {
  reset()
  job.value = null
  done.value = null
  nothingOnDock.value = false
}

// ── Step 1: the tote ────────────────────────────────────────────────────────────────────────

const toteInput = ref<HTMLInputElement | null>(null)
const toteText = ref('')
const toteError = ref<string | null>(null)
const tote = ref<string | null>(null)

function focusTote() {
  nextTick(() => toteInput.value?.focus())
}

function scanTote(code: string) {
  const text = code.trim().toUpperCase()
  toteText.value = ''
  toteError.value = null
  if (!text) {
    toteError.value = 'Scan the tote’s barcode.'
    focusTote()
    return
  }
  if (text.includes(' ')) {
    toteError.value = `“${text}” doesn’t look like a tote barcode.`
    focusTote()
    return
  }
  tote.value = text
  receiveError.value = null
  nextTick(() => damagedInput.value?.focus())
}

function changeTote() {
  tote.value = null
  receiveError.value = null
  focusTote()
}

// ── Step 2: damaged units and confirm ───────────────────────────────────────────────────────

const damagedInput = ref<HTMLInputElement | null>(null)
const damaged = ref(0)
const receiveError = ref<string | null>(null)

const damagedValid = computed(
  () => job.value != null && Number.isInteger(damaged.value) && damaged.value >= 0 && damaged.value <= job.value.quantity,
)

function received() {
  const c = job.value
  if (!c || !tote.value || badge.value == null || receive.isPending.value) return
  if (!damagedValid.value) {
    receiveError.value = `Damaged units must be between 0 and ${c.quantity}.`
    return
  }
  receiveError.value = null
  receive.mutate(
    { caseId: c.case_id, receiver_id: badge.value, tote_id: tote.value, damaged: damaged.value },
    {
      onSuccess: (result) => {
        done.value = result
        job.value = null
        record(result)
        reset()
      },
      onError: (error) => {
        if (error instanceof ApiError && error.status === 404) {
          toast.error('This case is no longer on the dock', { description: 'Get the next case.' })
          leave()
        } else if (error instanceof ApiError && error.status !== null && [400, 409, 422].includes(error.status)) {
          receiveError.value = error.message
        } else {
          toast.error('Couldn’t receive the case', { description: actionError(error) })
        }
      },
    },
  )
}

// ── This session ────────────────────────────────────────────────────────────────────────────

/** What this station has received since the page was opened. */
const history = ref<InboundCase[]>([])

function record(c: InboundCase) {
  if (history.value.some((h) => h.case_id === c.case_id)) return
  history.value.unshift(c)
  history.value.splice(10)
}
</script>

<template>
  <PageHeader
    title="Receive station"
    description="A receiver's bench: take the next case off the dock, scan its units into a tote, set aside anything damaged and confirm."
  >
    <Button variant="outline" as-child>
      <RouterLink to="/receiving">Receiving overview</RouterLink>
    </Button>
  </PageHeader>

  <!-- Sign in / claim -->
  <Card v-if="!job && !done" class="py-4">
    <CardContent class="flex flex-wrap items-end gap-3 px-4">
      <div class="grid gap-1.5">
        <Label for="receiver-id">Badge number</Label>
        <input
          id="receiver-id"
          v-model="receiverId"
          autocomplete="off"
          inputmode="numeric"
          maxlength="9"
          class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-10 w-44 rounded-md border px-3 font-mono outline-none focus-visible:ring-[3px]"
          @keydown.enter="getCase"
        />
      </div>
      <Button size="lg" :disabled="badge == null || claim.isPending.value" @click="getCase">
        <PackageOpen /> {{ claim.isPending.value ? 'Getting a case…' : 'Get next case' }}
      </Button>
      <p v-if="receiverId.trim() && badge == null" class="text-destructive w-full text-xs">
        A badge number is a whole number, e.g. 117.
      </p>
      <p class="text-muted-foreground w-full text-xs">
        If this receiver already has a case open, you'll pick up where you left off.
      </p>
    </CardContent>
  </Card>

  <div
    v-if="!job && !done && nothingOnDock"
    class="text-muted-foreground flex flex-col items-center gap-2 rounded-xl border border-dashed py-16 text-center"
  >
    <PackageOpen class="size-10" />
    <p class="text-sm">Nothing on the dock.</p>
    <p class="text-xs">Cases show up here once an unloader pulls them off a truck.</p>
  </div>

  <template v-if="job">
    <!-- Who and which case -->
    <Card class="py-4">
      <CardContent class="flex flex-wrap items-center justify-between gap-2 px-4 text-sm">
        <span>
          Badge <span class="font-mono font-medium">{{ badge ?? receiverId }}</span>
          <span class="text-muted-foreground">
            · case <span class="font-mono">{{ job.case_id }}</span>
          </span>
        </span>
        <span class="flex items-center gap-3">
          <span class="text-muted-foreground">Step {{ tote ? 2 : 1 }} of 2</span>
          <Button variant="ghost" size="sm" @click="leave">Sign out</Button>
        </span>
      </CardContent>
    </Card>

    <div class="grid gap-4 lg:grid-cols-[1fr_minmax(0,22rem)]">
      <!-- The work -->
      <Card class="gap-4 border-sky-500/40">
        <CardHeader>
          <CardDescription>{{ tote ? 'Step 2 of 2: check and confirm' : 'Step 1 of 2: scan a tote' }}</CardDescription>
          <CardTitle class="text-3xl">
            {{ tote ? `Put ${fmt(job.quantity - (damagedValid ? damaged : 0))} units in ${tote}` : 'Open the case and scan a tote' }}
          </CardTitle>
        </CardHeader>
        <CardContent class="space-y-5">
          <form v-if="!tote" class="space-y-2" @submit.prevent="scanTote(toteText)">
            <div class="flex flex-wrap items-center gap-3">
              <ScanLine class="text-muted-foreground size-6 shrink-0" />
              <input
                ref="toteInput"
                v-model="toteText"
                autocomplete="off"
                placeholder="Scan an empty tote, then Enter"
                aria-label="Scan tote"
                class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-12 min-w-56 flex-1 rounded-md border px-4 font-mono text-lg outline-none focus-visible:ring-[3px]"
              />
              <Button type="submit" size="lg" variant="outline">Use tote</Button>
            </div>
            <p v-if="toteError" class="text-destructive text-sm">{{ toteError }}</p>
          </form>

          <template v-else>
            <div class="flex flex-wrap items-center gap-3 rounded-lg border border-teal-500/40 bg-teal-500/5 p-3">
              <CheckCircle2 class="size-5 text-teal-600 dark:text-teal-400" />
              <span class="text-sm">Tote</span>
              <span class="font-mono text-xl font-semibold">{{ tote }}</span>
              <Button type="button" variant="ghost" size="sm" class="ml-auto" @click="changeTote">Change tote</Button>
            </div>

            <form class="space-y-4" @submit.prevent="received">
              <div class="grid gap-1.5">
                <Label for="damaged-units">Damaged units</Label>
                <div class="flex flex-wrap items-center gap-3">
                  <input
                    id="damaged-units"
                    ref="damagedInput"
                    v-model.number="damaged"
                    type="number"
                    min="0"
                    :max="job.quantity"
                    step="1"
                    aria-label="Damaged units"
                    class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-12 w-32 rounded-md border px-4 font-mono text-lg tabular-nums outline-none focus-visible:ring-[3px]"
                  />
                  <span class="text-muted-foreground text-sm">
                    of {{ fmt(job.quantity) }}. Set damaged units aside: they go to Problem Solve, not the tote.
                  </span>
                </div>
                <p v-if="!damagedValid" class="text-destructive text-sm">
                  Enter a whole number from 0 to {{ fmt(job.quantity) }}.
                </p>
              </div>

              <div
                v-if="receiveError"
                role="alert"
                class="flex gap-3 rounded-xl border border-red-500/40 bg-red-500/10 p-4 text-sm"
              >
                <TriangleAlert class="mt-0.5 size-5 shrink-0 text-red-600 dark:text-red-400" />
                <div>
                  <p class="font-medium">Couldn't receive this case</p>
                  <p class="text-muted-foreground">{{ receiveError }}</p>
                </div>
              </div>

              <Button type="submit" size="lg" :disabled="receive.isPending.value || !damagedValid">
                <CheckCircle2 /> {{ receive.isPending.value ? 'Receiving…' : 'Received' }}
              </Button>
            </form>
          </template>
        </CardContent>
      </Card>

      <!-- The case -->
      <Card class="gap-3 self-start">
        <CardHeader>
          <CardDescription class="font-mono">{{ job.case_id }}</CardDescription>
          <CardTitle class="text-xl">{{ productName }}</CardTitle>
        </CardHeader>
        <CardContent>
          <dl class="grid grid-cols-2 gap-3 text-sm">
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">SKU</dt>
              <dd class="font-mono">{{ job.sku }}</dd>
            </div>
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Quantity</dt>
              <dd class="font-mono text-2xl font-semibold tabular-nums">{{ fmt(job.quantity) }}</dd>
            </div>
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Truck</dt>
              <dd class="font-mono text-xs">{{ job.truck_id }}</dd>
            </div>
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Shipment</dt>
              <dd class="font-mono">{{ job.shipment_id }}</dd>
            </div>
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Unloaded by</dt>
              <dd class="font-mono text-xs">{{ job.unloaded_by ?? '–' }}</dd>
            </div>
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Unloaded</dt>
              <dd class="text-xs">{{ time(job.unloaded_at) }}</dd>
            </div>
          </dl>
        </CardContent>
      </Card>
    </div>
  </template>

  <!-- Done -->
  <Card v-if="done" class="gap-4 border-teal-500/40">
    <CardHeader>
      <CardDescription>
        Case <span class="font-mono">{{ done.case_id }}</span> received
        <template v-if="done.received_at">at {{ time(done.received_at) }}</template>
      </CardDescription>
      <CardTitle class="flex items-center gap-2 text-2xl">
        <CheckCircle2 class="size-6 text-teal-600 dark:text-teal-400" />
        Tote <span class="font-mono">{{ done.tote_id }}</span> sent to stow
      </CardTitle>
    </CardHeader>
    <CardContent class="space-y-4">
      <p class="text-sm">
        {{ fmt(done.quantity - done.damaged) }} × {{ productName }}
        <span class="text-muted-foreground font-mono text-xs">(SKU {{ done.sku }})</span> in the tote.
        <span v-if="done.damaged > 0" class="font-medium text-red-600 dark:text-red-400">
          {{ fmt(done.damaged) }} damaged unit(s) to Problem Solve.
        </span>
      </p>
      <div class="flex gap-2">
        <Button size="lg" :disabled="claim.isPending.value" @click="getCase">
          <PackageOpen /> {{ claim.isPending.value ? 'Getting a case…' : 'Get next case' }}
        </Button>
        <Button size="lg" variant="ghost" @click="leave">Sign out</Button>
      </div>
    </CardContent>
  </Card>

  <!-- This station's recent work -->
  <Card v-if="history.length" class="gap-3">
    <CardHeader>
      <CardTitle>This session</CardTitle>
    </CardHeader>
    <CardContent class="space-y-1.5">
      <div v-for="h in history" :key="h.case_id" class="flex items-center gap-3 text-sm">
        <span class="text-muted-foreground w-16 font-mono text-xs">{{ time(h.received_at) }}</span>
        <span class="w-32 shrink-0 font-mono text-xs">{{ h.case_id }}</span>
        <span class="min-w-0 flex-1 truncate">{{ names.get(h.sku) ?? `SKU ${h.sku}` }}</span>
        <span class="font-mono tabular-nums">× {{ fmt(h.quantity - h.damaged) }}</span>
        <span v-if="h.damaged" class="font-mono text-xs text-red-600 dark:text-red-400">{{ fmt(h.damaged) }} damaged</span>
        <span class="font-mono text-xs">{{ h.tote_id }}</span>
      </div>
    </CardContent>
  </Card>
</template>
