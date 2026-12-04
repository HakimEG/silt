import { type ReactNode, useContext } from 'react'
import { FileLinks, fileLinkOf } from '../fileLinks'
import { appHref, filePath } from '../permalink'

const LINK = 'text-accent-fg underline decoration-line-strong underline-offset-2 hover:text-fg-1'

/** A link in Markdown: one to a file of the thread opens it beside the conversation, where the page offers that. */
export function MarkdownLink({ href, children }: { href?: string; children?: ReactNode }) {
  const files = useContext(FileLinks)
  const file = files && fileLinkOf(href, files.repo, files.base)
  if (files && file)
    return (
      <a
        // A modified or middle click opens the file's own page, as any link would.
        href={appHref(filePath(files.thread, file.path, undefined, file.lines ?? undefined))}
        title={file.path}
        className={LINK}
        onClick={(event) => {
          if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return
          event.preventDefault()
          files.open(file)
        }}
      >
        {children}
      </a>
    )
  const outside = href !== undefined && /^https?:/.test(href)
  return (
    <a href={href} className={LINK} {...(outside ? { target: '_blank', rel: 'noreferrer noopener' } : {})}>
      {children}
    </a>
  )
}
