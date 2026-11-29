// The record limit (ADR 0146): files over it are kept by path and size only, never read or uploaded.
import type { RecordLimitView } from './api'

export const MIN_RECORD_LIMIT_MIB = 1
/** 1 TiB, as `silt_workspace::MAX_RECORD_LIMIT_MIB`. */
export const MAX_RECORD_LIMIT_MIB = 1 << 20

export const RECORD_LIMIT_NOTE =
  'Raising it reads the files now under it at the next scan. Lowering it leaves files already recorded as they are.'

/** A limit as typed: unset when empty, else a whole number of MiB in range, or why not. */
export type ParsedLimit = { ok: true; mib: number | null } | { ok: false; error: string }

export function parseLimit(text: string): ParsedLimit {
  const trimmed = text.trim()
  if (trimmed === '') return { ok: true, mib: null }
  const mib = Number(trimmed)
  if (!/^\d+$/.test(trimmed) || mib < MIN_RECORD_LIMIT_MIB || mib > MAX_RECORD_LIMIT_MIB)
    return {
      ok: false,
      error: `The record limit is between ${MIN_RECORD_LIMIT_MIB} and ${MAX_RECORD_LIMIT_MIB} MiB, not ${trimmed}.`,
    }
  return { ok: true, mib }
}

/** A project that sets its own limit, by name. */
export type Override = { name: string; mib: number }

/** Running text, with project names set apart in mono. */
export type Part = string | { project: string }

/** What a workspace's limit means for its projects, under its field. */
export function workspaceEffect(workspace: string, mib: number | null, defaultMib: number): string {
  return mib === null
    ? `Unset: projects here take the default, ${defaultMib} MiB.`
    : `Files over ${mib} MiB in ${workspace}'s projects are kept by path and size.`
}

/** Which of a workspace's projects set their own limit, after what it means. */
export function overrideParts(overrides: Override[]): Part[] {
  const [first, second] = overrides
  if (!first) return []
  if (!second) return [{ project: first.name }, ` sets its own: ${first.mib} MiB.`]
  if (overrides.length === 2) return [{ project: first.name }, ' and ', { project: second.name }, ' set their own.']
  return [`${overrides.length} projects set their own.`]
}

/** Under Settings › Projects, what the record limit is. */
export const PROJECTS_NOTE = `Record limit: files over it are kept by path and size only, never read or uploaded. ${RECORD_LIMIT_NOTE}`

/** Where a project's limit comes from, beside its field. */
export function projectSource(view: RecordLimitView, workspaceName: string): string {
  const below =
    view.workspace_mib === null ? `the default ${view.default_mib}` : `workspace ${workspaceName}'s ${view.workspace_mib}`
  if (view.project_mib !== null) return `its own, above ${below}`
  return view.workspace_mib === null ? 'the default' : `workspace ${workspaceName}'s`
}

/** What a project's field shows when it sets none: the limit it takes. */
export function inheritedMib(view: RecordLimitView): number {
  return view.workspace_mib ?? view.default_mib
}
