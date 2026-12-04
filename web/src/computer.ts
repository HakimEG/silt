// The Computer panel's pure parts (ADR 0161): the agent's computer steps as
// its transcript holds them, and the person's keys as the desktop reads them.

import type { ComputerInput, ComputerProfile, ComputerView, HistoryEntry } from './api'
import { agentKey } from './rules'

/** One of the agent's computer calls: when, which action, and on what. */
export interface ComputerStep {
  index: number
  time_ms: number
  action: string
  on: string
  failed: boolean
}

// Claude Code's `mcp__computer__left_click`, and the `computer` server's tools as other agents name them.
const TOOL = /^(?:mcp__computer__|computer[./:_]{1,2})(.+)$/

function asText(value: unknown): string {
  return typeof value === 'string' ? value : JSON.stringify(value)
}

function point(value: unknown): string | null {
  return Array.isArray(value) && value.length === 2 ? `(${value[0]}, ${value[1]})` : null
}

/** What a call's input acts on, as the panel lists it: a point, a region, the text typed or the keys pressed. */
export function actionTarget(input: Record<string, unknown>): string {
  const at =
    point(input.coordinate) ?? (typeof input.x === 'number' && typeof input.y === 'number' ? `(${input.x}, ${input.y})` : null)
  const region = Array.isArray(input.region) && input.region.length === 4 ? input.region : null
  if (region) return `(${region[0]}, ${region[1]}) – (${region[2]}, ${region[3]})`
  if (typeof input.text === 'string') return [at, JSON.stringify(input.text)].filter(Boolean).join(' · ')
  if (input.keys !== undefined || input.key !== undefined) return asText(input.keys ?? input.key)
  if (typeof input.command === 'string') return input.command
  if (Array.isArray(input.actions)) {
    return input.actions
      .map((action) => (action && typeof action === 'object' && 'type' in action ? String(action.type) : '?'))
      .join(', ')
  }
  return at ?? ''
}

/** The agent's computer calls in `entries`, oldest first, with whether each failed. */
export function computerSteps(entries: HistoryEntry[]): ComputerStep[] {
  const failed = new Set(entries.flatMap((entry) => (entry.outcome?.failed ? [entry.outcome.call] : [])))
  return entries.flatMap((entry) => {
    const name = entry.kind === 'tool_call' ? entry.tool?.name : undefined
    const action = name ? TOOL.exec(name)?.[1] : undefined
    if (!entry.tool || !action) return []
    let input: Record<string, unknown> = {}
    try {
      const parsed: unknown = JSON.parse(entry.text.slice(entry.tool.name.length).trim())
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) input = parsed as Record<string, unknown>
    } catch {
      // A call cut short in the history shows without its target.
    }
    return [{ index: entry.index, time_ms: entry.time_ms, action, on: actionTarget(input), failed: failed.has(entry.tool.id) }]
  })
}

/** The steps of the latest turn that used the computer, timed from its prompt. */
export function latestRun(entries: HistoryEntry[]): { steps: ComputerStep[]; began: number } {
  const steps = computerSteps(entries)
  const last = steps[steps.length - 1]
  if (!last) return { steps: [], began: 0 }
  const prompt = entries.findLast((entry) => (entry.kind === 'user' || entry.kind === 'wake') && entry.index < last.index)
  const from = prompt?.index ?? -1
  return { steps: steps.filter((step) => step.index > from), began: prompt?.time_ms ?? steps[0].time_ms }
}

/** `m:ss` since `began`. */
export function clock(time_ms: number, began: number): string {
  const seconds = Math.max(0, Math.round((time_ms - began) / 1000))
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`
}

const PROFILE_NAMES: Record<ComputerProfile, string> = {
  claude: "Claude's",
  openai: "OpenAI's",
  gemini: "Gemini's",
  agnostic: "Silt's own",
}

/** The format an agent's run gets: the workspace's choice, else by the agent, as `silt_computer::Profile::of_agent`. */
export function profileOf(chosen: ComputerProfile | null, agent: string | null | undefined): ComputerProfile {
  if (chosen) return chosen
  const key = agentKey(agent ?? '')
  return key === 'claude' ? 'claude' : key === 'codex' ? 'openai' : key === 'gemini' || key === 'agy' ? 'gemini' : 'agnostic'
}

export function profileName(profile: ComputerProfile): string {
  return `${PROFILE_NAMES[profile]} computer format, and ax`
}

const NAMED: Record<string, string> = { ' ': 'space', Escape: 'escape', ContextMenu: 'menu' }
const MODIFIERS = new Set(['Control', 'Shift', 'Alt', 'Meta', 'AltGraph', 'CapsLock', 'Dead', 'Unidentified', 'Process'])

/** A key pressed on the live view as the desktop's input: typed text, or a combination; none for a modifier alone. */
export function keyInput(
  event: Pick<KeyboardEvent, 'key' | 'ctrlKey' | 'altKey' | 'metaKey' | 'shiftKey'>,
): ComputerInput | null {
  const { key } = event
  if (MODIFIERS.has(key)) return null
  const chord = event.ctrlKey || event.altKey || event.metaKey
  if ([...key].length === 1 && !chord) return { kind: 'text', text: key }
  const name = NAMED[key] ?? ([...key].length === 1 ? key.toLowerCase() : key)
  const held = [
    event.ctrlKey && 'ctrl',
    event.altKey && 'alt',
    event.metaKey && 'super',
    event.shiftKey && [...key].length > 1 && 'shift',
  ]
  const keys = [...held.filter((part): part is string => typeof part === 'string'), name === '+' ? 'plus' : name]
  return { kind: 'keys', keys: keys.join('+') }
}

/** Whether a thread shows its Computer tab: its workspace allows computer use, a desktop is up, or the agent used one. */
export function showsComputer(view: ComputerView | undefined, entries: HistoryEntry[]): boolean {
  return Boolean(view?.allowed || (view && view.state !== 'off') || latestRun(entries).steps.length > 0)
}
