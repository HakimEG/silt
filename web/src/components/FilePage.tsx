import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { Link, useParams, useRouterState } from '@tanstack/react-router'
import { type ReactNode, useEffect, useRef, useState } from 'react'
import {
  api,
  blobUrl,
  short,
  type FileAt,
  type FileMedia as Shown,
  type NotKeptFile,
  type UnrecordedFile,
  type WaitingFile,
} from '../api'
import { formatOf, isAudio, isVideo, sizeOf, VIEWER_EDGE } from '../mediaInfo'
import { appHref, filePath, type LineRange, linesHash, parseLines } from '../permalink'
import { keys, message } from '../query'
import { hosted } from '../served'
import { Button, Icon, toast } from '../ui'
import { CopyLink } from './CopyLink'
import { AudioPlayer } from './Audio'
import { VideoPlayer, ZoomableImage } from './Media'
import { Page } from './Page'

/** A file of a thread at a version, with lines to link to (ADR 0031). */
export function FilePage() {
  const { id, _splat: path = '' } = useParams({ from: '/t/$id/files/$' })
  const location = useRouterState({ select: (state) => state.location })
  const at = new URLSearchParams(location.searchStr).get('at') ?? undefined
  const file = useQuery({ queryKey: keys.fileAt(id, path, at), queryFn: () => api.fileAt(id, path, at), retry: false })
  // A file held back on another machine, or arriving, says where it is rather than only that it's binary (ADR 0146).
  const waitingFiles = useQuery({ queryKey: keys.waiting(id), queryFn: () => api.waiting(id), enabled: !at, retry: false })
  const waiting = waitingFiles.data?.find((waiting) => waiting.path === path)
  const [lines, setLines] = useState<LineRange | null>(() => parseLines(location.hash))
  const anchor = useRef<number | null>(lines?.start ?? null)
  const scrolled = useRef(false)

  useEffect(() => {
    if (!file.data || !lines || scrolled.current) return
    scrolled.current = true
    document.getElementById(`L${lines.start}`)?.scrollIntoView({ block: 'center' })
  }, [file.data, lines])

  const pick = (line: number, extend: boolean) => {
    const picked = extend && anchor.current !== null ? parseLines(`L${anchor.current}-L${line}`) : { start: line, end: line }
    if (!extend) anchor.current = line
    setLines(picked)
    // The page's <base> would take a bare `#L4` to the app's root.
    const { pathname, search } = window.location
    if (picked) window.history.replaceState(window.history.state, '', `${pathname}${search}#${linesHash(picked)}`)
  }

  return (
    <div>
      <p className="text-sm">
        <Link className="text-accent-fg" to="/t/$id" params={{ id }}>
          thread {short(id)}
        </Link>
      </p>
      <div className="my-2 flex flex-wrap items-baseline gap-3">
        <h2 className="font-mono text-lg font-semibold">{path}</h2>
        {file.data && (
          <span className="font-mono text-xs text-fg-3" title={file.data.at}>
            {at ? 'at a pinned version' : 'as the thread has it now'}
          </span>
        )}
        {file.data && (
          <CopyLink
            path={filePath(id, path, file.data.at, lines ?? undefined)}
            thread={id}
            label={lines ? 'copy link to these lines' : 'copy link'}
          />
        )}
      </div>
      {file.error && <p className="text-danger">{message(file.error)}</p>}
      {file.data && <FileOther thread={id} path={path} file={file.data} pinned={at !== undefined} waiting={waiting} />}
      {file.data?.text != null && (
        <pre data-testid="file" className="overflow-x-auto rounded-md border border-line font-mono text-xs leading-5">
          {file.data.text
            .replace(/\n$/, '')
            .split('\n')
            .map((text, index) => {
              const line = index + 1
              const picked = lines !== null && line >= lines.start && line <= lines.end
              return (
                <div
                  key={line}
                  id={`L${line}`}
                  data-picked={picked || undefined}
                  className={`flex ${picked ? 'bg-accent-tint' : ''}`}
                >
                  <button
                    type="button"
                    aria-label={`line ${line}`}
                    className="w-12 shrink-0 select-none pr-2 text-right text-fg-3 hover:text-accent-fg"
                    onClick={(event) => pick(line, event.shiftKey)}
                  >
                    {line}
                  </button>
                  <span className="whitespace-pre pr-2">{text || ' '}</span>
                </div>
              )
            })}
        </pre>
      )}
    </div>
  )
}

/** What a file that isn't text shows: an image or a video to view, or where its content is when it isn't here. */
export function FileOther({
  thread,
  path,
  file,
  pinned,
  waiting,
}: {
  thread: string
  path: string
  file: FileAt
  pinned: boolean
  waiting: WaitingFile | undefined
}) {
  if (file.media) return <FileMedia thread={thread} path={path} media={file.media} />
  if (file.unrecorded) return <Unrecorded thread={thread} path={path} file={file.unrecorded} pinned={pinned} />
  if (file.not_kept) return <NotKept thread={thread} path={path} file={file.not_kept} pinned={pinned} />
  if (file.text === null) return waiting ? <NotHere file={waiting} /> : <p className="text-sm text-fg-2">A binary file.</p>
  return null
}

/** FilePage in a plain page of the shell, until it's drawn as its board (ADR 0039). */
export function FileRoute() {
  return (
    <Page width="wide">
      <FilePage />
    </Page>
  )
}

/** An image, a video or a sound in the repository, which plays or zooms where a binary file said only that (ADR 0121). */
function FileMedia({ thread, path, media }: { thread: string; path: string; media: Shown }) {
  const name = path.split('/').pop() ?? path
  const original = blobUrl(thread, media.blob)
  // A large image opens on a preview made for it, with its original a click away.
  const large = media.size > 4 << 20
  return (
    <div className="mt-3 overflow-hidden rounded-md border border-line" data-testid="file-media">
      {isAudio(media.media_type) ? (
        <div className="bg-surface-1 px-6 py-8">
          <AudioPlayer
            media={{ kind: 'audio', title: name, src: original, mediaType: media.media_type, size: media.size }}
            variant="panel"
            framed={false}
          />
        </div>
      ) : isVideo(media.media_type) ? (
        <VideoPlayer
          media={{ kind: 'video', title: name, src: original, mediaType: media.media_type }}
          variant="panel"
          className="rounded-none border-0"
        />
      ) : (
        <div className="relative h-[min(60vh,520px)]">
          <ZoomableImage
            layout="floating"
            media={{
              kind: 'image',
              title: name,
              src: large ? blobUrl(thread, media.blob, { preview: VIEWER_EDGE }) : original,
              full: large ? { src: original, size: media.size } : undefined,
            }}
          />
        </div>
      )}
      <div className="flex items-center gap-3 border-t border-line bg-elevated px-3 py-2 text-xs text-fg-2">
        <span className="font-mono text-2xs">
          {formatOf(media.media_type)}
          {media.size > 0 ? ` · ${sizeOf(media.size)}` : ''}
        </span>
        <span className="flex-1" />
        <a
          href={blobUrl(thread, media.blob, { download: name })}
          className="inline-flex h-7 items-center gap-1.5 rounded-sm border border-line bg-bg px-2 text-fg-1 hover:border-line-strong"
        >
          Download
        </a>
      </div>
    </div>
  )
}

/** A file over the record limit: Silt has its path and size only, until it's recorded (ADR 0146). */
function Unrecorded({ thread, path, file, pinned }: { thread: string; path: string; file: UnrecordedFile; pinned: boolean }) {
  const queries = useQueryClient()
  const threads = useQuery({ queryKey: keys.threads, queryFn: api.threads })
  const machine = threads.data?.find((summary) => summary.id === thread)?.machine ?? null
  const record = useMutation({
    mutationFn: () => api.record(thread, path),
    onSuccess: (recorded) => {
      toast(
        <>
          Recorded <span className="font-mono text-2xs">{recorded.path}</span>
        </>,
      )
      void queries.invalidateQueries()
    },
  })
  const progress = useQuery({
    queryKey: [...keys.fileAt(thread, path, undefined), 'recording'],
    queryFn: () => api.recording(thread, path),
    enabled: record.isPending,
    refetchInterval: 500,
  })
  const read = progress.data ?? null
  const canRecord = file.recordable && !pinned && !hosted()
  let foot = null
  if (pinned) {
    foot = (
      <a className="text-accent-fg hover:text-fg-1" href={appHref(filePath(thread, path))}>
        Current version
      </a>
    )
  } else if (record.isPending) {
    const percent = read && read.size > 0 ? Math.min(100, Math.round((read.read / read.size) * 100)) : 0
    foot = (
      <div className="flex w-full flex-col gap-1.5">
        <div
          role="progressbar"
          aria-label={`${path} read`}
          aria-valuenow={percent}
          className="h-1 w-full overflow-hidden rounded-full bg-surface-2"
        >
          <div className="h-1 bg-accent" style={{ width: `${percent}%` }} />
        </div>
        <span className="flex items-center gap-2">
          <span aria-hidden="true" className="inline-block h-1.5 w-1.5 shrink-0 rounded-full bg-accent" />
          Recording · {sizeOf(read?.read ?? 0)} of {sizeOf(file.size)}
          <span className="ml-auto">
            <Button variant="ghost" size="sm" onClick={() => void api.stopRecording(thread, path)}>
              Stop
            </Button>
          </span>
        </span>
      </div>
    )
  } else if (canRecord) {
    foot = (
      <>
        {record.error && (
          <span role="alert" className="flex items-start gap-2 text-danger">
            <Icon name="alert" className="mt-px h-3.5 w-3.5 shrink-0" />
            Couldn’t record it: {message(record.error)}
          </span>
        )}
        <span className={record.error ? 'ml-auto' : ''}>
          <Button onClick={() => record.mutate()}>{record.error ? 'Try again' : 'Record this file'}</Button>
        </span>
        {!record.error && <span className="ml-auto font-mono text-2xs">silt record {path}</span>}
      </>
    )
  }
  const sub = pinned ? (
    'This version can’t be shown or restored.'
  ) : file.recordable && !hosted() ? (
    'Silt has its path and size only.'
  ) : (
    <>
      Only {machine ? <b className="font-medium text-fg-1">{machine}</b> : 'the machine with its checkout'} has it. Record it
      there.
    </>
  )
  return (
    <div data-testid="unrecorded" className="mt-3 max-w-2xl overflow-hidden rounded-md border border-line">
      <div className="flex items-start gap-3 bg-elevated px-4 py-3">
        <Icon name="file" className="mt-0.5 h-4 w-4 shrink-0 text-fg-2" />
        <div className="flex min-w-0 flex-col gap-1">
          <span className="text-sm font-medium text-fg-1">Not recorded: {sizeOf(file.size)}, over the record limit</span>
          <span className="text-xs leading-normal text-fg-2">{sub}</span>
        </div>
      </div>
      {foot && (
        <div className="flex flex-wrap items-center gap-3 border-t border-line bg-surface-1 px-4 py-2 text-xs text-fg-2">
          {foot}
        </div>
      )}
    </div>
  )
}

/** Where a binary file whose content isn't here is: only on another machine, arriving, or refused by the server. */
function NotHere({ file }: { file: WaitingFile }) {
  const why = file.why
  const machine = 'from' in why && why.from ? why.from : 'another machine'
  const size = file.size === null ? null : sizeOf(file.size)
  let title: string
  let text: ReactNode
  let bar: number | null = null
  switch (why.state) {
    case 'arriving':
      title = `Coming from ${machine}`
      text = size ? `${sizeOf(file.received)} of ${size} here` : `${sizeOf(file.received)} here`
      bar = file.size ? file.received / file.size : null
      break
    case 'uploading':
      title = `Coming from ${machine}`
      text = size ? `${sizeOf(file.received)} of ${size} on the server` : `${sizeOf(file.received)} on the server`
      bar = file.size ? file.received / file.size : null
      break
    case 'refused':
      title = `Only on ${machine}`
      text = `The server refused it: ${why.reason}.`
      break
    case 'not_kept':
      title = 'Not kept'
      text = `It changed on ${machine} before it was uploaded, so no one has this version.`
      break
    case 'not_uploaded':
      title = `Only on ${machine}`
      text = `${size ? `${size}. ` : ''}${machine} hasn't handed it off yet, so this machine's checkout leaves it as it is on disk.`
      break
    default:
      title = 'Not here yet'
      text = 'Asking the server where it is.'
  }
  return (
    <Away title={title}>
      {text}
      {bar !== null && (
        <span className="h-1 w-44 overflow-hidden rounded-full bg-surface-3">
          <span className="block h-full bg-accent" style={{ width: `${Math.min(100, bar * 100)}%` }} />
        </span>
      )}
    </Away>
  )
}

/** A binary file's version no one has: it changed where it was held back before it was uploaded (ADR 0146). */
function NotKept({ thread, path, file, pinned }: { thread: string; path: string; file: NotKeptFile; pinned: boolean }) {
  const machine = file.here ? 'this machine' : (file.from ?? 'another machine')
  return (
    <Away title="Not kept" testId="file-not-kept">
      It changed on {machine} before it was uploaded, so no one has this version.
      {pinned && (
        <a className="text-accent-fg hover:text-fg-1" href={appHref(filePath(thread, path))}>
          Current version
        </a>
      )}
    </Away>
  )
}

/** The card a binary file's page shows when its content isn't here. */
function Away({ title, testId = 'file-waiting', children }: { title: string; testId?: string; children: ReactNode }) {
  return (
    <div className="mt-3 flex justify-center rounded-md border border-line px-4 py-12" data-testid={testId}>
      <span className="flex max-w-xs flex-col items-center gap-2 text-center text-xs text-fg-2">
        <Icon name="laptop" className="h-4 w-4" />
        <strong className="text-sm font-medium text-fg-1">{title}</strong>
        {children}
      </span>
    </div>
  )
}
