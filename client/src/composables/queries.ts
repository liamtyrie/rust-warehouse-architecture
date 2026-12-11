import type { MaybeRefOrGetter } from 'vue'
import { keepPreviousData, useMutation, useQuery, useQueryClient } from '@tanstack/vue-query'
import { computed, toValue } from 'vue'
import { ApiError, getFromService, getJson, postToService } from '@/api/client'
import type {
  CompleteStop,
  DepotSummary,
  Linehaul,
  LinehaulStatus,
  Parcel,
  ParcelStatus,
  PlanResult,
  RouteRow,
  RouteStatus,
  Tracking,
  VanFleet,
  CaseStatus,
  CountStatus,
  DockSummary,
  InboundCase,
  InboundDoor,
  StowingSummary,
  StowTote,
  ToteStatus,
  Truck,
  TruckStatus,
  Door,
  PackingSummary,
  PackJob,
  PackJobStatus,
  RecentPackage,
  ShippingSummary,
  Trailer,
  TrailerDetail,
  TrailerStatus,
  CountTask,
  IcqaSummary,
  PickingSummary,
  PickList,
  PickListStatus,
  PickResult,
  RecentPick,
  Backorder,
  Movement,
  Order,
  OrderStatus,
  OrderSummary,
  Overview,
  ProblemCase,
  ProblemSummary,
  ProductPage,
  Receipt,
  ReceiptSummary,
  ResolveRequest,
  SkuStock,
  StockSummary,
  Storage,
  StowedItem,
  WaitingReplacement,
} from '@/api/types'

// Polling (every 3 s) is configured once, in main.ts.

export function useOverview() {
  return useQuery({ queryKey: ['overview'], queryFn: () => getJson<Overview>('/overview') })
}

export function useStorage() {
  return useQuery({
    queryKey: ['stow', 'storage'],
    queryFn: () => getFromService<Storage>('stow-service', 'storage'),
  })
}

export function useRecentStows(limit = 20) {
  return useQuery({
    queryKey: ['stow', 'recent', limit],
    queryFn: () => getFromService<StowedItem[]>('stow-service', 'stowed/recent', { limit }),
  })
}

export function useStockSummary() {
  return useQuery({
    queryKey: ['inventory', 'summary'],
    queryFn: () => getFromService<StockSummary>('inventory-service', 'stock/summary'),
  })
}

export function useStock(q: MaybeRefOrGetter<string>, limit = 50) {
  return useQuery({
    queryKey: computed(() => ['inventory', 'stock', toValue(q), limit]),
    queryFn: () => getFromService<SkuStock[]>('inventory-service', 'stock', { q: toValue(q), limit }),
    placeholderData: keepPreviousData,
  })
}

export function useMovements(limit = 20) {
  return useQuery({
    queryKey: ['inventory', 'movements', limit],
    queryFn: () => getFromService<Movement[]>('inventory-service', 'movements/recent', { limit }),
  })
}

export function useReceiptSummary() {
  return useQuery({
    queryKey: ['inbound', 'summary'],
    queryFn: () => getFromService<ReceiptSummary>('inbound-relay', 'receipts/summary'),
  })
}

export function useRecentReceipts(limit = 20) {
  return useQuery({
    queryKey: ['inbound', 'recent', limit],
    queryFn: () => getFromService<Receipt[]>('inbound-relay', 'receipts/recent', { limit }),
  })
}

const INBOUND = 'inbound-relay'

export function useDockSummary() {
  return useQuery({
    queryKey: ['inbound', 'dock', 'summary'],
    queryFn: () => getFromService<DockSummary>(INBOUND, 'dock/summary'),
  })
}

/** One row per inbound door, in order, with the truck unloading there (null if empty). */
export function useInboundDoors() {
  return useQuery({
    queryKey: ['inbound', 'dock', 'doors'],
    queryFn: () => getFromService<InboundDoor[]>(INBOUND, 'dock/doors'),
  })
}

/** Yard/unloading oldest first; departed most recently departed first. */
export function useTrucks(status: TruckStatus, limit = 50) {
  return useQuery({
    queryKey: ['inbound', 'trucks', status, limit],
    queryFn: () => getFromService<Truck[]>(INBOUND, 'trucks', { status, limit }),
  })
}

/** On dock/receiving oldest-unloaded first; received most recent first. */
export function useCases(status: CaseStatus, limit = 50) {
  return useQuery({
    queryKey: ['inbound', 'cases', status, limit],
    queryFn: () => getFromService<InboundCase[]>(INBOUND, 'cases', { status, limit }),
  })
}

/** Claim the case that has waited longest on the dock, or resume the receiver's current one. Null when the dock is empty. */
export function useClaimCase() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (request: { receiver_id: number }) => postToService<InboundCase | null>(INBOUND, 'cases/claim', request),
    onSettled: () => client.invalidateQueries({ queryKey: ['inbound'] }),
  })
}

/** Confirm a case received into a tote: publishes ItemsReceived and sends the tote to stow. */
export function useReceiveCase() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({ caseId, ...body }: { caseId: string; receiver_id: number; tote_id: string; damaged: number }) =>
      postToService<InboundCase>(INBOUND, `cases/${encodeURIComponent(caseId)}/receive`, body),
    onSettled: () => {
      client.invalidateQueries({ queryKey: ['inbound'] })
      client.invalidateQueries({ queryKey: ['stow'] })
      client.invalidateQueries({ queryKey: ['problem-solve'] })
    },
  })
}

const STOW = 'stow-service'

export function useStowingSummary() {
  return useQuery({
    queryKey: ['stow', 'stowing', 'summary'],
    queryFn: () => getFromService<StowingSummary>(STOW, 'stowing/summary'),
  })
}

/** Waiting/stowing oldest first; done most recently finished first. */
export function useStowTotes(status: ToteStatus, limit = 50) {
  return useQuery({
    queryKey: ['stow', 'totes', status, limit],
    queryFn: () => getFromService<StowTote[]>(STOW, 'stow-totes', { status, limit }),
  })
}

/** Claim the tote that has waited longest, or resume the stower's current one. Null when nothing is waiting. */
export function useClaimStowTote() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (request: { stower_id: string }) => postToService<StowTote | null>(STOW, 'stow-totes/claim', request),
    onSettled: () => client.invalidateQueries({ queryKey: ['stow'] }),
  })
}

/** Record a put-away the stower scanned (bin, then item). Returns the tote with its next suggestion. */
export function useStowItem() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({ tripId, ...body }: { tripId: string; stower_id: string; bin_id: string; sku: string }) =>
      postToService<StowTote>(STOW, `stow-totes/${encodeURIComponent(tripId)}/stow`, body),
    onSettled: () => {
      client.invalidateQueries({ queryKey: ['stow'] })
      client.invalidateQueries({ queryKey: ['inventory'] })
      client.invalidateQueries({ queryKey: ['problem-solve'] })
    },
  })
}

export function useProducts(q: MaybeRefOrGetter<string>, limit = 50) {
  return useQuery({
    queryKey: computed(() => ['catalog', 'products', toValue(q), limit]),
    queryFn: () => getFromService<ProductPage>('catalog-service', 'products', { q: toValue(q), limit }),
    placeholderData: keepPreviousData,
  })
}

/** SKU → product name, for labelling other services' data. Product details rarely change. */
export function useProductNames() {
  const query = useQuery({
    queryKey: ['catalog', 'names'],
    queryFn: () => getFromService<ProductPage>('catalog-service', 'products', { limit: 500 }),
    refetchInterval: 60_000,
    staleTime: 60_000,
  })
  const names = computed(() => {
    const map = new Map<string, string>()
    for (const p of query.data.value?.items ?? []) map.set(p.sku, p.name)
    return map
  })
  return { names, query }
}

const PROBLEM_SOLVE = 'problem-solve-service'

export function useProblemSummary() {
  return useQuery({
    queryKey: ['problem-solve', 'summary'],
    queryFn: () => getFromService<ProblemSummary>(PROBLEM_SOLVE, 'cases/summary'),
  })
}

/** Open cases come oldest first; resolved ones most recently resolved first. */
export function useProblemCases(status: 'open' | 'resolved', limit = 50) {
  return useQuery({
    queryKey: ['problem-solve', 'cases', status, limit],
    queryFn: () => getFromService<ProblemCase[]>(PROBLEM_SOLVE, 'cases', { status, limit }),
  })
}

/** Open cases for one SKU, oldest first: what a scan station shows after a scan. */
export function useOpenCasesForSku(sku: MaybeRefOrGetter<string | null>) {
  return useQuery({
    queryKey: computed(() => ['problem-solve', 'cases', 'sku', toValue(sku)]),
    queryFn: () =>
      getFromService<ProblemCase[]>(PROBLEM_SOLVE, 'cases', { status: 'open', sku: toValue(sku) ?? undefined, limit: 50 }),
    enabled: computed(() => toValue(sku) != null),
  })
}

/** One product by exact SKU (null if the catalog doesn't know it). */
export function useProduct(sku: MaybeRefOrGetter<string | null>) {
  return useQuery({
    queryKey: computed(() => ['catalog', 'product', toValue(sku)]),
    queryFn: async () => {
      const page = await getFromService<ProductPage>('catalog-service', 'products', { q: toValue(sku) ?? undefined, limit: 20 })
      return page.items.find((p) => p.sku === toValue(sku)) ?? null
    },
    enabled: computed(() => toValue(sku) != null),
    staleTime: 60_000,
    refetchInterval: false,
  })
}

export function useResolveCase() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({ problemId, request }: { problemId: string; request: ResolveRequest }) =>
      postToService<ProblemCase>(
        PROBLEM_SOLVE,
        `cases/${encodeURIComponent(problemId)}/resolve`,
        request,
      ),
    // Refresh cases and summary whether it worked or someone else got there first (409).
    onSettled: () => client.invalidateQueries({ queryKey: ['problem-solve'] }),
  })
}

const ORDERS = 'order-service'

export function useOrderSummary() {
  return useQuery({
    queryKey: ['orders', 'summary'],
    queryFn: () => getFromService<OrderSummary>(ORDERS, 'orders/summary'),
  })
}

/** Newest first. `status` undefined means every status. */
export function useOrders(status: MaybeRefOrGetter<OrderStatus | undefined>, limit = 50) {
  return useQuery({
    queryKey: computed(() => ['orders', 'list', toValue(status) ?? 'all', limit]),
    queryFn: () => getFromService<Order[]>(ORDERS, 'orders', { status: toValue(status), limit }),
    placeholderData: keepPreviousData,
  })
}

/** Orders inventory couldn't fully allocate, oldest first. */
export function useBackorders(limit = 10) {
  return useQuery({
    queryKey: ['inventory', 'backorders', limit],
    queryFn: () => getFromService<Backorder[]>('inventory-service', 'backorders', { limit }),
  })
}

/** Short-picked units waiting for stock to re-reserve them, oldest first. */
export function useWaitingReplacements(limit = 50) {
  return useQuery({
    queryKey: ['inventory', 'replacements', limit],
    queryFn: () => getFromService<WaitingReplacement[]>('inventory-service', 'replacements', { limit }),
  })
}

const PICKING = 'pick-service'

export function usePickingSummary() {
  return useQuery({
    queryKey: ['picking', 'summary'],
    queryFn: () => getFromService<PickingSummary>(PICKING, 'picking/summary'),
  })
}

/** Active lists oldest first; completed lists most recently completed first (no tasks). */
export function usePickLists(status: PickListStatus, limit = 50) {
  return useQuery({
    queryKey: ['picking', 'lists', status, limit],
    queryFn: () => getFromService<PickList[]>(PICKING, 'pick-lists', { status, limit }),
  })
}

export function useRecentPicks(limit = 20) {
  return useQuery({
    queryKey: ['picking', 'recent', limit],
    queryFn: () => getFromService<RecentPick[]>(PICKING, 'picks/recent', { limit }),
  })
}

/** One pick list with its tasks in walk order. */
export function usePickList(id: MaybeRefOrGetter<string | null>) {
  return useQuery({
    queryKey: computed(() => ['picking', 'list', toValue(id)]),
    queryFn: () => getFromService<PickList>(PICKING, `pick-lists/${encodeURIComponent(toValue(id) ?? '')}`),
    enabled: computed(() => toValue(id) != null),
  })
}

/** Claim a new pick list, or resume the picker's active one. Resolves to null when nothing is waiting. */
export function useClaimPickList() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (request: { picker_id: string; max_orders?: number }) =>
      postToService<PickList | null>(PICKING, 'pick-lists', request),
    onSettled: () => client.invalidateQueries({ queryKey: ['picking'] }),
  })
}

/** Confirm a pick. A quantity below the task's is a short pick (0 = bin empty). */
export function useConfirmPick() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({ pickListId, taskId, quantity }: { pickListId: string; taskId: string; quantity: number }) =>
      postToService<PickResult>(PICKING, `pick-lists/${encodeURIComponent(pickListId)}/picks`, {
        task_id: taskId,
        quantity,
      }),
    onSettled: () => {
      client.invalidateQueries({ queryKey: ['picking'] })
      client.invalidateQueries({ queryKey: ['orders'] })
      client.invalidateQueries({ queryKey: ['icqa'] })
      client.invalidateQueries({ queryKey: ['inventory'] })
    },
  })
}

const ICQA = 'icqa-service'

export function useIcqaSummary() {
  return useQuery({
    queryKey: ['icqa', 'summary'],
    queryFn: () => getFromService<IcqaSummary>(ICQA, 'icqa/summary'),
  })
}

/** Open/assigned oldest first; completed most recently counted first. No status = open and assigned. */
export function useCounts(status?: CountStatus, limit = 50) {
  return useQuery({
    queryKey: ['icqa', 'counts', status ?? 'outstanding', limit],
    queryFn: () => getFromService<CountTask[]>(ICQA, 'counts', { status, limit }),
  })
}

/** One count. Pass a faster `refetchInterval` while waiting for inventory to apply it. */
export function useCount(id: MaybeRefOrGetter<string | null>, refetchInterval?: MaybeRefOrGetter<number | false>) {
  return useQuery({
    queryKey: computed(() => ['icqa', 'count', toValue(id)]),
    queryFn: () => getFromService<CountTask>(ICQA, `counts/${encodeURIComponent(toValue(id) ?? '')}`),
    enabled: computed(() => toValue(id) != null),
    refetchInterval: () => toValue(refetchInterval) ?? 3000,
  })
}

/** Claim the oldest open count, or resume the counter's assigned one. Resolves to null when nothing is open. */
export function useClaimCount() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (request: { counter_id: string }) => postToService<CountTask | null>(ICQA, 'counts/claim', request),
    onSettled: () => client.invalidateQueries({ queryKey: ['icqa'] }),
  })
}

export function useSubmitCount() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({ countId, counterId, counted }: { countId: string; counterId: string; counted: number }) =>
      postToService<CountTask>(ICQA, `counts/${encodeURIComponent(countId)}/submit`, {
        counter_id: counterId,
        counted,
      }),
    onSettled: () => {
      client.invalidateQueries({ queryKey: ['icqa'] })
      client.invalidateQueries({ queryKey: ['inventory'] })
    },
  })
}

const PACKING = 'pack-service'

export function usePackingSummary() {
  return useQuery({
    queryKey: ['packing', 'summary'],
    queryFn: () => getFromService<PackingSummary>(PACKING, 'packing/summary'),
  })
}

/** Waiting/packing oldest first; packed most recently packed first. No packages in the list. */
export function usePackJobs(status: PackJobStatus, limit = 50) {
  return useQuery({
    queryKey: ['packing', 'jobs', status, limit],
    queryFn: () => getFromService<PackJob[]>(PACKING, 'pack-jobs', { status, limit }),
  })
}

/** One order's pack job, with its recommended (or labelled) packages. */
export function usePackJob(orderId: MaybeRefOrGetter<string | null>) {
  return useQuery({
    queryKey: computed(() => ['packing', 'job', toValue(orderId)]),
    queryFn: () => getFromService<PackJob>(PACKING, `pack-jobs/${encodeURIComponent(toValue(orderId) ?? '')}`),
    enabled: computed(() => toValue(orderId) != null),
  })
}

export function useRecentPackages(limit = 20) {
  return useQuery({
    queryKey: ['packing', 'recent', limit],
    queryFn: () => getFromService<RecentPackage[]>(PACKING, 'packages/recent', { limit }),
  })
}

/** Claim the next order to pack, or resume the packer's current one. Resolves to null when nothing is waiting. */
export function useClaimPackJob() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (request: { packer_id: string }) => postToService<PackJob | null>(PACKING, 'pack-jobs/claim', request),
    onSettled: () => client.invalidateQueries({ queryKey: ['packing'] }),
  })
}

/** Mark an order packed: prints a label per package. */
export function usePackOrder() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: ({ orderId, packerId }: { orderId: string; packerId: string }) =>
      postToService<PackJob>(PACKING, `pack-jobs/${encodeURIComponent(orderId)}/pack`, { packer_id: packerId }),
    onSettled: () => {
      client.invalidateQueries({ queryKey: ['packing'] })
      client.invalidateQueries({ queryKey: ['shipping'] })
      client.invalidateQueries({ queryKey: ['orders'] })
    },
  })
}

const SHIPPING = 'ship-service'

export function useShippingSummary() {
  return useQuery({
    queryKey: ['shipping', 'summary'],
    queryFn: () => getFromService<ShippingSummary>(SHIPPING, 'shipping/summary'),
  })
}

/** One per carrier, in door order, with the trailer currently loading. */
export function useDoors() {
  return useQuery({
    queryKey: ['shipping', 'doors'],
    queryFn: () => getFromService<Door[]>(SHIPPING, 'doors'),
  })
}

/** Loading oldest first; departed most recently departed first. */
export function useTrailers(status: TrailerStatus, limit = 50) {
  return useQuery({
    queryKey: ['shipping', 'trailers', status, limit],
    queryFn: () => getFromService<Trailer[]>(SHIPPING, 'trailers', { status, limit }),
  })
}

/** One trailer with the packages on it. */
export function useTrailer(id: MaybeRefOrGetter<string | null>) {
  return useQuery({
    queryKey: computed(() => ['shipping', 'trailer', toValue(id)]),
    queryFn: () => getFromService<TrailerDetail>(SHIPPING, `trailers/${encodeURIComponent(toValue(id) ?? '')}`),
    enabled: computed(() => toValue(id) != null),
  })
}

/** Send a trailer now, however full it is. */
export function useDepartTrailer() {
  const client = useQueryClient()
  return useMutation({
    mutationFn: (trailerId: string) =>
      postToService<Trailer>(SHIPPING, `trailers/${encodeURIComponent(trailerId)}/depart`, {}),
    onSettled: () => {
      client.invalidateQueries({ queryKey: ['shipping'] })
      client.invalidateQueries({ queryKey: ['orders'] })
    },
  })
}

const DELIVERY = 'delivery-service'

export function useDepotSummary() {
  return useQuery({
    queryKey: ['delivery', 'summary'],
    queryFn: () => getFromService<DepotSummary>(DELIVERY, 'depot/summary'),
  })
}

/** The 8 vans with their areas, parcels waiting and active (or latest) route. */
export function useVans() {
  return useQuery({
    queryKey: ['delivery', 'vans'],
    queryFn: () => getFromService<VanFleet>(DELIVERY, 'vans'),
  })
}

/** Newest first. */
export function useRoutes(status?: RouteStatus, limit = 20) {
  return useQuery({
    queryKey: ['delivery', 'routes', status ?? 'all', limit],
    queryFn: () => getFromService<RouteRow[]>(DELIVERY, 'routes', { status, limit }),
  })
}

export function useDeliveryRoute(id: MaybeRefOrGetter<string | null>) {
  return useQuery({
    queryKey: computed(() => ['delivery', 'route', toValue(id)]),
    queryFn: () => getFromService<RouteRow>(DELIVERY, `routes/${encodeURIComponent(toValue(id) ?? '')}`),
    enabled: computed(() => toValue(id) != null),
  })
}

export function useLinehaul(status: LinehaulStatus, limit = 20) {
  return useQuery({
    queryKey: ['delivery', 'linehaul', status, limit],
    queryFn: () => getFromService<Linehaul[]>(DELIVERY, 'linehaul', { status, limit }),
  })
}

/** Parcels by status, or (held) the ones at the hub that didn't make a route. */
export function useParcels(filter: { status?: ParcelStatus; held?: boolean }, limit = 50) {
  return useQuery({
    queryKey: ['delivery', 'parcels', filter.status ?? 'all', filter.held ?? false, limit],
    queryFn: () =>
      getFromService<Parcel[]>(DELIVERY, 'parcels', {
        status: filter.status,
        held: filter.held ? 'true' : undefined,
        limit,
      }),
  })
}

/** Where's my delivery? By tracking number, order id or package id. 404 → null (nothing found). */
export function useTracking(q: MaybeRefOrGetter<string>) {
  return useQuery({
    queryKey: computed(() => ['delivery', 'tracking', toValue(q)]),
    queryFn: async () => {
      try {
        return await getFromService<Tracking>(DELIVERY, `tracking/${encodeURIComponent(toValue(q))}`)
      } catch (error) {
        if (error instanceof ApiError && error.status === 404) return null
        throw error
      }
    },
    enabled: computed(() => toValue(q) !== ''),
  })
}

function useDeliveryMutation<V, R>(fn: (vars: V) => Promise<R>) {
  const client = useQueryClient()
  return useMutation({
    mutationFn: fn,
    onSettled: () => client.invalidateQueries({ queryKey: ['delivery'] }),
  })
}

/** Mark a linehaul trailer arrived at the hub. */
export function useArriveLinehaul() {
  return useDeliveryMutation((trailerId: string) =>
    postToService<Linehaul>(DELIVERY, `linehaul/${encodeURIComponent(trailerId)}/arrive`, {}),
  )
}

/** Plan a route for every idle van from the parcels at the hub. */
export function usePlanRoutes() {
  return useDeliveryMutation(() => postToService<PlanResult>(DELIVERY, 'routes/plan', {}))
}

export function useStartRoute() {
  return useDeliveryMutation(({ routeId, crew }: { routeId: string; crew: string }) =>
    postToService<RouteRow>(DELIVERY, `routes/${encodeURIComponent(routeId)}/start`, { crew }),
  )
}

/** Report the next pending stop delivered or failed. */
export function useCompleteStop() {
  return useDeliveryMutation(({ routeId, seq, ...body }: { routeId: string; seq: number } & CompleteStop) =>
    postToService<RouteRow>(DELIVERY, `routes/${encodeURIComponent(routeId)}/stops/${seq}/complete`, body),
  )
}
