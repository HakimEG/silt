// A sound's waveform, drawn from the file in the browser (#499): Silt keeps a sound as it was given and makes
// nothing of it on the machine, so the player decodes it here, once per blob, and only when it's small enough.

/** The largest sound whose waveform is drawn: decoding needs the whole file, and a long one, much memory. */
export const WAVEFORM_BYTES = 50 << 20

/** How many peaks a decoded sound keeps, enough for the widest player; bars are taken from them. */
const PEAKS = 480

/** The rate it's decoded at: the waveform needs no more, and a lower one decodes a long file in less memory. */
const RATE = 8000

/**
 * The loudest sample's magnitude in each of `count` equal stretches of the sound's `channels`, as a fraction of the
 * loudest of all; silence stays 0.
 */
export function peaksOf(channels: Float32Array[], count: number): number[] {
  const length = Math.min(...channels.map((channel) => channel.length))
  if (!Number.isFinite(length) || length === 0 || count <= 0) return []
  const peaks: number[] = []
  for (let index = 0; index < count; index++) {
    const start = Math.floor((index * length) / count)
    const end = Math.max(start + 1, Math.floor(((index + 1) * length) / count))
    let loudest = 0
    for (const channel of channels)
      for (let at = start; at < end && at < length; at++) loudest = Math.max(loudest, Math.abs(channel[at]))
    peaks.push(loudest)
  }
  const top = Math.max(...peaks)
  return top > 0 ? peaks.map((peak) => peak / top) : peaks
}

/** `peaks` as `count` bars, each the loudest of the peaks it covers. */
export function barsOf(peaks: number[], count: number): number[] {
  if (peaks.length === 0 || count <= 0) return []
  return Array.from({ length: count }, (_, index) => {
    const start = Math.floor((index * peaks.length) / count)
    const end = Math.max(start + 1, Math.floor(((index + 1) * peaks.length) / count))
    return Math.max(...peaks.slice(start, end))
  })
}

const decoded = new Map<string, Promise<number[] | null>>()

/**
 * The peaks of the sound at `src`, `size` bytes, or null when it's too large or the browser can't decode it. Each
 * address is decoded once; the players that show it share the answer.
 */
export function waveformOf(src: string, size: number): Promise<number[] | null> {
  if (size > WAVEFORM_BYTES || typeof OfflineAudioContext === 'undefined') return Promise.resolve(null)
  let found = decoded.get(src)
  if (!found) {
    found = decode(src).catch(() => null)
    decoded.set(src, found)
  }
  return found
}

async function decode(src: string): Promise<number[] | null> {
  const response = await fetch(src)
  if (!response.ok) {
    // Not here yet, perhaps: a later player asks again.
    decoded.delete(src)
    return null
  }
  const bytes = await response.arrayBuffer()
  const sound = await new OfflineAudioContext(1, 1, RATE).decodeAudioData(bytes)
  const channels = Array.from({ length: sound.numberOfChannels }, (_, index) => sound.getChannelData(index))
  return peaksOf(channels, PEAKS)
}
