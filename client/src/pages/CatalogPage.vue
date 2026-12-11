<script setup lang="ts">
import { Search } from '@lucide/vue'
import { refDebounced } from '@vueuse/core'
import { ref } from 'vue'
import ErrorBanner from '@/components/ErrorBanner.vue'
import PageHeader from '@/components/PageHeader.vue'
import { Badge } from '@/components/ui/badge'
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card'
import { Input } from '@/components/ui/input'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { useProducts } from '@/composables/queries'
import { fmt } from '@/lib/format'

const search = ref('')
const q = refDebounced(search, 300)
const products = useProducts(q, 100)

/** "small_appliance" → "Small appliance". */
const categoryLabel = (c: string) => (c.charAt(0).toUpperCase() + c.slice(1)).replace(/_/g, ' ')

const temperatureTone: Record<string, string> = {
  chilled: 'bg-sky-500/15 text-sky-600 dark:text-sky-400',
  frozen: 'bg-indigo-500/15 text-indigo-600 dark:text-indigo-400',
}
</script>

<template>
  <PageHeader title="Catalog" description="Product master data: what each SKU is, and how it must be stored." />

  <Card>
    <CardHeader class="flex flex-row items-center justify-between gap-2">
      <CardTitle>
        Products
        <span v-if="products.data.value" class="text-muted-foreground ml-1 text-sm font-normal">
          {{ fmt(products.data.value.items.length) }} of {{ fmt(products.data.value.total) }}
        </span>
      </CardTitle>
      <div class="relative w-64">
        <Search class="text-muted-foreground absolute top-1/2 left-2 size-4 -translate-y-1/2" />
        <Input v-model="search" placeholder="Brand, model, SKU or EAN…" class="h-8 pl-8" />
      </div>
    </CardHeader>
    <CardContent>
      <ErrorBanner v-if="products.error.value" :error="products.error.value" />
      <Table v-else>
        <TableHeader>
          <TableRow>
            <TableHead>SKU / EAN</TableHead>
            <TableHead>Brand</TableHead>
            <TableHead>Model</TableHead>
            <TableHead>Category</TableHead>
            <TableHead class="text-right">L × W × H (mm)</TableHead>
            <TableHead class="text-right">Weight (g)</TableHead>
            <TableHead>Temperature</TableHead>
            <TableHead>Handling</TableHead>
            <TableHead class="text-right">Version</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          <TableRow v-for="p in products.data.value?.items ?? []" :key="p.sku">
            <TableCell class="font-mono">
              <div>{{ p.sku }}</div>
              <div v-if="p.ean" class="text-muted-foreground text-xs">{{ p.ean }}</div>
            </TableCell>
            <TableCell class="font-medium">{{ p.brand ?? '—' }}</TableCell>
            <TableCell class="max-w-72" :title="p.name">
              <template v-if="p.model">
                <div class="truncate">{{ p.model }}</div>
                <div v-if="p.variant" class="text-muted-foreground truncate text-xs">{{ p.variant }}</div>
              </template>
              <div v-else class="truncate">{{ p.name }}</div>
            </TableCell>
            <TableCell class="text-muted-foreground text-xs">{{ p.category ? categoryLabel(p.category) : '—' }}</TableCell>
            <TableCell class="text-right font-mono text-xs tabular-nums">
              {{ p.dimensions.length_mm }} × {{ p.dimensions.width_mm }} × {{ p.dimensions.height_mm }}
            </TableCell>
            <TableCell class="text-right font-mono tabular-nums">{{ fmt(p.weight_g) }}</TableCell>
            <TableCell>
              <Badge variant="secondary" :class="temperatureTone[p.temperature] ?? ''">{{ p.temperature }}</Badge>
            </TableCell>
            <TableCell class="space-x-1">
              <Badge v-if="p.hazmat_class" variant="destructive">hazmat {{ p.hazmat_class }}</Badge>
              <Badge v-if="p.fragile" variant="outline">fragile</Badge>
              <Badge
                v-if="p.category === 'large_appliance'"
                variant="secondary"
                class="bg-indigo-500/15 text-indigo-600 dark:text-indigo-400"
              >
                Large appliance
              </Badge>
            </TableCell>
            <TableCell class="text-right font-mono">v{{ p.version }}</TableCell>
          </TableRow>
          <TableRow v-if="products.data.value && !products.data.value.items.length">
            <TableCell colspan="9" class="text-muted-foreground py-6 text-center">No products match.</TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </CardContent>
  </Card>
</template>
