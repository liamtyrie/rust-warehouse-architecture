<script setup lang="ts">
import {
  Boxes,
  Calculator,
  ClipboardCheck,
  ClipboardList,
  Hand,
  LayoutDashboard,
  Layers,
  LifeBuoy,
  MapPinCheck,
  Moon,
  Network,
  Package,
  PackageCheck,
  PackageOpen,
  PackageSearch,
  Route,
  ScanBarcode,
  ScanLine,
  ScanText,
  ShoppingCart,
  Sun,
  Truck,
  Warehouse,
} from '@lucide/vue'
import { useColorMode } from '@vueuse/core'
import { RouterLink, RouterView, useRoute } from 'vue-router'
import LastUpdated from '@/components/LastUpdated.vue'
import { Button } from '@/components/ui/button'
import { Separator } from '@/components/ui/separator'
import { Toaster } from '@/components/ui/sonner'
import {
  Sidebar,
  SidebarContent,
  SidebarGroup,
  SidebarGroupContent,
  SidebarHeader,
  SidebarInset,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarProvider,
  SidebarTrigger,
} from '@/components/ui/sidebar'
import { pages } from '@/router'

const route = useRoute()
// Dark by default: it's an operations screen.
const mode = useColorMode({ initialValue: 'dark' })

const icons = {
  overview: LayoutDashboard,
  receiving: PackageOpen,
  'receiving-station': ScanText,
  stowing: Layers,
  'stowing-station': MapPinCheck,
  'problem-solve': LifeBuoy,
  'problem-solve-scan': ScanBarcode,
  storage: Warehouse,
  inventory: Boxes,
  orders: ShoppingCart,
  picking: Hand,
  'picking-station': ScanLine,
  icqa: ClipboardCheck,
  'icqa-station': Calculator,
  packing: Package,
  'packing-station': PackageCheck,
  shipping: Truck,
  delivery: Route,
  'delivery-track': PackageSearch,
  catalog: ClipboardList,
  kafka: Network,
} as const
</script>

<template>
  <SidebarProvider>
    <Sidebar collapsible="icon">
      <SidebarHeader>
        <div class="flex items-center gap-2 px-2 py-1.5">
          <Warehouse class="size-5 shrink-0" />
          <span class="truncate font-semibold group-data-[collapsible=icon]:hidden">Warehouse</span>
        </div>
      </SidebarHeader>
      <SidebarContent>
        <SidebarGroup>
          <SidebarGroupContent>
            <SidebarMenu>
              <SidebarMenuItem v-for="page in pages" :key="page.name">
                <SidebarMenuButton as-child :is-active="route.name === page.name" :tooltip="page.title">
                  <RouterLink :to="page.path">
                    <component :is="icons[page.name]" />
                    <span>{{ page.title }}</span>
                  </RouterLink>
                </SidebarMenuButton>
              </SidebarMenuItem>
            </SidebarMenu>
          </SidebarGroupContent>
        </SidebarGroup>
      </SidebarContent>
    </Sidebar>

    <SidebarInset>
      <header class="bg-background/80 sticky top-0 z-10 flex h-12 items-center gap-2 border-b px-4 backdrop-blur">
        <SidebarTrigger class="-ml-1" />
        <Separator orientation="vertical" class="mr-1 data-[orientation=vertical]:h-4" />
        <span class="text-sm font-medium">{{ route.meta.title }}</span>
        <div class="ml-auto flex items-center gap-3">
          <LastUpdated />
          <Button
            variant="ghost"
            size="icon"
            class="size-8"
            :aria-label="mode === 'dark' ? 'Switch to light mode' : 'Switch to dark mode'"
            @click="mode = mode === 'dark' ? 'light' : 'dark'"
          >
            <Sun v-if="mode === 'dark'" />
            <Moon v-else />
          </Button>
        </div>
      </header>
      <main class="mx-auto w-full max-w-7xl space-y-6 p-4 md:p-6">
        <RouterView />
      </main>
    </SidebarInset>
  </SidebarProvider>
  <Toaster :theme="mode === 'dark' ? 'dark' : 'light'" rich-colors position="bottom-right" />
</template>
