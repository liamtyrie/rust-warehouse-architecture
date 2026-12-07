<script setup lang="ts">
import { AlertTriangle } from '@lucide/vue'
import { Alert, AlertDescription, AlertTitle } from '@/components/ui/alert'
import { ApiError } from '@/api/client'

defineProps<{ error: unknown; title?: string }>()

function describe(error: unknown) {
  if (error instanceof ApiError && error.status === null) {
    return 'Can’t reach warehouse-api. Is it running on port 8090?'
  }
  if (error instanceof ApiError && error.status === 502) {
    return 'warehouse-api is up, but the service behind this view isn’t responding.'
  }
  return error instanceof Error ? error.message : String(error)
}
</script>

<template>
  <Alert variant="destructive">
    <AlertTriangle />
    <AlertTitle>{{ title ?? 'Couldn’t load data' }}</AlertTitle>
    <AlertDescription>{{ describe(error) }}</AlertDescription>
  </Alert>
</template>
