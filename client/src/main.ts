import '@/style.css'
import 'vue-sonner/style.css'
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query'
import { createApp } from 'vue'
import App from '@/App.vue'
import { router } from '@/router'

const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      // A live view: poll everything every 3 s while the tab is visible.
      refetchInterval: 3000,
      refetchIntervalInBackground: false,
      staleTime: 2000,
      retry: 1,
    },
  },
})

createApp(App).use(router).use(VueQueryPlugin, { queryClient }).mount('#app')
