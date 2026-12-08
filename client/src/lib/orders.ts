import type { OrderStatus } from '@/api/types'

export const orderStatusLabel: Record<OrderStatus, string> = {
  placed: 'Placed',
  backordered: 'Backordered',
  allocated: 'Allocated',
}

export const orderStatusTone: Record<OrderStatus, string> = {
  placed: '',
  backordered: 'bg-amber-500/15 text-amber-600 dark:text-amber-400',
  allocated: 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400',
}

export const shortId = (id: string) => id.slice(0, 8)

export const totalUnits = (lines: { quantity: number }[]) => lines.reduce((sum, l) => sum + l.quantity, 0)
