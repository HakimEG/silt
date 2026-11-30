import { useState } from 'react'
import type { Resumed, Reverted, Unrestored } from '../api'
import { sizeOf } from '../mediaInfo'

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
