<script setup lang="ts">
import { useIsFetching, useQueryClient } from '@tanstack/vue-query'
import { onMounted, onUnmounted, ref } from 'vue'

// The newest successful fetch of anything on screen.
const client = useQueryClient()
const fetching = useIsFetching()
const updatedAt = ref<number | null>(null)

let timer: ReturnType<typeof setInterval> | undefined
function refresh() {
  const times = client
    .getQueryCache()
    .getAll()
    .map((q) => q.state.dataUpdatedAt)
    .filter((t) => t > 0)
  updatedAt.value = times.length ? Math.max(...times) : null
}
onMounted(() => {
  refresh()
  timer = setInterval(refresh, 1000)
})
onUnmounted(() => clearInterval(timer))
</script>

<template>
  <div class="text-muted-foreground flex items-center gap-2 text-xs">
    <span class="size-1.5 rounded-full" :class="fetching > 0 ? 'bg-sky-500 animate-pulse' : 'bg-muted-foreground/40'" />
    <span v-if="updatedAt">Updated {{ new Date(updatedAt).toLocaleTimeString('en-GB') }}</span>
    <span v-else>Waiting for data…</span>
  </div>
</template>
