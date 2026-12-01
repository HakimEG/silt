import { act, cleanup, render } from '@testing-library/react'
import { afterEach, expect, test, vi } from 'vitest'
import { useStickyTop } from './scroll'

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

function StickyHost() {
  const bar = useStickyTop()
  return (
    <div data-testid="host">
      <div ref={bar} data-testid="bar" />
    </div>
  )
}

test('useStickyTop mirrors the sticky bar height onto its parent and updates on resize', () => {
  let onResize: ResizeObserverCallback | undefined
  let height = 48
  class FakeResizeObserver {
    constructor(callback: ResizeObserverCallback) {
      onResize = callback
    }
    observe() {}
    disconnect() {}
  }
  vi.stubGlobal('ResizeObserver', FakeResizeObserver)
  const original = HTMLElement.prototype.getBoundingClientRect
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (this: HTMLElement) {
    if (this.dataset.testid === 'bar') return { ...original.call(this), height }
    return original.call(this)
  })

  const { getByTestId, unmount } = render(<StickyHost />)
  const host = getByTestId('host')
  expect(host.style.getPropertyValue('--sticky-top')).toBe('48px')

  height = 84
  act(() => onResize?.([], {} as ResizeObserver))
  expect(host.style.getPropertyValue('--sticky-top')).toBe('84px')

  unmount()
  expect(host.style.getPropertyValue('--sticky-top')).toBe('')
})
