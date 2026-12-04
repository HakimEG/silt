// A file of the thread beside the conversation, opened from a link in a reply.

import { useQuery } from '@tanstack/react-query'
import { useNavigate } from '@tanstack/react-router'
import { useEffect, useMemo, useRef, useState } from 'react'
import { api } from '../api'
import { type FileLink, FileLinks, folderOf } from '../fileLinks'
import { languageOf, useHighlighted } from '../highlight'
import { appHref, filePath, type LineRange, parseLines } from '../permalink'
import { keys, message } from '../query'
import { Icon, IconButton, Menu, cx } from '../ui'
import { usePermalink } from '../usePermalink'
import { FileOther } from './FilePage'
import { Markdown } from './Markdown'

const ICON =
  'inline-flex items-center justify-center rounded-sm p-1 text-fg-2 hover:bg-surface-2 hover:text-fg-1 max-md:min-h-11 max-md:min-w-11'
const PRESSED = 'aria-pressed:bg-surface-2 aria-pressed:text-fg-1'
/** Past this, a file shows plain rather than wait on its highlighting. */
const HIGHLIGHT_MAX = 200_000

const isMarkdown = (path: string) => /\.(md|markdown|mdx)$/i.test(path)

export function FileViewer({
  thread,
  repo,
  file,
  onOpen,
  back,
  onBack,
  onClose,
}: {
  thread: string
  repo: string | null
  file: FileLink
  /** Opens another file, from a link in this one. */
  onOpen: (link: FileLink) => void
  /** The panel's tab going back returns to. */
  back: string
  onBack: () => void
  onClose: () => void
}) {
  const { path, lines, outside } = file
  const shown = useQuery({
    queryKey: keys.fileAt(thread, path, undefined),
    queryFn: () => api.fileAt(thread, path),
    enabled: !outside,
    retry: false,
  })
  const waitingFiles = useQuery({
    queryKey: keys.waiting(thread),
    queryFn: () => api.waiting(thread),
    enabled: !outside && shown.data?.text === null,
    retry: false,
  })
  const markdown = isMarkdown(path)
  // A link to lines shows them; a Markdown file otherwise opens as it reads.
  const [source, setSource] = useState(!markdown || lines !== null)
  const [picked, setPicked] = useState<LineRange | null>(lines)
  const copy = usePermalink(thread)
  const navigate = useNavigate()
  const page = filePath(thread, path, undefined, picked ?? undefined)
  const openPage = () =>
    void navigate({
      to: '/t/$id/files/$',
      params: { id: thread, _splat: path },
    })
  const copyLink = () => copy(filePath(thread, path, shown.data?.at, picked ?? undefined))
  const slash = path.lastIndexOf('/')
  const text = shown.data?.text ?? null
  const links = useMemo(() => ({ thread, repo, base: folderOf(path), open: onOpen }), [thread, repo, path, onOpen])

  return (
    <div className="flex h-full min-h-0 flex-col" data-testid="file-viewer">
      <div className="sticky top-0 z-20 flex h-12 shrink-0 items-center gap-0.5 border-b border-line-subtle bg-bg pr-2 pl-1.5">
        <button
          type="button"
          onClick={onBack}
          title="Back to the panel's tabs"
          className="inline-flex shrink-0 items-center gap-1 rounded-sm px-1.5 py-1 text-sm text-fg-2 hover:bg-surface-2 hover:text-fg-1 max-md:min-h-11"
        >
          <Icon name="chevronLeft" className="h-3.5 w-3.5" />
          <span className="max-md:sr-only">{back}</span>
        </button>
        <span aria-hidden="true" className="text-fg-3">
          /
        </span>
        <h2 className="flex min-w-0 items-center px-1.5 font-mono text-xs font-normal" title={path}>
          {slash >= 0 && <span className="truncate text-fg-2 max-md:hidden">{path.slice(0, slash + 1)}</span>}
          <span className="shrink-0 font-medium text-fg-1 max-md:shrink max-md:truncate">{path.slice(slash + 1)}</span>
        </h2>
        <span className="min-w-2 flex-1" />
        {markdown && text !== null && text !== '' && (
          <span role="group" aria-label="View" className="mr-1 inline-flex shrink-0 gap-px rounded-sm bg-surface-1 p-0.5">
            <IconButton icon="eye" label="Preview" aria-pressed={!source} onClick={() => setSource(false)} className={PRESSED} />
            <IconButton icon="code" label="Source" aria-pressed={source} onClick={() => setSource(true)} className={PRESSED} />
          </span>
        )}
        {!outside && (
          <>
            <span className="inline-flex shrink-0 items-center gap-0.5 max-md:hidden">
              <IconButton icon="link" label="Copy link" onClick={copyLink} disabled={!shown.data} />
              <a href={appHref(page)} aria-label="Open the file’s page" title="Open the file’s page" className={ICON}>
                <Icon name="external" />
              </a>
            </span>
            <span className="hidden shrink-0 max-md:inline-flex">
              <Menu
                label="More"
                trigger={<Icon name="more" className="h-4 w-4" />}
                triggerClassName={ICON}
                items={[
                  {
                    label: 'Copy link',
                    icon: 'link',
                    onSelect: copyLink,
                    disabled: !shown.data,
                  },
                  {
                    label: 'Open the file’s page',
                    icon: 'external',
                    onSelect: openPage,
                  },
                ]}
              />
            </span>
          </>
        )}
        <IconButton icon="x" label="Close" onClick={onClose} />
      </div>
      {outside ? (
        <Missing path={path} why="It’s outside the thread’s repository." />
      ) : shown.isPending ? (
        <Reading />
      ) : shown.error ? (
        /^the thread had no /.test(shown.error.message) ? (
          <Missing path={path} why="The agent may not have written it yet, or the link points outside the repository." />
        ) : (
          <Failure text={message(shown.error)} />
        )
      ) : text === '' ? (
        <p className="px-5 py-6 text-sm text-fg-2">An empty file.</p>
      ) : text === null ? (
        <div className="px-5 py-4">
          <FileOther
            thread={thread}
            path={path}
            file={shown.data}
            pinned={false}
            waiting={waitingFiles.data?.find((waiting) => waiting.path === path)}
          />
        </div>
      ) : markdown && !source ? (
        <FileLinks.Provider value={links}>
          <Markdown text={text} className="px-5 py-4" />
        </FileLinks.Provider>
      ) : (
        <Lines text={text} path={path} picked={picked} linked={lines} onPick={setPicked} />
      )}
    </div>
  )
}

/** A text file's lines, highlighted and numbered; a number picks its line, and with shift the lines up to it. */
function Lines({
  text,
  path,
  picked,
  linked,
  onPick,
}: {
  text: string
  path: string
  picked: LineRange | null
  /** The lines the link named, scrolled to once they're drawn. */
  linked: LineRange | null
  onPick: (lines: LineRange | null) => void
}) {
  const code = text.replace(/\n$/, '')
  const tokens = useHighlighted(code, code.length > HIGHLIGHT_MAX ? null : languageOf(path))
  const plain = useMemo(() => code.split('\n'), [code])
  const anchor = useRef<number | null>(linked?.start ?? null)
  const box = useRef<HTMLPreElement>(null)
  useEffect(() => {
    if (linked) box.current?.querySelector(`[data-line="${linked.start}"]`)?.scrollIntoView({ block: 'center' })
  }, [linked])
  const pick = (line: number, extend: boolean) => {
    if (!extend || anchor.current === null) anchor.current = line
    onPick(extend && anchor.current !== null ? parseLines(`L${anchor.current}-L${line}`) : { start: line, end: line })
  }
  return (
    <pre ref={box} data-testid="file" className="overflow-x-auto py-2 font-mono text-xs leading-5">
      {plain.map((line, index) => {
        const number = index + 1
        const on = picked !== null && number >= picked.start && number <= picked.end
        const highlighted = tokens?.[index]
        return (
          <div key={number} data-line={number} data-picked={on || undefined} className={cx('flex', on && 'bg-accent-tint')}>
            <button
              type="button"
              aria-label={`line ${number}`}
              className="w-12 shrink-0 pr-2 text-right text-fg-3 select-none hover:text-accent-fg"
              onClick={(event) => pick(number, event.shiftKey)}
            >
              {number}
            </button>
            <span className="pr-2 whitespace-pre">
              {highlighted
                ? highlighted.map((token, at) =>
                    token.className ? (
                      <span key={at} className={token.className}>
                        {token.text}
                      </span>
                    ) : (
                      token.text
                    ),
                  )
                : line || ' '}
            </span>
          </div>
        )
      })}
    </pre>
  )
}

function Reading() {
  return (
    <div role="status" aria-label="reading the file" className="flex flex-col gap-2.5 px-5 py-5">
      {[60, 92, 84, 40, 0, 96, 88, 72].map((width, at) =>
        width ? (
          <span key={at} className="h-3 animate-pulse rounded-sm bg-surface-2" style={{ width: `${width}%` }} />
        ) : (
          <span key={at} className="h-2" />
        ),
      )}
    </div>
  )
}

function Missing({ path, why }: { path: string; why: string }) {
  return (
    <div className="flex flex-col items-start gap-2 px-5 py-6 text-sm">
      <p className="flex items-center gap-2 font-medium text-fg-1">
        <Icon name="file" />
        Not in this thread
      </p>
      <p className="text-fg-2">
        This thread has no{' '}
        <code className="rounded-sm border border-line-subtle bg-surface-1 px-1 font-mono text-[0.92em] break-all">
          {path}
        </code>.{' '}
        {why}
      </p>
    </div>
  )
}

function Failure({ text }: { text: string }) {
  return (
    <div className="flex flex-col items-start gap-2 px-5 py-6 text-sm">
      <p className="flex items-center gap-2 font-medium text-fg-1">
        <Icon name="alert" />
        Couldn’t read the file
      </p>
      <p className="text-fg-2">{text}</p>
    </div>
  )
}
