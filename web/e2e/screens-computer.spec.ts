// A thread's Computer tab (ADR 0161): its virtual desktop live, the person
// taking it over, using it and handing it back, stopping it and starting it
// again; and its screen references, in each of the desktop's states.

import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { type Page, expect, test } from '@playwright/test'
import type { ComputerView } from '../src/api'
import { runFixture, teardown } from './fixture'

const SILT = process.env.SILT ?? join(import.meta.dirname, '..', '..', 'target', 'debug', 'silt')

let world: { url: string; thread: string; id: string; work: string; window: string }
let started: number

test.beforeAll(() => {
  started = Date.now()
  world = JSON.parse(runFixture('computer-fixture.sh') || '{}') as typeof world
})

test.afterAll(() => {
  teardown(SILT, world.work, [join(world.work, 'silt')])
})

async function open(page: Page) {
  await page.clock.setFixedTime(started)
  await page.goto(world.url)
  await page.goto(new URL(`/t/${world.thread}`, world.url).href)
  // A phone opens the thread's panel as a sheet, from its header.
  if ((page.viewportSize()?.width ?? 0) < 1024) await page.getByRole('button', { name: 'Changes', exact: true }).click()
  await page.getByRole('tab', { name: /^Computer/ }).click()
}

const panel = (page: Page) => page.locator('[aria-label="thread details"]')

/** Takes over, hands back or stops the desktop through the daemon, as the panel's buttons do. */
async function control(page: Page, control: string) {
  await page.evaluate(
    async ([thread, control]) => {
      const response = await fetch(`/api/threads/${thread}/computer`, {
        method: 'POST',
        headers: {
          Authorization: `Bearer ${sessionStorage.getItem('silt-token')}`,
          'Content-Type': 'application/json',
          'X-Silt-Request': '1',
        },
        body: JSON.stringify({ control }),
      })
      if (!response.ok) throw new Error(await response.text())
    },
    [world.thread, control],
  )
}
const windowLog = () => readFileSync(world.window, 'utf8')

/** The panel's desktop as the daemon would answer in a state the fixture can't hold still. */
async function answer(page: Page, view: Partial<ComputerView>) {
  await page.route(`**/api/threads/*/computer`, async (route) => {
    if (route.request().method() !== 'GET') return route.continue()
    const real = (await (await route.fetch()).json()) as ComputerView
    await route.fulfill({ json: { ...real, ...view } })
  })
}

function shotOptions(page: Page) {
  return {
    mask: [page.locator('[data-volatile]'), page.getByText(/\/tmp\/silt-|127\.0\.0\.1:\d+/).filter({ visible: true })],
    animations: 'disabled' as const,
    caret: 'hide' as const,
    maxDiffPixelRatio: 0.001,
  }
}

const VARIANTS = [
  { name: 'desktop-light', width: 1440, height: 900, colorScheme: 'light' },
  { name: 'desktop-dark', width: 1440, height: 900, colorScheme: 'dark' },
  { name: 'phone-light', width: 390, height: 844, colorScheme: 'light' },
  { name: 'phone-dark', width: 390, height: 844, colorScheme: 'dark' },
] as const

async function shoot(page: Page, name: string, ready: (page: Page) => Promise<void>, phone = true) {
  for (const variant of VARIANTS.filter((variant) => phone || variant.width > 1024)) {
    await page.setViewportSize({ width: variant.width, height: variant.height })
    await page.emulateMedia({ colorScheme: variant.colorScheme, reducedMotion: 'reduce' })
    await open(page)
    await ready(page)
    await page.mouse.move(0, 0)
    await expect(page).toHaveScreenshot(`computer-${name}-${variant.name}.png`, shotOptions(page))
  }
}

// One test a state, each with its own time: fourteen shots in one outran a slow runner's.
test('the Computer tab live', async ({ page }) => {
  await shoot(page, 'live', async (shown) => {
    await expect(
      panel(shown)
        .getByRole('img', { name: /The desktop .* uses, live/ })
        .locator('img'),
    ).toHaveAttribute('src', /^blob:/)
  })
})

test('the Computer tab taken over', async ({ page }) => {
  await page.goto(world.url)
  await control(page, 'take_over')
  try {
    await shoot(page, 'taken-over', async (shown) => {
      await expect(shown.getByRole('toolbar', { name: 'the computer' })).toContainText('You have it')
      await expect(panel(shown).getByRole('application').locator('img')).toHaveAttribute('src', /^blob:/)
      await shown.evaluate(() => (document.activeElement as HTMLElement | null)?.blur())
    })
  } finally {
    await control(page, 'return_control')
  }
})

test('the Computer tab while the desktop starts', async ({ page }) => {
  await answer(page, { state: 'starting', taken_over: false })
  await shoot(
    page,
    'loading',
    async (shown) => {
      await expect(shown.getByRole('toolbar', { name: 'the computer' })).toContainText('Starting the desktop')
    },
    false,
  )
})

test('the Computer tab when the desktop couldn’t start', async ({ page }) => {
  await answer(page, {
    state: 'failed',
    taken_over: false,
    error: "Xvfb isn't installed, so there's no virtual desktop; install it (the xvfb package on Debian and Ubuntu)",
  })
  await shoot(
    page,
    'error',
    async (shown) => {
      await expect(panel(shown).getByRole('alert')).toContainText('The desktop couldn’t start')
    },
    false,
  )
})

test('the Computer tab with no desktop', async ({ page }) => {
  await answer(page, { state: 'off', taken_over: false })
  await shoot(
    page,
    'empty',
    async (shown) => {
      await expect(panel(shown)).toContainText('No desktop yet')
    },
    false,
  )
})

test('the person watches the desktop, takes it over and uses it, hands it back, and stops and starts it', async ({ page }) => {
  await open(page)
  const shown = panel(page)
  const screen = shown.getByRole('img', { name: /The desktop .* uses, live/ })
  await expect(screen.locator('img')).toHaveAttribute('src', /^blob:/)
  const actions = shown.getByRole('region', { name: 'Actions' })
  await expect(actions).toContainText('5 in this run')
  await expect(actions).toContainText('left_click (300, 250)')
  await expect(actions).toContainText('type "q3.csv"')

  await shown.getByRole('button', { name: 'Take over' }).click()
  const taken = shown.getByRole('application', { name: /your mouse and keys go to it/ })
  await expect(taken).toContainText('Your mouse and keys go to the desktop')
  await expect(page.getByRole('toolbar', { name: 'the computer' })).toContainText('You have it')
  // The window is at (100, 100), 400×300, on the 1280×800 screen: a click at (200, 150) in it.
  const box = await taken.boundingBox()
  if (!box) throw new Error('the live view has no box')
  const clicks = () => windowLog().match(/^click /gm)?.length ?? 0
  const before = clicks()
  await page.mouse.click(box.x + (300 * box.width) / 1280, box.y + (250 * box.height) / 800)
  await expect.poll(clicks).toBeGreaterThan(before)
  const [x, y] = windowLog()
    .split('\n')
    .findLast((line) => line.startsWith('click '))!
    .split(' ')
    .slice(1)
    .map(Number)
  expect(Math.abs(x - 200)).toBeLessThanOrEqual(3)
  expect(Math.abs(y - 150)).toBeLessThanOrEqual(3)
  await page.keyboard.type('hi')
  await expect.poll(windowLog).toContain('key 0x68\nkey 0x69')

  await shown.getByRole('button', { name: 'Return control' }).click()
  await expect(shown.getByRole('img', { name: /The desktop .* uses, live/ })).toBeVisible()
  await expect(page.getByRole('toolbar', { name: 'the computer' })).toContainText('Ready for')

  await page.getByRole('toolbar', { name: 'the computer' }).getByRole('button', { name: 'Stop' }).click()
  await expect(shown).toContainText('No desktop yet')
  await expect(shown.getByRole('region', { name: 'When it starts' })).toContainText('no network · checkout read-only')
  await shown.getByRole('button', { name: 'Start it now' }).click()
  await expect(shown.getByRole('img', { name: /The desktop .* uses, live/ })).toBeVisible({ timeout: 20_000 })
})
