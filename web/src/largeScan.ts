import { useQuery } from '@tanstack/react-query'
import { type LargeScan, api } from './api'
import { sizeOf } from './handoff'
import { keys } from './query'
import { hosted } from './served'

/** The daemon's warnings, asked now and then: a scan's warning comes while capture goes on. */
export function useLargeScans() {
  return useQuery({
    queryKey: keys.largeScans,
    queryFn: api.largeScans,
    enabled: !hosted(),
    refetchInterval: 15_000,
    retry: false,
  })
}

/** A count as people read it: `41,203`. */
export function count(n: number): string {
  return n.toLocaleString('en-US')
}

export function filesOf(n: number): string {
  return n === 1 ? '1 file' : `${count(n)} files`
}

/** The card's first line: what one scan took in. */
export function scanHead(scan: LargeScan): string {
  return `One scan took in ${count(scan.files)} new ${scan.files === 1 ? 'file' : 'files'}, ${sizeOf(scan.bytes)}`
}

/** The warning for `thread`, whose id the route may give whole or by its end. */
export function scanOf(scans: LargeScan[] | undefined, thread: string): LargeScan | undefined {
  return scans?.find((scan) => scan.thread === thread || scan.thread.endsWith(thread))
}

/** A project's warning: the largest of its threads'. */
export function projectScan(scans: LargeScan[] | undefined, repo: string): LargeScan | undefined {
  return scans?.filter((scan) => scan.repo === repo).sort((a, b) => b.files - a.files)[0]
}
