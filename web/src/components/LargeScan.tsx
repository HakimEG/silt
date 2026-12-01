// A scan that took in thousands of new files or a gigabyte, which almost always means a directory isn't ignored yet
// (#221): a card above the composer, and a line on the project's row.
import { useQueryClient } from '@tanstack/react-query'
import { type ReactNode, useState } from 'react'
import { type IgnorePlace, type LargeScan, type LargeScanIgnored, api } from '../api'
import { count, filesOf, projectScan, scanHead, scanOf, useLargeScans } from '../largeScan'
import { appHref, filePath } from '../permalink'
import { keys, message } from '../query'
import { hosted } from '../served'
import { Button, Dot, buttonClass, cx, toast } from '../ui'

function Path({ children }: { children: ReactNode }) {
  return <span className="font-mono text-xs">{children}</span>
}

/** What the warning says of where the files came from, and what ignoring does. */
function scanBody(scan: LargeScan): ReactNode {
  if (!scan.dir) {
    return scan.folder
      ? "They're spread across the folder, so no one directory explains them. Exclude what shouldn't be recorded in the excludes Silt keeps for it."
      : "They're spread across the project, so no one directory explains them. Ignore what shouldn't be recorded in .gitignore."
  }
  const dir = <Path>{scan.dir}/</Path>
  return scan.folder ? (
    <>
      {count(scan.dir_files)} of them are in {dir}. This folder has no git, so Silt keeps what it excludes for it. Excluding {dir}{' '}
      takes them out of this thread; they stay on disk.
    </>
  ) : (
    <>
      {count(scan.dir_files)} of them are in {dir}, which git doesn't ignore. Ignoring it takes them out of this thread; they stay
      on disk.
    </>
  )
}

/** Ignoring, dismissing and warning again, each refreshing the warnings. */
function useActions() {
  const queryClient = useQueryClient()
  const [busy, setBusy] = useState<string | null>(null)
  const run = async <T,>(what: string, call: () => Promise<T>): Promise<T | undefined> => {
    setBusy(what)
    try {
      return await call()
    } catch (failure) {
      toast(message(failure), 'danger')
      return undefined
    } finally {
      setBusy(null)
      await queryClient.invalidateQueries({ queryKey: keys.largeScans })
    }
  }
  return {
    busy,
    ignore: (scan: LargeScan, place: IgnorePlace) => run(place, () => api.ignoreLargeScan(scan.thread, scan.dir ?? '', place)),
    dismiss: (scan: LargeScan) => run('dismiss', () => api.dismissLargeScan(scan.repo, scan.dir)),
    warnAgain: (repo: string, dir: string) => run(`again:${dir}`, () => api.warnAgain(repo, dir)),
  }
}

function Card({ tone, head, children, actions }: { tone: 'warn' | 'ok'; head: string; children: ReactNode; actions: ReactNode }) {
  return (
    <div
      role="status"
      aria-label="large scan"
      className={cx(
        'flex flex-col gap-2 rounded-md border bg-elevated px-3.5 py-3',
        tone === 'warn' ? 'border-warn' : 'border-line',
      )}
    >
      <span className="flex min-w-0 items-center gap-2 text-xs text-fg-2">
        <Dot tone={tone} />
        {head}
      </span>
      <p className="text-sm leading-normal text-fg-1">{children}</p>
      <span className="flex flex-wrap gap-1.5">{actions}</span>
    </div>
  )
}

/** What ignoring did, until the person has read it. */
function Ignored({ thread, done, onOk }: { thread: string; done: LargeScanIgnored; onOk: () => void }) {
  const rule = <Path>{done.rule}</Path>
  const ok = (
    <Button variant="ghost" onClick={onOk}>
      OK
    </Button>
  )
  if (done.file === '.gitignore') {
    return (
      <Card
        tone="ok"
        head="Ignored"
        actions={
          <>
            <a className={buttonClass('secondary')} href={appHref(filePath(thread, '.gitignore'))}>
              Show the change
            </a>
            {ok}
          </>
        }
      >
        Added {rule} to <Path>.gitignore</Path>, and took its {filesOf(done.files)} out of this thread. The change to{' '}
        <Path>.gitignore</Path> is the thread's, to commit with the rest.
      </Card>
    )
  }
  if (done.file) {
    return (
      <Card tone="ok" head="Ignored in this clone" actions={ok}>
        Added {rule} to <Path>{done.file}</Path>, which only this clone reads, and took its {filesOf(done.files)} out of this
        thread.
      </Card>
    )
  }
  return (
    <Card tone="ok" head="Excluded" actions={ok}>
      Added {rule} to the excludes Silt keeps for this folder, and took its {filesOf(done.files)} out of this thread.
    </Card>
  )
}

/** Above the composer: that one scan of this thread's checkout took in too much, and what to do about it. */
export function LargeScanCard({ thread }: { thread: string }) {
  const scans = useLargeScans()
  const actions = useActions()
  const [done, setDone] = useState<{ thread: string; ignored: LargeScanIgnored } | null>(null)
  if (hosted()) return null
  if (done?.thread === thread) return <Ignored thread={thread} done={done.ignored} onOk={() => setDone(null)} />
  const scan = scanOf(scans.data?.scans, thread)
  if (!scan) return null
  const ignore = async (place: IgnorePlace) => {
    const ignored = await actions.ignore(scan, place)
    if (ignored) setDone({ thread, ignored })
  }
  const disabled = actions.busy !== null
  return (
    <Card
      tone="warn"
      head={scanHead(scan)}
      actions={
        <>
          {scan.dir && scan.folder && (
            <Button variant="primary" disabled={disabled} onClick={() => void ignore('exclude')}>
              Exclude {scan.dir}/
            </Button>
          )}
          {scan.dir && !scan.folder && (
            <>
              <Button variant="primary" disabled={disabled} onClick={() => void ignore('gitignore')}>
                Add to .gitignore
              </Button>
              <Button disabled={disabled} onClick={() => void ignore('exclude')}>
                Ignore in this clone only
              </Button>
            </>
          )}
          <Button variant="ghost" disabled={disabled} onClick={() => void actions.dismiss(scan)}>
            Dismiss
          </Button>
        </>
      }
    >
      {scanBody(scan)}
    </Card>
  )
}

/** On the project's row in Settings › Projects: its warning, and the directories it's meant to record. */
export function ProjectLargeScan({ repo }: { repo: string }) {
  const scans = useLargeScans()
  const actions = useActions()
  if (hosted() || !scans.data) return null
  const scan = projectScan(scans.data.scans, repo)
  const dismissed = scans.data.dismissed.filter((recorded) => recorded.repo === repo)
  const disabled = actions.busy !== null
  return (
    <>
      {scan && (
        <div
          role="status"
          aria-label="large scan"
          className="flex w-full flex-wrap items-center gap-x-2 gap-y-1.5 rounded-md bg-warn-tint px-3 py-2 text-xs text-fg-1 md:ml-5"
        >
          <Dot tone="warn" />
          <span className="min-w-0 flex-1">
            A scan took in {filesOf(scan.files).replace(' files', ' new files')}
            {scan.dir ? (
              <>
                , {count(scan.dir_files)} of them in <Path>{scan.dir}/</Path>
                {scan.folder ? '.' : ", which git doesn't ignore."}
              </>
            ) : (
              ', spread across the project.'
            )}
          </span>
          <span className="flex flex-wrap gap-1.5">
            {scan.dir && (
              <Button disabled={disabled} onClick={() => void actions.ignore(scan, scan.folder ? 'exclude' : 'gitignore')}>
                {scan.folder ? `Exclude ${scan.dir}/` : 'Add to .gitignore'}
              </Button>
            )}
            <Button variant="ghost" disabled={disabled} onClick={() => void actions.dismiss(scan)}>
              Dismiss
            </Button>
          </span>
        </div>
      )}
      {dismissed.map((recorded) => (
        <span key={recorded.dir} className="w-full text-xs text-fg-2 md:pl-5">
          Not warning about <Path>{recorded.dir}/</Path> here.{' '}
          <button
            type="button"
            className="text-accent-fg hover:text-fg-1"
            disabled={disabled}
            onClick={() => void actions.warnAgain(repo, recorded.dir)}
          >
            Warn again
          </button>
        </span>
      ))}
    </>
  )
}
