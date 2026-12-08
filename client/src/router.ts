import { createRouter, createWebHistory } from 'vue-router'

export const pages = [
  { path: '/', name: 'overview', title: 'Overview', component: () => import('@/pages/OverviewPage.vue') },
  { path: '/receiving', name: 'receiving', title: 'Receiving', component: () => import('@/pages/ReceivingPage.vue') },
  { path: '/receiving/station', name: 'receiving-station', title: 'Receive station', component: () => import('@/pages/ReceiveStationPage.vue') },
  { path: '/stow', name: 'stowing', title: 'Stowing', component: () => import('@/pages/StowingPage.vue') },
  { path: '/stow/station', name: 'stowing-station', title: 'Stow station', component: () => import('@/pages/StowStationPage.vue') },
  { path: '/problem-solve', name: 'problem-solve', title: 'Problem Solve', component: () => import('@/pages/ProblemSolvePage.vue') },
  { path: '/problem-solve/scan', name: 'problem-solve-scan', title: 'Scan station', component: () => import('@/pages/ScanStationPage.vue') },
  { path: '/storage', name: 'storage', title: 'Storage', component: () => import('@/pages/StoragePage.vue') },
  { path: '/inventory', name: 'inventory', title: 'Inventory', component: () => import('@/pages/InventoryPage.vue') },
  { path: '/orders', name: 'orders', title: 'Orders', component: () => import('@/pages/OrdersPage.vue') },
  { path: '/picking', name: 'picking', title: 'Picking', component: () => import('@/pages/PickingPage.vue') },
  { path: '/picking/station', name: 'picking-station', title: 'Pick station', component: () => import('@/pages/PickStationPage.vue') },
  { path: '/icqa', name: 'icqa', title: 'ICQA', component: () => import('@/pages/IcqaPage.vue') },
  { path: '/icqa/station', name: 'icqa-station', title: 'Count station', component: () => import('@/pages/CountStationPage.vue') },
  { path: '/packing', name: 'packing', title: 'Packing', component: () => import('@/pages/PackingPage.vue') },
  { path: '/packing/station', name: 'packing-station', title: 'Pack station', component: () => import('@/pages/PackStationPage.vue') },
  { path: '/shipping', name: 'shipping', title: 'Shipping', component: () => import('@/pages/ShippingPage.vue') },
  { path: '/delivery', name: 'delivery', title: 'Delivery', component: () => import('@/pages/DeliveryPage.vue') },
  { path: '/delivery/track', name: 'delivery-track', title: 'Track delivery', component: () => import('@/pages/TrackPage.vue') },
  { path: '/catalog', name: 'catalog', title: 'Catalog', component: () => import('@/pages/CatalogPage.vue') },
  { path: '/kafka', name: 'kafka', title: 'Kafka', component: () => import('@/pages/KafkaPage.vue') },
] as const

export const router = createRouter({
  history: createWebHistory(),
  routes: [
    ...pages.map(({ path, name, title, component }) => ({ path, name, component, meta: { title } })),
    { path: '/:pathMatch(.*)*', redirect: '/' },
  ],
})

router.afterEach((to) => {
  document.title = `${(to.meta.title as string) ?? 'Warehouse'} · Warehouse`
})
