<script setup lang="ts">
import { CalendarClock, Check, MapPin, PackageSearch, Play, Route as RouteIcon, Truck, X } from '@lucide/vue'
import { useIntervalFn } from '@vueuse/core'
import { computed, reactive, ref, watch } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import { toast } from 'vue-sonner'
import { ApiError } from '@/api/client'
import type { HeldReason, Linehaul, PlanResult, RouteRow, RouteStop, Van } from '@/api/types'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import RouteMap from '@/components/RouteMap.vue'
import StatTile from '@/components/StatTile.vue'
import UtilisationBar from '@/components/UtilisationBar.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Sheet, SheetContent, SheetDescription, SheetHeader, SheetTitle } from '@/components/ui/sheet'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import {
  useArriveLinehaul,
  useCompleteStop,
  useDeliveryRoute,
  useDepotSummary,
  useLinehaul,
  useParcels,
  usePlanRoutes,
  useRoutes,
  useStartRoute,
  useVans,
} from '@/composables/queries'
import {
  heldReasonLabel,
  hoursMins,
  km,
  routeStatusLabel,
  routeStatusTone,
  stopStatusLabel,
  stopStatusTone,
  dayLabel,
  hhmm,
  windowLabel,
} from '@/lib/delivery'
import { dateTime, duration, fmt, time } from '@/lib/format'
import { shortId } from '@/lib/orders'
import { carrierTone, serviceLabel, serviceTone } from '@/lib/outbound'

const summary = useDepotSummary()
const vans = useVans()
const onTheRoad = useLinehaul('in_transit', 20)
const arrivals = useLinehaul('arrived', 10)
const held = useParcels({ held: true }, 50)
const exceptions = useParcels({ status: 'exception' }, 50)
const recentRoutes = useRoutes(undefined, 20)

const arrive = useArriveLinehaul()
const plan = usePlanRoutes()
const start = useStartRoute()
const complete = useCompleteStop()

const now = ref(Date.now())
useIntervalFn(() => (now.value = Date.now()), 1000)
const since = (iso: string | null) => (iso ? duration(Math.max(0, (now.value - new Date(iso).getTime()) / 1000)) : '–')

/** Explain an API failure: the service's own message for 4xx (e.g. "stop 3 is next, not stop 1"). */
function failure(title: string, error: unknown) {
  if (error instanceof ApiError && error.status === 409) toast.info(title, { description: error.message })
  else if (error instanceof ApiError && error.status === null) toast.error(title, { description: 'Can’t reach warehouse-api.' })
  else toast.error(title, { description: error instanceof Error ? error.message : String(error) })
}

// ── Linehaul ───────────────────────────────────────────────────────────────────────────────

function markArrived(t: Linehaul) {
  arrive.mutate(t.trailer_id, {
    onSuccess: (row) =>
      toast.success(`Trailer ${row.trailer_id} arrived at the hub`, {
        description: `${fmt(row.packages)} parcel(s) unloaded${row.exceptions ? `, ${fmt(row.exceptions)} to exception` : ''}.`,
      }),
    onError: (error) => failure('Trailer not marked arrived', error),
  })
}
const arriving = (t: Linehaul) => arrive.isPending.value && arrive.variables.value === t.trailer_id

// ── Planning ───────────────────────────────────────────────────────────────────────────────

const lastPlan = ref<{ at: number; result: PlanResult } | null>(null)

const heldByReason = computed(() => {
  const counts = new Map<HeldReason, number>()
  for (const h of lastPlan.value?.result.held ?? []) counts.set(h.reason, (counts.get(h.reason) ?? 0) + 1)
  return [...counts.entries()]
})

function planRoutes() {
  plan.mutate(undefined, {
    onSuccess: (result) => {
      lastPlan.value = { at: Date.now(), result }
      const parcels = result.routes.reduce((n, r) => n + r.stops.reduce((m, s) => m + s.packages.length, 0), 0)
      toast.success(`${fmt(result.routes.length)} route(s) planned for ${dayLabel(result.delivery_date).toLowerCase()}`, {
        description: `${fmt(parcels)} parcel(s) on routes, ${fmt(result.held.length)} held. Customers have their windows.`,
      })
    },
    onError: (error) => failure('Couldn’t plan routes', error),
  })
}

// ── Starting a route ───────────────────────────────────────────────────────────────────────

const starting = ref<RouteRow | null>(null)
const crew = ref('')

function askCrew(route: RouteRow) {
  starting.value = route
  crew.value = `${route.van} crew`
}

function startRoute() {
  const route = starting.value
  if (!route || !crew.value.trim()) return
  start.mutate(
    { routeId: route.route_id, crew: crew.value.trim() },
    {
      onSuccess: (row) => {
        toast.success(`${row.van} is out for delivery`, { description: `${row.crew} · ${fmt(row.stops_total)} stop(s).` })
        starting.value = null
      },
      onError: (error) => {
        failure('Route not started', error)
        starting.value = null
      },
    },
  )
}

// ── Route detail ───────────────────────────────────────────────────────────────────────────

const urlRoute = useRoute()
const router = useRouter()

// `?route=RT-…` opens a route, so it can be linked to.
const selectedId = ref<string | null>(typeof urlRoute.query.route === 'string' ? urlRoute.query.route : null)
watch(selectedId, (id) => {
  router.replace({ query: { ...urlRoute.query, route: id ?? undefined } })
})

const selected = useDeliveryRoute(selectedId)
const detail = computed<RouteRow | null>(() => {
  const fetched = selected.data.value
  if (fetched && fetched.route_id === selectedId.value) return fetched
  // Show what the van list already has while the route itself loads.
  return vans.data.value?.vans.find((v) => v.route?.route_id === selectedId.value)?.route ?? null
})

const nextStop = computed<RouteStop | null>(() =>
  detail.value && detail.value.status === 'out' && detail.value.next_stop != null
    ? (detail.value.stops.find((s) => s.seq === detail.value!.next_stop) ?? null)
    : null,
)

// The crew's report for the next stop. Reset whenever the next stop changes.
const report = reactive({ installed: true, recycled: true, failing: false, reason: '' })
watch(
  () => `${detail.value?.route_id}/${nextStop.value?.seq}`,
  () => Object.assign(report, { installed: true, recycled: true, failing: false, reason: '' }),
)

const failureReasons = ['customer not in', 'customer refused delivery', 'no access to the property', 'item damaged in transit']

function completeStop(outcome: 'delivered' | 'failed') {
  const route = detail.value
  const stop = nextStop.value
  if (!route || !stop) return
  const body =
    outcome === 'delivered'
      ? {
          outcome,
          installed: stop.services.includes('installation') ? report.installed : false,
          recycled: stop.services.includes('recycling') ? report.recycled : false,
        }
      : { outcome, reason: report.reason.trim() || 'customer not in' }
  complete.mutate(
    { routeId: route.route_id, seq: stop.seq, ...body },
    {
      onSuccess: (row) => {
        const done = row.status === 'complete' ? ' Route complete.' : ''
        if (outcome === 'delivered') toast.success(`Stop ${stop.seq} delivered`, { description: `${stop.address.name}, ${stop.address.town}.${done}` })
        else toast.warning(`Stop ${stop.seq} failed`, { description: `${body.reason}. Back to the hub.${done}` })
      },
      onError: (error) => failure(`Stop ${stop.seq} not updated`, error),
    },
  )
}

const servicesDone = (s: RouteStop) =>
  [s.installed && 'installed', s.recycled && 'old appliance taken'].filter(Boolean).join(', ')

/** "3/5 stops · 2 delivered · 1 failed". */
const progress = (r: RouteRow) =>
  `${fmt(r.stops_done)}/${fmt(r.stops_total)} stops · ${fmt(r.delivered)} delivered${r.failed ? ` · ${fmt(r.failed)} failed` : ''}`

const nextOf = (r: RouteRow) => r.stops.find((s) => s.seq === r.next_stop) ?? null
const isActive = (v: Van) => v.route && v.route.status !== 'complete'
</script>

<template>
  <PageHeader
    title="Delivery"
    :description="`${summary.data.value?.depot ?? 'The two-person partner’s hub'}. The nightly trunk brings large items from the fulfilment centre; each evening the hub plans the next day’s routes, one per van, and texts each customer a window. Crews load in the morning, reach their first stop at ${summary.data.value?.first_drop ?? '10:00'}, deliver, install and take old appliances away, and come back when they’re done.`"
  >
    <div class="flex flex-wrap gap-2">
      <Button variant="outline" as-child>
        <RouterLink to="/delivery/track"><PackageSearch /> Track delivery</RouterLink>
      </Button>
      <Button :disabled="plan.isPending.value" @click="planRoutes">
        <CalendarClock /> {{ plan.isPending.value ? 'Planning…' : 'Plan routes now' }}
      </Button>
    </div>
  </PageHeader>

  <!-- The hub's day -->
  <div v-if="summary.data.value" class="text-muted-foreground flex flex-wrap items-center gap-x-5 gap-y-1 text-sm">
    <span class="flex items-center gap-1.5">
      <CalendarClock class="size-4" /> Routes are planned automatically at
      <span class="text-foreground font-mono">{{ summary.data.value.plan_at }}</span> for the next day
    </span>
    <span>First drop <span class="text-foreground font-mono">{{ summary.data.value.first_drop }}</span></span>
    <span v-if="summary.data.value.last_plan">
      Last plan: <span class="text-foreground">{{ dayLabel(summary.data.value.last_plan.delivery_date) }}</span>,
      {{ fmt(summary.data.value.last_plan.routes) }} route(s), {{ fmt(summary.data.value.last_plan.stops) }} stop(s)<template
        v-if="summary.data.value.last_plan.held"
      >, {{ fmt(summary.data.value.last_plan.held) }} held</template>
      <template v-if="summary.data.value.last_plan.planned_at"> · made {{ dateTime(summary.data.value.last_plan.planned_at) }}</template>
    </span>
  </div>

  <ErrorBanner v-if="summary.error.value" :error="summary.error.value" title="Delivery unavailable" />

  <div class="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
    <StatTile
      label="To the hub"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.parcels.in_transit)"
      :hint="summary.data.value ? `On ${fmt(summary.data.value.linehaul_in_transit)} linehaul trailer(s)` : undefined"
    />
    <StatTile
      label="At the hub"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value ? summary.data.value.parcels.at_depot + summary.data.value.parcels.planned : undefined)"
      :hint="summary.data.value ? `${fmt(summary.data.value.parcels.planned)} on routes · ${fmt(summary.data.value.held)} held` : undefined"
      :warn="(summary.data.value?.held ?? 0) > 0"
    />
    <StatTile
      label="Out for delivery"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.parcels.out_for_delivery)"
      :hint="summary.data.value ? `${fmt(summary.data.value.routes_out)} van(s) out · ${fmt(summary.data.value.routes_planned)} planned` : undefined"
    />
    <StatTile
      label="Delivered"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.delivered_last_24h)"
      :hint="summary.data.value ? `Last 24 h · ${fmt(summary.data.value.routes_completed_last_24h)} route(s) done` : 'Last 24 h'"
    />
    <StatTile
      label="Failed"
      :loading="summary.isPending.value"
      :value="fmt(summary.data.value?.failed_last_24h)"
      :hint="summary.data.value ? `Last 24 h · ${fmt(summary.data.value.parcels.exception)} in exception` : 'Last 24 h'"
      :warn="(summary.data.value?.failed_last_24h ?? 0) > 0"
    />
    <StatTile
      label="Installs / recycling"
      :loading="summary.isPending.value"
      :value="summary.data.value ? `${fmt(summary.data.value.installed_last_24h)} / ${fmt(summary.data.value.recycled_last_24h)}` : undefined"
      hint="Last 24 h · done at the door"
    />
  </div>

  <!-- Result of the last "Plan routes" -->
  <Card v-if="lastPlan" class="gap-2 py-4">
    <CardContent class="flex flex-wrap items-center gap-x-6 gap-y-2 px-4 text-sm">
      <span class="flex items-center gap-1.5 font-medium">
        <CalendarClock class="size-4" /> Planned at {{ time(new Date(lastPlan.at).toISOString()) }}:
        {{ fmt(lastPlan.result.routes.length) }} route(s) for {{ dayLabel(lastPlan.result.delivery_date).toLowerCase() }}
      </span>
      <span v-if="lastPlan.result.routes.length" class="flex flex-wrap gap-1">
        <Badge
          v-for="r in lastPlan.result.routes"
          :key="r.route_id"
          variant="outline"
          class="cursor-pointer font-mono"
          @click="selectedId = r.route_id"
        >
          {{ r.van }} · {{ r.stops_total }} stops
        </Badge>
      </span>
      <span class="text-muted-foreground">{{ fmt(lastPlan.result.held.length) }} parcel(s) held</span>
      <span v-if="heldByReason.length" class="flex flex-wrap gap-1">
        <Badge v-for="[reason, n] in heldByReason" :key="reason" variant="secondary">
          {{ heldReasonLabel[reason] ?? reason }} × {{ fmt(n) }}
        </Badge>
      </span>
      <Button variant="ghost" size="icon" class="ml-auto size-7" aria-label="Dismiss" @click="lastPlan = null"><X /></Button>
    </CardContent>
  </Card>

  <!-- Vans -->
  <ErrorBanner v-if="vans.error.value" :error="vans.error.value" title="Vans unavailable" />
  <div v-else class="grid gap-4 md:grid-cols-2 xl:grid-cols-4">
    <template v-if="vans.isPending.value">
      <Skeleton v-for="i in 8" :key="i" class="h-80 rounded-xl" />
    </template>
    <Card v-for="v in vans.data.value?.vans ?? []" :key="v.van" class="gap-3">
      <CardHeader>
        <CardDescription class="flex items-center justify-between gap-1.5">
          <span class="flex items-center gap-1.5"><Truck class="size-4" /> <span class="font-mono">{{ v.van }}</span></span>
          <span class="text-xs" :class="v.waiting ? 'text-amber-600 dark:text-amber-400' : ''">{{ fmt(v.waiting) }} waiting</span>
        </CardDescription>
        <CardTitle class="text-base leading-snug">{{ v.area }}</CardTitle>
        <div class="flex flex-wrap gap-1">
          <Badge v-for="d in v.districts" :key="d.code" variant="outline" class="font-mono text-[11px]" :title="d.town">
            {{ d.code }}
          </Badge>
          <span v-if="!v.districts.length" class="text-muted-foreground text-xs">
            Extra van for stops that didn't fit their own area's van
          </span>
        </div>
      </CardHeader>
      <CardContent class="flex flex-1 flex-col gap-3">
        <template v-if="v.route">
          <button
            type="button"
            class="hover:bg-muted/50 -mx-2 block w-[calc(100%+1rem)] space-y-1.5 rounded-md px-2 py-1 text-left"
            title="Show this route's stops"
            @click="selectedId = v.route.route_id"
          >
            <div class="flex items-center justify-between gap-2 text-sm">
              <span class="flex items-center gap-1.5">
                <RouteIcon class="size-4" /> <span class="font-mono">{{ v.route.route_id }}</span>
              </span>
              <Badge variant="secondary" :class="routeStatusTone[v.route.status]">
                {{ isActive(v) ? routeStatusLabel[v.route.status] : 'Last route complete' }}
              </Badge>
            </div>
            <div class="text-xs">
              <span class="font-medium">{{ dayLabel(v.route.delivery_date) }}</span>
              <template v-if="v.route.status === 'planned' && v.route.depart_at"> · leaves the hub {{ hhmm(v.route.depart_at) }}</template>
              <template v-else-if="v.route.started_at"> · left {{ hhmm(v.route.started_at) }}</template>
            </div>
            <div class="text-muted-foreground text-xs">
              {{ progress(v.route) }}<template v-if="v.route.crew"> · {{ v.route.crew }}</template>
            </div>
            <div class="bg-muted flex h-2 overflow-hidden rounded-full">
              <div class="h-full bg-emerald-500" :style="{ width: `${(v.route.delivered / Math.max(1, v.route.stops_total)) * 100}%` }" />
              <div class="h-full bg-red-500" :style="{ width: `${(v.route.failed / Math.max(1, v.route.stops_total)) * 100}%` }" />
            </div>
            <div v-if="nextOf(v.route)" class="flex items-center gap-1.5 text-xs">
              <MapPin class="size-3.5" />
              Next: stop {{ v.route.next_stop }} · {{ nextOf(v.route)!.address.town }}
              <span class="font-mono">{{ nextOf(v.route)!.address.postcode }}</span>
            </div>
            <div v-else-if="v.route.completed_at" class="text-muted-foreground text-xs">
              Back at the hub {{ time(v.route.completed_at) }}
            </div>
          </button>
          <template v-if="isActive(v) && vans.data.value">
            <div class="space-y-2">
              <UtilisationBar label="Volume" :used="v.route.volume_m3" :total="vans.data.value.usable_m3" unit="m³" />
              <UtilisationBar label="Weight" :used="v.route.weight_kg" :total="vans.data.value.max_weight_kg" unit="kg" />
              <UtilisationBar label="Stops" :used="v.route.stops_total" :total="vans.data.value.max_stops" unit="stops" />
            </div>
          </template>
          <dl class="grid grid-cols-2 gap-2 text-sm">
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Distance</dt>
              <dd class="font-mono tabular-nums">{{ km(v.route.distance_km) }}</dd>
            </div>
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Planned time</dt>
              <dd class="font-mono tabular-nums">{{ hoursMins(v.route.planned_mins) }}</dd>
            </div>
          </dl>
          <div v-if="v.route.installations || v.route.recycling" class="flex flex-wrap gap-1.5">
            <Badge v-if="v.route.installations" variant="secondary" :class="serviceTone.installation">
              {{ fmt(v.route.installations) }} install{{ v.route.installations === 1 ? '' : 's' }}
            </Badge>
            <Badge v-if="v.route.recycling" variant="secondary" :class="serviceTone.recycling">
              {{ fmt(v.route.recycling) }} to recycle
            </Badge>
          </div>
        </template>
        <p v-else class="text-muted-foreground text-sm">No routes yet.</p>
        <Button
          v-if="v.route?.status === 'planned'"
          class="mt-auto w-full"
          :disabled="start.isPending.value"
          @click="askCrew(v.route)"
        >
          <Play /> Start route
        </Button>
      </CardContent>
    </Card>
  </div>

  <!-- Linehaul -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Linehaul</CardTitle>
      <CardDescription>
        The nightly trunk (and any trailer that filled early) on its way from the fulfilment centre to the hub. Its parcels can be planned before it arrives, but a van can’t leave until they’re unloaded. Mark one arrived to unload it.
      </CardDescription>
    </CardHeader>
    <CardContent class="grid gap-6 lg:grid-cols-2">
      <div>
        <div class="text-muted-foreground mb-1 text-xs font-medium uppercase">On the road</div>
        <ErrorBanner v-if="onTheRoad.error.value" :error="onTheRoad.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Trailer</TableHead>
              <TableHead>Departed</TableHead>
              <TableHead class="text-right">Parcels</TableHead>
              <TableHead />
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="t in onTheRoad.data.value ?? []" :key="t.trailer_id">
              <TableCell>
                <Badge variant="secondary" class="font-mono" :class="carrierTone.two_person">{{ t.trailer_id }}</Badge>
                <span class="text-muted-foreground ml-1 font-mono text-xs">{{ t.door }}</span>
              </TableCell>
              <TableCell class="text-xs" :title="dateTime(t.departed_at)">{{ since(t.departed_at) }} ago</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(t.packages) }}</TableCell>
              <TableCell class="text-right">
                <Button size="sm" variant="outline" :disabled="arrive.isPending.value" @click="markArrived(t)">
                  <Check /> {{ arriving(t) ? 'Arriving…' : 'Arrived' }}
                </Button>
              </TableCell>
            </TableRow>
            <TableRow v-if="onTheRoad.data.value && !onTheRoad.data.value.length">
              <TableCell colspan="4" class="text-muted-foreground py-6 text-center">Nothing on the road.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </div>
      <div>
        <div class="text-muted-foreground mb-1 text-xs font-medium uppercase">Recent arrivals</div>
        <ErrorBanner v-if="arrivals.error.value" :error="arrivals.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Trailer</TableHead>
              <TableHead>Arrived</TableHead>
              <TableHead>On the road</TableHead>
              <TableHead class="text-right">Parcels</TableHead>
              <TableHead class="text-right">Exceptions</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="t in arrivals.data.value ?? []" :key="t.trailer_id">
              <TableCell class="font-mono text-xs">{{ t.trailer_id }}</TableCell>
              <TableCell class="text-muted-foreground text-xs" :title="dateTime(t.arrived_at)">{{ time(t.arrived_at) }}</TableCell>
              <TableCell class="font-mono text-xs tabular-nums">
                {{ t.arrived_at ? duration((new Date(t.arrived_at).getTime() - new Date(t.departed_at).getTime()) / 1000) : '–' }}
              </TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(t.packages) }}</TableCell>
              <TableCell
                class="text-right font-mono tabular-nums"
                :class="t.exceptions ? 'text-red-600 dark:text-red-400' : 'text-muted-foreground'"
              >
                {{ fmt(t.exceptions) }}
              </TableCell>
            </TableRow>
            <TableRow v-if="arrivals.data.value && !arrivals.data.value.length">
              <TableCell colspan="5" class="text-muted-foreground py-6 text-center">No arrivals yet.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </div>
    </CardContent>
  </Card>

  <!-- Held and exception parcels -->
  <div class="grid gap-4 xl:grid-cols-2">
    <Card class="gap-3">
      <CardHeader>
        <CardTitle>Held at the hub</CardTitle>
        <CardDescription>Not on a route: the van had already left or was full, or a failed attempt came back. They go on the next plan, first in line.</CardDescription>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="held.error.value" :error="held.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Tracking</TableHead>
              <TableHead>Van</TableHead>
              <TableHead>Destination</TableHead>
              <TableHead>Waiting</TableHead>
              <TableHead>Note</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="p in held.data.value ?? []" :key="p.package_id">
              <TableCell class="font-mono text-xs">
                <RouterLink :to="{ path: '/delivery/track', query: { q: p.tracking_number } }" class="hover:underline">
                  {{ p.tracking_number }}
                </RouterLink>
              </TableCell>
              <TableCell class="font-mono text-xs">{{ p.van ?? '–' }}</TableCell>
              <TableCell class="text-xs">
                <template v-if="p.address">{{ p.address.town }} <span class="font-mono">{{ p.address.postcode }}</span></template>
                <span v-else class="text-muted-foreground">–</span>
              </TableCell>
              <TableCell class="text-xs" :title="dateTime(p.waiting_since)">{{ since(p.waiting_since) }}</TableCell>
              <TableCell class="max-w-64 text-xs whitespace-normal">
                {{ p.note ?? '–' }}
                <Badge v-if="p.attempts" variant="outline" class="ml-1 text-[11px]">attempt {{ p.attempts }}/3</Badge>
              </TableCell>
            </TableRow>
            <TableRow v-if="held.data.value && !held.data.value.length">
              <TableCell colspan="5" class="text-muted-foreground py-6 text-center">Nothing held.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>

    <Card class="gap-3">
      <CardHeader>
        <CardTitle>Exceptions</CardTitle>
        <CardDescription>Parcels that can’t be delivered: no address in the hub’s areas, or three failed attempts.</CardDescription>
      </CardHeader>
      <CardContent>
        <ErrorBanner v-if="exceptions.error.value" :error="exceptions.error.value" />
        <Table v-else>
          <TableHeader>
            <TableRow>
              <TableHead>Tracking</TableHead>
              <TableHead>Order</TableHead>
              <TableHead>Destination</TableHead>
              <TableHead>Since</TableHead>
              <TableHead>Note</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="p in exceptions.data.value ?? []" :key="p.package_id">
              <TableCell class="font-mono text-xs">
                <RouterLink :to="{ path: '/delivery/track', query: { q: p.tracking_number } }" class="hover:underline">
                  {{ p.tracking_number }}
                </RouterLink>
              </TableCell>
              <TableCell class="font-mono text-xs" :title="p.order_id">{{ shortId(p.order_id) }}</TableCell>
              <TableCell class="text-xs">
                <template v-if="p.address">{{ p.address.town }} <span class="font-mono">{{ p.address.postcode }}</span></template>
                <span v-else class="text-muted-foreground">No address</span>
              </TableCell>
              <TableCell class="text-muted-foreground text-xs" :title="dateTime(p.updated_at)">{{ time(p.updated_at) }}</TableCell>
              <TableCell class="max-w-64 text-xs whitespace-normal">{{ p.note ?? '–' }}</TableCell>
            </TableRow>
            <TableRow v-if="exceptions.data.value && !exceptions.data.value.length">
              <TableCell colspan="5" class="text-muted-foreground py-6 text-center">No exceptions.</TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </CardContent>
    </Card>
  </div>

  <!-- Recent routes -->
  <Card class="gap-3">
    <CardHeader>
      <CardTitle>Recent routes</CardTitle>
      <CardDescription>Newest first. Click a route for its stops.</CardDescription>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="recentRoutes.error.value" :error="recentRoutes.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>Day</TableHead>
            <TableHead>Route</TableHead>
            <TableHead>Van</TableHead>
            <TableHead>Area</TableHead>
            <TableHead>Status</TableHead>
            <TableHead>Crew</TableHead>
            <TableHead class="text-right">Stops</TableHead>
            <TableHead class="text-right">Delivered</TableHead>
            <TableHead class="text-right">Failed</TableHead>
            <TableHead class="text-right">Distance</TableHead>
            <TableHead class="text-right">Planned time</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow
            v-for="r in recentRoutes.data.value ?? []"
            :key="r.route_id"
            class="cursor-pointer"
            @click="selectedId = r.route_id"
          >
            <TableCell class="text-xs" :title="`Planned ${dateTime(r.planned_at)}`">{{ dayLabel(r.delivery_date) }}</TableCell>
            <TableCell class="font-mono text-xs">{{ r.route_id }}</TableCell>
            <TableCell class="font-mono text-xs">{{ r.van }}</TableCell>
            <TableCell class="text-xs">{{ r.area }}</TableCell>
            <TableCell>
              <Badge variant="secondary" :class="routeStatusTone[r.status]">{{ routeStatusLabel[r.status] }}</Badge>
            </TableCell>
            <TableCell class="text-xs">{{ r.crew ?? '–' }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(r.stops_done) }}/{{ fmt(r.stops_total) }}</TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(r.delivered) }}</TableCell>
            <TableCell
              class="text-right font-mono tabular-nums"
              :class="r.failed ? 'text-red-600 dark:text-red-400' : 'text-muted-foreground'"
            >
              {{ fmt(r.failed) }}
            </TableCell>
            <TableCell class="text-right font-mono text-xs tabular-nums">{{ km(r.distance_km) }}</TableCell>
            <TableCell class="text-right font-mono text-xs tabular-nums">{{ hoursMins(r.planned_mins) }}</TableCell>
          </TableRow>
          <TableRow v-if="recentRoutes.data.value && !recentRoutes.data.value.length">
            <TableCell colspan="11" class="text-muted-foreground py-6 text-center">No routes planned yet.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>

  <!-- Start a route -->
  <Dialog :open="starting !== null" @update:open="(open) => !open && (starting = null)">
    <DialogContent v-if="starting" class="sm:max-w-md">
      <DialogHeader>
        <DialogTitle>Start {{ starting.van }}’s route?</DialogTitle>
        <DialogDescription>
          {{ starting.area }} · {{ fmt(starting.stops_total) }} stop(s) · {{ km(starting.distance_km) }} ·
          {{ hoursMins(starting.planned_mins) }}. Every parcel on it goes out for delivery.
        </DialogDescription>
      </DialogHeader>
      <form class="grid gap-2" @submit.prevent="startRoute">
        <Label for="crew-name">Crew</Label>
        <Input id="crew-name" v-model="crew" placeholder="e.g. Dave & Sam" maxlength="80" autofocus />
      </form>
      <DialogFooter>
        <Button variant="outline" :disabled="start.isPending.value" @click="starting = null">Cancel</Button>
        <Button :disabled="start.isPending.value || !crew.trim()" @click="startRoute">
          <Play /> {{ start.isPending.value ? 'Starting…' : 'Start route' }}
        </Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>

  <!-- A route's stops -->
  <Sheet :open="selectedId !== null" @update:open="(open) => !open && (selectedId = null)">
    <SheetContent class="w-full gap-0 sm:max-w-2xl">
      <SheetHeader>
        <SheetTitle class="flex items-center gap-2">
          <RouteIcon class="size-5" /> Route <span class="font-mono">{{ selectedId }}</span>
          <Badge v-if="detail" variant="secondary" :class="routeStatusTone[detail.status]">{{ routeStatusLabel[detail.status] }}</Badge>
        </SheetTitle>
        <SheetDescription v-if="detail">
          <span class="font-mono">{{ detail.van }}</span> · {{ detail.area }} · {{ dayLabel(detail.delivery_date) }}
          <template v-if="detail.depart_at"> (leaves {{ hhmm(detail.depart_at) }})</template> · {{ progress(detail) }} ·
          {{ km(detail.distance_km) }} ({{ km(detail.return_km) }} back to the hub) · {{ hoursMins(detail.planned_mins) }} planned
          <template v-if="detail.crew"> · {{ detail.crew }}</template>
          <template v-if="detail.started_at"> · out {{ time(detail.started_at) }}</template>
          <template v-if="detail.completed_at"> · back {{ time(detail.completed_at) }}</template>
        </SheetDescription>
      </SheetHeader>
      <div class="space-y-4 overflow-y-auto px-4 pb-4">
        <ErrorBanner v-if="selected.error.value && !detail" :error="selected.error.value" />
        <div v-else-if="!detail" class="space-y-2">
          <Skeleton v-for="i in 6" :key="i" class="h-12 w-full" />
        </div>
        <template v-else>
          <Button v-if="detail.status === 'planned'" class="w-full" :disabled="start.isPending.value" @click="askCrew(detail)">
            <Play /> Start route
          </Button>

          <RouteMap v-if="detail.stops.length" :stops="detail.stops" :next-stop="detail.status === 'out' ? detail.next_stop : null" />

          <ol class="space-y-2">
            <li
              v-for="s in detail.stops"
              :key="s.seq"
              class="rounded-lg border p-3 text-sm"
              :class="nextStop?.seq === s.seq ? 'border-amber-500/60 bg-amber-500/5' : ''"
            >
              <div class="flex items-start gap-3">
                <span
                  class="bg-muted flex size-7 shrink-0 items-center justify-center rounded-full font-mono text-xs font-semibold"
                  :class="stopStatusTone[s.status]"
                >
                  {{ s.seq }}
                </span>
                <div class="min-w-0 flex-1 space-y-1">
                  <div class="flex flex-wrap items-baseline justify-between gap-2">
                    <span class="font-medium">
                      {{ s.address.name }}
                      <Badge
                        v-if="s.area && s.area !== detail?.area"
                        variant="outline"
                        class="ml-1 text-[11px] font-normal"
                        title="Overflow from another area's van"
                      >from {{ s.area }}</Badge>
                    </span>
                    <Badge variant="secondary" :class="stopStatusTone[s.status]" :title="s.completed_at ? dateTime(s.completed_at) : undefined">
                      {{ stopStatusLabel[s.status] }}<template v-if="s.completed_at"> {{ time(s.completed_at) }}</template>
                    </Badge>
                  </div>
                  <div class="text-muted-foreground text-xs">
                    {{ s.address.line1 }}, {{ s.address.town }} <span class="font-mono">{{ s.address.postcode }}</span>
                  </div>
                  <div class="flex flex-wrap items-center gap-1 text-xs">
                    <RouterLink
                      v-for="tn in s.tracking_numbers"
                      :key="tn"
                      :to="{ path: '/delivery/track', query: { q: tn } }"
                      class="bg-muted rounded px-1.5 py-0.5 font-mono text-[11px] hover:underline"
                    >
                      {{ tn }}
                    </RouterLink>
                    <span class="text-muted-foreground">
                      · {{ s.orders.length === 1 ? 'order' : 'orders' }}
                      <span class="font-mono">{{ s.orders.map(shortId).join(', ') }}</span>
                    </span>
                    <Badge v-for="svc in s.services" :key="svc" variant="secondary" :class="serviceTone[svc]">{{ serviceLabel[svc] }}</Badge>
                  </div>
                  <div class="text-muted-foreground font-mono text-xs tabular-nums">
                    <template v-if="s.window_start">
                      <span class="text-foreground">Window {{ windowLabel(s.window_start, s.window_end) }}</span> · due {{ hhmm(s.eta) }} ·
                    </template>
                    {{ km(s.leg_km) }} · {{ hoursMins(s.drive_mins) }} drive · {{ hoursMins(s.service_mins) }} at the door
                  </div>
                  <div v-if="s.status === 'delivered' && servicesDone(s)" class="text-xs text-emerald-700 dark:text-emerald-400">
                    {{ servicesDone(s) }}
                  </div>
                  <div v-if="s.status === 'failed'" class="text-xs text-red-600 dark:text-red-400">{{ s.reason ?? 'Failed' }}</div>

                  <!-- The crew's report for the next stop -->
                  <div v-if="nextStop?.seq === s.seq" class="mt-2 space-y-2 border-t pt-2">
                    <div v-if="!report.failing" class="flex flex-wrap items-center gap-x-4 gap-y-2">
                      <label v-if="s.services.includes('installation')" class="flex items-center gap-1.5 text-xs">
                        <input v-model="report.installed" type="checkbox" class="accent-cyan-600 size-4" /> Installed
                      </label>
                      <label v-if="s.services.includes('recycling')" class="flex items-center gap-1.5 text-xs">
                        <input v-model="report.recycled" type="checkbox" class="accent-green-600 size-4" /> Old appliance taken
                      </label>
                      <div class="ml-auto flex gap-2">
                        <Button size="sm" :disabled="complete.isPending.value" @click="completeStop('delivered')">
                          <Check /> Delivered
                        </Button>
                        <Button size="sm" variant="outline" :disabled="complete.isPending.value" @click="report.failing = true">
                          <X /> Failed
                        </Button>
                      </div>
                    </div>
                    <form v-else class="flex flex-wrap items-center gap-2" @submit.prevent="completeStop('failed')">
                      <Input
                        v-model="report.reason"
                        list="failure-reasons"
                        placeholder="Reason, e.g. customer not in"
                        class="h-8 min-w-48 flex-1 text-xs"
                        maxlength="200"
                        autofocus
                      />
                      <datalist id="failure-reasons">
                        <option v-for="r in failureReasons" :key="r" :value="r" />
                      </datalist>
                      <Button size="sm" variant="destructive" type="submit" :disabled="complete.isPending.value">
                        <X /> Report failed
                      </Button>
                      <Button size="sm" variant="ghost" type="button" @click="report.failing = false">Cancel</Button>
                    </form>
                  </div>
                </div>
              </div>
            </li>
          </ol>
        </template>
      </div>
    </SheetContent>
  </Sheet>
</template>
