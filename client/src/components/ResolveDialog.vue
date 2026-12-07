<script setup lang="ts">
import { ref, watch } from 'vue'
import { toast } from 'vue-sonner'
import { actionError } from '@/api/client'
import type { ProblemCase, Resolution } from '@/api/types'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Label } from '@/components/ui/label'
import { Textarea } from '@/components/ui/textarea'
import { useResolveCase } from '@/composables/queries'
import { fmt } from '@/lib/format'
import { reasonLabel, resolutionLabel } from '@/lib/problem'

/** The case and chosen resolution; null when closed. */
const props = defineProps<{
  target: { problem: ProblemCase; resolution: Resolution; productName?: string } | null
}>()
const emit = defineEmits<{ close: [] }>()

const notes = ref('')
const resolve = useResolveCase()

watch(
  () => props.target,
  () => {
    notes.value = ''
  },
)

function submit() {
  const target = props.target
  if (!target) return
  const label = resolutionLabel[target.resolution]
  resolve.mutate(
    {
      problemId: target.problem.problem_id,
      request: {
        resolution: target.resolution,
        ...(notes.value.trim() ? { notes: notes.value.trim() } : {}),
      },
    },
    {
      onSuccess: () => {
        toast.success(`${label}: ${fmt(target.problem.quantity)} × SKU ${target.problem.sku}`, {
          description:
            target.resolution === 'restow'
              ? 'Sent back to stow. If it still doesn’t fit, it comes back here as a new case.'
              : 'Case resolved.',
        })
        emit('close')
      },
      onError: (error) => {
        toast.error('Couldn’t resolve the case', { description: actionError(error) })
        // A 409 means it's gone from the open list anyway; nothing left to do here.
        emit('close')
      },
    },
  )
}
</script>

<template>
  <Dialog :open="target !== null" @update:open="(open) => !open && emit('close')">
    <DialogContent v-if="target" class="sm:max-w-md">
      <DialogHeader>
        <DialogTitle>{{ resolutionLabel[target.resolution] }}?</DialogTitle>
        <DialogDescription>
          {{ fmt(target.problem.quantity) }} × SKU {{ target.problem.sku }}
          <template v-if="target.productName">({{ target.productName }})</template>
          · {{ reasonLabel[target.problem.reason] }}
        </DialogDescription>
      </DialogHeader>

      <p v-if="target.resolution === 'restow'" class="text-muted-foreground text-sm">
        Restow sends the units back to stow; if they still don’t fit they come back here as a new case.
      </p>

      <div class="grid gap-2">
        <Label for="resolve-notes">Notes (optional)</Label>
        <Textarea
          id="resolve-notes"
          v-model="notes"
          placeholder="e.g. crushed outer carton, RMA 1234"
          rows="3"
          maxlength="500"
        />
      </div>

      <DialogFooter>
        <Button variant="outline" :disabled="resolve.isPending.value" @click="emit('close')">Cancel</Button>
        <Button :disabled="resolve.isPending.value" @click="submit">
          {{ resolve.isPending.value ? 'Resolving…' : resolutionLabel[target.resolution] }}
        </Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>
</template>
