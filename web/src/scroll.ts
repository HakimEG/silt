import { createContext, type RefObject, useEffect, useState } from 'react'

/** The element the main panel scrolls in, for lists that render only what's in view. */
export const MainScroll = createContext<RefObject<HTMLElement | null>>({ current: null })

/**
 * Measures a sticky bar and writes its height to `--sticky-top` on its parent, so sticky headers
 * below it (such as diff file headers) pin right beneath it even when the bar wraps onto multiple rows.
 */
export function useStickyTop() {
  const [bar, setBar] = useState<HTMLElement | null>(null)
  useEffect(() => {
    const host = bar?.parentElement
    if (!bar || !host) return
    let last = -1
    const sync = () => {
      const height = bar.getBoundingClientRect().height
      if (height > 0 && height !== last) {
        last = height
        host.style.setProperty('--sticky-top', `${height}px`)
      }
    }
    sync()
    if (typeof ResizeObserver === 'undefined') return () => host.style.removeProperty('--sticky-top')
    const observer = new ResizeObserver(sync)
    observer.observe(bar)
    return () => {
      observer.disconnect()
      host.style.removeProperty('--sticky-top')
    }
  }, [bar])
  return setBar
}
