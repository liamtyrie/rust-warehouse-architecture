import type { Address, HeldReason, LinehaulStatus, ParcelStatus, RouteStatus, StopStatus } from '@/api/types'

/** The partner's hub, where every route starts and ends. */
export const DEPOT = { lat: 54.555, lon: -1.28 }

export const parcelStatusLabel: Record<ParcelStatus, string> = {
  in_transit: 'On the way to the hub',
  at_depot: 'At the hub',
  planned: 'Planned on a route',
  out_for_delivery: 'Out for delivery',
  delivered: 'Delivered',
  exception: 'Exception',
}

export const parcelStatusTone: Record<ParcelStatus, string> = {
  in_transit: 'bg-sky-500/15 text-sky-600 dark:text-sky-400',
  at_depot: 'bg-slate-500/15 text-slate-600 dark:text-slate-300',
  planned: 'bg-indigo-500/15 text-indigo-600 dark:text-indigo-400',
  out_for_delivery: 'bg-amber-500/15 text-amber-600 dark:text-amber-400',
  delivered: 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400',
  exception: 'bg-red-500/15 text-red-600 dark:text-red-400',
}

export const routeStatusLabel: Record<RouteStatus, string> = {
  planned: 'Planned',
  out: 'Out',
  complete: 'Complete',
}

export const routeStatusTone: Record<RouteStatus, string> = {
  planned: 'bg-indigo-500/15 text-indigo-600 dark:text-indigo-400',
  out: 'bg-amber-500/15 text-amber-600 dark:text-amber-400',
  complete: 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400',
}

export const stopStatusLabel: Record<StopStatus, string> = {
  pending: 'Pending',
  delivered: 'Delivered',
  failed: 'Failed',
}

export const stopStatusTone: Record<StopStatus, string> = {
  pending: '',
  delivered: 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400',
  failed: 'bg-red-500/15 text-red-600 dark:text-red-400',
}

export const linehaulStatusLabel: Record<LinehaulStatus, string> = {
  in_transit: 'On the road',
  arrived: 'Arrived',
}

export const heldReasonLabel: Record<HeldReason, string> = {
  van_busy: 'Van already has a route',
  van_full: 'Van full',
  too_big: 'Too big for a van',
  unknown_area: 'Outside the hub’s areas',
}

/** "1h 52m" from minutes. */
export function hoursMins(mins: number | null | undefined) {
  if (mins == null) return '–'
  const m = Math.round(mins)
  return m < 60 ? `${m}m` : `${Math.floor(m / 60)}h ${m % 60}m`
}

export const km = (n: number | null | undefined) => (n == null ? '–' : `${n.toFixed(1)} km`)

export const oneLine = (a: Address) => `${a.name}, ${a.line1}, ${a.town} ${a.postcode}`

/** The site's clock: schedules and windows are UK times, whatever the browser's zone. */
const SITE_TZ = 'Europe/London'

/** "14:00" in the site's time. */
export function hhmm(iso: string | null | undefined) {
  if (!iso) return '–'
  return new Date(iso).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', timeZone: SITE_TZ })
}

/** "12:00–16:00". */
export function windowLabel(start: string | null | undefined, end: string | null | undefined) {
  return start && end ? `${hhmm(start)}–${hhmm(end)}` : '–'
}

/** "Today", "Tomorrow", or "Thu 10 Dec", for a "YYYY-MM-DD" delivery date. */
export function dayLabel(date: string | null | undefined) {
  if (!date) return '–'
  const today = new Date().toLocaleDateString('en-CA', { timeZone: SITE_TZ })
  const tomorrow = new Date(Date.now() + 86_400_000).toLocaleDateString('en-CA', { timeZone: SITE_TZ })
  if (date === today) return 'Today'
  if (date === tomorrow) return 'Tomorrow'
  return new Date(`${date}T12:00:00Z`).toLocaleDateString('en-GB', { weekday: 'short', day: 'numeric', month: 'short' })
}
