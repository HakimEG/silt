import { useQuery, useQueryClient } from '@tanstack/react-query'
import { api, type ComputerView, type WorkspaceView } from './api'
import { mayAddComputer } from './computer'
import type { MenuItem } from './ui'
import { keys } from './query'
import { hosted } from './served'

/** The thread's desktop (ADR 0161), polled often while it starts or runs; none where the server hosts the app. */
export function useComputer(thread: string): ComputerView | undefined {
  const query = useQuery({
    queryKey: keys.computer(thread),
    queryFn: () => api.computer(thread),
    enabled: !hosted(),
    refetchInterval: (query) => {
      const state = query.state.data?.state
      return state === 'starting' || state === 'running' ? 1000 : 5000
    },
  })
  return query.data
}

/** Whether the thread added computer use (ADR 0161), and adding or removing it for its agent's next start. */
export function useComputerChoice(thread: string) {
  const queries = useQueryClient()
  const query = useQuery({
    queryKey: keys.computerChoice(thread),
    queryFn: () => api.live(thread).then((live) => live.computer ?? false),
    enabled: !hosted(),
  })
  const set = (added: boolean) =>
    api.setComputer(thread, added).then(() => {
      queries.setQueryData(keys.computerChoice(thread), added)
      return queries.invalidateQueries({ queryKey: keys.computer(thread) })
    })
  return { added: query.data ?? false, set }
}

/**
 * The + menu's item that adds computer use to a thread (ADR 0161), greyed out where its workspace's rules keep it off;
 * none once added, or where the hosted app can't start agents.
 */
export function addComputerItem(workspace: WorkspaceView | undefined, added: boolean, onAdd: () => void): MenuItem[] {
  if (hosted() || added || !workspace) return []
  const name = workspace.workspace.name
  const allowed = mayAddComputer(workspace.effective)
  return [
    {
      label: 'Add computer use',
      icon: 'pointer',
      divided: true,
      disabled: !allowed,
      hint: allowed ? undefined : `off in ${name}'s rules`,
      title: allowed
        ? "Gives the agent the computer tools, on a virtual desktop of this thread's own"
        : `${name}'s rules keep computer use off; an owner of the workspace can allow it in Settings › Workspaces`,
      onSelect: onAdd,
    },
  ]
}
