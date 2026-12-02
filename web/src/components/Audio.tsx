// Silt's sound player (#499): play, a waveform to seek on, time, speed, volume and Download. It sits on the
// conversation's own surface, as a sound has no picture, and the waveform is drawn from the file in the browser.

import { useEffect, useRef, useState, type KeyboardEvent } from 'react'
import { clock, type AudioMedia } from '../mediaInfo'
import { Icon, cx } from '../ui'
import { barsOf, waveformOf } from '../waveform'
import { gone, playsAlone } from '../playing'
import { Unavailable } from './Media'

const RATES = [0.5, 0.75, 1, 1.25, 1.5, 2]

/** How many bars each variant draws until its width is known. */
const BARS = { inline: 56, compact: 40, panel: 120 }

/** The px each bar takes with the gap after it, which sets how many fit. */
const BAR_PITCH = 5

/**
 * A sound that plays where it is: `inline` in the conversation, at most 420 px wide, or `compact`, 320 px, beside a
 * prompt; `panel` beside the conversation or on a file's page, as wide as its place, with loop and a volume slider.
 * Only one sound or video plays at a time.
 */
export function AudioPlayer({
  media,
  variant,
  onDuration,
  framed = true,
  className,
}: {
  media: AudioMedia
  variant: 'inline' | 'compact' | 'panel'
  /** Hears the sound's length once it knows it, for its caption. */
  onDuration?: (seconds: number) => void
  /** Drawn in a box of its own; a file's page frames it already. */
  framed?: boolean
  className?: string
}) {
  const audio = useRef<HTMLAudioElement>(null)
  const track = useRef<HTMLDivElement>(null)
  const [paused, setPaused] = useState(true)
  const [time, setTime] = useState(0)
  const [duration, setDuration] = useState(0)
  const [buffered, setBuffered] = useState(0)
  const [volume, setVolume] = useState(1)
  const [muted, setMuted] = useState(false)
  const [rate, setRate] = useState(1)
  const [loop, setLoop] = useState(false)
  const [menu, setMenu] = useState(false)
  const [hover, setHover] = useState<number | null>(null)
  const [failed, setFailed] = useState<'unplayable' | 'missing' | null>(null)
  // The waveform's peaks: undefined while it's read, null when it isn't drawn.
  const [peaks, setPeaks] = useState<number[] | null | undefined>(undefined)
  // Bumped once a sound that wasn't here has arrived, to read it again.
  const [attempt, setAttempt] = useState(0)
  const [count, setCount] = useState(BARS[variant])
  const scrubbing = useRef(false)
  const panel = variant === 'panel'

  useEffect(() => {
    const box = track.current
    if (!box || typeof ResizeObserver === 'undefined') return
    const observer = new ResizeObserver(([seen]) => {
      const fit = Math.floor(seen.contentRect.width / BAR_PITCH)
      if (fit > 0) setCount(Math.max(16, fit))
    })
    observer.observe(box)
    return () => observer.disconnect()
  }, [])

  useEffect(() => {
    let left = false
    void waveformOf(media.src, media.size).then((found) => !left && setPeaks(found))
    return () => {
      left = true
    }
  }, [media.src, media.size, attempt])
  useEffect(() => {
    const element = audio.current
    return () => {
      if (element) gone(element)
    }
  }, [])

  const element = () => audio.current
  const toggle = () => {
    const at = element()
    if (!at) return
    if (at.paused) void at.play().catch(() => {})
    else at.pause()
  }
  const seek = (to: number) => {
    const at = element()
    if (!at || !Number.isFinite(at.duration)) return
    at.currentTime = Math.min(at.duration, Math.max(0, to))
    setTime(at.currentTime)
  }
  const setSpeed = (next: number) => {
    const at = element()
    if (at) at.playbackRate = next
    setRate(next)
    setMenu(false)
  }
  const fraction = (clientX: number) => {
    const box = track.current?.getBoundingClientRect()
    if (!box || box.width === 0) return 0
    return Math.min(1, Math.max(0, (clientX - box.left) / box.width))
  }
  const onKeyDown = (event: KeyboardEvent) => {
    if (event.metaKey || event.ctrlKey || event.altKey) return
    const at = element()
    if (!at) return
    const keys: Record<string, () => void> = {
      ' ': toggle,
      k: toggle,
      j: () => seek(at.currentTime - 5),
      l: () => seek(at.currentTime + 5),
      ArrowLeft: () => seek(at.currentTime - 5),
      ArrowRight: () => seek(at.currentTime + 5),
      m: () => {
        at.muted = !at.muted
      },
      '<': () => setSpeed(RATES[Math.max(0, RATES.indexOf(rate) - 1)]),
      '>': () => setSpeed(RATES[Math.min(RATES.length - 1, RATES.indexOf(rate) + 1)]),
    }
    for (let digit = 0; digit <= 9; digit++) keys[String(digit)] = () => seek(((at.duration || 0) * digit) / 10)
    if (event.key === 'Escape' && menu) {
      event.stopPropagation()
      setMenu(false)
      return
    }
    const run = keys[event.key]
    if (!run) return
    event.preventDefault()
    event.stopPropagation()
    run()
  }

  const played = duration ? time / duration : 0
  const width = { inline: 'w-[420px] max-w-full', compact: 'w-[320px] max-w-full', panel: 'w-full' }[variant]
  if (failed && media.state)
    return (
      <div className={cx('grid min-h-30 place-items-center rounded-md border border-line bg-surface-1 p-4', width, className)}>
        <Unavailable
          state={media.state}
          kind="sound"
          mediaType={media.mediaType}
          download={media.download}
          onBack={
            failed === 'missing'
              ? () => {
                  setFailed(null)
                  setPeaks(undefined)
                  setAttempt((count) => count + 1)
                }
              : undefined
          }
        />
      </div>
    )
  const bars = peaks ? barsOf(peaks, count) : null
  const button =
    'inline-flex h-6 min-w-7 items-center justify-center rounded-sm px-1.5 text-2xs font-medium text-fg-2 hover:bg-surface-2 hover:text-fg-1 aria-pressed:text-accent-fg max-md:h-9 max-md:min-w-9'
  return (
    <div
      role="group"
      aria-label={`sound: ${media.title}`}
      tabIndex={0}
      onKeyDown={onKeyDown}
      className={cx(
        'flex items-center gap-3 rounded-md outline-none focus-visible:ring-2 focus-visible:ring-accent',
        framed && 'border border-line bg-surface-1',
        framed && (panel ? 'px-5 py-4' : 'px-3 py-2.5'),
        width,
        className,
      )}
      data-testid="audio-player"
    >
      <audio
        ref={audio}
        src={media.src}
        preload="metadata"
        loop={loop}
        onPlay={(event) => {
          playsAlone(event.currentTarget)
          setPaused(false)
        }}
        onPause={() => setPaused(true)}
        onTimeUpdate={(event) => {
          if (!scrubbing.current) setTime(event.currentTarget.currentTime)
        }}
        onDurationChange={(event) => setDuration(event.currentTarget.duration)}
        onLoadedMetadata={(event) => {
          setDuration(event.currentTarget.duration)
          if (Number.isFinite(event.currentTarget.duration)) onDuration?.(event.currentTarget.duration)
        }}
        onProgress={(event) => {
          const ranges = event.currentTarget.buffered
          if (ranges.length > 0) setBuffered(ranges.end(ranges.length - 1))
        }}
        onVolumeChange={(event) => {
          setVolume(event.currentTarget.volume)
          setMuted(event.currentTarget.muted)
        }}
        onError={(event) => setFailed(event.currentTarget.error?.code === 4 ? 'unplayable' : 'missing')}
      />
      <button
        type="button"
        aria-label={paused ? `play ${media.title}` : 'pause (k)'}
        onClick={toggle}
        className={cx(
          'grid shrink-0 place-items-center rounded-full bg-accent text-on-accent hover:bg-accent-hover',
          panel ? 'h-12 w-12' : 'h-9 w-9',
        )}
      >
        <Icon name={paused ? 'playSolid' : 'pause'} className={cx('h-4.5 w-4.5', paused && 'ml-0.5')} />
      </button>
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <div
          ref={track}
          role="slider"
          aria-label="seek"
          aria-valuemin={0}
          aria-valuemax={Math.round(duration)}
          aria-valuenow={Math.round(time)}
          aria-valuetext={`${clock(time)} of ${clock(duration)}`}
          tabIndex={-1}
          onPointerDown={(event) => {
            event.currentTarget.setPointerCapture(event.pointerId)
            scrubbing.current = true
            seek(fraction(event.clientX) * duration)
          }}
          onPointerMove={(event) => {
            setHover(fraction(event.clientX))
            if (scrubbing.current) seek(fraction(event.clientX) * duration)
          }}
          onPointerUp={() => {
            scrubbing.current = false
          }}
          onPointerLeave={() => setHover(null)}
          className={cx('relative cursor-pointer touch-none', panel ? 'h-24' : 'h-8')}
          data-testid="audio-seek"
        >
          {bars ? (
            <span
              aria-hidden="true"
              className="absolute inset-0 flex items-center gap-0.5 overflow-hidden"
              data-testid="audio-waveform"
            >
              {bars.map((bar, index) => (
                <span
                  key={index}
                  className={cx(
                    'min-w-px flex-1 rounded-[1px]',
                    (index + 0.5) / bars.length <= played ? 'bg-accent' : 'bg-line-strong',
                  )}
                  style={{ height: `${Math.max(6, Math.round(bar * 100))}%` }}
                />
              ))}
            </span>
          ) : peaks === undefined ? (
            <span aria-hidden="true" className="absolute inset-0 flex items-center gap-0.5 opacity-55">
              {Array.from({ length: count }, (_, index) => (
                <span key={index} className="h-[3px] min-w-px flex-1 rounded-[1px] bg-line-strong" />
              ))}
            </span>
          ) : (
            <span aria-hidden="true" className="absolute inset-0">
              <span className="absolute inset-x-0 top-1/2 -mt-0.5 h-1 rounded-full bg-surface-3" />
              <span
                className="absolute top-1/2 left-0 -mt-0.5 h-1 rounded-full bg-line-strong"
                style={{ width: `${duration ? (buffered / duration) * 100 : 0}%` }}
              />
              <span
                className="absolute top-1/2 left-0 -mt-0.5 h-1 rounded-full bg-accent"
                style={{ width: `${played * 100}%` }}
              />
              <span
                className="absolute top-1/2 -mt-1.5 -ml-1.5 h-3 w-3 rounded-full bg-accent shadow-[0_0_0_3px_var(--accent-tint)]"
                style={{ left: `${played * 100}%` }}
              />
            </span>
          )}
          {hover !== null && duration > 0 && (
            <>
              <span
                aria-hidden="true"
                className="pointer-events-none absolute -inset-y-0.5 w-px bg-fg-2"
                style={{ left: `${hover * 100}%` }}
              />
              <span
                className="pointer-events-none absolute bottom-[calc(100%+4px)] -translate-x-1/2 rounded-sm bg-[#1a1714] px-1.5 py-0.5 font-mono text-2xs whitespace-nowrap text-[#f4ecdd]"
                style={{ left: `${hover * 100}%` }}
              >
                {clock(hover * duration)}
              </span>
            </>
          )}
        </div>
        <div className="flex min-w-0 items-center gap-0.5">
          <span className="pr-1.5 font-mono text-2xs whitespace-nowrap text-fg-2 tabular-nums" data-testid="audio-time">
            {clock(time)} / {duration ? clock(duration) : '–:––'}
          </span>
          {peaks === undefined && <span className="truncate text-2xs text-fg-3">Reading the waveform…</span>}
          <span className="flex-1" />
          <span className="relative">
            <button
              type="button"
              className={button}
              aria-label="speed"
              aria-haspopup="menu"
              aria-expanded={menu}
              onClick={() => setMenu((open) => !open)}
            >
              {rate}×
            </button>
            {menu && (
              <div
                role="menu"
                aria-label="playback speed"
                className="absolute right-0 bottom-8 z-30 min-w-36 rounded-md border border-line bg-elevated p-1 text-xs text-fg-1 shadow-overlay"
              >
                <p className="px-2 pt-1 pb-1 font-mono text-2xs tracking-[0.06em] text-fg-2 uppercase">Speed</p>
                {RATES.map((option) => (
                  <button
                    key={option}
                    type="button"
                    role="menuitemradio"
                    aria-checked={option === rate}
                    onClick={() => setSpeed(option)}
                    className="flex w-full items-center gap-2 rounded-sm px-2 py-1.5 text-left hover:bg-surface-2"
                  >
                    <Icon name="check" className={cx('h-3.5 w-3.5 text-accent-fg', option !== rate && 'invisible')} />
                    {option === 1 ? 'Normal' : `${option}×`}
                  </button>
                ))}
              </div>
            )}
          </span>
          {panel && (
            <button type="button" className={button} aria-label="loop" aria-pressed={loop} onClick={() => setLoop((on) => !on)}>
              <Icon name="loop" className="h-3.5 w-3.5" />
            </button>
          )}
          <button
            type="button"
            className={button}
            aria-label={muted ? 'unmute (m)' : 'mute (m)'}
            onClick={() => {
              const at = element()
              if (at) at.muted = !at.muted
            }}
          >
            <Icon name={muted || volume === 0 ? 'muted' : 'sound'} className="h-3.5 w-3.5" />
          </button>
          {panel && (
            <input
              type="range"
              aria-label="volume"
              min={0}
              max={1}
              step={0.05}
              value={muted ? 0 : volume}
              onChange={(event) => {
                const at = element()
                if (!at) return
                at.volume = Number(event.target.value)
                at.muted = false
              }}
              className="w-18 accent-(--accent) max-md:hidden"
            />
          )}
          {media.download && (
            <a href={media.download} aria-label={`download ${media.title}`} title="Download" className={button}>
              <Icon name="download" className="h-3.5 w-3.5" />
            </a>
          )}
        </div>
      </div>
    </div>
  )
}
