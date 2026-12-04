import { type AgentChoice, type WorkspaceView } from '../api'
import { computerGets, computerRule, mayAddComputer, profileOf } from '../computer'
import { hosted } from '../served'
import { Button, Icon, Popover, cx } from '../ui'
import { GHOST_CHIP } from './ChipSelect'

/**
 * Computer use in a thread's composer, beside the sandbox chip (ADR 0161): an icon on its own while the thread has it,
 * whose menu says what the agent gets, opens the Computer tab and removes it. A running agent keeps the tools it started
 * with, so a change offers to restart it, which resumes its session.
 */
export function ComputerChip({
  workspace,
  added,
  agent,
  running,
  onOpen,
  onChange,
  scope = 'thread',
}: {
  workspace: WorkspaceView | undefined
  /** The thread's own choice. */
  added: boolean
  /** The agent it's for, by id and name. */
  agent: Pick<AgentChoice, 'id' | 'name'> | null
  /** The agent running now and whether it started with the computer tools, if one runs. */
  running?: { name: string; computer: boolean; onRestart: () => void } | null
  /** Opens the thread's Computer tab; none before the thread exists. */
  onOpen?: () => void
  onChange: (added: boolean) => void
  scope?: 'thread' | 'chat'
}) {
  const pending = Boolean(running && running.computer !== added)
  if (hosted() || !(added || pending)) return null
  const policy = workspace?.effective
  const rule = policy ? computerRule(policy) : null
  const allowed = policy ? mayAddComputer(policy) : true
  const profile = profileOf(policy?.computer_profile ?? null, agent?.id)
  const host = rule?.computer === 'host' && !policy?.silt_sandbox
  const who = running?.name ?? agent?.name ?? ''
  const title = !allowed
    ? `Computer use · off in ${workspace?.workspace.name}'s rules`
    : host
      ? 'Computer use · a virtual desktop, and your desktop app by app'
      : 'Computer use · a virtual desktop in a sandbox of its own'
  return (
    <Popover
      label="computer use"
      triggerLabel="computer use"
      triggerTitle={title}
      triggerValue={added ? 'on' : 'off'}
      triggerClassName={cx(GHOST_CHIP, 'relative px-1.5 aria-expanded:bg-surface-2')}
      panelClassName="w-72 p-1"
      trigger={
        <>
          <Icon name="pointer" className={cx('h-4 w-4', allowed ? 'text-accent-fg' : 'text-fg-3')} />
          {pending && (
            <span
              aria-label="changed for its next start"
              className="absolute top-1 right-0.5 h-1.5 w-1.5 rounded-full bg-accent ring-2 ring-bg"
            />
          )}
        </>
      }
    >
      {(close) => (
        <div className="flex flex-col">
          {pending && running && (
            <div className="m-1 flex flex-col gap-2 rounded-md bg-warn-tint px-2.5 py-2 text-xs text-fg-1">
              <span className="flex items-start gap-2">
                <Icon name="reload" className="mt-0.5 h-3.5 w-3.5 shrink-0 text-warn-fg" />
                <span>
                  {added
                    ? `${running.name} started without the computer tools. They arrive when it restarts; the ${scope} keeps everything.`
                    : `${running.name} still lists the computer tools, which now refuse its calls. They go when it restarts; the ${scope} keeps everything.`}
                </span>
              </span>
              <span className="flex gap-1.5 pl-5.5">
                <Button
                  size="sm"
                  variant="primary"
                  onClick={() => {
                    close()
                    running.onRestart()
                  }}
                >
                  Restart {running.name}
                </Button>
                <Button size="sm" onClick={close}>
                  At its next start
                </Button>
              </span>
            </div>
          )}
          <p className="m-0 px-2.5 pt-1.5 pb-1 text-xs text-fg-2">
            {allowed
              ? computerGets(who, profile, host)
              : `${workspace?.workspace.name}'s rules keep computer use off now, so ${who || 'the agent'} gets none; an owner of the workspace can allow it in Settings › Workspaces.`}
          </p>
          <ul role="menu" aria-label="computer use" className="m-0 list-none p-0">
            {onOpen && added && (
              <li role="none">
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    close()
                    onOpen()
                  }}
                  className="flex w-full items-center gap-2.5 rounded-sm px-2.5 py-1 text-left text-sm whitespace-nowrap text-fg-1 hover:bg-surface-2 focus:bg-surface-2 max-md:min-h-11"
                >
                  <Icon name="pointer" className="h-4 w-4 shrink-0 text-fg-2" />
                  <span className="flex-1">Open the Computer tab</span>
                </button>
              </li>
            )}
            <li role="none" className={cx(onOpen && added && 'mt-1 border-t border-line pt-1')}>
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  close()
                  onChange(!added)
                }}
                className={cx(
                  'flex w-full items-center gap-2.5 rounded-sm px-2.5 py-1 text-left text-sm whitespace-nowrap hover:bg-surface-2 focus:bg-surface-2 max-md:min-h-11',
                  added ? 'text-danger' : 'text-fg-1',
                )}
              >
                <Icon name={added ? 'x' : 'pointer'} className={cx('h-4 w-4 shrink-0', !added && 'text-fg-2')} />
                <span className="flex-1">{added ? 'Remove computer use' : 'Keep computer use'}</span>
              </button>
            </li>
          </ul>
        </div>
      )}
    </Popover>
  )
}
