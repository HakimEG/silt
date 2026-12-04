import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  api,
  type AgentChoice,
  type Judge,
  type ResearchDefaults,
  type ResearchPolicy,
  type WorkspaceView,
  type WorkspacesView,
} from '../api'
import { isModel } from '../agentSettings'
import { judgeName } from '../judges'
import { keys, message } from '../query'
import { agentKey, agentRefused } from '../rules'
import { SETTINGS_HEADING } from '../settingsContext'
import { Icon, Switch, toast } from '../ui'
import { AgentMark } from './AgentMark'
import { ChipMenu, type ChipChoice } from './ChipMenu'
import { WorkspaceBadge } from './WorkspaceSwitcher'

const ROW = 'grid grid-cols-1 gap-2 border-b border-line-subtle px-4 py-3 last:border-b-0 md:grid-cols-[200px_minmax(0,1fr)]'
const AUTO = 'thread'

function idOf(judge: Judge | null | undefined): string {
  if (!judge || judge.kind === 'thread') return AUTO
  return `${judge.agent}/${judge.model ?? ''}`
}

function judgeOf(id: string): Judge | null {
  if (id === AUTO) return null
  const at = id.indexOf('/')
  const model = id.slice(at + 1)
  return { kind: 'agent', agent: id.slice(0, at), model: model || null }
}

/**
 * Settings › Research (ADR 0164): per-workspace routing for Lead, Workers, and
 * independent Verifier, default effort & parallel cap, search plugin, web
 * worker sandbox isolation, and MCP `silt_research` permission.
 */
export function ResearchSettings() {
  const queries = useQueryClient()
  const view = useQuery({ queryKey: keys.workspaces, queryFn: api.workspaces })
  const choices = useQuery({ queryKey: keys.agents, queryFn: api.agents })
  const pluginsQuery = useQuery({ queryKey: keys.plugins, queryFn: api.plugins })
  const agents = choices.data?.agents ?? []
  const plugins = pluginsQuery.data ?? []

  const updateWorkspace = (
    all: WorkspacesView,
    id: string,
    patchDefaults?: Partial<ResearchDefaults>,
    patchPolicy?: Partial<ResearchPolicy>,
  ) => {
    const workspaces = all.workspaces.map(({ workspace }) => {
      if (workspace.id !== id) return workspace
      return {
        ...workspace,
        defaults: patchDefaults
          ? { ...workspace.defaults, research: { ...(workspace.defaults.research ?? {}), ...patchDefaults } }
          : workspace.defaults,
        policy: patchPolicy
          ? { ...workspace.policy, research: { ...(workspace.policy.research ?? {}), ...patchPolicy } }
          : workspace.policy,
      }
    })
    api.setWorkspaces({ default: all.default, workspaces }).then(
      () => {
        void queries.invalidateQueries({ queryKey: keys.workspaces })
        toast('Research settings saved', 'ok')
      },
      (failure: unknown) => toast(message(failure), 'danger'),
    )
  }

  return (
    <section aria-label="Research" className="flex flex-col gap-5">
      <div className="flex flex-col gap-1">
        <h2 className={SETTINGS_HEADING}>Research</h2>
        <p className="text-sm text-fg-2">
          Deep Research decomposes open-ended questions into isolated parallel workers, builds a Source Ledger, synthesizes a
          report artifact, and verifies claims with deterministic checks plus an independent verifier. Every stage runs on your
          installed agents with no extra API keys.
        </p>
      </div>
      {!view.data ? (
        <p className="text-sm text-fg-2">Loading workspaces…</p>
      ) : (
        view.data.workspaces.map((shown) => (
          <WorkspaceResearchCard
            key={shown.workspace.id}
            shown={shown}
            agents={agents}
            plugins={plugins.map((p) => ({ id: p.installed.id, name: p.manifest?.name ?? p.installed.id }))}
            onPatch={(defaults, policy) => view.data && updateWorkspace(view.data, shown.workspace.id, defaults, policy)}
          />
        ))
      )}
      <p className="text-xs text-fg-2">
        Workspace and organization agent rules apply uniformly across all research stages (ADR 0157, ADR 0164). Start a run
        anytime from the composer&apos;s <span className="font-mono">+</span> menu.
      </p>
    </section>
  )
}

function WorkspaceResearchCard({
  shown,
  agents,
  plugins,
  onPatch,
}: {
  shown: WorkspaceView
  agents: AgentChoice[]
  plugins: { id: string; name: string }[]
  onPatch: (defaults?: Partial<ResearchDefaults>, policy?: Partial<ResearchPolicy>) => void
}) {
  const { workspace, org_policy: org, effective } = shown
  const defaults = workspace.defaults.research ?? {}
  const policy = workspace.policy.research ?? {}
  const orgResearch = org?.policy.research

  const verifierLocked = org && orgResearch?.verifier ? { judge: orgResearch.verifier, by: org.org } : null
  const sandboxLockedByOrg = orgResearch?.sandbox_web_workers === true
  const mcpLockedOffByOrg = orgResearch?.mcp_allowed === false
  const searchLockedByOrg = orgResearch?.search_plugin ?? null
  const orgMaxParallel = orgResearch?.max_parallel ?? null

  const buildAgentOptions = (automated: boolean, autoLabel: string): ChipChoice[] => [
    { id: AUTO, name: autoLabel, description: 'Chosen automatically from allowed agents' },
    ...agents.flatMap((agent) => {
      const group = {
        key: agent.id,
        heading: (
          <>
            <AgentMark agent={agent.id} name={agent.name} className="h-3 w-3" />
            {agent.name}
          </>
        ),
      }
      const key = agentKey(agent.id)
      const refused =
        agentRefused(shown, agent.id) ??
        (automated && effective.research?.agents && !effective.research.agents.includes(key)
          ? 'Not in this workspace’s allowed research agents'
          : undefined)
      const models = agent.settings.find(isModel)?.choices ?? []
      if (refused || models.length === 0) return [{ id: `${agent.id}/`, name: agent.name, refused, group }]
      return models.map((model) => ({ id: `${agent.id}/${model.id}`, name: model.name, group }))
    }),
  ]

  const effectiveSandbox = sandboxLockedByOrg || (defaults.sandbox_web_workers ?? policy.sandbox_web_workers ?? true)
  const effectiveMcpAllowed = !mcpLockedOffByOrg && (policy.mcp_allowed ?? true)
  const effectiveEffort = defaults.effort ?? 'standard'
  const effectiveParallel = Math.min(defaults.max_parallel ?? 4, orgMaxParallel ?? 8)
  const effectiveSearch = searchLockedByOrg ?? defaults.search_plugin ?? ''

  return (
    <section aria-label={`Research in ${workspace.name}`} className="flex flex-col gap-2">
      <h3 className="flex flex-wrap items-center gap-2 text-sm font-medium">
        <WorkspaceBadge name={workspace.name} size={20} />
        {workspace.name}
        <span className="font-mono text-2xs text-fg-2">{org ? `org ${org.org}` : workspace.id}</span>
        {effective.local_only && (
          <span className="inline-flex items-center gap-1 rounded-sm bg-surface-2 px-1.5 py-0.5 font-mono text-2xs text-fg-2">
            <Icon name="lock" className="h-3 w-3" />
            Local only · web search off
          </span>
        )}
      </h3>

      <div className="overflow-hidden rounded-md border border-line bg-elevated text-sm">
        {/* Lead & Writer */}
        <div className={ROW}>
          <div className="flex flex-col">
            <span>Lead &amp; writer</span>
            <span className="text-2xs text-fg-3">Plans sub-questions and drafts the final report</span>
          </div>
          <div>
            <ChipMenu
              label={`Lead agent in ${workspace.name}`}
              value={idOf(defaults.lead)}
              ghost={false}
              heading="Lead & writer"
              trigger={defaults.lead ? judgeName(defaults.lead, agents) : 'Workspace default agent'}
              options={buildAgentOptions(false, 'Workspace default agent')}
              onChange={(id) => onPatch({ lead: judgeOf(id) })}
            />
          </div>
        </div>

        {/* Workers */}
        <div className={ROW}>
          <div className="flex flex-col">
            <span>Workers</span>
            <span className="text-2xs text-fg-3">Parallel isolated subagents investigating each angle</span>
          </div>
          <div>
            <ChipMenu
              label={`Worker agent in ${workspace.name}`}
              value={idOf(defaults.worker)}
              ghost={false}
              heading="Research workers"
              trigger={defaults.worker ? judgeName(defaults.worker, agents) : 'Auto (same as lead)'}
              options={buildAgentOptions(true, 'Auto (same as lead)')}
              onChange={(id) => onPatch({ worker: judgeOf(id) })}
            />
          </div>
        </div>

        {/* Independent Verifier */}
        <div className={ROW}>
          <div className="flex flex-col">
            <span>Verifier (Critic)</span>
            <span className="text-2xs text-fg-3">Audits claims against cached sources; cross-model preferred</span>
          </div>
          <div className="flex flex-col gap-1">
            {verifierLocked ? (
              <span className="inline-flex h-7 w-fit items-center gap-1.5 rounded-sm border border-line bg-surface-1 px-2 text-xs text-fg-2">
                <Icon name="lock" className="h-3 w-3" />
                {judgeName(verifierLocked.judge, agents)} (set by {verifierLocked.by})
              </span>
            ) : (
              <div>
                <ChipMenu
                  label={`Verifier agent in ${workspace.name}`}
                  value={idOf(defaults.verifier)}
                  ghost={false}
                  heading="Independent verifier"
                  trigger={defaults.verifier ? judgeName(defaults.verifier, agents) : 'Auto (different model family)'}
                  options={buildAgentOptions(true, 'Auto (different model family)')}
                  onChange={(id) => onPatch({ verifier: judgeOf(id) })}
                />
              </div>
            )}
          </div>
        </div>

        {/* Default effort & parallel cap */}
        <div className={ROW}>
          <div className="flex flex-col">
            <span>Default effort &amp; concurrency</span>
            <span className="text-2xs text-fg-3">
              {orgMaxParallel ? `Capped at ${orgMaxParallel} concurrent workers by ${org?.org}` : 'Controls worker fan-out'}
            </span>
          </div>
          <div className="flex flex-wrap items-center gap-3">
            <select
              aria-label={`Default research effort in ${workspace.name}`}
              value={effectiveEffort}
              onChange={(event) => onPatch({ effort: event.target.value })}
              className="h-7 rounded-sm border border-line bg-surface-1 px-2 text-xs text-fg-1"
            >
              <option value="quick">Quick</option>
              <option value="standard">Standard</option>
              <option value="thorough">Thorough</option>
            </select>
            <label className="flex items-center gap-1.5 text-xs text-fg-2">
              <span>Max parallel</span>
              <select
                aria-label={`Max parallel workers in ${workspace.name}`}
                value={effectiveParallel}
                onChange={(event) => onPatch({ max_parallel: Number(event.target.value) })}
                className="h-7 rounded-sm border border-line bg-surface-1 px-2 text-xs text-fg-1"
              >
                {[1, 2, 3, 4, 6, 8]
                  .filter((n) => !orgMaxParallel || n <= orgMaxParallel)
                  .map((n) => (
                    <option key={n} value={n}>
                      {n}
                    </option>
                  ))}
              </select>
            </label>
          </div>
        </div>

        {/* Search provider plugin */}
        <div className={ROW}>
          <div className="flex flex-col">
            <span>Web search plugin</span>
            <span className="text-2xs text-fg-3">Optional Silt search plugin handed to public web workers</span>
          </div>
          <div>
            {searchLockedByOrg ? (
              <span className="inline-flex h-7 items-center gap-1.5 rounded-sm border border-line bg-surface-1 px-2 text-xs text-fg-2">
                <Icon name="lock" className="h-3 w-3" />
                {searchLockedByOrg} (set by {org?.org})
              </span>
            ) : (
              <select
                aria-label={`Web search plugin in ${workspace.name}`}
                value={effectiveSearch}
                disabled={effective.local_only}
                onChange={(event) => onPatch({ search_plugin: event.target.value || null })}
                className="h-7 rounded-sm border border-line bg-surface-1 px-2 text-xs text-fg-1 disabled:opacity-50"
              >
                <option value="">Agent built-in web search + Silt clean fetch</option>
                {plugins.map((plugin) => (
                  <option key={plugin.id} value={plugin.id}>
                    {plugin.name} ({plugin.id})
                  </option>
                ))}
              </select>
            )}
          </div>
        </div>

        {/* Sandbox web workers */}
        <div className={ROW}>
          <div className="flex flex-col">
            <span>Isolate public web workers</span>
            <span className="text-2xs text-fg-3">
              Run web workers inside Silt&apos;s sandbox with no repo mount or private plugins
            </span>
          </div>
          <div className="flex items-center gap-2">
            <Switch
              label={`Isolate public web workers in ${workspace.name}`}
              on={effectiveSandbox}
              disabled={sandboxLockedByOrg}
              onChange={(checked) => onPatch({ sandbox_web_workers: checked }, { sandbox_web_workers: checked })}
            />
            {sandboxLockedByOrg && (
              <span className="inline-flex items-center gap-1 text-2xs text-fg-3">
                <Icon name="lock" className="h-3 w-3" />
                Required by {org?.org}
              </span>
            )}
          </div>
        </div>

        {/* MCP invocation */}
        <div className={ROW}>
          <div className="flex flex-col">
            <span>Agents may start research</span>
            <span className="text-2xs text-fg-3">Allow running agents to invoke the silt_research MCP tool</span>
          </div>
          <div className="flex items-center gap-2">
            <Switch
              label={`Allow agents to start research in ${workspace.name}`}
              on={effectiveMcpAllowed}
              disabled={mcpLockedOffByOrg}
              onChange={(checked) => onPatch(undefined, { mcp_allowed: checked })}
            />
            {mcpLockedOffByOrg && (
              <span className="inline-flex items-center gap-1 text-2xs text-fg-3">
                <Icon name="lock" className="h-3 w-3" />
                Disabled by {org?.org}
              </span>
            )}
          </div>
        </div>
      </div>
    </section>
  )
}
