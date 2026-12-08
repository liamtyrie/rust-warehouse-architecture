import type { OrderStatus } from '@/api/types'

export const orderStatusLabel: Record<OrderStatus, string> = {
  placed: 'Placed',
  backordered: 'Backordered',
  allocated: 'Allocated',
  picking: 'Picking',
  picked: 'Picked',
  packed: 'Packed',
  shipped: 'Shipped',
}

export const orderStatusTone: Record<OrderStatus, string> = {
  placed: '',
  backordered: 'bg-amber-500/15 text-amber-600 dark:text-amber-400',
  allocated: 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400',
  picking: 'bg-sky-500/15 text-sky-600 dark:text-sky-400',
  picked: 'bg-teal-500/20 text-teal-700 dark:text-teal-300',
  packed: 'bg-indigo-500/15 text-indigo-600 dark:text-indigo-400',
  shipped: 'bg-violet-500/15 text-violet-600 dark:text-violet-400',
}

export const shortId = (id: string) => id.slice(0, 8)

export const totalUnits = (lines: { quantity: number }[]) => lines.reduce((sum, l) => sum + l.quantity, 0)
