import { useQueries, useQuery, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { api, type Project } from '../api'
import { projectName } from '../projects'
import { keys, message } from '../query'
import {
  PROJECTS_NOTE,
  RECORD_LIMIT_NOTE,
  inheritedMib,
  overrideParts,
  parseLimit,
  projectSource,
  workspaceEffect,
} from '../recordLimit'
import { Button, Input, Skeleton, cx, toast } from '../ui'

const SUB = 'text-xs text-fg-2'
const ROW = 'grid grid-cols-1 gap-2 border-b border-line-subtle px-4 py-3 last:border-b-0 md:grid-cols-[200px_minmax(0,1fr)]'
const ALERT = 'rounded-sm bg-danger-tint px-2 py-1 text-xs text-fg-1'
const NUMBER = 'w-28 font-mono text-xs aria-invalid:border-danger'

/**
 * A workspace's record limit, in its draft like the rest of its settings: `text` is what was typed while it
 * differs from `mib`, kept by the page so Save can wait for a valid one.
 */
export function WorkspaceRecordLimit({
  name,
  mib,
  projects,
  text,
  onText,
  onChange,
}: {
  name: string
  mib: number | null
  projects: string[]
  text: string | undefined
  onText: (text: string | undefined) => void
  onChange: (mib: number | null) => void
}) {
  const defaults = useQuery({ queryKey: keys.recordLimits, queryFn: () => api.recordLimit() })
  const views = useQueries({
    queries: projects.map((repo) => ({ queryKey: keys.recordLimit(repo), queryFn: () => api.recordLimit(repo) })),
  })
  const defaultMib = defaults.data?.default_mib ?? 100
  const overrides = views.flatMap((view, index) =>
    view.data?.project_mib != null ? [{ name: projectName(projects[index]!), mib: view.data.project_mib }] : [],
  )
  const shown = text ?? (mib === null ? '' : String(mib))
  const parsed = parseLimit(shown)
  return (
    <>
      <section aria-label="Large files" className="flex flex-col gap-2">
        <h3 className="text-sm font-medium">Large files</h3>
        <div className="overflow-hidden rounded-md border border-line bg-elevated">
          <div className={ROW}>
            <span className="flex flex-col gap-0.5">
              <span>Record limit</span>
              <span className={SUB}>Files over this size are kept by path and size only, never read or uploaded.</span>
            </span>
            <span className="flex flex-col gap-1.5">
              <span className="flex flex-wrap items-center gap-2">
                <Input
                  type="number"
                  inputMode="numeric"
                  min={1}
                  max={1048576}
                  aria-label={`${name}'s record limit`}
                  aria-invalid={!parsed.ok}
                  placeholder={String(defaultMib)}
                  value={shown}
                  onChange={(event) => {
                    const next = parseLimit(event.target.value)
                    onText(event.target.value)
                    if (next.ok) onChange(next.mib)
                  }}
                  className={NUMBER}
                />
                <span className={SUB}>MiB</span>
                {mib !== null && (
                  <Button
                    variant="ghost"
                    onClick={() => {
                      onText(undefined)
                      onChange(null)
                    }}
                  >
                    Use the default
                  </Button>
                )}
              </span>
              {parsed.ok ? (
                <span className={SUB}>
                  {workspaceEffect(name, mib, defaultMib)}
                  {overrides.length > 0 && ' '}
                  {overrideParts(overrides).map((part, index) =>
                    typeof part === 'string' ? (
                      part
                    ) : (
                      <span key={index} className="font-mono">
                        {part.project}
                      </span>
                    ),
                  )}
                </span>
              ) : (
                <span role="alert" className={ALERT}>
                  {parsed.error}
                </span>
              )}
            </span>
          </div>
        </div>
      </section>
      <p className={cx(SUB, '-mt-3')}>{RECORD_LIMIT_NOTE} Each project can set its own in Settings › Projects.</p>
    </>
  )
}

/** A project's own record limit on this machine, above its workspace's; saved when the field is left or Enter pressed. */
export function ProjectRecordLimit({ project, workspaceName }: { project: Project; workspaceName: (id: string) => string }) {
  const queries = useQueryClient()
  const view = useQuery({ queryKey: keys.recordLimit(project.repo), queryFn: () => api.recordLimit(project.repo) })
  const [text, setText] = useState<string>()
  const [failed, setFailed] = useState<string>()
  if (view.isPending)
    return (
      <span className="flex flex-wrap items-center gap-2 text-xs text-fg-2" aria-busy="true">
        Record limit
        <Skeleton className="h-4 w-36" />
      </span>
    )
  if (!view.data)
    return (
      <span role="alert" className={ALERT}>
        Couldn't read the record limit: {message(view.error)}
      </span>
    )
  const limit = view.data
  const shown = text ?? (limit.project_mib === null ? '' : String(limit.project_mib))
  const parsed = parseLimit(shown)
  const save = (mib: number | null) => {
    if (mib === limit.project_mib) return setText(undefined)
    setFailed(undefined)
    api.setRecordLimit({ repo: project.repo, workspace: null, mib }).then(
      (saved) => {
        queries.setQueryData(keys.recordLimit(project.repo), saved)
        setText(undefined)
        toast(mib === null ? `${project.name} takes its workspace's record limit` : `Saved ${project.name}'s record limit`, 'ok')
      },
      (failure: unknown) => setFailed(`Couldn't save it: ${message(failure)}. It's still ${limit.effective_mib} MiB.`),
    )
  }
  const commit = () => {
    if (parsed.ok) save(parsed.mib)
  }
  return (
    <span className="flex flex-col gap-1">
      <label className="flex flex-wrap items-center gap-2 text-xs text-fg-2">
        Record limit
        <Input
          type="number"
          inputMode="numeric"
          min={1}
          max={1048576}
          aria-label={`${project.name}'s record limit`}
          aria-invalid={!parsed.ok}
          placeholder={String(inheritedMib(limit))}
          value={shown}
          onChange={(event) => {
            setText(event.target.value)
            setFailed(undefined)
          }}
          onBlur={commit}
          onKeyDown={(event) => {
            if (event.key === 'Enter') commit()
            if (event.key === 'Escape') setText(undefined)
          }}
          className={NUMBER}
        />
        MiB
        <span className="font-mono text-2xs">{projectSource(limit, workspaceName(limit.workspace))}</span>
        {limit.project_mib !== null && (
          <Button variant="ghost" size="sm" onClick={() => save(null)}>
            Use the workspace's
          </Button>
        )}
      </label>
      {!parsed.ok && (
        <span role="alert" className={ALERT}>
          {parsed.error}
        </span>
      )}
      {parsed.ok && failed && (
        <span role="alert" className={ALERT}>
          {failed}
        </span>
      )}
    </span>
  )
}

/** Under the projects list: what the record limit is, beside the field each project has. */
export function ProjectsRecordLimitNote() {
  return <p className="mt-2 text-2xs text-fg-2">{PROJECTS_NOTE}</p>
}
