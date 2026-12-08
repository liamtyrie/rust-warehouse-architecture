<script setup lang="ts">
import { computed } from 'vue'
import type { RouteStop } from '@/api/types'
import { DEPOT } from '@/lib/delivery'

/** A schematic of a route: stops by lat/lon, joined in order, out of and back to the hub. Not to a map. */
const props = defineProps<{ stops: RouteStop[]; nextStop: number | null }>()

const W = 480
const H = 260
const PAD = 22

const layout = computed(() => {
  const points = [DEPOT, ...props.stops]
  // Squash longitude by cos(latitude) so distances look right at 54.5°N.
  const kx = Math.cos((DEPOT.lat * Math.PI) / 180)
  const xs = points.map((p) => p.lon * kx)
  const ys = points.map((p) => p.lat)
  const minX = Math.min(...xs)
  const minY = Math.min(...ys)
  const spanX = Math.max(Math.max(...xs) - minX, 0.01)
  const spanY = Math.max(Math.max(...ys) - minY, 0.01)
  const scale = Math.min((W - 2 * PAD) / spanX, (H - 2 * PAD) / spanY)
  // Centre the drawing in the box.
  const offX = (W - spanX * scale) / 2
  const offY = (H - spanY * scale) / 2
  const at = (p: { lat: number; lon: number }) => ({
    x: offX + (p.lon * kx - minX) * scale,
    y: H - (offY + (p.lat - minY) * scale),
  })
  return { depot: at(DEPOT), stops: props.stops.map((s) => ({ stop: s, ...at(s) })) }
})

const path = computed(() => {
  const { depot, stops } = layout.value
  return [depot, ...stops].map((p, i) => `${i ? 'L' : 'M'}${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ')
})

const returnLeg = computed(() => {
  const { depot, stops } = layout.value
  const last = stops.at(-1)
  return last ? `M${last.x.toFixed(1)},${last.y.toFixed(1)} L${depot.x.toFixed(1)},${depot.y.toFixed(1)}` : ''
})

function fill(s: RouteStop) {
  if (s.status === 'delivered') return 'fill-emerald-500'
  if (s.status === 'failed') return 'fill-red-500'
  return s.seq === props.nextStop ? 'fill-amber-500' : 'fill-indigo-500'
}
</script>

<template>
  <svg :viewBox="`0 0 ${W} ${H}`" class="bg-muted/30 w-full rounded-lg border" role="img" aria-label="Route schematic">
    <path :d="returnLeg" class="stroke-muted-foreground/50 fill-none" stroke-width="1.5" stroke-dasharray="4 4" />
    <path :d="path" class="stroke-muted-foreground fill-none" stroke-width="1.5" stroke-linejoin="round" />
    <g>
      <rect :x="layout.depot.x - 7" :y="layout.depot.y - 7" width="14" height="14" rx="2" class="fill-foreground" />
      <text :x="layout.depot.x + 10" :y="layout.depot.y + 4" class="fill-muted-foreground text-[10px]">Hub</text>
    </g>
    <g v-for="p in layout.stops" :key="p.stop.seq">
      <title>{{ p.stop.seq }}. {{ p.stop.address.town }} {{ p.stop.address.postcode }} ({{ p.stop.status }})</title>
      <circle
        :cx="p.x"
        :cy="p.y"
        :r="p.stop.seq === nextStop ? 10 : 8"
        :class="[fill(p.stop), p.stop.seq === nextStop ? 'stroke-foreground' : 'stroke-background']"
        stroke-width="1.5"
      />
      <text :x="p.x" :y="p.y + 3.5" text-anchor="middle" class="fill-white font-mono text-[9px] font-semibold">
        {{ p.stop.seq }}
      </text>
    </g>
  </svg>
</template>
