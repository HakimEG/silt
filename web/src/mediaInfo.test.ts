import { describe, expect, it } from 'vitest'
import { thumbBox } from './mediaInfo'

const preview = (width: number, height: number) => ({ blob: 'b', media_type: 'image/webp', width, height, size: 1 })

describe('thumbBox', () => {
  it('sizes the smallest preview, no taller than the limit', () => {
    expect(thumbBox([preview(960, 540), preview(2048, 1152)], { width: 3200, height: 1800 }, 288)).toEqual({
      width: 512,
      aspectRatio: '960 / 540',
    })
  })

  it('keeps a small image at its own size', () => {
    expect(thumbBox(undefined, { width: 200, height: 100 }, 288)).toEqual({ width: 200, aspectRatio: '200 / 100' })
  })

  it('narrows a tall image to the limit', () => {
    expect(thumbBox([preview(540, 960)], {}, 288)).toEqual({ width: 162, aspectRatio: '540 / 960' })
  })

  it('leaves an image of unknown size to load at its own', () => {
    expect(thumbBox(undefined, { width: null, height: null }, 288)).toBeUndefined()
  })
})
