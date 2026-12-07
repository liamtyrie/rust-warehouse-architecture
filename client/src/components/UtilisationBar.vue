<script setup lang="ts">
import { computed } from 'vue'
import { fmt1, pct } from '@/lib/format'

const props = defineProps<{ label: string; used: number; total: number; unit: string }>()

const percent = computed(() => pct(props.used, props.total))
// Green while there's room, amber as it fills, red when nearly full.
const colour = computed(() =>
  percent.value >= 90 ? 'bg-red-500' : percent.value >= 70 ? 'bg-amber-500' : 'bg-emerald-500',
)
</script>

<template>
  <div class="space-y-1">
    <div class="flex items-baseline justify-between gap-2 text-xs">
      <span class="text-muted-foreground">{{ label }}</span>
      <span class="font-mono tabular-nums">
        {{ fmt1(percent) }}%
        <span class="text-muted-foreground">({{ fmt1(used) }} / {{ fmt1(total) }} {{ unit }})</span>
      </span>
    </div>
    <div class="bg-muted h-2 overflow-hidden rounded-full">
      <div class="h-full rounded-full transition-all" :class="colour" :style="{ width: `${percent}%` }" />
    </div>
  </div>
</template>
