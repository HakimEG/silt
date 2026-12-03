// Draws snowpile.ts's snow on a canvas: falling while the thread is left
// alone, resting on the composer once it's piled up, and wiped off when the
// person comes back. Seasonal.tsx's `ThreadSnow` drives it.

import {
  CELL,
  type Flake,
  type Pile,
  type Spray,
  WIPE_MS,
  catchUp,
  empty,
  fall,
  flake,
  fly,
  fullness,
  groundsOf,
  heaps,
  outline,
  perFlake,
  pile,
  random,
  regrounded,
  shed,
  sweep,
  wiped,
} from './snowpile'

/** Where the canvas is, and the composer's top edge in it, which snow rests on; elsewhere it rests on the canvas's bottom. */
export interface Layout {
  width: number
  height: number
  shelf?: { left: number; right: number; top: number }
}

export interface Colours {
  snow: string
  /** The pile's top edge and a flake's shadow, on a light ground; transparent on a dark one. */
  edge: string
  blade: string
}

export interface SnowCanvas {
  /** Whether snow falls: on once the thread is left alone, off when the person comes back, which wipes it. */
  snowing(on: boolean): void
  layout(layout: Layout): void
  /** Less motion: the pile builds without falling flakes, and goes without a wipe. */
  reduce(reduced: boolean): void
  dispose(): void
}

type Phase = 'clear' | 'snowing' | 'settled' | 'wiping'

/** Fewer flakes than the empty New thread screen's, as there's a conversation behind them. */
const DENSITY = 22_000
/** How often a pile builds while motion is reduced. */
const STILL_MS = 4000

export function snowCanvas(canvas: HTMLCanvasElement, colours: () => Colours, reduced = false): SnowCanvas {
  const context = canvas.getContext('2d')
  const next = random(7)
  let size: Layout = { width: 0, height: 0 }
  let snow: Pile = pile(groundsOf(0, 0))
  let flakes: Flake[] = []
  let spray: Spray[] = []
  let phase: Phase = 'clear'
  let wipeStart = 0
  let blade = 0
  let ridge = 0
  let frame = 0
  let still: ReturnType<typeof setInterval> | undefined
  let last = 0
  let hiddenAt = 0
  let tone: Colours = colours()

  const count = () => Math.round((size.width * size.height) / DENSITY)

  const paint = () => {
    if (!context) return
    const ratio = window.devicePixelRatio || 1
    context.setTransform(ratio, 0, 0, ratio, 0, 0)
    context.clearRect(0, 0, size.width, size.height)
    const wipeT = phase === 'wiping' ? Math.min(1, (performance.now() - wipeStart) / WIPE_MS) : 0
    context.fillStyle = tone.snow
    context.shadowColor = tone.edge
    context.shadowBlur = tone.edge === 'transparent' ? 0 : 2
    for (const each of flakes) {
      if (phase === 'wiping' && each.x < blade) continue
      context.globalAlpha = each.alpha * (1 - wipeT)
      context.beginPath()
      context.arc(each.x, each.y, each.r, 0, Math.PI * 2)
      context.fill()
    }
    for (const bit of spray) {
      context.globalAlpha = Math.max(0, bit.life)
      context.beginPath()
      context.arc(bit.x, bit.y, bit.r, 0, Math.PI * 2)
      context.fill()
    }
    context.globalAlpha = 1
    context.shadowBlur = 0
    for (const [first, last] of heaps(snow)) {
      const points = outline(snow, first, last)
      if (points.every(([, y], at) => (snow.grounds[first + at] ?? 0) - y < 0.4)) continue
      const ground = snow.grounds[first] ?? 0
      context.beginPath()
      context.moveTo(first * CELL, ground)
      for (const [x, y] of points) context.lineTo(x, y)
      context.lineTo((last + 1) * CELL, ground)
      context.closePath()
      context.fillStyle = tone.snow
      context.fill()
      context.beginPath()
      points.forEach(([x, y], at) => (at === 0 ? context.moveTo(x, y) : context.lineTo(x, y)))
      context.strokeStyle = tone.edge
      context.lineWidth = 0.8
      context.stroke()
    }
    if (phase === 'wiping' && blade < size.width + 8) {
      if (ridge > 0.5) {
        const at = Math.min(snow.grounds.length - 1, Math.max(0, Math.floor(blade / CELL)))
        const ground = snow.grounds[at] ?? size.height
        // A drift banked against the blade, falling away ahead of it.
        context.beginPath()
        context.moveTo(blade, ground)
        context.lineTo(blade, ground - ridge)
        context.quadraticCurveTo(blade + ridge * 0.9, ground - ridge, blade + ridge * 2.2, ground)
        context.closePath()
        context.fillStyle = tone.snow
        context.fill()
        context.strokeStyle = tone.edge
        context.stroke()
      }
      // The blade.
      context.globalAlpha = 0.55
      context.fillStyle = tone.blade
      context.beginPath()
      context.roundRect(blade - 1.5, 2, 3, size.height - 4, 1.5)
      context.fill()
      context.globalAlpha = 1
    }
  }

  const loop = (now: number) => {
    const seconds = Math.min(0.05, (now - (last || now)) / 1000)
    last = now
    if (phase === 'snowing') {
      const more = fullness(snow) < 0.92
      fall(flakes, snow, seconds, perFlake(snow, size.height, count()), more, next, size.width)
      if (!more && flakes.length === 0) phase = 'settled'
    } else if (phase === 'wiping') {
      const ms = now - wipeStart
      const to = wiped(ms) * (size.width + 12)
      ridge = sweep(snow, blade, to, ridge, spray, next)
      blade = to
      fall(flakes, snow, seconds, 0, false, next, size.width)
      flakes = flakes.filter((each) => each.x >= blade)
      if (ms >= WIPE_MS && ridge > 0) ridge = shed(ridge, size.width, size.height, spray, next)
      fly(spray, seconds)
      if (ms >= WIPE_MS && spray.length === 0) {
        phase = 'clear'
        flakes = []
        snow = pile(snow.grounds)
      }
    }
    paint()
    frame = phase === 'snowing' || phase === 'wiping' ? requestAnimationFrame(loop) : 0
  }

  const run = () => {
    cancelAnimationFrame(frame)
    clearInterval(still)
    frame = 0
    still = undefined
    last = 0
    tone = colours()
    if (document.hidden) {
      hiddenAt ||= performance.now()
      return
    }
    if (hiddenAt && phase === 'snowing') catchUp(snow, performance.now() - hiddenAt, next)
    hiddenAt = 0
    if (reduced && phase === 'snowing') {
      paint()
      still = setInterval(() => {
        catchUp(snow, STILL_MS, next)
        if (fullness(snow) >= 0.9) {
          phase = 'settled'
          clearInterval(still)
        }
        paint()
      }, STILL_MS)
      return
    }
    if (phase === 'snowing' || phase === 'wiping') frame = requestAnimationFrame(loop)
    else paint()
  }

  const onVisibility = () => run()
  document.addEventListener('visibilitychange', onVisibility)

  return {
    snowing(on) {
      if (on) {
        if (phase === 'snowing' || phase === 'settled') return
        phase = 'snowing'
        spray = []
        ridge = 0
        flakes = reduced
          ? []
          : Array.from({ length: count() }, () => {
              const each = flake(size.width, size.height, next)
              // Staggered above the top, so the snow starts gently rather than all at once.
              each.y = -next() * size.height
              return each
            })
      } else {
        if (phase === 'clear' || phase === 'wiping') return
        if (reduced || (empty(snow) && flakes.length === 0)) {
          phase = 'clear'
          flakes = []
          snow = pile(snow.grounds)
        } else {
          phase = 'wiping'
          wipeStart = performance.now()
          blade = 0
          ridge = 0
        }
      }
      run()
    },
    layout(layout) {
      if (!context) return
      const ratio = window.devicePixelRatio || 1
      const changed = layout.width !== size.width || layout.height !== size.height
      size = layout
      if (changed) {
        canvas.width = Math.round(layout.width * ratio)
        canvas.height = Math.round(layout.height * ratio)
      }
      snow = regrounded(snow, groundsOf(layout.width, layout.height, layout.shelf))
      tone = colours()
      if (!frame) paint()
    },
    reduce(less) {
      reduced = less
      if (less) flakes = []
      run()
    },
    dispose() {
      cancelAnimationFrame(frame)
      clearInterval(still)
      document.removeEventListener('visibilitychange', onVisibility)
    },
  }
}
