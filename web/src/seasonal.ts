// The desktop app's seasonal touches (ADR 0133): which season it is, when
// they show, and whether anything in them may move.

import { useEffect, useState, useSyncExternalStore } from 'react'
import type { SeasonalSettings } from './api'
import { inDesktop } from './desktop'
import { useNow } from './now'
import { hosted } from './served'
import { useAppearance } from './theme'

export const DEFAULT_SEASONAL: SeasonalSettings = { show: 'auto', snow: true }

export type Season = 'christmas' | 'new-year'

/** Christmas from 1 to 30 December, New Year from 31 December to 6 January, by the local calendar. */
export function seasonOf(date: Date): Season | null {
  const month = date.getMonth()
  const day = date.getDate()
  if (month === 11) return day === 31 ? 'new-year' : 'christmas'
  if (month === 0 && day <= 6) return 'new-year'
  return null
}

export function inSeason(date: Date): boolean {
  return seasonOf(date) !== null
}

/** The year New Year's touches greet, and whether it has begun: on 31 December it's still to come. */
export function greetedYear(date: Date): { year: number; begun: boolean } {
  return date.getMonth() === 11 ? { year: date.getFullYear() + 1, begun: false } : { year: date.getFullYear(), begun: true }
}

/** Milliseconds from `now` to the next local midnight. */
export function untilMidnight(now: number): number {
  const next = new Date(now)
  next.setHours(24, 0, 0, 0)
  return next.getTime() - now
}

/** Whether the decorations show: only in the desktop app, and on Auto only in season. */
export function decorated(settings: SeasonalSettings, date: Date, desktop: boolean): boolean {
  if (!desktop) return false
  return settings.show === 'always' || (settings.show === 'auto' && inSeason(date))
}

/** Whether this page is the desktop app's, which alone offers the decorations. */
export function seasonalOffered(): boolean {
  return inDesktop() && !hosted()
}

/** Whether the decorations show now, which season's, and whether snow or confetti may fall. */
export function useSeasonal(): { on: boolean; snow: boolean; season: Season; now: number } {
  const { settings } = useAppearance()
  const now = useNow(60_000)
  const seasonal = settings.seasonal ?? DEFAULT_SEASONAL
  const date = new Date(now)
  const on = decorated(seasonal, date, seasonalOffered())
  return { on, snow: on && seasonal.snow, season: seasonOf(date) ?? 'christmas', now }
}

function motionReduced(): boolean {
  const set = document.documentElement.dataset.motion
  if (set === 'reduced') return true
  if (set === 'full') return false
  return typeof matchMedia === 'function' && matchMedia('(prefers-reduced-motion: reduce)').matches
}

function hearMotion(changed: () => void) {
  const root = new MutationObserver(changed)
  root.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['data-motion'],
  })
  const query = typeof matchMedia === 'function' ? matchMedia('(prefers-reduced-motion: reduce)') : null
  query?.addEventListener('change', changed)
  return () => {
    root.disconnect()
    query?.removeEventListener('change', changed)
  }
}

/** Less motion, as Settings › Text and layout or the system asks (ADR 0107). */
export function useMotionReduced(): boolean {
  return useSyncExternalStore(hearMotion, motionReduced)
}

const INPUT = ['pointermove', 'pointerdown', 'keydown', 'wheel', 'touchstart'] as const

/**
 * Whether the person has left Silt alone for `ms`: no pointer, keys or
 * scrolling, however long the window was hidden. Any input brings them back.
 */
export function useAway(ms: number): boolean {
  const [away, setAway] = useState(false)
  useEffect(() => {
    let last = Date.now()
    let gone = false
    let timer: ReturnType<typeof setTimeout> | undefined
    // The timer isn't set again on every input, as a moving pointer sends many: when it fires, it waits out what's left.
    const wait = (left: number) => {
      timer = setTimeout(() => {
        const since = Date.now() - last
        if (since < ms) return wait(ms - since)
        gone = true
        setAway(true)
      }, left)
    }
    const input = () => {
      last = Date.now()
      if (!gone) return
      gone = false
      setAway(false)
      wait(ms)
    }
    wait(ms)
    for (const kind of INPUT) window.addEventListener(kind, input, { capture: true, passive: true })
    return () => {
      clearTimeout(timer)
      for (const kind of INPUT) window.removeEventListener(kind, input, { capture: true })
    }
  }, [ms])
  return away
}
