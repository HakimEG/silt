// Snow that falls on a thread left alone and piles up on the composer, then
// is wiped off when the person comes back. The pile and the flakes, with no
// DOM: the canvas that draws them is Seasonal.tsx's `SnowPile`.

/** How long without input, or with the window hidden, before snow starts falling. */
export const IDLE_MS = 3 * 60_000
/** How long the pile takes to reach its full depth; it stops snowing then. */
export const FILL_MS = 12 * 60_000
/** The deepest the pile gets, in CSS pixels, so the last lines above the composer stay mostly readable. */
export const MAX_DEPTH = 52
/** How long the wipe takes. */
export const WIPE_MS = 900
/** How wide a column of the pile is, in CSS pixels. */
export const CELL = 3
/** The steepest the pile's surface gets between two columns, as rise over a column's width. */
const SLOPE = 0.8

/** Where snow rests at each column, measured down from the canvas's top. */
export type Grounds = Float32Array

export interface Pile {
  /** The y each column's snow rests on, from the canvas's top. */
  grounds: Grounds
  /** How deep each column's snow is. */
  depths: Float32Array
  /** How deep each column's snow gets: rolling drifts, rounded off at each heap's ends. */
  caps: Float32Array
}

/** How many columns a heap's ends take to round off. */
const ROUNDING = 10

export function pile(grounds: Grounds): Pile {
  const caps = new Float32Array(grounds.length)
  for (const [first, last] of runs(grounds)) {
    for (let at = first; at <= last; at++) {
      const x = at * CELL
      const roll = 0.6 * Math.sin(x / 41 + first) + 0.4 * Math.sin(x / 17 + 2.3)
      const end = Math.min(at - first, last - at) + 0.5
      const round = end >= ROUNDING ? 1 : 1 - (1 - end / ROUNDING) ** 2
      caps[at] = MAX_DEPTH * (0.8 + 0.2 * roll) * round
    }
  }
  return { grounds, depths: new Float32Array(grounds.length), caps }
}

/** The same pile on new grounds, as when the window resizes: each new column takes the depth at its share of the old. */
export function regrounded(old: Pile, grounds: Grounds): Pile {
  const next = pile(grounds)
  const from = old.depths.length
  if (from === 0) return next
  for (let at = 0; at < grounds.length; at++) {
    next.depths[at] = old.depths[Math.min(from - 1, Math.floor((at / grounds.length) * from))] ?? 0
  }
  return next
}

/** Grounds for a canvas `width` wide whose snow rests on `floor`, and on `shelf` from `left` to `right` (the composer's top). */
export function groundsOf(width: number, floor: number, shelf?: { left: number; right: number; top: number }): Grounds {
  const grounds = new Float32Array(Math.max(1, Math.ceil(width / CELL)))
  for (let at = 0; at < grounds.length; at++) {
    const x = (at + 0.5) * CELL
    grounds[at] = shelf && x >= shelf.left && x <= shelf.right ? shelf.top : floor
  }
  return grounds
}

function settle(snow: Pile, at: number) {
  const { depths, grounds } = snow
  const step = SLOPE * CELL
  // Snow slides to the lower neighbour on the same ground; a shelf's edge is a wall it doesn't slide over.
  for (let spread = 0; spread < 8; spread++) {
    let moved = false
    for (const side of [at - 1, at + 1]) {
      if (side < 0 || side >= depths.length || grounds[side] !== grounds[at]) continue
      const over = (depths[at] ?? 0) - (depths[side] ?? 0) - step
      if (over <= 0) continue
      const move = Math.min(over / 2, (snow.caps[side] ?? 0) - (depths[side] ?? 0))
      if (move <= 0) continue
      depths[at] = (depths[at] ?? 0) - move
      depths[side] = (depths[side] ?? 0) + move
      moved = true
    }
    if (!moved) return
  }
}

/** How many columns either side a landing flake's snow spreads over, so the pile builds smooth. */
const SPREAD = 4

/** Snow `amount` deep lands at `x`, spread over the columns around it on the same ground. */
export function land(snow: Pile, x: number, amount: number) {
  const at = Math.floor(x / CELL)
  if (at < 0 || at >= snow.depths.length) return
  const share = amount / (SPREAD + 1)
  let over = 0
  for (let side = -SPREAD; side <= SPREAD; side++) {
    const near = at + side
    if (near < 0 || near >= snow.depths.length || snow.grounds[near] !== snow.grounds[at]) continue
    over += add(snow, near, (share * (SPREAD + 1 - Math.abs(side))) / (SPREAD + 1))
  }
  // What a full column can't hold drifts outward to the nearest that can; past them all it melts away.
  for (let reach = SPREAD + 1; over > 0.01 && reach < 80; reach++) {
    for (const near of [at - reach, at + reach]) {
      if (near >= 0 && near < snow.depths.length && snow.grounds[near] === snow.grounds[at]) over = add(snow, near, over)
    }
  }
  settle(snow, at)
}

/** Adds `amount` to a column up to its cap, and returns what didn't fit. */
function add(snow: Pile, at: number, amount: number): number {
  const depth = snow.depths[at] ?? 0
  const room = Math.max(0, (snow.caps[at] ?? 0) - depth)
  snow.depths[at] = depth + Math.min(room, amount)
  return Math.max(0, amount - room)
}

/** The surface's y at `x`: where a flake falling there lands. */
export function surface(snow: Pile, x: number): number {
  const at = Math.min(snow.depths.length - 1, Math.max(0, Math.floor(x / CELL)))
  return (snow.grounds[at] ?? 0) - (snow.depths[at] ?? 0)
}

/** How full the pile is, from 0 to 1. */
export function fullness(snow: Pile): number {
  let depth = 0
  let room = 0
  for (let at = 0; at < snow.depths.length; at++) {
    depth += snow.depths[at] ?? 0
    room += snow.caps[at] ?? 0
  }
  return room === 0 ? 1 : depth / room
}

export function empty(snow: Pile): boolean {
  return snow.depths.every((depth) => depth < 0.25)
}

/** The same random numbers for the same `seed`. */
export function random(seed: number): () => number {
  let state = seed % 233280
  return () => (state = (state * 9301 + 49297) % 233280) / 233280
}

/** How deep a landing flake piles, so a pile of any width fills in `FILL_MS` with `count` flakes falling `height`. */
export function perFlake(snow: Pile, height: number, count: number): number {
  if (count === 0 || height <= 0) return 0
  let room = 0
  for (const cap of snow.caps) room += cap
  const landings = (count * (FALL_MIN + FALL_MAX)) / 2 / height
  return (room * 0.95) / ((FILL_MS / 1000) * landings)
}

/** Snow that fell while nothing was drawn, as while the window was hidden: `ms` of it, spread over the pile. */
export function catchUp(snow: Pile, ms: number, next: () => number) {
  const share = Math.min(ms, FILL_MS) / FILL_MS
  for (let at = 0; at < snow.depths.length; at++) {
    const cap = snow.caps[at] ?? 0
    snow.depths[at] = Math.min(cap, (snow.depths[at] ?? 0) + cap * share * (0.9 + next() * 0.2))
  }
}

const FALL_MIN = 22
const FALL_MAX = 48

export interface Flake {
  x: number
  y: number
  r: number
  alpha: number
  fall: number
  sway: number
}

/** A new flake somewhere above the canvas's top, or anywhere in it with `anywhere`. */
export function flake(width: number, height: number, next: () => number, anywhere = false): Flake {
  return {
    x: next() * width,
    y: anywhere ? next() * height : -4 - next() * 20,
    r: 1 + next() * 2.2,
    alpha: 0.5 + next() * 0.45,
    fall: FALL_MIN + next() * (FALL_MAX - FALL_MIN),
    sway: next() * 6.28,
  }
}

/** Moves the flakes `seconds` on. A flake that reaches the pile lands on it; `more` says whether a new one starts at the top. */
export function fall(
  flakes: Flake[],
  snow: Pile,
  seconds: number,
  amount: number,
  more: boolean,
  next: () => number,
  width: number,
) {
  for (let at = flakes.length - 1; at >= 0; at--) {
    const each = flakes[at]
    if (!each) continue
    each.y += each.fall * seconds
    each.sway += seconds * 0.8
    each.x += Math.sin(each.sway) * 7 * seconds
    if (each.y + each.r < surface(snow, each.x)) continue
    land(snow, each.x, amount * (each.r / 2.1))
    if (more) flakes[at] = flake(width, 0, next)
    else flakes.splice(at, 1)
  }
}

export interface Spray {
  x: number
  y: number
  vx: number
  vy: number
  r: number
  life: number
}

/** How far the wipe has gone, from 0 to 1, `ms` after it began: slow to start, quick across, slowing at the end. */
export function wiped(ms: number): number {
  const t = Math.min(1, Math.max(0, ms / WIPE_MS))
  return t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2
}

/**
 * The blade sweeps from the left edge to `to`: the snow it passes is pushed
 * ahead of it, a ridge against the blade, and flung off as spray where the
 * pile ends. Returns the ridge's depth.
 */
export function sweep(snow: Pile, from: number, to: number, ridge: number, spray: Spray[], next: () => number): number {
  const first = Math.max(0, Math.floor(from / CELL))
  const last = Math.min(snow.depths.length - 1, Math.floor(to / CELL))
  let carried = ridge
  for (let at = first; at <= last; at++) {
    const depth = snow.depths[at] ?? 0
    const ground = snow.grounds[at] ?? 0
    const before = snow.grounds[at - 1]
    // Off a shelf's edge, what the blade pushes falls away.
    if (before !== undefined && before !== ground) {
      carried = shed(carried, at * CELL, before, spray, next)
    }
    carried += depth * 0.05
    snow.depths[at] = 0
    const x = (at + 1) * CELL
    const top = ground - depth
    if (next() < 0.45 && depth > 1) {
      spray.push({
        x,
        y: top + next() * depth,
        vx: 90 + next() * 260,
        vy: -60 - next() * 140,
        r: 0.8 + next() * 1.8,
        life: 1,
      })
    }
  }
  return Math.min(carried, MAX_DEPTH * 0.4)
}

/** The ridge falls away at `x` as spray, as at the end of the sweep. */
export function shed(ridge: number, x: number, ground: number, spray: Spray[], next: () => number): number {
  const pieces = Math.round(ridge * 3)
  for (let count = 0; count < pieces; count++) {
    spray.push({
      x: x + next() * 6,
      y: ground - next() * ridge,
      vx: 40 + next() * 160,
      vy: -40 - next() * 120,
      r: 1 + next() * 2,
      life: 1,
    })
  }
  return 0
}

/** Spray flies on `seconds`, falling and fading. */
export function fly(spray: Spray[], seconds: number) {
  for (let at = spray.length - 1; at >= 0; at--) {
    const bit = spray[at]
    if (!bit) continue
    bit.vy += 520 * seconds
    bit.x += bit.vx * seconds
    bit.y += bit.vy * seconds
    bit.life -= seconds * 1.6
    if (bit.life <= 0) spray.splice(at, 1)
  }
}

/** The pile's top edge from `first` to `last` column, as a smooth path of points through each column's middle. */
export function outline(snow: Pile, first: number, last: number): [number, number][] {
  const points: [number, number][] = []
  for (let at = first; at <= last; at++) {
    let sum = 0
    let weights = 0
    for (let side = -4; side <= 4; side++) {
      const near = at + side
      if (near < first || near > last) continue
      const weight = 5 - Math.abs(side)
      sum += (snow.depths[near] ?? 0) * weight
      weights += weight
    }
    points.push([(at + 0.5) * CELL, (snow.grounds[at] ?? 0) - sum / weights])
  }
  return points
}

/** The runs of columns that share a ground, as `[first, last]`: each is drawn as its own heap. */
export function heaps(snow: Pile): [number, number][] {
  return runs(snow.grounds)
}

function runs(grounds: Grounds): [number, number][] {
  const found: [number, number][] = []
  let start = 0
  for (let at = 1; at <= grounds.length; at++) {
    if (at < grounds.length && grounds[at] === grounds[start]) continue
    found.push([start, at - 1])
    start = at
  }
  return found
}
