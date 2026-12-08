import type { Carrier, CartonCode, DeliveryService, DepartureReason } from '@/api/types'

export const carrierLabel: Record<Carrier, string> = {
  amazon: 'Amazon Logistics',
  two_person: 'Two-person delivery',
}

export const carrierTone: Record<Carrier, string> = {
  amazon: 'bg-orange-500/15 text-orange-600 dark:text-orange-400',
  two_person: 'bg-indigo-500/15 text-indigo-600 dark:text-indigo-400',
}

/** How each carrier is chosen, for explanatory text. */
export const carrierRule =
  'Everything goes with Amazon Logistics except items over 23 kg or longer than 1 m, which go with the two-person delivery partner.'

export const serviceLabel: Record<DeliveryService, string> = {
  installation: 'Installation',
  recycling: 'Recycling',
}

export const serviceTone: Record<DeliveryService, string> = {
  installation: 'bg-cyan-500/15 text-cyan-700 dark:text-cyan-400',
  recycling: 'bg-green-500/15 text-green-700 dark:text-green-400',
}

/** Cartons smallest first, for listing them in a stable order. */
export const cartons: CartonCode[] = ['ENV', 'A', 'B', 'C', 'D', 'E', 'SIOC']

export const cartonLabel: Record<CartonCode, string> = {
  ENV: 'Envelope',
  A: 'Box A',
  B: 'Box B',
  C: 'Box C',
  D: 'Box D',
  E: 'Box E',
  SIOC: 'Own container',
}

/** "450×350×250 mm" (an envelope's height is its thickness). */
export const dimensions = (p: { length_mm: number; width_mm: number; height_mm: number }) =>
  `${p.length_mm}×${p.width_mm}×${p.height_mm} mm`

const kilos = new Intl.NumberFormat('en-GB', { maximumFractionDigits: 2 })

/** "0.45 kg", "12.3 kg", "1,204 kg". */
export function weight(grams: number | null | undefined) {
  if (grams == null) return '–'
  const kg = grams / 1000
  return `${kilos.format(kg >= 100 ? Math.round(kg) : kg)} kg`
}

export const departureLabel: Record<DepartureReason, string> = {
  full: 'Full',
  scheduled: 'Scheduled',
  dispatched: 'Dispatched',
}

export const departureTone: Record<DepartureReason, string> = {
  full: 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400',
  scheduled: 'bg-sky-500/15 text-sky-600 dark:text-sky-400',
  dispatched: 'bg-amber-500/15 text-amber-600 dark:text-amber-400',
}

export const fragileTone = 'bg-amber-500/15 text-amber-700 dark:text-amber-400'
export const hazmatTone = 'bg-red-500/15 text-red-600 dark:text-red-400'
