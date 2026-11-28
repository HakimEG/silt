// A binary file both sides of a merge request changed (#329): the request lists it, approving waits for a side to
// be picked, and the merge keeps that side's bytes. With SILT_SCREENSHOTS set to a folder, it keeps pictures of each
// state for the pull request.
import { execFileSync } from 'node:child_process'
import { readFileSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import { type Page, expect, test } from '@playwright/test'
import { type Fixture, runFixture, SILT } from './fixture'

type World = Fixture & { mr: string }

let world: World | undefined

if (process.env.SILT_SCREENSHOTS) test.use({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2 })

test.afterEach(() => {
  if (!world) return
  execFileSync(SILT, ['daemon', 'stop'], { env: { ...process.env, SILT_HOME: world.siltHome } })
  rmSync(world.work, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 })
  world = undefined
})

/** Pictures of the page as it is, light and dark, wide and at a phone's width, when asked for. */
async function picture(page: Page, name: string): Promise<void> {
  const folder = process.env.SILT_SCREENSHOTS
  if (!folder) return
  for (const scheme of ['light', 'dark'] as const) {
    await page.emulateMedia({ colorScheme: scheme })
    // Buttons ease into the new colours; a picture mid-way shows them blank.
    await page.waitForTimeout(300)
    await page.screenshot({ path: join(folder, `binary-${name}-${scheme}.png`) })
  }
  const wide = page.viewportSize()!
  await page.setViewportSize({ width: 390, height: 844 })
  await page.getByTestId('binary-conflicts').scrollIntoViewIfNeeded()
  await page.screenshot({ path: join(folder, `binary-${name}-phone.png`) })
  await page.getByRole('region', { name: 'approval' }).scrollIntoViewIfNeeded()
  await page.screenshot({ path: join(folder, `binary-${name}-phone-decision.png`) })
  await page.setViewportSize(wide)
  await page.emulateMedia({ colorScheme: 'light' })
}

test('a binary both sides changed waits for a side, and the merge keeps it', async ({ page }) => {
  world = JSON.parse(runFixture('binary-fixture.sh', { ...process.env, SILT_ASK_AGENTS: '0' })) as World
  await page.goto(world.url)
  await page.getByRole('link', { name: 'Merge requests' }).click()
  await page.getByTestId('merge-requests').getByRole('link', { name: 'A new logo' }).click()
  const note = page.getByTestId('binary-conflicts')
  await expect(note).toContainText('assets/logo.png')
  await expect(note.getByRole('radio', { name: /Fork’s 24 KB/ })).toBeVisible()
  await expect(note.getByRole('radio', { name: /Target’s 19 KB/ })).toBeVisible()
  const decision = page.getByRole('region', { name: 'approval' })
  await expect(decision).toContainText('Pick a side for 1 binary file')
  const approve = decision.getByRole('button', { name: 'Approve and merge' })
  await expect(approve).toBeDisabled()
  await picture(page, 'unpicked')

  await note.getByRole('radio', { name: /Fork’s/ }).click()
  await expect(note.getByRole('radio', { name: /Fork’s/ })).toHaveAttribute('aria-checked', 'true')
  await expect(decision).toContainText('Sides picked')
  await expect(decision).toContainText('It keeps the fork’s assets/logo.png.')
  await picture(page, 'picked')

  await approve.click()
  await expect(page.getByTestId('mr-status')).toHaveText('approved')
  await expect(note).toContainText('kept the fork’s')
  await expect(decision).toContainText('It kept the fork’s assets/logo.png.')
  await expect.poll(() => readFileSync(join(world!.work, 'repo', 'assets', 'logo.png'), 'latin1').at(-1)).toBe('f')
  await picture(page, 'merged')
})
