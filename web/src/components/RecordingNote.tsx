import { behindNote, useFilesBehind } from '../filesBehind'
import { hosted } from '../served'
import { Spinner } from '../ui'

/** On the Changes tab: that this machine is still recording the thread's files, and how many, so what's below is what's
 * recorded so far (ADR 0169). Nothing while it's caught up, or when it can't be asked. */
export function RecordingNote({ thread }: { thread: string }) {
  const behind = useFilesBehind(thread)
  const note = hosted() ? undefined : behindNote(behind.data)
  if (!note) return null
  return (
    <p role="status" className="mb-4 flex items-start gap-2 rounded-md border border-line-subtle px-3 py-2 text-xs text-fg-2">
      <Spinner className="mt-[3px]" />
      <span className="min-w-0">
        {note.before}
        {note.count && <span className="font-mono tabular-nums text-fg-1">{note.count}</span>}
        {note.after}
      </span>
    </p>
  )
}
