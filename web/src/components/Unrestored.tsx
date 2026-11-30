import { useQuery } from '@tanstack/react-query'
import { useState } from 'react'
import { api, type Resumed, type Reverted, type Unrestored } from '../api'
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

/** What a toast says once a revert is done. */
export function RevertedNote({ reverted }: { reverted: Reverted }) {
  const unrecorded = reverted.unrestored.filter((file) => file.why === 'unrecorded')
  const missing = reverted.unrestored.filter((file) => file.why === 'missing')
  return (
    <span className="flex flex-col gap-1">
      Reverted to turn {reverted.turn}: {reverted.files.length} files written back.
      {unrecorded.length > 0 && (
        <>
          <span className="text-xs text-fg-2">Not recorded, left as is:</span>
          <UnrestoredList files={unrecorded} />
        </>
      )}
      {missing.length > 0 && (
        <>
          <span className="text-xs text-fg-2">Not on this machine, left as is:</span>
          <UnrestoredList files={missing} />
        </>
      )}
    </span>
  )
}

/** What a toast says once a fork from a turn is made that lacks files. */
export function ForkedNote({ made, turn }: { made: Resumed; turn: number }) {
  return (
    <span className="flex flex-col gap-1">
      Forked from turn {turn}.<span className="text-xs text-fg-2">Not recorded, so not in the fork:</span>
      <UnrestoredList files={made.unrestored} />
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
  if (files.length === 0) return null
  return (
    <span className="flex basis-full items-start gap-1.5 text-fg-2">
      <Icon name="info" className="mt-px h-3.5 w-3.5 shrink-0" />
      <span>
        Not recorded, left as is: <span className="font-mono text-2xs">{files.map((file) => file.path).join(', ')}</span>
      </span>
    </span>
  )
}
