import { useQuery } from '@tanstack/react-query'
import { Fragment, useState } from 'react'
import { api, type Resumed, type Reverted, type Unrestorable, type Unrestored } from '../api'
import { sizeOf } from '../mediaInfo'
import { Icon } from '../ui'

/** How many of the files left as they are a toast names before "N more". */
const LISTED = 3

/** Files revert or a fork left as they are, as the turn's content wasn't there to write (ADR 0146). */
export function UnrestoredList({ files }: { files: Unrestored[] }) {
  const [all, setAll] = useState(false)
  const shown = all ? files : files.slice(0, LISTED)
  return (
    <>
      <span className="flex flex-col font-mono text-2xs">
        {shown.map((file) => (
          <span key={file.path} className="break-all">
            {file.path} {file.size !== null && <span className="text-fg-3">{sizeOf(file.size)}</span>}
          </span>
        ))}
      </span>
      {!all && files.length > LISTED && (
        <button type="button" className="self-start text-xs text-accent-fg hover:text-fg-1" onClick={() => setAll(true)}>
          {files.length - LISTED} more
        </button>
      )}
    </>
  )
}

/** The files left as they are, a group for each reason, each named by what follows it: `left as is`. */
function ByWhy({ files, then }: { files: Unrestored[]; then: string }) {
  const groups: [Unrestorable, string][] = [
    ['unrecorded', `Not recorded, ${then}:`],
    ['not_kept', `Not kept, ${then}:`],
    ['missing', 'Not on this machine, left as is:'],
  ]
  return groups.map(([why, said]) => {
    const these = files.filter((file) => file.why === why)
    if (these.length === 0) return null
    return (
      <Fragment key={why}>
        <span className="text-xs text-fg-2">{said}</span>
        <UnrestoredList files={these} />
      </Fragment>
    )
  })
}

/** What a toast says once a revert is done. */
export function RevertedNote({ reverted }: { reverted: Reverted }) {
  const count = reverted.files.length
  return (
    <span className="flex flex-col gap-1">
      Reverted to turn {reverted.turn}: {count} {count === 1 ? 'file' : 'files'} written back.
      <ByWhy files={reverted.unrestored} then="left as is" />
    </span>
  )
}

/** What a toast says once a fork from a turn is made that lacks files. */
export function ForkedNote({ made, turn }: { made: Resumed; turn: number }) {
  return (
    <span className="flex flex-col gap-1">
      Forked from turn {turn}.
      <ByWhy files={made.unrestored} then="so not in the fork" />
    </span>
  )
}

/** Revert's confirm: the files it would leave as they are, asked for only while the confirm is open. */
export function UnrestorableNote({ thread, turn }: { thread: string; turn: number }) {
  const unrestorable = useQuery({
    queryKey: ['thread', thread, 'unrestorable', turn],
    queryFn: () => api.unrestorable(thread, turn),
  })
  const files = unrestorable.data ?? []
  const groups: [Unrestorable, string][] = [
    ['unrecorded', 'Not recorded, left as is:'],
    ['not_kept', 'Not kept, left as is:'],
  ]
  return groups.map(([why, said]) => {
    const these = files.filter((file) => file.why === why)
    if (these.length === 0) return null
    return (
      <span key={why} className="flex basis-full items-start gap-1.5 text-fg-2">
        <Icon name="info" className="mt-px h-3.5 w-3.5 shrink-0" />
        <span>
          {said} <span className="font-mono text-2xs">{these.map((file) => file.path).join(', ')}</span>
        </span>
      </span>
    )
  })
}
