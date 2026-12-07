<script setup lang="ts">
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from '@/components/ui/card'
import { Skeleton } from '@/components/ui/skeleton'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { useOverview } from '@/composables/queries'
import { fmt } from '@/lib/format'

const overview = useOverview()
</script>

<template>
  <PageHeader
    title="Kafka"
    description="Per-partition position of every consumer group. Lag is end offset minus committed offset."
  />

  <ErrorBanner v-if="overview.error.value" :error="overview.error.value" />
  <Skeleton v-if="overview.isPending.value" class="h-64" />

  <Card v-for="topic in overview.data.value?.topics ?? []" :key="topic.name">
    <CardHeader>
      <div class="flex flex-wrap items-center justify-between gap-2">
        <CardTitle class="font-mono text-base">{{ topic.name }}</CardTitle>
        <div class="flex gap-2">
          <Badge variant="secondary">{{ topic.partitions }} partitions</Badge>
          <Badge variant="secondary">{{ fmt(topic.messages) }} retained</Badge>
          <Badge :variant="topic.dead_letters.pending > 0 ? 'destructive' : 'secondary'" class="font-mono">
            {{ topic.dead_letters.topic }}: {{ fmt(topic.dead_letters.pending) }} pending / {{ fmt(topic.dead_letters.total) }}
          </Badge>
        </div>
      </div>
      <CardDescription>
        Produced by <span class="font-mono">{{ topic.producer }}</span>
        <span v-if="topic.error" class="text-red-600 dark:text-red-400"> · {{ topic.error }}</span>
      </CardDescription>
    </CardHeader>
    <CardContent class="space-y-4">
      <p v-if="!topic.consumers.length" class="text-muted-foreground text-sm italic">No consumer groups read this topic yet.</p>
      <div v-for="group in topic.consumers" :key="group.group">
        <div class="mb-1 flex items-center gap-2 text-sm">
          <span class="font-mono font-medium">{{ group.group }}</span>
          <Badge
            variant="outline"
            class="font-mono"
            :class="group.lag > 0 ? 'border-amber-500/50 text-amber-600 dark:text-amber-400' : ''"
          >
            lag {{ fmt(group.lag) }}
          </Badge>
        </div>
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead class="w-24">Partition</TableHead>
              <TableHead class="text-right">Committed</TableHead>
              <TableHead class="text-right">End</TableHead>
              <TableHead class="text-right">Lag</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            <TableRow v-for="p in group.partitions" :key="p.partition">
              <TableCell class="font-mono">{{ p.partition }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ p.committed === null ? '–' : fmt(p.committed) }}</TableCell>
              <TableCell class="text-right font-mono tabular-nums">{{ fmt(p.end) }}</TableCell>
              <TableCell
                class="text-right font-mono tabular-nums"
                :class="p.lag > 0 ? 'text-amber-600 dark:text-amber-400' : 'text-muted-foreground'"
              >
                {{ fmt(p.lag) }}
              </TableCell>
            </TableRow>
          </TableBody>
        </Table>
      </div>
    </CardContent>
  </Card>
</template>
