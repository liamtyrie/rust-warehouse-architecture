/** "+2", "−3", "0": a count's variance (counted − books before). */
export function varianceText(variance: number | null | undefined) {
  if (variance == null) return '–'
  if (variance > 0) return `+${variance}`
  if (variance < 0) return `−${Math.abs(variance)}`
  return '0'
}

/** Red for units lost, green for units found, neutral for a match. */
export function varianceTone(variance: number | null | undefined) {
  if (variance == null || variance === 0) return ''
  return variance < 0 ? 'text-red-600 dark:text-red-400' : 'text-emerald-600 dark:text-emerald-400'
}
