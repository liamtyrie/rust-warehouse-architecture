<script setup lang="ts">
import { Card, CardContent } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'

defineProps<{
  label: string
  value?: string
  hint?: string
  loading?: boolean
  /** Highlight as a problem (red). */
  alert?: boolean
  /** Highlight as worth watching (amber). */
  warn?: boolean
}>()
</script>

<template>
  <Card class="gap-1 py-4">
    <CardContent class="px-4">
      <div class="text-muted-foreground text-xs font-medium tracking-wide uppercase">{{ label }}</div>
      <Skeleton v-if="loading" class="mt-2 h-7 w-24" />
      <div
        v-else
        class="mt-1 font-mono text-2xl font-semibold tabular-nums"
        :class="alert ? 'text-red-600 dark:text-red-400' : warn ? 'text-amber-600 dark:text-amber-400' : ''"
      >
        {{ value ?? '–' }}
      </div>
      <div v-if="hint" class="text-muted-foreground mt-0.5 text-xs">{{ hint }}</div>
    </CardContent>
  </Card>
</template>
