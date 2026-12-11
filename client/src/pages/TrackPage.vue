<script setup lang="ts">
import { CircleCheck, Clock, MapPin, PackageSearch, Search, Truck, X } from '@lucide/vue'
import { computed, ref, watch } from 'vue'
import { RouterLink, useRoute, useRouter } from 'vue-router'
import type { DeliveryService, TrackedParcel } from '@/api/types'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { useTracking } from '@/composables/queries'
import { dayLabel, parcelStatusLabel, parcelStatusTone, windowLabel } from '@/lib/delivery'
import { dateTime, fmt } from '@/lib/format'
import { shortId } from '@/lib/orders'
import { serviceLabel, serviceTone } from '@/lib/outbound'

const route = useRoute()
const router = useRouter()

// The URL is the source of truth (`?q=`), so a search can be linked to, e.g. from an order.
const query = computed(() => (typeof route.query.q === 'string' ? route.query.q.trim() : ''))
const text = ref(query.value)
watch(query, (q) => (text.value = q))

function search() {
  router.replace({ query: { ...route.query, q: text.value.trim() || undefined } })
}
function clear() {
  text.value = ''
  router.replace({ query: {} })
}

const tracking = useTracking(query)
const parcels = computed(() => tracking.data.value?.parcels ?? [])
const notFound = computed(() => query.value !== '' && tracking.data.value === null)

/** The one-line answer to "where's my delivery?". */
function headline(p: TrackedParcel): string {
  switch (p.status) {
    case 'in_transit':
      return 'On its way from the fulfilment centre to the delivery hub in Teesside. You’ll get a delivery window the evening before.'
    case 'at_depot':
      return p.attempts
        ? 'Back at the delivery hub after a failed attempt. You’ll get a new window the evening before it comes out again.'
        : 'At the delivery hub. You’ll get a delivery window the evening before.'
    case 'planned':
      return booked(p)
        ? `${booked(p)}. You’re stop ${p.stop ?? '?'} of ${p.stops_total ?? '?'}; the van hasn’t left the hub yet.`
        : `Stop ${p.stop ?? '?'} of ${p.stops_total ?? '?'} on ${p.van ?? 'the van'}’s next route. The van hasn’t left the hub yet.`
    case 'out_for_delivery': {
      const where = `You’re stop ${p.stop ?? '?'} of ${p.stops_total ?? '?'}`
      if (p.stops_ahead === 0) return `${where}, and you’re next${minutes(p)}.`
      if (p.now_serving != null && p.stops_ahead != null)
        return `${where}. The crew is on stop ${p.now_serving}, ${p.stops_ahead} stop${p.stops_ahead === 1 ? '' : 's'} away${minutes(p)}.`
      return `${where}. Out for delivery with ${p.van ?? 'the crew'}.`
    }
    case 'delivered':
      return `Delivered ${dateTime(p.delivered_at)}.`
    case 'exception':
      return 'We can’t deliver this parcel. Customer services will be in touch.'
  }
}

/** "Arriving tomorrow between 12:00 and 16:00", or "Arriving on Thu 10 Dec between...". */
function booked(p: TrackedParcel) {
  if (!p.delivery_date || !p.window_start || !p.window_end) return ''
  const day = dayLabel(p.delivery_date)
  const when = day === 'Today' || day === 'Tomorrow' ? day.toLowerCase() : `on ${day}`
  return `Arriving ${when} between ${windowLabel(p.window_start, p.window_end).replace('–', ' and ')}`
}

const minutes = (p: TrackedParcel) =>
  p.minutes_away == null ? '' : ` (about ${fmt(p.minutes_away)} minute${p.minutes_away === 1 ? '' : 's'})`

/** Progress through the stops so far, for the bar: how far the crew is towards you. */
const queuePct = (p: TrackedParcel) =>
  p.stop && p.stops_ahead != null ? Math.max(4, ((p.stop - p.stops_ahead - 1) / Math.max(1, p.stop - 1)) * 100) : 0

function serviceOutcome(p: TrackedParcel, svc: DeliveryService) {
  const done = svc === 'installation' ? p.installed : p.recycled
  if (p.status !== 'delivered') return 'booked'
  return done ? 'done' : 'not done'
}

const dot: Record<string, string> = {
  in_transit: 'bg-sky-500',
  at_depot: 'bg-slate-400',
  planned: 'bg-indigo-500',
  out_for_delivery: 'bg-amber-500',
  delivered: 'bg-emerald-500',
  exception: 'bg-red-500',
}
</script>

<template>
  <PageHeader
    title="Track delivery"
    description="Where’s my delivery? Two-person deliveries by tracking number (TP…) or order id."
  >
    <Button variant="outline" as-child>
      <RouterLink to="/delivery">Delivery overview</RouterLink>
    </Button>
  </PageHeader>

  <!-- Search -->
  <Card class="py-4">
    <CardContent class="flex flex-wrap items-center gap-3 px-4">
      <PackageSearch class="text-muted-foreground size-6 shrink-0" />
      <form class="flex min-w-60 flex-1 gap-2" @submit.prevent="search">
        <input
          v-model="text"
          autocomplete="off"
          placeholder="Tracking number or order id, then Enter"
          aria-label="Tracking number or order id"
          class="border-input bg-background focus-visible:ring-ring/50 focus-visible:border-ring h-12 w-full rounded-md border px-4 font-mono text-lg outline-none focus-visible:ring-[3px]"
        />
        <Button type="submit" size="lg" class="h-12"><Search /> Track</Button>
      </form>
      <Button v-if="query" variant="ghost" size="lg" @click="clear"><X /> Clear</Button>
    </CardContent>
  </Card>

  <div
    v-if="!query"
    class="text-muted-foreground flex flex-col items-center gap-2 rounded-xl border border-dashed py-16 text-center"
  >
    <PackageSearch class="size-10" />
    <p class="text-sm">Enter a tracking number (e.g. TP1469474643) or an order id.</p>
    <p class="text-xs">Find one on the Orders page or a route’s stops on the Delivery page.</p>
  </div>

  <ErrorBanner v-else-if="tracking.error.value" :error="tracking.error.value" title="Tracking unavailable" />

  <div v-else-if="tracking.isPending.value" class="space-y-3">
    <Skeleton class="h-40 w-full rounded-xl" />
    <Skeleton class="h-56 w-full rounded-xl" />
  </div>

  <div
    v-else-if="notFound"
    class="text-muted-foreground flex flex-col items-center gap-2 rounded-xl border border-dashed py-16 text-center"
  >
    <Search class="size-10" />
    <p class="text-sm">
      Nothing found for <span class="text-foreground font-mono">{{ query }}</span>.
    </p>
    <p class="text-xs">
      Only two-person deliveries are tracked here, from when they leave the fulfilment centre. Check the number, or try the
      full order id.
    </p>
  </div>

  <template v-else>
    <p v-if="parcels.length > 1" class="text-muted-foreground text-sm">
      {{ fmt(parcels.length) }} parcels for <span class="font-mono">{{ query }}</span>.
    </p>
    <Card v-for="p in parcels" :key="p.package_id" class="gap-4">
      <CardHeader>
        <CardDescription class="flex flex-wrap items-center gap-x-3 gap-y-1">
          <span class="font-mono">{{ p.tracking_number }}</span>
          <span>Order <span class="font-mono" :title="p.order_id">{{ shortId(p.order_id) }}</span></span>
          <span v-if="p.town" class="flex items-center gap-1">
            <MapPin class="size-3.5" /> {{ p.town }} <span class="font-mono">{{ p.postcode }}</span>
          </span>
        </CardDescription>
        <CardTitle class="flex flex-wrap items-center gap-3">
          <Badge variant="secondary" class="px-3 py-1 text-base" :class="parcelStatusTone[p.status]">
            <CircleCheck v-if="p.status === 'delivered'" class="size-4" />
            <Truck v-else-if="p.status === 'out_for_delivery'" class="size-4" />
            {{ parcelStatusLabel[p.status] }}
          </Badge>
        </CardTitle>
        <p class="text-lg leading-snug font-medium">{{ headline(p) }}</p>
        <p v-if="p.status === 'out_for_delivery' && p.window_start" class="text-muted-foreground flex items-center gap-1 text-sm">
          <Clock class="size-4" /> Your window: {{ windowLabel(p.window_start, p.window_end) }}
        </p>
      </CardHeader>
      <CardContent class="grid gap-6 md:grid-cols-2">
        <div class="space-y-4">
          <!-- Queue position -->
          <div v-if="p.status === 'out_for_delivery' && p.stop && p.stops_ahead != null" class="space-y-1">
            <div class="text-muted-foreground flex justify-between text-xs">
              <span>Crew <template v-if="p.now_serving">on stop {{ p.now_serving }}</template></span>
              <span>You: stop {{ p.stop }}</span>
            </div>
            <div class="bg-muted h-3 overflow-hidden rounded-full">
              <div class="h-full rounded-full bg-amber-500 transition-all" :style="{ width: `${queuePct(p)}%` }" />
            </div>
            <p v-if="p.minutes_away != null" class="text-muted-foreground flex items-center gap-1 text-xs">
              <Clock class="size-3.5" /> About {{ fmt(p.minutes_away) }} minutes at the crew’s planned pace.
            </p>
          </div>

          <dl class="grid grid-cols-2 gap-3 text-sm">
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Van</dt>
              <dd>
                <span class="font-mono">{{ p.van ?? '–' }}</span>
                <span v-if="p.area" class="text-muted-foreground block text-xs">{{ p.area }}</span>
              </dd>
            </div>
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Route</dt>
              <dd>
                <RouterLink
                  v-if="p.route_id"
                  :to="{ path: '/delivery', query: { route: p.route_id } }"
                  class="font-mono hover:underline"
                >
                  {{ p.route_id }}
                </RouterLink>
                <span v-else>–</span>
                <span v-if="p.stop" class="text-muted-foreground block text-xs">Stop {{ p.stop }} of {{ p.stops_total ?? '?' }}</span>
              </dd>
            </div>
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Attempts</dt>
              <dd class="font-mono tabular-nums" :class="p.attempts > 1 ? 'text-amber-600 dark:text-amber-400' : ''">
                {{ fmt(p.attempts) }} <span class="text-muted-foreground">/ 3</span>
              </dd>
            </div>
            <div>
              <dt class="text-muted-foreground text-xs font-medium uppercase">Services</dt>
              <dd class="flex flex-wrap gap-1">
                <Badge v-for="svc in p.services" :key="svc" variant="secondary" :class="serviceTone[svc]">
                  {{ serviceLabel[svc] }}: {{ serviceOutcome(p, svc) }}
                </Badge>
                <span v-if="!p.services.length" class="text-muted-foreground">Delivery only</span>
              </dd>
            </div>
          </dl>

          <p v-if="p.note" class="bg-muted/50 rounded-md px-3 py-2 text-sm">{{ p.note }}</p>
        </div>

        <!-- History -->
        <div>
          <div class="text-muted-foreground mb-2 text-xs font-medium uppercase">History</div>
          <ol class="relative space-y-3 border-l pl-5">
            <li v-for="(h, i) in [...p.history].reverse()" :key="i" class="relative">
              <span
                class="ring-background absolute top-1 -left-[1.6rem] size-2.5 rounded-full ring-4"
                :class="dot[h.status] ?? 'bg-muted-foreground'"
              />
              <div class="flex flex-wrap items-baseline gap-x-2 text-sm">
                <span :class="i === 0 ? 'font-medium' : ''">{{ parcelStatusLabel[h.status] ?? h.status }}</span>
                <span class="text-muted-foreground text-xs">{{ dateTime(h.at) }}</span>
              </div>
              <p v-if="h.note" class="text-muted-foreground text-xs">{{ h.note }}</p>
            </li>
          </ol>
        </div>
      </CardContent>
    </Card>
  </template>
</template>
