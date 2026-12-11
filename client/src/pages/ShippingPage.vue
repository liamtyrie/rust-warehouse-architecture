<script setup lang="ts">
import { DoorOpen, Send, Truck } from '@lucide/vue'
import { useIntervalFn } from '@vueuse/core'
import { computed, ref } from 'vue'
import { toast } from 'vue-sonner'
import { actionError, ApiError } from '@/api/client'
import type { Trailer } from '@/api/types'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import StatTile from '@/components/StatTile.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { useDepartTrailer, useDoors, useShippingSummary, useTrailer, useTrailers } from '@/composables/queries'
import { dateTime, duration, fmt, pct, time } from '@/lib/format'
import { shortId } from '@/lib/orders'
import { carrierLabel, carrierRule, carrierTone, departureLabel, departureTone, serviceLabel, serviceTone, weight } from '@/lib/outbound'

const summary = useShippingSummary()
const doors = useDoors()
const departed = useTrailers('departed', 20)
const depart = useDepartTrailer()

// Tick every second so departure countdowns move between polls.
const now = ref(Date.now())
useIntervalFn(() => (now.value = Date.now()), 1000)

/** "4m 10s" until the trailer's scheduled departure, or "due now" once it's passed. */
function countdown(iso: string | null) {
  if (!iso) return '–'
  const secs = (new Date(iso).getTime() - now.value) / 1000
  return secs <= 0 ? 'due now' : duration(secs)
}

const sinceOpened = (iso: string) => duration(Math.max(0, (now.value - new Date(iso).getTime()) / 1000))

/** Fill colour: sky while loading, teal once nearly full. */
const fillTone = (t: Trailer) => (pct(t.packages, t.capacity) >= 90 ? 'bg-teal-500' : 'bg-sky-500')

function dispatch(trailer: Trailer) {
  depart.mutate(trailer.trailer_id, {
    onSuccess: (gone) =>
      toast.success(`Trailer ${shortId(gone.trailer_id)} dispatched from ${gone.door}`, {
        description: `${fmt(gone.packages)} package(s), ${weight(gone.weight_g)}.`,
      }),
    onError: (error) => {
      if (error instanceof ApiError && error.status === 409) {
        toast.info('Trailer not dispatched', { description: error.message })
      } else {
        toast.error('Couldn’t dispatch the trailer', { description: actionError(error) })
      }
    },
  })
}

/** "3 installs · 2 old appliances to collect", or null when nothing is booked. */
function servicesText(t: Pick<Trailer, 'installations' | 'recycling'>) {
  const parts = []
  if (t.installations) parts.push(`${fmt(t.installations)} install${t.installations === 1 ? '' : 's'}`)
  if (t.recycling) parts.push(`${fmt(t.recycling)} old appliance${t.recycling === 1 ? '' : 's'} to collect`)
  return parts.length ? parts.join(' · ') : null
}

const dispatching = (t: Trailer) => depart.isPending.value && depart.variables.value === t.trailer_id

// ── Trailer contents ────────────────────────────────────────────────────────────────────────

const selectedId = ref<string | null>(null)
const selected = useTrailer(selectedId)
const detail = computed(() =>
  selected.data.value && selected.data.value.trailer_id === selectedId.value ? selected.data.value : null,
)
</script>

<template>
  <PageHeader
    title="Shipping"
    :description="`Packed packages are loaded onto their carrier's trailer at its dock door. ${carrierRule} A trailer leaves when it's full, on schedule, or when dispatched.`"
  />

  <ErrorBanner v-if="summary.error.value" :error="summary.error.value" title="Shipping unavailable" />

  <div class="grid grid-cols-2 gap-3 md:grid-cols-4">
    <StatTile
      label="Packages loading"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.packages_loading)"
      hint="On trailers at the doors"
    />
    <StatTile
      label="Trailers loading"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.trailers_loading)"
      :hint="
        summary.data.value
          ? `Capacity ${fmt(summary.data.value.trailer_capacity)} (Amazon) · ${fmt(summary.data.value.two_person_capacity)} (two-person)`
          : undefined
      "
    />
    <StatTile
      label="Waiting for trailers"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.orders_waiting_for_trailers)"
      hint="Packed orders not fully departed"
    />
    <StatTile
      label="Orders shipped"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.orders_shipped_last_hour)"
      hint="Last hour"
    />
    <StatTile
      label="Packages shipped"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.packages_shipped_last_hour)"
      hint="Last hour"
    />
    <StatTile
      label="Departures"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.departures_last_hour)"
      :hint="
        summary.data.value
          ? `Last hour · Amazon every ${duration(summary.data.value.departure_interval_secs)} at most · partner trunk ${summary.data.value.two_person_departs.join(', ') || 'when full'}`
          : 'Last hour'
      "
    />
    <StatTile
      label="Installs shipped"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.installations_shipped_last_hour)"
      hint="Last hour · two-person crew installs"
    />
    <StatTile
      label="Recycling collections"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.recycling_shipped_last_hour)"
      hint="Last hour · old appliances to take away"
    />
  </div>

  <!-- Dock doors -->
  <ErrorBanner v-if="doors.error.value" :error="doors.error.value" title="Dock doors unavailable" />
  <div v-else class="grid gap-4 md:grid-cols-2">
    <template v-if="doors.isPending.value">
      <Skeleton v-for="i in 2" :key="i" class="h-56 rounded-xl" />
    </template>
    <Card v-for="d in doors.data.value ?? []" :key="d.door" class="gap-3">
      <CardHeader>
        <CardDescription class="flex items-center gap-1.5">
          <DoorOpen class="size-4" /> <span class="font-mono">{{ d.door }}</span>
        </CardDescription>
        <CardTitle class="flex items-center justify-between gap-2">
          <Badge variant="secondary" class="text-base" :class="carrierTone[d.carrier]">{{ carrierLabel[d.carrier] }}</Badge>
          <span v-if="d.trailer" class="text-muted-foreground text-xs font-normal">Loading</span>
          <span v-else class="text-muted-foreground text-xs font-normal">Empty door</span>
        </CardTitle>
      </CardHeader>
      <CardContent class="space-y-3">
        <template v-if="d.trailer">
          <button
            type="button"
            class="hover:bg-muted/50 -mx-2 block w-[calc(100%+1rem)] space-y-1.5 rounded-md px-2 py-1 text-left"
            title="Show the packages on this trailer"
            @click="selectedId = d.trailer.trailer_id"
          >
            <div class="flex items-center justify-between gap-2 text-sm">
              <span class="flex items-center gap-1.5">
                <Truck class="size-4" />
                <span class="font-mono" :title="d.trailer.trailer_id">{{ shortId(d.trailer.trailer_id) }}</span>
              </span>
              <span class="font-mono text-xs tabular-nums">
                {{ fmt(d.trailer.packages) }} / {{ fmt(d.trailer.capacity) }}
                {{ d.carrier === 'two_person' ? 'large items' : 'packages' }}
              </span>
            </div>
            <div class="bg-muted h-3 overflow-hidden rounded-full">
              <div
                class="h-full rounded-full transition-all"
                :class="fillTone(d.trailer)"
                :style="{ width: `${pct(d.trailer.packages, d.trailer.capacity)}%` }"
              />
            </div>
          </button>
          <dl class="grid grid-cols-2 gap-2 text-sm">
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Weight</dt>
              <dd class="font-mono tabular-nums">{{ weight(d.trailer.weight_g) }}</dd>
            </div>
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Departs in</dt>
              <dd class="font-mono tabular-nums" :title="dateTime(d.trailer.departs_at)">{{ countdown(d.trailer.departs_at) }}</dd>
            </div>
          </dl>
          <div v-if="d.carrier === 'two_person'" class="flex flex-wrap items-center gap-1.5 text-sm">
            <Badge variant="secondary" :class="serviceTone.installation">
              {{ fmt(d.trailer.installations) }} install{{ d.trailer.installations === 1 ? '' : 's' }}
            </Badge>
            <Badge variant="secondary" :class="serviceTone.recycling">
              {{ fmt(d.trailer.recycling) }} old appliance{{ d.trailer.recycling === 1 ? '' : 's' }} to collect
            </Badge>
          </div>
          <p class="text-muted-foreground text-xs">At the door for {{ sinceOpened(d.trailer.opened_at) }}.</p>
        </template>
        <p v-else class="text-muted-foreground text-sm">
          No trailer yet. One is opened when the first package for {{ carrierLabel[d.carrier] }} arrives.
        </p>
        <Button
          class="w-full"
          variant="outline"
          :disabled="!d.trailer || d.trailer.packages === 0 || depart.isPending.value"
          @click="d.trailer && dispatch(d.trailer)"
        >
          <Send /> {{ d.trailer && dispatching(d.trailer) ? 'Dispatching…' : 'Dispatch now' }}
        </Button>
      </CardContent>
    </Card>
    <p
      v-if="doors.data.value && !doors.data.value.length"
      class="text-muted-foreground col-span-full rounded-xl border border-dashed py-10 text-center text-sm"
    >
      No dock doors configured.
    </p>
  </div>

  <!-- Departures -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Recent departures</CardTitle>
      <CardDescription>Most recent first. An order is shipped once all of its packages have left. Click a trailer for its packages.</CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="departed.error.value" :error="departed.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Departed</TableHead>
            <TableHead>Trailer</TableHead>
            <TableHead>Carrier</TableHead>
            <TableHead>Door</TableHead>
            <TableHead class="text-right">Packages</TableHead>
            <TableHead class="text-right">Weight</TableHead>
            <TableHead>Services</TableHead>
            <TableHead>Reason</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow
            v-for="t in departed.data.value ?? []"
            :key="t.trailer_id"
            class="cursor-pointer"
            @click="selectedId = t.trailer_id"
          >
            <TableCell class="text-muted-foreground text-xs" :title="dateTime(t.departed_at)">{{ time(t.departed_at) }}</TableCell>
            <TableCell class="font-mono text-xs" :title="t.trailer_id">{{ shortId(t.trailer_id) }}</TableCell>
            <TableCell>
              <Badge variant="secondary" :class="carrierTone[t.carrier]">{{ carrierLabel[t.carrier] }}</Badge>
            </TableCell>
            <TableCell class="font-mono text-xs">{{ t.door }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">
              {{ fmt(t.packages) }}<span class="text-muted-foreground"> / {{ fmt(t.capacity) }}</span>
            </TableCell>
            <TableCell class="text-right font-mono text-xs tabular-nums">{{ weight(t.weight_g) }}</TableCell>
            <TableCell class="text-xs" :class="servicesText(t) ? '' : 'text-muted-foreground'">{{ servicesText(t) ?? '–' }}</TableCell>
            <TableCell>
              <Badge v-if="t.departure_reason" variant="secondary" :class="departureTone[t.departure_reason]">
                {{ departureLabel[t.departure_reason] }}
              </Badge>
              <span v-else class="text-muted-foreground text-xs">–</span>
            </TableCell>
          </TableRow>
          <TableRow v-if="departed.data.value && !departed.data.value.length">
            <TableCell colspan="8" class="text-muted-foreground py-6 text-center">No trailers have left yet.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>

  <!-- A trailer's packages -->
  <Sheet :open="selectedId !== null" @update:open="(open) => !open && (selectedId = null)">
    <SheetContent class="w-full gap-0 sm:max-w-xl">
      <SheetHeader>
        <SheetTitle class="flex items-center gap-2">
          <Truck class="size-5" /> Trailer <span class="font-mono">{{ selectedId ? shortId(selectedId) : '' }}</span>
        </SheetTitle>
        <SheetDescription v-if="detail">
          {{ carrierLabel[detail.carrier] }} · <span class="font-mono">{{ detail.door }}</span> ·
          {{ fmt(detail.packages) }} / {{ fmt(detail.capacity) }} packages · {{ weight(detail.weight_g) }} ·
          <template v-if="servicesText(detail)">{{ servicesText(detail) }} ·</template>
          <template v-if="detail.status === 'loading'">loading, departs in {{ countdown(detail.departs_at) }}</template>
          <template v-else>
            departed {{ time(detail.departed_at) }}
            <template v-if="detail.departure_reason">({{ departureLabel[detail.departure_reason].toLowerCase() }})</template>
          </template>
        </SheetDescription>
      </SheetHeader>
      <div class="overflow-y-auto px-4 pb-4">
        <ErrorBanner v-if="selected.error.value" :error="selected.error.value" />
        <div v-else-if="!detail" class="space-y-2">
          <Skeleton v-for="i in 6" :key="i" class="h-6 w-full" />
        </div>
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Loaded</TableHead>
              <TableHead>Order</TableHead>
              <TableHead>Tracking</TableHead>
              <TableHead>Carton</TableHead>
              <TableHead class="text-right">Weight</TableHead>
              <TableHead>Services</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="p in detail.package_list" :key="p.package_id">
              <TableCell class="text-muted-foreground text-xs" :title="dateTime(p.loaded_at)">{{ time(p.loaded_at) }}</TableCell>
              <TableCell class="font-mono text-xs" :title="p.order_id">{{ shortId(p.order_id) }}</TableCell>
              <TableCell class="font-mono text-xs">{{ p.tracking_number }}</TableCell>
              <TableCell class="font-mono text-xs">{{ p.carton }}</TableCell>
              <TableCell class="text-right font-mono text-xs tabular-nums">{{ weight(p.weight_g) }}</TableCell>
              <TableCell>
                <div class="flex flex-wrap gap-1">
                  <Badge v-for="svc in p.services ?? []" :key="svc" variant="secondary" :class="serviceTone[svc]">
                    {{ serviceLabel[svc] }}
                  </Badge>
                </div>
              </TableCell>
            </TableRow>
            <TableRow v-if="!detail.package_list.length">
              <TableCell colspan="6" class="text-muted-foreground py-6 text-center">Nothing loaded yet.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </div>
    </SheetContent>
  </Sheet>
</template>
