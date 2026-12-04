import { execFileSync } from 'node:child_process'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { type Page, expect, test } from '@playwright/test'
import { pick, runFixture, stopAgent, teardown } from './fixture'

const SILT = join(import.meta.dirname, '..', '..', 'target', 'debug', 'silt')

interface Fixture {
  ada: string
  work: string
  oss: string
  dir: string
}

let fixture: Fixture

// Each test goes on from what the ones before it set up, such as the Personal workspace: after a failure, a new
// worker's fixture would have none of it, so the rest don't run.
test.describe.configure({ mode: 'serial' })

test.beforeAll(() => {
  fixture = JSON.parse(runFixture('workspaces-fixture.sh') || '{}') as Fixture
})

test.afterAll(() => {
  const servers = ['work', 'oss'].map((server) => join(fixture.dir, `${server}.pid`))
  teardown(SILT, fixture.dir, [join(fixture.dir, 'ada', 'silt')], servers)
})

const host = (url: string) => new URL(url).host

/** Starts the fake agent in a new thread of the project whose name matches, then stops it. */
async function startIn(page: Page, project: RegExp, prompt: string) {
  await page.getByRole('navigation', { name: 'projects' }).getByRole('link', { name: 'New thread', exact: true }).click()
  const form = page.getByRole('form', { name: 'new thread' })
  await page.getByRole('button', { name: /^project:/ }).click()
  await page.getByRole('dialog', { name: 'Pick a project' }).getByRole('option', { name: project }).click()
  await form.getByLabel('first prompt').fill(prompt)
  await form.getByRole('radio', { name: 'Worktree' }).click()
  await pick(form, 'agent to start', { label: 'Fake agent' })
  await form.getByLabel('first prompt').press('Enter')
  await expect(page.getByText(new RegExp(`^Done: [\\s\\S]*${prompt}$`))).toBeVisible()
  await stopAgent(page)
}

test('each server is a workspace, and the sidebar shows only the threads of the one chosen', async ({ page }) => {
  await page.goto(fixture.ada)
  const switcher = page.getByRole('button', { name: /^workspace: / })
  const choose = async (name: string | RegExp) => {
    await switcher.click()
    await page.getByRole('dialog', { name: 'Switch workspace' }).getByRole('button', { name }).click()
  }
  await switcher.click()
  const workspaces = page.getByRole('dialog', { name: 'Switch workspace' })
  await expect(workspaces.getByRole('region', { name: /^On / })).toHaveCount(2)
  await expect(workspaces.getByRole('region', { name: /^On / }).first()).toHaveAccessibleName(`On ${host(fixture.work)}`)
  await page.keyboard.press('Escape')

  // The tools project's threads go to the open-source server; the app's to work, the default.
  await page.getByRole('link', { name: 'Settings', exact: true }).click()
  const tools = page.getByTestId('projects').getByRole('listitem', { name: 'tools' }).first()
  await tools.getByLabel('where tools syncs').selectOption(fixture.oss)
  await expect(page.getByText(/new threads of .* sync with/).first()).toBeVisible()
  await startIn(page, /app/, 'work on the app')
  await startIn(page, /tools/, 'work on the tools')

  const sidebar = page.getByRole('navigation', { name: 'projects' })
  await expect(sidebar).toContainText('work on the app')
  await expect(sidebar).toContainText('work on the tools')
  await choose(new RegExp(`^All of ${host(fixture.oss)}`))
  await expect(sidebar).toContainText('work on the tools')
  await expect(sidebar).not.toContainText('work on the app')
  await choose(new RegExp(`^All of ${host(fixture.work)}`))
  await expect(sidebar).toContainText('work on the app')
  await expect(sidebar).not.toContainText('work on the tools')
  await choose(/^This machine/)
  await expect(sidebar).not.toContainText('work on the')

  // The choice holds for the tab, across a reload.
  await page.reload()
  await expect(switcher).toHaveAccessibleName('workspace: this machine')
  await choose(/^Everything/)
  await expect(sidebar).toContainText('work on the tools')

  await switcher.click()
  await page.getByRole('button', { name: 'Connect another server' }).click()
  await expect(page.getByRole('dialog', { name: 'Connect another server' })).toContainText('silt auth login --server')
})

/** `silt` as Ada's machine runs it, in her clone of `project`. */
function ada(args: string[], project = 'app'): string {
  const home = join(fixture.dir, 'ada')
  return execFileSync(SILT, args, {
    cwd: join(home, project),
    encoding: 'utf8',
    env: { ...process.env, SILT_HOME: join(home, 'silt'), HOME: join(home, 'home'), CLAUDE_CONFIG_DIR: join(home, 'claude') },
  })
}

/** A screenshot for the pull request and the guide, when `SILT_SCREENSHOTS_DIR` asks for them. */
async function shoot(page: Page, name: string, height = 720) {
  const dir = process.env.SILT_SCREENSHOTS_DIR
  if (!dir) return
  await page.setViewportSize({ width: 1280, height })
  await page.screenshot({ path: join(dir, `${name}.png`) })
  await page.setViewportSize({ width: 1280, height: 720 })
}

test("workspaces keep work and personal apart, with the org's rules on work (ADR 0065)", async ({ page }) => {
  // acme on the work server, whose policy caps what agents do and keeps its projects there.
  execFileSync(SILT, ['server', 'user', 'admin', 'ada', '--data', join(fixture.dir, 'work')])
  ada(['org', 'create', 'acme'])
  ada(['org', 'policy', 'acme', '--agents', 'copilot', '--max-preset', 'ask_before_commands', '--home-locked'])
  ada(['workspace', 'new', 'Work', '--server', fixture.work, '--org', 'acme', '--folder', join(fixture.dir, 'ada', 'app')])
  ada(['workspace', 'new', 'Personal', '--server', fixture.oss, '--folder', join(fixture.dir, 'ada', 'tools'), '--default'])
  ada(['workspace', 'remove', 'default'])
  ada(['workspace', 'policy', 'Work', '--hide-other-workspaces', 'on'])
  ada(['workspace', 'env', 'Work', `CLAUDE_CONFIG_DIR=${join(fixture.dir, 'ada', 'work-claude')}`])
  await expect.poll(() => ada(['workspace', 'list']), { timeout: 15_000 }).toContain("acme's policy")
  expect(ada(['workspace', 'which'])).toContain('Work (by rule folder')

  await page.goto(fixture.ada)
  const switcher = page.getByRole('button', { name: /^workspace: / })
  await switcher.click()
  const workspaces = page.getByRole('dialog', { name: 'Switch workspace' })
  await expect(workspaces.getByRole('region', { name: 'Workspaces' }).getByRole('button')).toHaveCount(2)
  await expect(workspaces.getByRole('button', { name: /^Work/ })).toContainText("acme's rules")
  await shoot(page, '1-switcher')
  await workspaces.getByRole('button', { name: /^Work/ }).click()
  const sidebar = page.getByRole('navigation', { name: 'projects' })
  await expect(sidebar).toContainText('work on the app')
  await expect(sidebar).not.toContainText('work on the tools')

  await page.goto(`${new URL(fixture.ada).origin}/settings/workspaces${new URL(fixture.ada).hash}`)
  const settings = page.getByRole('region', { name: 'Workspaces' })
  await settings.getByRole('tab', { name: /Work/ }).click()
  await expect(settings.getByRole('region', { name: 'Rules' })).toContainText('acme on')
  await expect(settings.getByRole('region', { name: 'Rules' })).toContainText('Ask before commands')
  await expect(settings.getByLabel('server')).toBeDisabled()
  await shoot(page, '2-settings', 1900)

  await page.getByRole('link', { name: 'Projects', exact: true }).click()
  await expect(page.getByRole('region', { name: 'Work projects' })).toContainText('app')
  await expect(page.getByRole('region', { name: 'Personal projects' })).toContainText('tools')
  await shoot(page, '4-projects')

  await page.getByRole('link', { name: 'Orgs', exact: true }).click()
  await expect(page.getByRole('region', { name: "acme's policy" })).toContainText(
    'GitHub Copilot only · at most Ask before commands · home locked',
  )
  await shoot(page, '6-org-policy', 820)

  await sidebar.getByRole('link', { name: 'New thread', exact: true }).click()
  await page.getByRole('button', { name: /^project:/ }).click()
  await page.getByRole('dialog', { name: 'Pick a project' }).getByRole('option', { name: /app/ }).click()
  const line = page.getByLabel('workspace', { exact: true })
  await expect(line).toContainText('In Work')
  await expect(line).toContainText(
    "GitHub Copilot only · at most Ask before commands · other workspaces' files hidden · home locked",
  )
  await expect(page.getByRole('form', { name: 'new thread' })).toContainText('No agent installed here is allowed in Work')
  await shoot(page, '3-new-thread')

  // The daemon refuses what the page greys out, however it's asked.
  const [daemon, token] = fixture.ada.split('#token=')
  const refused = await page.request.post(`${new URL(daemon!).origin}/api/agents/start`, {
    headers: { authorization: `Bearer ${token}` },
    data: { agent: 'fake', clone: join(fixture.dir, 'ada', 'app'), prompt: 'hi' },
  })
  expect(refused.ok()).toBe(false)
  expect(await refused.text()).toContain("Fake agent isn't allowed in Work: acme's policy on")
})

test("a workspace's defaults pick the agent's model, and the project picker moves to a project by its first letter", async ({
  page,
}) => {
  await page.goto(`${new URL(fixture.ada).origin}/settings/workspaces${new URL(fixture.ada).hash}`)
  const settings = page.getByRole('region', { name: 'Workspaces' })
  await settings.getByRole('tab', { name: /Personal/ }).click()
  await settings.getByLabel('agent whose defaults to set').selectOption({ label: 'Fake agent' })
  await settings.getByLabel('default model for Fake agent').selectOption({ label: 'Smart' })
  await settings.getByRole('button', { name: 'Save workspaces' }).click()
  await expect(page.getByText('Workspaces saved')).toBeVisible()

  await page.getByRole('navigation', { name: 'projects' }).getByRole('link', { name: 'New thread', exact: true }).click()
  await page.getByRole('button', { name: /^project:/ }).click()
  const picker = page.getByRole('dialog', { name: 'Pick a project' })
  await page.keyboard.press('t')
  await expect(picker.getByRole('option', { name: /tools/ }).getByRole('button')).toBeFocused()
  await page.keyboard.press('ArrowUp')
  await expect(picker.getByRole('option', { name: /app/ }).getByRole('button')).toBeFocused()
  await page.keyboard.press('t')
  await expect(picker.getByRole('option', { name: /tools/ }).getByRole('button')).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page.getByRole('button', { name: 'project: tools' })).toBeVisible()
  const form = page.getByRole('form', { name: 'new thread' })
  await pick(form, 'agent to start', { label: 'Fake agent' })
  await expect(form.getByRole('button', { name: /^model and effort: Smart/ })).toBeVisible()
})

test("a record limit is set for a workspace and for a project, which can go back to its workspace's (ADR 0146)", async ({
  page,
}) => {
  const { origin, hash } = new URL(fixture.ada)
  await page.goto(`${origin}/settings/workspaces${hash}`)
  const settings = page.getByRole('region', { name: 'Workspaces' })
  await settings.getByRole('tab', { name: /Work/ }).click()
  const workspace = settings.getByRole('region', { name: 'Large files' })
  const limit = workspace.getByLabel("Work's record limit")
  await expect(workspace).toContainText('Unset: projects here take the default, 100 MiB.')
  await limit.fill('0')
  await expect(workspace.getByRole('alert')).toHaveText('The record limit is between 1 and 1048576 MiB, not 0.')
  await expect(settings.getByRole('button', { name: 'Save workspaces' })).toBeDisabled()
  await limit.fill('20')
  await expect(workspace).toContainText("Files over 20 MiB in Work's projects are kept by path and size.")
  await settings.getByRole('button', { name: 'Save workspaces' }).click()
  await expect(page.getByText('Workspaces saved')).toBeVisible()

  await page.goto(`${origin}/settings/projects${hash}`)
  const app = page.getByRole('listitem', { name: 'app' })
  const own = app.getByLabel("app's record limit")
  await expect(own).toHaveAttribute('placeholder', '20')
  await expect(app).toContainText("workspace Work's")
  await own.fill('0')
  await expect(app.getByRole('alert')).toHaveText('The record limit is between 1 and 1048576 MiB, not 0.')
  await own.fill('2048')
  await own.press('Enter')
  await expect(page.getByText("Saved app's record limit")).toBeVisible()
  await expect(app).toContainText("its own, above workspace Work's 20")
  await page.reload()
  await expect(own).toHaveValue('2048')
  await expect(page.getByText(/^Record limit: files over it are kept by path and size only/)).toBeVisible()

  await page.goto(`${origin}/settings/workspaces${hash}`)
  await settings.getByRole('tab', { name: /Work/ }).click()
  await expect(workspace).toContainText(
    "Files over 20 MiB in Work's projects are kept by path and size. app sets its own: 2048 MiB.",
  )
  await page.goto(`${origin}/settings/projects${hash}`)

  await app.getByRole('button', { name: "Use the workspace's" }).click()
  await expect(page.getByText("app takes its workspace's record limit")).toBeVisible()
  await expect(own).toHaveValue('')
  await expect(own).toHaveAttribute('placeholder', '20')
})

test("a workspace's sandbox reach and its plugins are set in its settings, and a plugin is on only where turned on (ADR 0093)", async ({
  page,
}) => {
  await page.goto(`${new URL(fixture.ada).origin}/settings/workspaces${new URL(fixture.ada).hash}`)
  const settings = page.getByRole('region', { name: 'Workspaces' })
  await settings.getByRole('tab', { name: /Personal/ }).click()

  const plugins = settings.getByRole('region', { name: 'Plugins its agents can use' })
  // Silt's own plugins are there from the start: Folders on everywhere, GitHub off until turned on.
  await expect(plugins).toContainText('Folders')
  await expect(plugins.getByLabel('silt.folders in Personal')).toBeChecked()
  await plugins.getByLabel('silt.github in Personal').click()
  await expect(plugins.getByLabel('silt.github in Personal')).toBeChecked()
  await expect.poll(() => ada(['plugin', 'list'])).toMatch(/silt\.github .*on in personal/)
  await settings.getByRole('tab', { name: /Work/ }).click()
  await expect(plugins.getByLabel('silt.github in Work')).not.toBeChecked()

  const reach = settings.getByRole('region', { name: 'What its agents can reach' })
  const sandbox = reach.getByLabel("Run its agents in Silt's sandbox")
  // Hiding other workspaces' files asks only for the agent's own sandbox, so what Silt's reaches waits for it.
  await expect(sandbox).not.toBeChecked()
  await expect(reach.getByRole('radio', { name: /No network/ })).toBeDisabled()
  await expect(reach.getByLabel('The GPU')).toBeDisabled()
  await sandbox.check()
  const isolation = reach.getByRole('radiogroup', { name: 'Isolation' })
  await expect(isolation.getByRole('radio', { name: /bubblewrap/ })).toBeChecked()
  await expect(isolation.getByRole('radio', { name: /Virtual machine/ })).toBeDisabled()
  await expect(reach.getByRole('radio', { name: /Full internet/ })).toBeChecked()
  await reach.getByRole('radio', { name: /No network/ }).check()
  await reach.getByLabel('The GPU').check()
  await settings.getByRole('button', { name: 'Save workspaces' }).click()
  await expect(page.getByText('Workspaces saved')).toBeVisible()
  await page.reload()
  await settings.getByRole('tab', { name: /Work/ }).click()
  await expect(sandbox).toBeChecked()
  await expect(reach.getByRole('radio', { name: /No network/ })).toBeChecked()
  await expect(reach.getByLabel('The GPU')).toBeChecked()
  await reach.scrollIntoViewIfNeeded()
  await shoot(page, '7-sandbox-settings', 1600)

  // A thread's Access tab says what its agent's sandbox reaches, to read rather than change, what reached the thread
  // through Silt, and the grants in force.
  await page
    .getByRole('navigation', { name: 'projects' })
    .getByRole('link', { name: /work on the app/ })
    .first()
    .click()
  await page.getByRole('tab', { name: 'Details' }).click()
  const next = page.getByRole('region', { name: 'this run' })
  await expect(next).toContainText('The next run')
  await expect(next).toContainText('None')
  await expect(next).toContainText('the GPU')
  await shoot(page, '8-sandbox-access')
  await expect(page.getByRole('region', { name: 'granted' })).toContainText('Nothing beyond each call you approve')
  await expect(page.getByRole('region', { name: 'plugin calls' })).toContainText('None yet')
})

test('Settings › Workspaces sets computer use, off until chosen (ADR 0161)', async ({ page }) => {
  await page.goto(`${new URL(fixture.ada).origin}/settings/workspaces${new URL(fixture.ada).hash}`)
  const settings = page.getByRole('region', { name: 'Workspaces' })
  await settings.getByRole('tab', { name: /Personal/ }).click()
  const reach = settings.getByRole('region', {
    name: 'What its agents can reach',
  })
  const computer = reach.getByRole('radiogroup', { name: 'Computer' })
  await expect(computer.getByRole('radio', { name: /^Off/ })).toBeChecked()
  await expect(computer.getByRole('radio', { name: /This machine's desktop/ })).toBeDisabled()
  await computer.getByRole('radio', { name: /A virtual desktop per thread/ }).check()
  await reach.getByLabel('Computer tools', { exact: true }).selectOption({ label: "Silt's" })
  await reach.getByLabel('Sync screenshots with the thread').check()
  await settings.getByRole('button', { name: 'Save workspaces' }).click()
  await expect(page.getByText('Workspaces saved')).toBeVisible()
  await page.reload()
  await settings.getByRole('tab', { name: /Personal/ }).click()
  await expect(computer.getByRole('radio', { name: /A virtual desktop per thread/ })).toBeChecked()
  await expect(reach.getByLabel('Computer tools', { exact: true })).toHaveValue('agnostic')
  await expect(reach.getByLabel('Sync screenshots with the thread')).toBeChecked()
  await expect(reach.getByLabel('Let agents use their own computer use')).not.toBeChecked()
  await expect
    .poll(() => ada(['workspace', 'list'], 'tools'))
    .toContain('computer use: a virtual desktop, Agnostic format, screenshots synced')
  await computer.scrollIntoViewIfNeeded()
  await shoot(page, '11-computer-settings', 1100)

  ada(
    ['workspace', 'policy', 'Personal', '--computer', 'off', '--computer-profile', 'auto', '--computer-sync-screenshots', 'off'],
    'tools',
  )
  await expect.poll(() => ada(['workspace', 'list'], 'tools')).not.toContain('computer use')
})

test("Settings › Plugins lists the plugins here, and a plugin's page sets what runs without asking (ADR 0104)", async ({
  page,
}) => {
  await page.goto(`${new URL(fixture.ada).origin}/settings/plugins${new URL(fixture.ada).hash}`)
  const plugins = page.getByRole('region', { name: 'Plugins', exact: true })
  for (const name of ['Folders', 'GitHub', 'GraphQL API', 'SSH commands', 'Local MCP', 'Remote MCP']) {
    await expect(plugins.getByRole('link', { name, exact: true })).toBeVisible()
  }
  await expect(plugins).toContainText("Only Silt's own plugins so far")
  await shoot(page, '9-plugins', 1100)

  await plugins.getByRole('button', { name: 'Add from git…' }).click()
  const adding = page.getByRole('dialog', { name: /Add a plugin/ })
  await adding.getByLabel('repository').fill(`file://${join(fixture.dir, 'nowhere')}#v1.0.0`)
  await adding.getByRole('button', { name: 'See what it gets' }).click()
  await expect(adding).toContainText('cloning it failed')
  await adding.getByRole('button', { name: 'Cancel' }).click()

  await plugins.getByRole('link', { name: 'GitHub', exact: true }).click()
  await expect(page.getByRole('region', { name: 'How it works' })).toBeVisible()
  const actions = page.getByRole('region', { name: 'What runs without asking' })
  const push = actions.getByLabel("Push a branch's rule")
  await expect(push).toHaveValue('ask')
  await push.selectOption('allow')
  // Once the daemon has the rule and the page has read it again.
  await expect(actions).toContainText('your rule', { timeout: 15_000 })
  await page.reload()
  await expect(push).toHaveValue('allow')
  await shoot(page, '10-plugin-page', 1800)
  await actions.getByRole('button', { name: 'reset' }).first().click()
  await expect(push).toHaveValue('ask')

  // A workspace's rules for folders its agents ask for, under the org's.
  await page.goto(`${new URL(fixture.ada).origin}/settings/workspaces${new URL(fixture.ada).hash}`)
  const settings = page.getByRole('region', { name: 'Workspaces' })
  await settings.getByRole('tab', { name: /Personal/ }).click()
  // Folders are given into Silt's sandbox, so the rules wait for it.
  await settings.getByRole('region', { name: 'What its agents can reach' }).getByLabel("Run its agents in Silt's sandbox").check()
  const rules = settings.getByLabel('folder rules')
  await rules.getByLabel('folder to add a rule for').fill('~/datasets')
  await rules.getByRole('button', { name: 'Add' }).click()
  await rules.getByLabel('answer for ~/datasets').selectOption('allow')
  await rules.getByLabel('folder to add a rule for').fill('~/.aws')
  await rules.getByRole('button', { name: 'Add' }).click()
  await rules.getByLabel('answer for ~/.aws').selectOption('never')
  await settings.getByRole('button', { name: 'Save workspaces' }).click()
  await expect(page.getByText('Workspaces saved')).toBeVisible()
  await expect.poll(() => ada(['workspace', 'list'], 'tools')).toContain('Personal')
  await page.reload()
  await settings.getByRole('tab', { name: /Personal/ }).click()
  await expect(rules.getByLabel('answer for ~/datasets')).toHaveValue('allow')
  await expect(rules.getByLabel('answer for ~/.aws')).toHaveValue('never')
  await rules.scrollIntoViewIfNeeded()
  await shoot(page, '11-folder-rules', 1600)
})

test('a plugin from git says when a newer version is out, asks for what it adds, and shows its calls (ADR 0104)', async ({
  page,
}) => {
  // Two builds of a third party's plugin, each offline in a sandbox.
  test.setTimeout(240_000)
  const repository = join(fixture.dir, 'probe-repo')
  execFileSync(join(import.meta.dirname, 'probe-repo.sh'), [repository])
  const home = join(fixture.dir, 'ada')
  // The real home, for the toolchain a sandboxed build is given.
  execFileSync(SILT, ['plugin', 'add', `file://${repository}#v1.0.0`, '--yes'], {
    cwd: join(home, 'app'),
    encoding: 'utf8',
    env: { ...process.env, SILT_HOME: join(home, 'silt') },
  })
  execFileSync(join(import.meta.dirname, 'probe-repo.sh'), [repository, 'bump'])

  await page.goto(`${new URL(fixture.ada).origin}/settings/plugins${new URL(fixture.ada).hash}`)
  const plugins = page.getByRole('region', { name: 'Plugins', exact: true })
  await expect(plugins.getByRole('link', { name: 'Probe', exact: true })).toBeVisible()
  const update = plugins.getByLabel('update to 1.1.0')
  await expect(update).toContainText('1.1.0 is out at v1.1.0; this is 1.0.0')
  await expect(update).toContainText('elsewhere.test')
  await update.scrollIntoViewIfNeeded()
  await shoot(page, '5-update-waiting', 900)

  await plugins.getByRole('link', { name: 'Probe', exact: true }).click()
  const status = page.getByRole('region', { name: 'Status' })
  await expect(status).toContainText('yes, offering')
  await expect(status).toContainText('none yet')
  await expect(page.getByRole('region', { name: 'Calls' })).toContainText('None yet')
  await page.getByLabel('update to 1.1.0').getByRole('button', { name: 'Agree and update' }).click()
  await expect(page.getByText('Updated test.probe to 1.1.0')).toBeVisible({ timeout: 180_000 })
  await expect(page.getByLabel('update to 1.1.0')).toHaveCount(0)
  expect(ada(['plugin', 'list'])).toContain('test.probe 1.1.0')
  await shoot(page, '6-plugin-status', 1400)
})

/** Whether this machine can make Silt's sandbox, which Folders gives folders into. */
function sandboxed(): boolean {
  try {
    execFileSync('bwrap', ['--ro-bind', '/', '/', 'true'])
    return true
  } catch {
    return false
  }
}

test('an agent asks for a folder on a card, and goes on with it once approved (ADR 0102)', async ({ page }) => {
  test.skip(!sandboxed(), "this machine can't make Silt's sandbox")
  test.setTimeout(120_000)
  const shared = join(fixture.dir, 'shared-lib')
  mkdirSync(shared, { recursive: true })
  writeFileSync(join(shared, 'notes.md'), 'kept\n')
  // Personal runs its agents in Silt's sandbox (set above); no network, which they don't need here.
  ada(['workspace', 'policy', 'Personal', '--silt-sandbox', 'on', '--network', 'none'], 'tools')

  await page.goto(fixture.ada)
  await page.getByRole('navigation', { name: 'projects' }).getByRole('link', { name: 'New thread', exact: true }).click()
  const form = page.getByRole('form', { name: 'new thread' })
  await page.getByRole('button', { name: /^project:/ }).click()
  await page.getByRole('dialog', { name: 'Pick a project' }).getByRole('option', { name: /tools/ }).click()
  await form.getByLabel('first prompt').fill(`Folder ${shared}`)
  await form.getByRole('radio', { name: 'Worktree' }).click()
  await pick(form, 'agent to start', { label: 'Fake agent' })
  await form.getByLabel('first prompt').press('Enter')

  // No folder rule names it, so it's asked, on a card Silt draws.
  const card = page.getByRole('group', { name: 'approval' }).first()
  await expect(card).toContainText('silt.folders', { timeout: 30_000 })
  await expect(card).toContainText(shared)
  await expect(card).toContainText('Prepared by the plugin, drawn by Silt')
  await shoot(page, '7-folder-request')
  await card.getByRole('button', { name: /^Approve/ }).click()

  // The agent is restarted in a sandbox with it, told what's there, and goes on.
  // Silt's note isn't the person's, so it isn't drawn, though the fake's answer quotes it.
  await expect(page.getByText(/^Done: /).nth(1)).toBeVisible({ timeout: 60_000 })
  await expect(page.getByText(/is now in your sandbox/)).toHaveCount(0)
  await page.getByRole('tab', { name: 'Details' }).click()
  const folders = page.getByRole('region', { name: 'folders' })
  await expect(folders).toContainText(shared)
  await shoot(page, '8-folder-granted')
  await folders.getByRole('button', { name: `unfolder ${shared}` }).click()
  await expect(folders).toHaveCount(0)
  await stopAgent(page)
})
