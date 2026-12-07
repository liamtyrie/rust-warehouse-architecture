<script setup lang="ts">
import { computed } from 'vue'
import { Badge } from '@/components/ui/badge'
import type { ServiceState } from '@/api/types'

const props = defineProps<{ status: ServiceState }>()

const tone = computed(() => {
  switch (props.status) {
    case 'ready':
      return 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400'
    case 'unreachable':
      return 'bg-red-500/15 text-red-600 dark:text-red-400'
    default:
      return 'bg-amber-500/15 text-amber-600 dark:text-amber-400'
  }
})
</script>

<template>
  <Badge variant="secondary" :class="tone">
    <span class="size-1.5 rounded-full bg-current" />
    {{ status }}
  </Badge>
</template>
