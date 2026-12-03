// The desktop app's seasonal touches (ADR 0133): Christmas in December, New
// Year from 31 December. Each one is drawn over the page, takes no pointer
// events and is hidden from screen readers, and takes its colours from the
// theme's tokens, so the theme stays as it is.

import { useContext, useEffect, useId, useRef, useState } from 'react'
import { MainScroll } from '../scroll'
import { greetedYear, untilMidnight, useAway, useMotionReduced, useSeasonal } from '../seasonal'
import { snowCanvas } from '../snowcanvas'
import { IDLE_MS } from '../snowpile'
import { cx } from '../ui'

/** The bulbs' and baubles' colours, in turn: the theme's own. */
const TONES = ['var(--danger)', 'var(--ok)', 'var(--warn)', 'var(--info)', 'var(--accent)']
const SNOW = 'light-dark(#ffffff, #f4efe6)'
/** Snow on a light ground needs an edge to be seen; on a dark one it has none. */
const SNOW_EDGE = 'light-dark(rgb(0 0 0 / 0.3), transparent)'

function useWidth<T extends Element>() {
  const ref = useRef<T>(null)
  const [width, setWidth] = useState(0)
  useEffect(() => {
    const element = ref.current
    if (!element || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(([entry]) => setWidth(Math.round(entry?.contentRect.width ?? 0)))
    observer.observe(element)
    return () => observer.disconnect()
  }, [])
  return [ref, width] as const
}

const SPAN = 66

/** A string of lights hanging from the bottom edge of a page's header. */
export function SeasonalLights() {
  const { on, season } = useSeasonal()
  if (!on) return null
  return season === 'new-year' ? <Streamers /> : <Lights />
}

/** Four-point sparkle, centred on `x`,`y`. */
function sparkle(x: number, y: number, r: number): string {
  const k = r * 0.28
  return `M${x} ${y - r} L${x + k} ${y - k} L${x + r} ${y} L${x + k} ${y + k} L${x} ${y + r} L${x - k} ${y + k} L${x - r} ${y} L${x - k} ${y - k} Z`
}

/** New Year's streamers, draped from the bottom edge of a page's header, with a sparkle where each pair meets. */
function Streamers() {
  const [ref, width] = useWidth<HTMLSpanElement>()
  const scallops = Math.ceil(width / SPAN)
  return (
    <span
      ref={ref}
      aria-hidden="true"
      data-testid="seasonal-streamers"
      className="pointer-events-none absolute inset-x-0 top-full -mt-px block h-4 overflow-hidden"
    >
      {width > 0 && (
        <svg width={width} height={16} viewBox={`0 0 ${width} 16`} className="block">
          {Array.from({ length: scallops }, (_, at) => {
            const x = at * SPAN
            const mid = x + SPAN / 2
            const tone = TONES[at % TONES.length]
            return (
              <g key={at}>
                <path
                  d={`M${x} 1 Q ${mid} 12 ${x + SPAN} 1`}
                  fill="none"
                  stroke={tone}
                  strokeWidth={2.2}
                  strokeLinecap="round"
                  opacity={0.85}
                />
                <path
                  d={`M${mid} 6.6 c 2.6 1 2.6 3 0 3.6 c -2.6 .6 -2.6 2.6 0 3`}
                  fill="none"
                  stroke={tone}
                  strokeWidth={1.3}
                  strokeLinecap="round"
                  opacity={0.85}
                />
              </g>
            )
          })}
          {Array.from({ length: scallops + 1 }, (_, at) => (
            <path
              key={at}
              d={sparkle(at * SPAN, 3.4, 3.2)}
              fill="var(--warn)"
              className="silt-twinkle"
              style={{ animationDelay: `${-((at * 1.37) % 3.6)}s` }}
            />
          ))}
        </svg>
      )}
    </span>
  )
}

function Lights() {
  const [ref, width] = useWidth<HTMLSpanElement>()
  const scallops = Math.ceil(width / SPAN)
  let wire = 'M0 1'
  for (let at = 0; at < scallops; at++) wire += ` Q ${at * SPAN + SPAN / 2} 11 ${(at + 1) * SPAN} 1`
  return (
    <span
      ref={ref}
      aria-hidden="true"
      data-testid="seasonal-lights"
      className="pointer-events-none absolute inset-x-0 top-full -mt-px block h-4 overflow-hidden"
    >
      {width > 0 && (
        <svg width={width} height={16} viewBox={`0 0 ${width} 16`} className="block">
          <path d={wire} fill="none" stroke="var(--border-strong)" strokeWidth={1.2} opacity={0.75} />
          {Array.from({ length: scallops }, (_, at) => {
            const x = at * SPAN + SPAN / 2
            const delay = `${-((at * 1.37) % 3.6)}s`
            return (
              <g key={at}>
                <rect x={x - 1.4} y={5} width={2.8} height={2.6} rx={0.6} fill="var(--fg-3)" />
                <ellipse
                  cx={x}
                  cy={10.2}
                  rx={2.5}
                  ry={3.3}
                  fill={TONES[at % TONES.length]}
                  className="silt-twinkle"
                  style={{ animationDelay: delay }}
                />
              </g>
            )
          })}
        </svg>
      )}
    </span>
  )
}

/** A hat on the workspace's tile, at its top right. */
export function SeasonalHat() {
  const { on, season } = useSeasonal()
  if (!on) return null
  if (season === 'new-year') return <PartyHat />
  return (
    <svg
      aria-hidden="true"
      data-testid="seasonal-hat"
      width={17}
      height={15}
      viewBox="0 0 17 15"
      className="pointer-events-none absolute -top-2 -right-2.5 rotate-[14deg] overflow-visible"
    >
      <path d="M2.5 11.5 C4 5 8 1.2 13 2.4 C15.6 3 16.4 6 15.2 8.6 C14 6.8 12.4 6.4 11.4 7.4 L12.6 11.5 Z" fill="var(--danger)" />
      <circle cx={15.3} cy={9.4} r={1.9} fill={SNOW} stroke={SNOW_EDGE} strokeWidth={0.8} />
      <rect x={1} y={10.6} width={13.4} height={3.6} rx={1.8} fill={SNOW} stroke={SNOW_EDGE} strokeWidth={0.8} />
    </svg>
  )
}

/** New Year's party hat: a striped cone with a pompom. */
function PartyHat() {
  const clip = useId()
  return (
    <svg
      aria-hidden="true"
      data-testid="seasonal-party-hat"
      width={15}
      height={17}
      viewBox="0 0 15 17"
      className="pointer-events-none absolute -top-2.5 -right-2 rotate-[16deg] overflow-visible"
    >
      <clipPath id={clip}>
        <path d="M1.6 15.4 L8 3 L13.4 15.4 Z" />
      </clipPath>
      <path d="M1.6 15.4 L8 3 L13.4 15.4 Z" fill="var(--info)" />
      <g clipPath={`url(#${clip})`} fill="var(--warn)">
        <path d="M0 9 L16 5 L16 7.4 L0 11.4 Z" />
        <path d="M0 14 L16 10 L16 12.4 L0 16.4 Z" />
      </g>
      <path d="M1.6 15.4 L8 3 L13.4 15.4 Z" fill="none" stroke="var(--bg)" strokeWidth={0.8} strokeLinejoin="round" />
      <circle cx={8} cy={2.6} r={2.1} fill="var(--danger)" stroke="var(--bg)" strokeWidth={0.8} />
    </svg>
  )
}

/** The same drift for the same `seed`, so it doesn't shift as the page draws again. */
function drift(seed: number): string {
  let state = seed
  const next = () => (state = (state * 9301 + 49297) % 233280) / 233280
  let path = 'M0 9'
  for (let x = 0; x < 400;) {
    const step = 18 + next() * 40
    path += ` Q ${(x + step / 2).toFixed(1)} ${(0.5 + next() * 3).toFixed(1)} ${Math.min(x + step, 400).toFixed(1)} ${(4 + next() * 3).toFixed(1)}`
    x += step
  }
  return path
}

/** Snow resting on the top edge of the box it's in, which must be positioned. */
export function SnowDrift({ seed = 11, className }: { seed?: number; className?: string }) {
  const { on, season } = useSeasonal()
  if (!on) return null
  if (season === 'new-year') return <ConfettiRest seed={seed} className={className} />
  const top = drift(seed)
  return (
    <svg
      aria-hidden="true"
      data-testid="seasonal-drift"
      viewBox="0 0 400 11"
      preserveAspectRatio="none"
      height={11}
      className={cx('pointer-events-none absolute -top-2 -right-px -left-px z-[1] w-[calc(100%+2px)]', className)}
    >
      <path d={`${top} L 400 9.6 L 0 9.6 Z`} fill={SNOW} />
      <path d={`${top} L 400 9`} fill="none" stroke={SNOW_EDGE} strokeWidth={0.8} vectorEffect="non-scaling-stroke" />
    </svg>
  )
}

interface Piece {
  x: number
  y: number
  tone: string
  round: boolean
  turn: number
}

/** The same pieces for the same `seed`, so they don't shift as the page draws again. */
function confetti(seed: number, width: number): Piece[] {
  let state = seed
  const next = () => (state = (state * 9301 + 49297) % 233280) / 233280
  const pieces: Piece[] = []
  for (let x = 4 + next() * 10; x < width - 4; x += 12 + next() * 22) {
    const tone = TONES[Math.floor(next() * TONES.length)] ?? 'var(--accent)'
    const y = 2.6 + next() * 2.6
    const round = next() < 0.25
    pieces.push({ x, y, tone, round, turn: Math.round(next() * 160 - 80) })
  }
  return pieces
}

/** Confetti come to rest on the top edge of the box it's in, which must be positioned. */
function ConfettiRest({ seed, className }: { seed: number; className?: string }) {
  const [ref, width] = useWidth<SVGSVGElement>()
  return (
    <svg
      ref={ref}
      aria-hidden="true"
      data-testid="seasonal-confetti"
      height={8}
      className={cx(
        'pointer-events-none absolute -top-[7px] -right-px -left-px z-[1] w-[calc(100%+2px)] overflow-visible',
        className,
      )}
    >
      {confetti(seed, width).map((piece, at) =>
        piece.round ? (
          <circle key={at} cx={piece.x} cy={piece.y + 0.6} r={1.2} fill={piece.tone} />
        ) : (
          <rect
            key={at}
            x={piece.x - 2}
            y={piece.y - 0.85}
            width={4}
            height={1.7}
            rx={0.4}
            fill={piece.tone}
            transform={`rotate(${piece.turn} ${piece.x} ${piece.y})`}
          />
        ),
      )}
    </svg>
  )
}

const ROWS: [number, number][] = [
  [38, 14],
  [62, 26],
  [86, 38],
  [110, 50],
]

/**
 * A fir drawn as a branch graph: branches fork out of `main` and merge back,
 * with commits for baubles. `lit` baubles are lit; `dark` puts out the star too.
 */
export function BranchTree({ lit = 8, dark = false, className }: { lit?: number; dark?: boolean; className?: string }) {
  const mid = 66
  const branch = {
    fill: 'none',
    stroke: 'var(--ok)',
    strokeWidth: 2,
    strokeLinecap: 'round' as const,
  }
  let bauble = 0
  return (
    <svg aria-hidden="true" data-testid="seasonal-tree" viewBox="0 0 132 168" className={className}>
      <path d={`M${mid} 22 V140`} {...branch} />
      {ROWS.map(([y, w]) =>
        [-1, 1].map((side) => (
          <g key={`${y}${side}`}>
            <path d={`M${mid} ${y - 14} C ${mid} ${y - 4}, ${mid + side * w} ${y - 10}, ${mid + side * w} ${y}`} {...branch} />
            <path
              d={`M${mid + side * w} ${y} C ${mid + side * w} ${y + 8}, ${mid} ${y + 6}, ${mid} ${y + 14}`}
              {...branch}
              opacity={0.45}
            />
          </g>
        )),
      )}
      {ROWS.flatMap(([y, w], row) =>
        [-1, 1].map((side) => {
          const at = bauble++
          const on = !dark && at < lit
          return (
            <circle
              key={`${y}${side}`}
              cx={mid + side * w}
              cy={y}
              r={5}
              stroke="var(--bg)"
              strokeWidth={2.5}
              fill={on ? TONES[(row * 2 + (side > 0 ? 3 : 0)) % TONES.length] : 'var(--surface-3)'}
            />
          )
        }),
      )}
      <path
        d={`M${mid} 4 l3.2 6.6 7.2 1 -5.2 5 1.3 7.1 -6.5 -3.4 -6.5 3.4 1.3 -7.1 -5.2 -5 7.2 -1z`}
        fill={dark ? 'var(--surface-3)' : 'var(--accent)'}
      />
      <rect x={mid - 9} y={140} width={18} height={12} rx={2} fill="var(--surface-2)" stroke="var(--border-strong)" />
      <text x={mid} y={165} textAnchor="middle" fontFamily="var(--font-mono)" fontSize={10} fontWeight={500} fill="var(--fg-3)">
        main
      </text>
    </svg>
  )
}

/** The tree over an empty screen's question; it sits above it, so nothing under it moves. A phone's header would cut it off. */
export function SeasonalTree() {
  const { on, season, now } = useSeasonal()
  if (!on) return null
  if (season === 'new-year') return <SeasonalFireworks now={now} />
  return (
    <BranchTree className="pointer-events-none absolute bottom-full left-1/2 mb-4 h-[107px] w-[84px] -translate-x-1/2 max-md:hidden [@media(max-height:640px)]:hidden" />
  )
}

/** The fireworks' bursts: where each goes off, where its rocket leaves `main`, and its tone. */
const BURSTS = [
  { x: 32, y: 50, from: 124, tone: 'var(--danger)' },
  { x: 66, y: 30, from: 104, tone: 'var(--warn)' },
  { x: 100, y: 46, from: 114, tone: 'var(--info)' },
]

/**
 * New Year's fireworks drawn as a branch graph: rockets fork off `main` and
 * burst into rings of commits, over a tag for the year. `lit` bursts are lit;
 * `dark` puts out the tag too. `begun` is false on 31 December, when the tag
 * is still to be pushed and shows dashed.
 */
export function BranchFireworks({
  lit = 3,
  dark = false,
  year,
  begun,
  bursting = false,
  className,
}: {
  lit?: number
  dark?: boolean
  year: number
  begun: boolean
  bursting?: boolean
  className?: string
}) {
  const mid = 66
  const id = useId()
  return (
    <svg aria-hidden="true" data-testid="seasonal-fireworks" viewBox="0 0 132 168" className={cx('overflow-visible', className)}>
      <defs>
        {BURSTS.map((burst, at) => (
          <linearGradient
            key={at}
            id={`${id}${at}`}
            gradientUnits="userSpaceOnUse"
            x1={mid}
            y1={burst.from}
            x2={burst.x}
            y2={burst.y}
          >
            <stop offset="0" stopColor={burst.tone} stopOpacity={0.15} />
            <stop offset="1" stopColor={burst.tone} stopOpacity={0.95} />
          </linearGradient>
        ))}
      </defs>
      <path d={`M${mid} 140 V${BURSTS[1]?.from ?? 104}`} fill="none" stroke="var(--ok)" strokeWidth={2} strokeLinecap="round" />
      {BURSTS.map((burst, at) => {
        const on = !dark && at < lit
        const tone = on ? burst.tone : 'var(--surface-3)'
        const rise =
          burst.x === mid
            ? `M${mid} ${burst.from} V${burst.y + 8}`
            : `M${mid} ${burst.from} C ${mid} ${burst.from - 22}, ${burst.x} ${burst.y + 34}, ${burst.x} ${burst.y + 8}`
        return (
          <g key={at}>
            <path
              d={rise}
              fill="none"
              stroke={on ? `url(#${id}${at})` : 'var(--surface-3)'}
              strokeWidth={2}
              strokeLinecap="round"
            />
            <circle cx={mid} cy={burst.from} r={2.6} fill="var(--ok)" stroke="var(--bg)" strokeWidth={1.5} />
            <g
              className={bursting && on ? 'silt-burst' : undefined}
              style={{ animationDelay: `${at * 0.35}s`, transformOrigin: `${burst.x}px ${burst.y}px` }}
            >
              {Array.from({ length: 8 }, (_, ray) => {
                const angle = (ray / 8) * Math.PI * 2 + at * 0.4
                const [dx, dy] = [Math.cos(angle), Math.sin(angle)]
                return (
                  <g key={ray}>
                    <line
                      x1={burst.x + dx * 6}
                      y1={burst.y + dy * 6}
                      x2={burst.x + dx * 13}
                      y2={burst.y + dy * 13}
                      stroke={tone}
                      strokeWidth={1.6}
                      strokeLinecap="round"
                      opacity={0.6}
                    />
                    <circle
                      cx={burst.x + dx * 17.5}
                      cy={burst.y + dy * 17.5}
                      r={ray % 2 ? 2.2 : 3}
                      fill={on && ray % 2 ? 'var(--accent)' : tone}
                      stroke="var(--bg)"
                      strokeWidth={1.4}
                    />
                  </g>
                )
              })}
              <circle cx={burst.x} cy={burst.y} r={2.4} fill={tone} />
            </g>
          </g>
        )
      })}
      <rect x={mid - 9} y={140} width={18} height={12} rx={2} fill="var(--surface-2)" stroke="var(--border-strong)" />
      <path
        d={`M${mid - 22} 161 l5 -5.5 h37 a2 2 0 0 1 2 2 v7 a2 2 0 0 1 -2 2 h-37 z`}
        fill={begun && !dark ? 'var(--surface-2)' : 'none'}
        stroke={dark ? 'var(--surface-3)' : begun ? 'var(--accent)' : 'var(--border-strong)'}
        strokeWidth={1}
        strokeDasharray={begun ? undefined : '2.4 1.8'}
      />
      <circle cx={mid - 15.5} cy={161} r={1.3} fill={dark ? 'var(--surface-3)' : begun ? 'var(--accent)' : 'var(--fg-3)'} />
      <text
        x={mid + 2}
        y={164.4}
        textAnchor="middle"
        fontFamily="var(--font-mono)"
        fontSize={10}
        fontWeight={500}
        fill={dark ? 'var(--fg-3)' : begun ? 'var(--fg-1)' : 'var(--fg-3)'}
      >
        v{year}
      </text>
    </svg>
  )
}

/** The last year the fireworks went off for, so they go off once a year; without storage they may go off again, which is harmless. */
const BURST_FOR = 'silt-new-year-burst'

function burstFor(): number | null {
  try {
    return Number(localStorage.getItem(BURST_FOR)) || null
  } catch {
    return null
  }
}

function rememberBurst(year: number) {
  try {
    localStorage.setItem(BURST_FOR, String(year))
  } catch {
    // Unremembered, they go off again next time: harmless.
  }
}

/** How long the bursts take to go off, the last one's delay included. */
const BURST_MS = 2500

/**
 * The fireworks over an empty screen's question. They go off once a year: at
 * midnight on 31 December if the screen is open then, else the first time it
 * opens in the new year.
 */
function SeasonalFireworks({ now }: { now: number }) {
  const { year, begun } = greetedYear(new Date(now))
  const [bursting, setBursting] = useState(false)
  useEffect(() => {
    if (begun && burstFor() === year) return
    const go = setTimeout(
      () => {
        rememberBurst(year)
        setBursting(true)
      },
      begun ? 0 : untilMidnight(Date.now()),
    )
    return () => clearTimeout(go)
  }, [year, begun])
  useEffect(() => {
    if (!bursting) return
    const done = setTimeout(() => setBursting(false), BURST_MS)
    return () => clearTimeout(done)
  }, [bursting])
  return (
    <BranchFireworks
      year={year}
      begun={begun || bursting}
      bursting={bursting}
      className="pointer-events-none absolute bottom-full left-1/2 mb-4 h-[107px] w-[84px] -translate-x-1/2 max-md:hidden [@media(max-height:640px)]:hidden"
    />
  )
}

interface Flake {
  x: number
  y: number
  r: number
  alpha: number
  fall: number
  sway: number
  tone: number
  spin: number
}

function luminance(color: string): number {
  const [r = 0, g = 0, b = 0] = (color.match(/\d+(\.\d+)?/g) ?? []).map(Number)
  return (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255
}

/**
 * Snow falling behind a screen with nothing to read yet. It lies still with
 * less motion, and stops while the window is hidden.
 */
export function Snowfall() {
  const { snow, season } = useSeasonal()
  const confetti = season === 'new-year'
  const reduced = useMotionReduced()
  const canvas = useRef<HTMLCanvasElement>(null)
  useEffect(() => {
    const element = canvas.current
    const context = element?.getContext('2d')
    if (!element || !context) return
    let flakes: Flake[] = []
    let width = 0
    let height = 0
    let frame = 0
    let last = 0
    const size = () => {
      const ratio = window.devicePixelRatio || 1
      width = element.clientWidth
      height = element.clientHeight
      element.width = width * ratio
      element.height = height * ratio
      context.setTransform(ratio, 0, 0, ratio, 0, 0)
      let seed = 5
      const next = () => (seed = (seed * 9301 + 49297) % 233280) / 233280
      flakes = Array.from({ length: Math.round((width * height) / 14_000) }, () => ({
        x: next() * width,
        y: next() * height,
        r: 1 + next() * 2.2,
        alpha: 0.45 + next() * 0.45,
        fall: 8 + next() * 14,
        sway: next() * 6.28,
        tone: Math.floor(next() * 5),
        spin: next() * 6.28,
      }))
    }
    const paint = () => {
      const light = luminance(getComputedStyle(document.body).backgroundColor) > 0.5
      context.clearRect(0, 0, width, height)
      if (confetti) {
        // Tokens may be `light-dark()`, which a canvas can't take, so each is resolved through the element's colour.
        const tones = TONES.map((tone) => {
          element.style.color = tone
          return getComputedStyle(element).color
        })
        element.style.color = SNOW
        for (const flake of flakes) {
          context.globalAlpha = 0.5 + flake.alpha * 0.4
          context.fillStyle = tones[flake.tone] || 'gray'
          context.save()
          context.translate(flake.x, flake.y)
          context.rotate(flake.spin)
          context.scale(1, Math.cos(flake.sway * 2.2))
          context.fillRect(-flake.r * 1.3, -flake.r * 0.6, flake.r * 2.6, flake.r * 1.2)
          context.restore()
        }
        context.globalAlpha = 1
        return
      }
      context.fillStyle = getComputedStyle(element).color
      context.shadowColor = light ? 'rgba(0, 0, 0, 0.35)' : 'transparent'
      context.shadowBlur = light ? 2 : 0
      for (const flake of flakes) {
        context.globalAlpha = flake.alpha
        context.beginPath()
        context.arc(flake.x, flake.y, flake.r, 0, Math.PI * 2)
        context.fill()
      }
      context.globalAlpha = 1
    }
    const tick = (now: number) => {
      const seconds = Math.min(0.05, (now - (last || now)) / 1000)
      last = now
      for (const flake of flakes) {
        flake.y += flake.fall * seconds
        flake.sway += seconds * 0.8
        flake.x += Math.sin(flake.sway) * 6 * seconds
        flake.spin += seconds * 0.6
        if (flake.y > height + 4) {
          flake.y = -4
          flake.x = Math.random() * width
        }
      }
      paint()
      frame = requestAnimationFrame(tick)
    }
    const run = () => {
      cancelAnimationFrame(frame)
      last = 0
      if (reduced || document.hidden) paint()
      else frame = requestAnimationFrame(tick)
    }
    size()
    run()
    const resized =
      typeof ResizeObserver === 'undefined'
        ? null
        : new ResizeObserver(() => {
            size()
            run()
          })
    resized?.observe(element)
    document.addEventListener('visibilitychange', run)
    return () => {
      cancelAnimationFrame(frame)
      resized?.disconnect()
      document.removeEventListener('visibilitychange', run)
    }
  }, [snow, reduced, confetti])
  if (!snow) return null
  return (
    <canvas
      ref={canvas}
      aria-hidden="true"
      data-testid="seasonal-snow"
      style={{ color: SNOW }}
      className="pointer-events-none absolute inset-0 h-full w-full"
    />
  )
}

/** The thread's header, which snow falls from under. */
const HEADER = 48
/** How far in from the composer's sides its rounded corners leave a flat top to rest on. */
const CORNER = 6

/**
 * Snow falling on a thread left alone while no agent works on it, piling up
 * on the composer; it's wiped off when the person comes back. It goes in the
 * box the composer sticks in, which holds the `data-snow-ground` box snow
 * rests on, and spans the conversation's scroller from under its header.
 */
export function ThreadSnow({ quiet }: { quiet: boolean }) {
  const { snow, season } = useSeasonal()
  return snow && season === 'christmas' ? <SnowOnThread quiet={quiet} /> : null
}

function SnowOnThread({ quiet }: { quiet: boolean }) {
  const away = useAway(IDLE_MS)
  const reduced = useMotionReduced()
  const scroller = useContext(MainScroll)
  const canvas = useRef<HTMLCanvasElement>(null)
  const drawn = useRef<ReturnType<typeof snowCanvas> | null>(null)
  useEffect(() => {
    const element = canvas.current
    const box = element?.parentElement
    if (!element || !box) return
    const colours = () => {
      element.style.color = SNOW
      const snow = getComputedStyle(element).color
      element.style.color = 'var(--fg-3)'
      const blade = getComputedStyle(element).color
      const light = luminance(getComputedStyle(document.body).backgroundColor) > 0.5
      return { snow, blade, edge: light ? 'rgba(0, 0, 0, 0.3)' : 'transparent' }
    }
    const drawing = snowCanvas(element, colours)
    drawn.current = drawing
    const place = () => {
      const scroll = scroller.current
      if (!scroll) return
      const outer = scroll.getBoundingClientRect()
      const inner = box.getBoundingClientRect()
      const top = outer.top + scroll.clientTop + HEADER
      const left = outer.left + scroll.clientLeft
      const width = Math.floor(scroll.clientWidth)
      const height = Math.max(0, Math.floor(inner.bottom - top))
      element.style.left = `${left - inner.left}px`
      element.style.top = `${top - inner.top}px`
      element.style.width = `${width}px`
      element.style.height = `${height}px`
      const ground = box.querySelector('[data-snow-ground]')?.getBoundingClientRect()
      drawing.layout({
        width,
        height,
        shelf: ground && { left: ground.left - left + CORNER, right: ground.right - left - CORNER, top: ground.top - top + 1 },
      })
    }
    place()
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(place)
    observer?.observe(box)
    if (scroller.current) observer?.observe(scroller.current)
    window.addEventListener('resize', place)
    return () => {
      observer?.disconnect()
      window.removeEventListener('resize', place)
      drawing.dispose()
      drawn.current = null
    }
  }, [scroller])
  useEffect(() => drawn.current?.reduce(reduced), [reduced])
  useEffect(() => drawn.current?.snowing(quiet && away), [quiet, away])
  return (
    <canvas ref={canvas} aria-hidden="true" data-testid="seasonal-thread-snow" className="pointer-events-none absolute z-[2]" />
  )
}
