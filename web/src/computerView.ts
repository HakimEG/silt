import { useQuery } from '@tanstack/react-query'
import { api, type ComputerView } from './api'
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
