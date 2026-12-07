/** Thrown for any failed API call, so pages can tell "API down" from "service down". */
export class ApiError extends Error {
  /** HTTP status, or null if the API couldn't be reached at all. */
  readonly status: number | null

  constructor(message: string, status: number | null) {
    super(message)
    this.name = 'ApiError'
    this.status = status
  }
}

export type Params = Record<string, string | number | undefined>

/** GET a JSON endpoint under /api. */
export async function getJson<T>(path: string, params: Params = {}): Promise<T> {
  const query = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== '') query.set(key, String(value))
  }
  const url = `/api${path}${query.size ? `?${query}` : ''}`

  let response: Response
  try {
    response = await fetch(url, { headers: { Accept: 'application/json' } })
  } catch {
    throw new ApiError('warehouse-api is unreachable', null)
  }
  if (!response.ok) {
    let detail = response.statusText
    try {
      const body = await response.json()
      detail = body?.error ?? detail
    } catch {
      // not JSON; keep the status text
    }
    throw new ApiError(`${url}: ${response.status} ${detail}`, response.status)
  }
  return (await response.json()) as T
}

/** A service's own endpoints, passed through by warehouse-api. */
export function getFromService<T>(service: string, path: string, params?: Params) {
  return getJson<T>(`/services/${service}/${path}`, params)
}
