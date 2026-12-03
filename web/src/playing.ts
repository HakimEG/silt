// The video or sound playing, so starting another pauses it: one plays at a time (ADR 0121).

let playing: HTMLMediaElement | null = null

/** `element` starts playing, pausing whichever played before it. */
export function playsAlone(element: HTMLMediaElement) {
  if (playing && playing !== element) playing.pause()
  playing = element
}

/** `element` is gone, so nothing need pause it. */
export function gone(element: HTMLMediaElement) {
  if (playing === element) playing = null
}
