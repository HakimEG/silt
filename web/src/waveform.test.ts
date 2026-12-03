import { describe, expect, it } from 'vitest'
import { barsOf, peaksOf } from './waveform'

describe('peaksOf', () => {
  it('takes the loudest sample of each stretch, across channels, as a share of the loudest', () => {
    const left = Float32Array.from([0.125, -0.5, 0, 0, 0.25, 0.2])
    const right = Float32Array.from([0, 0, 0, 0.0625, -0.125, 0])
    expect(peaksOf([left, right], 3)).toEqual([1, 0.125, 0.5])
  })

  it('leaves silence at nothing and an empty sound without peaks', () => {
    expect(peaksOf([new Float32Array(4)], 2)).toEqual([0, 0])
    expect(peaksOf([new Float32Array(0)], 2)).toEqual([])
    expect(peaksOf([], 2)).toEqual([])
  })

  it('gives as many peaks as asked of a sound shorter than that', () => {
    expect(peaksOf([Float32Array.from([0.5, 1])], 4)).toHaveLength(4)
  })
})

describe('barsOf', () => {
  it('makes each bar the loudest of the peaks it covers', () => {
    expect(barsOf([0.1, 0.9, 0.2, 0.3, 0.5, 0.4], 3)).toEqual([0.9, 0.3, 0.5])
  })

  it('repeats peaks when there are more bars than peaks', () => {
    expect(barsOf([0.2, 1], 4)).toEqual([0.2, 0.2, 1, 1])
    expect(barsOf([], 4)).toEqual([])
  })
})
