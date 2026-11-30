import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render, screen, within } from '@testing-library/react'
import { afterEach, expect, test, vi } from 'vitest'
import type { OrgPolicy, Policy, WorkspaceView, WorkspacesView } from '../api'
import { WorkspacesSettings } from './Workspaces'

afterEach(() => {
  cleanup()
  vi.unstubAllGlobals()
})

function workspaceView(options: { policy?: Policy; org_policy?: OrgPolicy | null; agy_api_key?: boolean }): WorkspaceView {
  const policy = options.policy ?? {}
  return {
    workspace: {
      id: 'default',
      name: 'Personal',
      server: options.org_policy ? { url: options.org_policy.server, org: options.org_policy.org } : null,
      rules: [],
      defaults: {},
      env: {},
      policy,
    },
    org_policy: options.org_policy ?? null,
    waiting_for_policy: false,
    effective: { ...policy, ...options.org_policy?.policy },
    projects: [],
    agy_api_key: options.agy_api_key ?? false,
  }
}

function renderWorkspaces(view: WorkspaceView) {
  const payload: WorkspacesView = {
    default: view.workspace.id,
    saved: false,
    workspaces: [view],
    backends: [],
  }
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string) => {
      const json = (body: unknown) => new Response(JSON.stringify(body), { status: 200 })
      if (url.endsWith('/api/workspaces')) return json(payload)
      if (url.endsWith('/api/status')) return json({ servers: [] })
      if (url.endsWith('/api/agents')) return json({ agents: [] })
      if (url.endsWith('/api/design-systems')) return json([])
      if (url.endsWith('/api/plugins')) return json([])
      return new Response('{}', { status: 404 })
    }),
  )
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <WorkspacesSettings />
    </QueryClientProvider>,
  )
}

async function askAgentsRow() {
  const rules = await screen.findByRole('region', { name: 'Rules' })
  const label = within(rules).getByText('Agents they may ask')
  return label.closest('tr')!
}

test('flags Antigravity in danger with an explanation tooltip under Any agent when not on Gemini API key', async () => {
  renderWorkspaces(workspaceView({ policy: { agents: ['agy', 'claude', 'copilot'] }, agy_api_key: false }))
  const row = await askAgentsRow()
  const agy = within(row).getByRole('checkbox', { name: 'allows Antigravity' })
  const claude = within(row).getByRole('checkbox', { name: 'allows Claude Code' })

  // Sibling chips remain natively disabled; Antigravity stays focusable/hoverable with aria-disabled and danger mark.
  expect(claude).toBeDisabled()
  expect(agy).not.toBeDisabled()
  expect(agy).toHaveAttribute('aria-disabled', 'true')
  expect(agy).toHaveClass('bg-danger-tint', 'border-dashed')
  expect(agy.querySelector('svg')).toHaveClass('text-danger')
  expect(within(row).getByText('Any the workspace allows')).toBeInTheDocument()

  // Tooltip is linked by aria-describedby and opens on hover or focus, closing on leave or Escape.
  const tip = screen.getByRole('tooltip', { hidden: true })
  expect(agy).toHaveAttribute('aria-describedby', tip.id)
  expect(tip).toHaveClass('hidden')
  expect(tip).toHaveTextContent("Other agents can't ask Antigravity")
  expect(tip).toHaveTextContent('"modelProvider": "gemini"')

  fireEvent.mouseEnter(agy)
  expect(tip).not.toHaveClass('hidden')
  fireEvent.mouseLeave(agy)
  expect(tip).toHaveClass('hidden')

  fireEvent.focus(agy)
  expect(tip).not.toHaveClass('hidden')
  fireEvent.keyDown(agy, { key: 'Escape' })
  expect(tip).toHaveClass('hidden')

  // Clicking the flagged chip while under Any agent does not toggle ask policy into an unsaved draft.
  fireEvent.click(agy)
  expect(screen.queryByText('Unsaved changes')).toBeNull()
})

test('clears the Antigravity flag when Gemini API key mode is configured', async () => {
  renderWorkspaces(workspaceView({ policy: { agents: ['agy', 'claude'] }, agy_api_key: true }))
  const row = await askAgentsRow()
  const agy = within(row).getByRole('checkbox', { name: 'allows Antigravity' })

  expect(agy).toBeDisabled()
  expect(agy).not.toHaveClass('bg-danger-tint')
  expect(screen.queryByRole('tooltip', { hidden: true })).toBeNull()
})

test('clears the Antigravity flag when switching to Only these or disabling asks', async () => {
  renderWorkspaces(workspaceView({ policy: { agents: ['agy', 'claude'] }, agy_api_key: false }))
  const row = await askAgentsRow()
  expect(screen.getByRole('tooltip', { hidden: true })).toBeInTheDocument()

  // Switching to Only these lets the person opt Antigravity in explicitly.
  fireEvent.click(within(row).getByRole('radio', { name: 'only these agents' }))
  expect(screen.queryByRole('tooltip', { hidden: true })).toBeNull()
  const agy = within(row).getByRole('checkbox', { name: 'allows Antigravity' })
  expect(agy).not.toBeDisabled()
  expect(agy).not.toHaveAttribute('aria-disabled')
  fireEvent.click(agy)
  expect(agy).toHaveAttribute('aria-checked', 'true')

  // Back to Any agent restores the flag; setting Agents asking other agents to Never clears it.
  fireEvent.click(within(row).getByRole('radio', { name: 'any agent' }))
  expect(screen.getByRole('tooltip', { hidden: true })).toBeInTheDocument()
  const asksToggle = screen.getByRole('radiogroup', { name: 'agents asking other agents' })
  fireEvent.click(within(asksToggle).getByRole('radio', { name: 'Never' }))
  expect(screen.queryByRole('tooltip', { hidden: true })).toBeNull()
})

test('does not flag Antigravity when the workspace or org policy already excludes it', async () => {
  renderWorkspaces(workspaceView({ policy: { agents: ['copilot'] }, agy_api_key: false }))
  await askAgentsRow()
  expect(screen.queryByRole('tooltip', { hidden: true })).toBeNull()

  cleanup()
  renderWorkspaces(
    workspaceView({
      policy: {},
      org_policy: { org: 'acme', server: 'https://silt.acme.dev', policy: { asks: { agents: ['claude'] } } },
      agy_api_key: false,
    }),
  )
  const row = await askAgentsRow()
  const agy = within(row).getByRole('checkbox', { name: 'allows Antigravity' })
  expect(agy).toHaveAttribute('title', "acme doesn't allow it")
  expect(screen.queryByRole('tooltip', { hidden: true })).toBeNull()
})
