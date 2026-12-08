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
  return request<T>(url, { headers: { Accept: 'application/json' } })
}

/** POST a JSON body to an endpoint under /api. */
export async function postJson<T>(path: string, body: unknown): Promise<T> {
  return request<T>(`/api${path}`, {
    method: 'POST',
    headers: { Accept: 'application/json', 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  })
}

async function request<T>(url: string, init: RequestInit): Promise<T> {
  let response: Response
  try {
    response = await fetch(url, init)
  } catch {
    throw new ApiError('warehouse-api is unreachable', null)
  }
  if (!response.ok) {
    // Services answer errors as {"error": "..."}; fall back to the status text.
    let detail = response.statusText
    try {
      const body = await response.json()
      detail = body?.error ?? detail
    } catch {
      // not JSON; keep the status text
    }
    throw new ApiError(detail || `HTTP ${response.status}`, response.status)
  }
  // 204 No Content (e.g. "nothing to pick"): there's no body to parse.
  if (response.status === 204) return null as T
  return (await response.json()) as T
}

/** A short, human message for an action that failed (e.g. a toast). */
export function actionError(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 409) return 'Already resolved by someone else.'
    if (error.status === null) return 'Can’t reach warehouse-api.'
    return error.message
  }
  return error instanceof Error ? error.message : String(error)
}

/** A service's own endpoints, passed through by warehouse-api. */
export function getFromService<T>(service: string, path: string, params?: Params) {
  return getJson<T>(`/services/${service}/${path}`, params)
}

/** POST to a service's own endpoint, passed through by warehouse-api. */
export function postToService<T>(service: string, path: string, body: unknown) {
  return postJson<T>(`/services/${service}/${path}`, body)
}
