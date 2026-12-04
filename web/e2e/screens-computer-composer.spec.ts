// Computer use per thread (ADR 0161): added from the composer's + menu, greyed out where the workspace's rules keep it
// off, its chip's menu, and a change while the agent runs offering to restart it; with their screen references.

import { writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { type Page, expect, test } from '@playwright/test'
import type { WorkspacesView } from '../src/api'
import { runFixture, teardown } from './fixture'

const SILT = process.env.SILT ?? join(import.meta.dirname, '..', '..', 'target', 'debug', 'silt')

let world: { url: string; thread: string; id: string; work: string; window: string }
let started: number

test.beforeAll(() => {
  started = Date.now()
  world = JSON.parse(runFixture('computer-fixture.sh') || '{}') as typeof world
  const agent = join(import.meta.dirname, '..', '..', 'target', 'debug', 'silt-fake-agent')
  writeFileSync(join(world.work, 'silt', 'agents.json'), JSON.stringify([{ id: 'fake', name: 'Fake agent', command: agent }]))
})

test.afterAll(() => {
  teardown(SILT, world.work, [join(world.work, 'silt')])
})

/** Asks the daemon as the page does, with its token. */
async function ask(page: Page, method: string, path: string, body?: unknown) {
  return page.evaluate(
    async ([method, path, body]) => {
      const response = await fetch(path, {
        method,
        headers: {
          Authorization: `Bearer ${sessionStorage.getItem('silt-token')}`,
          'Content-Type': 'application/json',
          'X-Silt-Request': '1',
        },
        body: body === undefined ? undefined : JSON.stringify(body),
      })
      if (!response.ok) throw new Error(await response.text())
      return (await response.json()) as unknown
    },
    [method, path, body] as const,
  )
}

async function open(page: Page) {
  await page.clock.setFixedTime(started)
  await page.goto(world.url)
  await page.goto(new URL(`/t/${world.thread}`, world.url).href)
  await expect(page.getByRole('button', { name: 'add to the prompt' })).toBeVisible()
}

const setComputer = (page: Page, added: boolean) => ask(page, 'POST', `/api/threads/${world.thread}/agent/computer`, { added })

/** The workspaces as the daemon would answer with computer use off in their rules. */
async function rulesOff(page: Page) {
  await page.route('**/api/workspaces', async (route) => {
    if (route.request().method() !== 'GET') return route.continue()
    const real = (await (await route.fetch()).json()) as WorkspacesView
    for (const view of real.workspaces) view.effective = { ...view.effective, computer: 'off', computer_builtin: false }
    await route.fulfill({ json: real })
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
    await expect(page).toHaveScreenshot(`computer-use-${name}-${variant.name}.png`, shotOptions(page))
  }
}

const plus = (page: Page) => page.getByRole('button', { name: 'add to the prompt' })
const item = (page: Page) =>
  page.getByRole('menu', { name: 'add to the prompt' }).getByRole('menuitem', { name: /Add computer use/ })
const chip = (page: Page) => page.getByRole('button', { name: 'computer use', exact: true })

test('a thread adds computer use from the + menu, its chip says what the agent gets, and a change while it runs offers a restart', async ({
  page,
}) => {
  // Sixteen screens, each opened afresh, and an agent restarted: more than the default time on a busy runner.
  test.slow()
  await open(page)
  // The fixture's desktop runs; a thread without computer use has none.
  await ask(page, 'POST', `/api/threads/${world.thread}/computer`, { control: 'stop' })
  await setComputer(page, false)

  // Off in the thread: no chip and no Computer tab, and + offers to add it.
  await shoot(page, 'add', async (shown) => {
    await expect(chip(shown)).toHaveCount(0)
    await plus(shown).click()
    await expect(item(shown)).toBeEnabled()
    await item(shown).hover()
  })
  await expect(page.getByRole('tab', { name: /^Computer/ })).toHaveCount(0)

  await rulesOff(page)
  await shoot(page, 'blocked', async (shown) => {
    await plus(shown).click()
    await expect(item(shown)).toBeDisabled()
    await expect(item(shown)).toContainText("off in Default's rules")
    await expect(item(shown)).toHaveAttribute('title', /Settings › Workspaces/)
  })
  await page.unrouteAll()

  // Added: the chip shows, and its menu opens the Computer tab.
  await page.setViewportSize({ width: 1440, height: 900 })
  await open(page)
  await plus(page).click()
  await item(page).click()
  await expect(chip(page)).toBeVisible()
  await expect
    .poll(() => ask(page, 'GET', `/api/threads/${world.thread}/live`).then((live) => (live as { computer: boolean }).computer))
    .toBe(true)
  await chip(page).click()
  await page.getByRole('menuitem', { name: 'Open the Computer tab' }).click()
  await expect(page.getByRole('tab', { name: /^Computer/ })).toHaveAttribute('aria-selected', 'true')

  await shoot(page, 'chip-menu', async (shown) => {
    await chip(shown).click()
    await expect(shown.getByRole('menuitem', { name: 'Remove computer use' })).toBeVisible()
    await expect(shown.getByText(/gets the computer tools in Silt's own format, on a virtual desktop/)).toBeVisible()
  })

  // Added while the agent runs: it keeps the tools it started with until it restarts.
  await setComputer(page, false)
  await ask(page, 'POST', '/api/agents/start', { agent: 'fake', thread: world.thread })
  await expect
    .poll(() =>
      ask(page, 'GET', `/api/threads/${world.thread}/live`).then(
        (live) => (live as { agent: { state: string } | null }).agent?.state,
      ),
    )
    .toBe('idle')
  await setComputer(page, true)
  await shoot(page, 'pending', async (shown) => {
    await expect(chip(shown).getByLabel('changed for its next start')).toBeVisible()
    await chip(shown).click()
    await expect(shown.getByText('Fake agent started without the computer tools.')).toBeVisible()
    await expect(shown.getByRole('button', { name: 'At its next start' })).toBeVisible()
  })

  await restartTakesItIn(page)
})

/** Restarting takes the change in: the agent comes back with the tools, and the dot goes. */
async function restartTakesItIn(page: Page) {
  await page.getByRole('button', { name: 'Restart Fake agent' }).click()
  await expect
    .poll(
      () =>
        ask(page, 'GET', `/api/threads/${world.thread}/live`).then(
          (live) => (live as { agent: { state: string; computer: boolean; error: string | null } | null }).agent,
        ),
      { timeout: 30_000 },
    )
    .toMatchObject({ state: 'idle', computer: true })
  await expect(chip(page).getByLabel('changed for its next start')).toHaveCount(0)
  await ask(page, 'POST', `/api/threads/${world.thread}/agent/stop`)
}
