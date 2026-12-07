<script setup lang="ts">
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import StatTile from '@/components/StatTile.vue'
import UtilisationBar from '@/components/UtilisationBar.vue'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { useStorage } from '@/composables/queries'
import { fmt, fmt1, pct } from '@/lib/format'

const storage = useStorage()
</script>

<template>
  <PageHeader title="Storage" description="How full the building is, by floor and zone (from stow)." />

  <ErrorBanner v-if="storage.error.value" :error="storage.error.value" />

  <template v-if="storage.isPending.value">
    <div class="grid grid-cols-2 gap-3 lg:grid-cols-4">
      <Skeleton v-for="i in 4" :key="i" class="h-24" />
    </div>
    <Skeleton class="h-64" />
  </template>

  <template v-else-if="storage.data.value">
    <div class="grid grid-cols-2 gap-3 lg:grid-cols-4">
      <StatTile
        label="Bins in use"
        :value="`${fmt(storage.data.value.totals.occupied_bins)} / ${fmt(storage.data.value.totals.bins)}`"
        :hint="`${fmt1(pct(storage.data.value.totals.occupied_bins, storage.data.value.totals.bins))}% of locations`"
      />
      <StatTile
        label="Volume used"
        :value="`${fmt1(pct(storage.data.value.totals.used_volume_m3, storage.data.value.totals.usable_volume_m3))}%`"
        :hint="`${fmt1(storage.data.value.totals.used_volume_m3)} of ${fmt1(storage.data.value.totals.usable_volume_m3)} m³ usable`"
      />
      <StatTile
        label="Weight stored"
        :value="`${fmt1(storage.data.value.totals.used_weight_kg / 1000)} t`"
        :hint="`${fmt1(pct(storage.data.value.totals.used_weight_kg, storage.data.value.totals.max_weight_kg))}% of rated capacity`"
      />
      <StatTile label="Floors" :value="fmt(storage.data.value.floors.length)" />
    </div>

    <Card v-for="floor in storage.data.value.floors" :key="floor.floor">
      <CardHeader>
        <CardTitle>Floor {{ floor.floor }}</CardTitle>
        <CardDescription>
          {{ fmt(floor.totals.occupied_bins) }} of {{ fmt(floor.totals.bins) }} bins in use ·
          {{ fmt1(pct(floor.totals.used_volume_m3, floor.totals.usable_volume_m3)) }}% of volume
        </CardDescription>
      </CardHeader>
      <CardContent class="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
        <div v-for="zone in floor.zones" :key="zone.zone" class="space-y-2 rounded-lg border p-3">
          <div class="flex items-center justify-between gap-2">
            <span class="font-mono text-sm font-medium">{{ zone.zone }}</span>
            <span class="text-muted-foreground font-mono text-xs tabular-nums">
              {{ fmt(zone.occupied_bins) }}/{{ fmt(zone.bins) }} bins
            </span>
          </div>
          <UtilisationBar label="Volume" :used="zone.used_volume_m3" :total="zone.usable_volume_m3" unit="m³" />
          <UtilisationBar label="Weight" :used="zone.used_weight_kg" :total="zone.max_weight_kg" unit="kg" />
          <div class="flex flex-wrap gap-1">
            <Badge v-for="t in zone.location_types" :key="t" variant="secondary" class="font-mono text-[10px]">{{ t }}</Badge>
          </div>
        </div>
      </CardContent>
    </Card>
  </template>
</template>
