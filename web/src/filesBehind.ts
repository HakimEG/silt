import { useQuery } from '@tanstack/react-query'
import { type FilesBehind, api } from './api'
import { filesOf } from './largeScan'
import { keys } from './query'

/** How far behind this machine is in recording the thread's files (ADR 0169). The page hears when it changes; it asks
 * again by itself too, often while behind, as a long listing says nothing until it ends. */
export function useFilesBehind(thread: string) {
  return useQuery({
    queryKey: keys.filesBehind(thread),
    queryFn: () => api.filesBehind(thread),
    refetchInterval: (query) => (behindNote(query.state.data) ? 2_000 : 15_000),
    retry: false,
  })
}

/** What the Changes tab says while files are behind: the count once there is one. Nothing when caught up. */
export function behindNote(behind: FilesBehind | undefined): { count?: string; before: string; after: string } | undefined {
  if (!behind) return undefined
  if (behind.files > 0) {
    const [count, ...noun] = filesOf(behind.files).split(' ')
    return { before: 'Recording ', count, after: ` ${noun.join(' ')}. ${SO_FAR}` }
  }
  if (behind.looking) return { before: `Looking for changes in this thread\u2019s files. ${SO_FAR}`, after: '' }
  return undefined
}

const SO_FAR = 'The changes here are those recorded so far.'
