// Links in an agent's reply to files of its thread, which open beside the conversation rather than leave the page.

import { createContext } from 'react'
import { type LineRange, parseLines } from './permalink'

export interface FileLink {
  /** The file's path in the thread's repository, `/`-separated. */
  path: string
  lines: LineRange | null
  /** The link names a file outside the repository, which the thread can't have. */
  outside: boolean
}

/** A path relative to `base` without `.` and `..`, or null where `..` climbs above the root. */
function normalized(path: string, base: string): string | null {
  const parts: string[] = base ? base.split('/') : []
  for (const part of path.split('/')) {
    if (part === '' || part === '.') continue
    if (part === '..') {
      if (parts.length === 0) return null
      parts.pop()
    } else parts.push(part)
  }
  return parts.join('/')
}

/** An absolute path within `repo`, its clone or one of its managed checkouts, as a path in the repository. */
function inRepo(path: string, repo: string | null): string | null {
  const checkout = /\/\.silt\/checkouts\/[^/]+\/(.+)$/.exec(path)
  if (checkout) return checkout[1]
  if (!repo) return null
  const root = repo.replace(/\/+$/, '')
  if (path.startsWith(`${root}/`)) return path.slice(root.length + 1)
  // An agent on another machine names the clone where it is there; its folder's name is usually the same.
  const name = root.slice(root.lastIndexOf('/') + 1)
  const at = name ? path.indexOf(`/${name}/`) : -1
  return at < 0 ? null : path.slice(at + name.length + 2)
}

/**
 * The file `href` names, as an agent writes a link to one: `docs/a.md`, `./src/lib.rs#L12`, `src/lib.rs:12-16`, or an
 * absolute path in the thread's clone (`repo`) or a checkout of it. `base` is the folder a relative link starts from,
 * the repository's root for a reply. Null for anything else: a URL, an anchor in the page, a query.
 */
export function fileLinkOf(href: string | undefined, repo: string | null, base = ''): FileLink | null {
  if (!href) return null
  let rest = href.trim()
  const file = /^file:\/\/(?:localhost)?(\/.*)$/i.exec(rest)
  if (file) rest = file[1]
  else if (/^[a-z][a-z0-9+.-]*:/i.test(rest) || /^(#|\/\/|\?)/.test(rest)) return null
  const hash = rest.indexOf('#')
  let lines = hash < 0 ? null : parseLines(rest.slice(hash + 1).replace(/^L(\d+)-(\d+)$/, 'L$1-L$2'))
  rest = (hash < 0 ? rest : rest.slice(0, hash)).replace(/\?.*$/, '')
  // `path:12`, `path:12-16` or `path:12:5`, as agents write a place in a file.
  const place = /:(\d+)(?:-(\d+)|:\d+)?$/.exec(rest)
  if (place) {
    lines ??= parseLines(place[2] ? `L${place[1]}-L${place[2]}` : `L${place[1]}`)
    rest = rest.slice(0, place.index)
  }
  try {
    rest = decodeURIComponent(rest)
  } catch {
    return null
  }
  rest = rest.replace(/\\/g, '/')
  if (!rest || rest.endsWith('/')) return null
  if (rest.startsWith('/')) {
    const found = inRepo(rest, repo)
    const path = found === null ? null : normalized(found, '')
    return path ? { path, lines, outside: false } : { path: rest, lines, outside: true }
  }
  const path = normalized(rest, base)
  return path ? { path, lines, outside: false } : { path: rest, lines, outside: true }
}

/** The folder a file is in, as the `base` its own relative links start from. */
export function folderOf(path: string): string {
  const at = path.lastIndexOf('/')
  return at < 0 ? '' : path.slice(0, at)
}

/** Where links to a thread's files open: beside the conversation, on its page (absent elsewhere, as in a doc). */
export const FileLinks = createContext<{
  thread: string
  /** The thread's clone on this machine, which absolute paths in links start with. */
  repo: string | null
  /** The folder relative links start from: the repository's root, or the folder of the file shown. */
  base: string
  open: (link: FileLink) => void
} | null>(null)
