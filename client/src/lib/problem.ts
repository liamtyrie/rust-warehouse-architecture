import type { ProblemReason, ProblemSource, Resolution } from '@/api/types'

export const reasons: ProblemReason[] = ['damaged', 'no_space', 'no_compatible_location', 'unknown_product']

export const reasonLabel: Record<ProblemReason, string> = {
  damaged: 'Damaged',
  no_space: 'No space',
  no_compatible_location: 'No compatible location',
  unknown_product: 'Not in the catalog',
}

export const reasonTone: Record<ProblemReason, string> = {
  damaged: 'bg-red-500/15 text-red-600 dark:text-red-400',
  no_space: 'bg-amber-500/15 text-amber-600 dark:text-amber-400',
  no_compatible_location: 'bg-violet-500/15 text-violet-600 dark:text-violet-400',
  unknown_product: 'bg-slate-500/15 text-slate-600 dark:text-slate-400',
}

/** Bar colour for the open-by-reason breakdown. */
export const reasonBar: Record<ProblemReason, string> = {
  damaged: 'bg-red-500',
  no_space: 'bg-amber-500',
  no_compatible_location: 'bg-violet-500',
  unknown_product: 'bg-slate-500',
}

export const sourceLabel: Record<ProblemSource, string> = {
  receive: 'Receive',
  stow: 'Stow',
}

export const resolutions: Resolution[] = ['restow', 'return_to_vendor', 'liquidate', 'donate', 'dispose']

export const resolutionLabel: Record<Resolution, string> = {
  restow: 'Restow',
  return_to_vendor: 'Return to vendor',
  liquidate: 'Liquidate',
  donate: 'Donate',
  dispose: 'Dispose',
}

export const resolutionHint: Record<Resolution, string> = {
  restow: 'Send the units back to stow.',
  return_to_vendor: 'Ship them back to the supplier.',
  liquidate: 'Sell off through a liquidation channel.',
  donate: 'Give to charity.',
  dispose: 'Write off and destroy.',
}

export const resolutionTone: Record<Resolution, string> = {
  restow: 'bg-emerald-500/15 text-emerald-600 dark:text-emerald-400',
  return_to_vendor: 'bg-sky-500/15 text-sky-600 dark:text-sky-400',
  liquidate: 'bg-amber-500/15 text-amber-600 dark:text-amber-400',
  donate: 'bg-violet-500/15 text-violet-600 dark:text-violet-400',
  dispose: 'bg-red-500/15 text-red-600 dark:text-red-400',
}
