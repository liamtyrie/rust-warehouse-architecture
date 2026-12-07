const integer = new Intl.NumberFormat('en-GB')
const oneDecimal = new Intl.NumberFormat('en-GB', { maximumFractionDigits: 1 })

export const fmt = (n: number | null | undefined) => (n == null ? '–' : integer.format(n))
export const fmt1 = (n: number | null | undefined) => (n == null ? '–' : oneDecimal.format(n))

/** Percentage 0–100 (guarding against divide-by-zero). */
export function pct(used: number, total: number) {
  return total > 0 ? Math.min(100, (used / total) * 100) : 0
}

export function time(iso: string | null | undefined) {
  if (!iso) return '–'
  return new Date(iso).toLocaleTimeString('en-GB')
}

export function dateTime(iso: string | null | undefined) {
  if (!iso) return '–'
  return new Date(iso).toLocaleString('en-GB', { dateStyle: 'short', timeStyle: 'medium' })
}

/** "3s", "4m 10s", "2h 5m". */
export function duration(secs: number | null | undefined) {
  if (secs == null) return '–'
  const s = Math.round(secs)
  if (s < 60) return `${s}s`
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`
  return `${Math.floor(s / 3600)}h ${Math.floor((s % 3600) / 60)}m`
}
