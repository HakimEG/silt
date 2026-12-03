import { expect, test } from 'vitest'
import {
  CELL,
  FILL_MS,
  MAX_DEPTH,
  WIPE_MS,
  catchUp,
  empty,
  fall,
  flake,
  fullness,
  groundsOf,
  heaps,
  land,
  perFlake,
  pile,
  random,
  regrounded,
  surface,
  sweep,
  wiped,
} from './snowpile'

test('snow rests on the composer over it and on the bottom beside it', () => {
  const grounds = groundsOf(300, 200, { left: 60, right: 240, top: 120 })
  expect(grounds[0]).toBe(200)
  expect(grounds[Math.floor(150 / CELL)]).toBe(120)
  expect(grounds[grounds.length - 1]).toBe(200)
  expect(heaps(pile(grounds))).toHaveLength(3)
})

test('a pile never gets deeper than its cap', () => {
  const snow = pile(groundsOf(30, 100))
  for (let count = 0; count < 500; count++) land(snow, 15, 5)
  expect(Math.max(...snow.depths)).toBeLessThanOrEqual(MAX_DEPTH)
  expect(surface(snow, 15)).toBeGreaterThanOrEqual(100 - MAX_DEPTH)
})

test('snow slides off a peak onto its neighbours on the same ground, but not off the composer', () => {
  const snow = pile(groundsOf(60, 100, { left: 30, right: 60, top: 50 }))
  land(snow, 16, 30)
  const at = Math.floor(16 / CELL)
  expect(snow.depths[at]).toBeLessThan(30)
  expect(snow.depths[at - 1]).toBeGreaterThan(0)
  // Landing on the composer's edge, none of it reaches the floor beside it.
  const shelved = pile(groundsOf(60, 100, { left: 30, right: 60, top: 50 }))
  land(shelved, 31, 10)
  expect(shelved.depths.slice(0, Math.floor(30 / CELL)).every((depth) => depth === 0)).toBe(true)
  expect(shelved.depths[Math.floor(31 / CELL)]).toBeGreaterThan(0)
})

test('a pile fills in about the time it should, however wide', () => {
  for (const width of [400, 1600]) {
    const next = random(3)
    const snow = pile(groundsOf(width, 600))
    const flakes = Array.from({ length: 20 }, () => flake(width, 600, next, true))
    const amount = perFlake(snow, 600, flakes.length)
    for (let ms = 0; ms < FILL_MS; ms += 50) fall(flakes, snow, 0.05, amount, true, next, width)
    expect(fullness(snow)).toBeGreaterThan(0.75)
    expect(fullness(snow)).toBeLessThanOrEqual(1)
  }
})

test('snow that fell while hidden is caught up at once', () => {
  const snow = pile(groundsOf(200, 100))
  catchUp(snow, FILL_MS * 3, random(1))
  expect(fullness(snow)).toBeGreaterThan(0.85)
  expect(Math.max(...snow.depths)).toBeLessThanOrEqual(MAX_DEPTH)
})

test('the wipe clears all it passes and flings it off', () => {
  const snow = pile(groundsOf(300, 100, { left: 50, right: 250, top: 60 }))
  catchUp(snow, FILL_MS, random(2))
  const spray: Parameters<typeof sweep>[4] = []
  let ridge = sweep(snow, 0, 150, 0, spray, random(4))
  expect(snow.depths.slice(0, Math.floor(150 / CELL)).every((depth) => depth === 0)).toBe(true)
  expect(snow.depths[Math.floor(200 / CELL)]).toBeGreaterThan(0)
  expect(ridge).toBeGreaterThan(0)
  ridge = sweep(snow, 150, 320, ridge, spray, random(5))
  expect(empty(snow)).toBe(true)
  expect(spray.length).toBeGreaterThan(0)
})

test('the wipe goes from start to end in its time', () => {
  expect(wiped(0)).toBe(0)
  expect(wiped(WIPE_MS)).toBe(1)
  expect(wiped(WIPE_MS * 2)).toBe(1)
  let before = 0
  for (let ms = 0; ms <= WIPE_MS; ms += 50) {
    expect(wiped(ms)).toBeGreaterThanOrEqual(before)
    before = wiped(ms)
  }
})

test('a pile keeps its snow through a resize', () => {
  const snow = pile(groundsOf(300, 100))
  catchUp(snow, FILL_MS / 2, random(6))
  const wider = regrounded(snow, groundsOf(600, 140))
  expect(wider.depths).toHaveLength(Math.ceil(600 / CELL))
  expect(Math.abs(fullness(wider) - fullness(snow))).toBeLessThan(0.05)
})
