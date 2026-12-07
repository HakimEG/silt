// Settings › Dictation (ADR 0168): this machine's engine, Scribe's key and language, and the workspaces that choose
// for themselves or whose rules refuse an engine.

import { useQuery, useQueryClient } from '@tanstack/react-query'
import { Link } from '@tanstack/react-router'
import { type ReactNode, useState } from 'react'
import { ApiError, type DictationEngine, type KeptKey, type VoiceSettings, type VoiceSettingsView, api } from '../api'
import { keys, message } from '../query'
import { SETTINGS_HEADING } from '../settingsContext'
import { useNow } from '../now'
import { agoWithSuffix } from '../time'
import { Button, Input, Select, Skeleton, Spinner, Tag, type Tone, cx, toast } from '../ui'
import { DICTATION_KEYS } from '../voice'
import { Keys } from './VoiceButton'

/** The languages offered by name, by the ISO 639-1 codes Scribe takes; Scribe hears about 90. */
const LANGUAGES: [string, string][] = [
  ['en', 'English'],
  ['da', 'Danish'],
  ['nl', 'Dutch'],
  ['fi', 'Finnish'],
  ['fr', 'French'],
  ['de', 'German'],
  ['hi', 'Hindi'],
  ['it', 'Italian'],
  ['ja', 'Japanese'],
  ['ko', 'Korean'],
  ['zh', 'Mandarin Chinese'],
  ['no', 'Norwegian'],
  ['pl', 'Polish'],
  ['pt', 'Portuguese'],
  ['es', 'Spanish'],
  ['sv', 'Swedish'],
  ['uk', 'Ukrainian'],
]

const KEY_TEXT =
  "From your ElevenLabs account, under Developers › API keys. It needs speech to text. Silt keeps it in this machine's keyring, never in a file or a browser."

function Head() {
  return (
    <>
      <div className="flex min-h-7 items-center gap-2.5">
        <h2 className={SETTINGS_HEADING}>Dictation</h2>
      </div>
      <p className="text-sm text-fg-2">
        What turns your voice into words when you dictate in a composer, hold <Keys keys={DICTATION_KEYS} />, or a page dictates:
        this machine's choice, which a workspace can change, and its rules can refuse.
      </p>
    </>
  )
}

function Line({ label, text, note, control }: { label: string; text: ReactNode; note?: ReactNode; control: ReactNode }) {
  return (
    <li className="flex flex-col items-start gap-2 border-t border-line-subtle px-3 py-2.5 md:flex-row">
      <div className="flex w-full min-w-0 flex-1 flex-col gap-0.5">
        <span className="text-sm text-fg-1">{label}</span>
        <span className="text-xs text-fg-2">{text}</span>
        {note}
      </div>
      {control}
    </li>
  )
}

function EngineCard({
  engine,
  chosen,
  title,
  about,
  hosts,
  status,
  onChoose,
}: {
  engine: DictationEngine
  chosen: boolean
  title: string
  about: string
  hosts?: string
  status?: ReactNode
  onChoose: () => void
}) {
  return (
    <label
      className={cx(
        'flex cursor-pointer items-start gap-2.5 rounded-md border px-3 py-2.5',
        chosen
          ? 'border-accent bg-accent-tint shadow-[inset_2px_0_0_var(--accent)]'
          : 'border-line bg-bg hover:border-line-strong',
      )}
    >
      <input
        type="radio"
        name="dictation-engine"
        value={engine}
        checked={chosen}
        onChange={onChoose}
        className="mt-1 accent-[var(--accent)]"
      />
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="flex flex-wrap items-center gap-1.5 font-medium text-fg-1">
          {title}
          {status}
        </span>
        <span className="text-xs text-fg-2">{about}</span>
        {hosts && <span className="font-mono text-2xs break-words text-fg-3">{hosts}</span>}
      </span>
    </label>
  )
}

/** What came of checking a key with ElevenLabs. */
type Checked = { state: 'idle' } | { state: 'checking' } | { state: 'refused' } | { state: 'failed'; why: string }

/**
 * Scribe's key for the machine, or for `workspace`: typed, checked with ElevenLabs, and kept in the keyring once it
 * takes it; or kept already, to replace or forget.
 */
export function KeyField({
  workspace,
  kept,
  label = 'ElevenLabs API key',
  onKept,
}: {
  workspace?: string
  kept: KeptKey | null
  label?: string
  onKept: () => void
}) {
  const [value, setValue] = useState('')
  const [replacing, setReplacing] = useState(false)
  const [checked, setChecked] = useState<Checked>({ state: 'idle' })
  const now = useNow()
  const keep = (key: string | null) => {
    setChecked({ state: key ? 'checking' : 'idle' })
    api.setVoiceKey(key, workspace).then(
      () => {
        setValue('')
        setReplacing(false)
        setChecked({ state: 'idle' })
        onKept()
      },
      (failure: unknown) => {
        if (failure instanceof ApiError && failure.status === 422) setChecked({ state: 'refused' })
        else setChecked({ state: 'failed', why: message(failure) })
      },
    )
  }
  if (kept && !replacing) {
    return (
      <span className="flex flex-col gap-0.5">
        <span className="flex flex-wrap items-center gap-1.5">
          <span className="inline-flex items-center gap-1 rounded-sm border border-line px-1.5 py-0.5 text-xs">
            <span className="font-mono">sk_…{kept.tail}</span>
            <span className="text-fg-3">in the keyring</span>
          </span>
          <Button variant="ghost" size="sm" onClick={() => setReplacing(true)}>
            Replace
          </Button>
          <Button variant="ghost" size="sm" onClick={() => keep(null)}>
            Forget
          </Button>
        </span>
        <span className="text-2xs text-fg-2">Checked with ElevenLabs {agoWithSuffix(kept.checked * 1000, now)}.</span>
      </span>
    )
  }
  const checking = checked.state === 'checking'
  return (
    <span className="flex flex-col gap-1.5">
      <form
        className="flex flex-wrap items-center gap-1.5"
        onSubmit={(event) => {
          event.preventDefault()
          if (value.trim()) keep(value.trim())
        }}
      >
        <Input
          aria-label={label}
          type="password"
          autoComplete="off"
          placeholder="sk_…"
          value={value}
          disabled={checking}
          onChange={(event) => setValue(event.target.value)}
          className="w-full font-mono md:w-56"
        />
        <Button variant="primary" type="submit" disabled={checking || !value.trim()}>
          Keep in the keyring
        </Button>
        {replacing && (
          <Button variant="ghost" onClick={() => setReplacing(false)}>
            Cancel
          </Button>
        )}
      </form>
      {checking && (
        <span className="inline-flex items-center gap-1.5 text-xs text-fg-2">
          <Spinner />
          Checking the key with ElevenLabs…
        </span>
      )}
      {checked.state === 'refused' && (
        <span role="alert" className="flex flex-col gap-0.5 rounded-md bg-danger-tint px-3 py-2 text-xs">
          <span className="font-medium text-danger">ElevenLabs refused this key</span>
          <span className="text-fg-1">It may be mistyped, deleted, or without access to speech to text. Nothing was kept.</span>
        </span>
      )}
      {checked.state === 'failed' && (
        <span role="alert" className="text-xs text-danger">
          {checked.why}
        </span>
      )}
    </span>
  )
}

function localStatus(helper: boolean | undefined, model: boolean | undefined): { text: string; tone: Tone } | null {
  if (helper === undefined) return null
  if (!helper) return { text: "silt-voice isn't installed", tone: 'warn' }
  return model ? { text: 'Downloaded', tone: 'ok' } : { text: 'Downloaded on first use', tone: 'neutral' }
}

function capital(text: string): string {
  return text.charAt(0).toUpperCase() + text.slice(1)
}

/** The workspaces that choose for themselves, or whose rules refuse an engine. */
function Workspaces({ view }: { view: VoiceSettingsView }) {
  const own = view.workspaces.filter(
    (workspace) =>
      workspace.dictation.engine || workspace.dictation.own_key || workspace.refused_elevenlabs || workspace.refused_local,
  )
  if (own.length === 0) return null
  const others = view.workspaces.filter((workspace) => !own.includes(workspace)).map((workspace) => workspace.name)
  const engineName = (engine: DictationEngine) => (engine === 'elevenlabs' ? 'ElevenLabs Scribe' : 'On this machine')
  return (
    <section aria-label="workspaces" className="overflow-hidden rounded-md border border-line bg-surface-1">
      <h3 className="px-3 pt-2.5 pb-1.5 font-medium">Workspaces that choose for themselves</h3>
      <ul>
        {own.map((workspace) => {
          const engine = workspace.dictation.engine ?? view.settings.engine
          const refused = engine === 'elevenlabs' ? workspace.refused_elevenlabs : workspace.refused_local
          const parts = [workspace.dictation.engine ? engineName(engine) : `This machine's: ${engineName(engine)}`]
          if (engine === 'elevenlabs' && workspace.dictation.own_key) parts.push('with its own key')
          return (
            <li key={workspace.id} className="flex items-start gap-3 border-t border-line-subtle px-3 py-2.5">
              <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="text-sm text-fg-1">{workspace.name}</span>
                <span className="text-xs text-fg-2">{parts.join(', ')}.</span>
                {(refused ?? workspace.refused_elevenlabs) && (
                  <span className={cx('text-xs', refused ? 'text-danger' : 'text-fg-2')}>
                    {capital(refused ?? workspace.refused_elevenlabs ?? '')}.
                  </span>
                )}
              </div>
              {refused ? (
                <Tag tone="danger">refused</Tag>
              ) : workspace.refused_elevenlabs || workspace.refused_local ? (
                <Tag tone="warn">its rules</Tag>
              ) : workspace.dictation.own_key ? (
                <Tag>own key</Tag>
              ) : null}
            </li>
          )
        })}
      </ul>
      <p className="border-t border-line-subtle px-3 py-2 text-xs text-fg-2">
        {others.length > 0 && `The others, ${others.join(' and ')}, take this machine's. `}
        Change one in{' '}
        <Link to="/settings/$section" params={{ section: 'workspaces' }} className="text-accent-fg underline underline-offset-2">
          Settings › Workspaces
        </Link>
        .
      </p>
    </section>
  )
}

export function DictationSettings() {
  const queries = useQueryClient()
  const view = useQuery({ queryKey: keys.voiceSettings, queryFn: api.voiceSettings })
  const local = useQuery({ queryKey: keys.voiceAt(undefined, undefined), queryFn: () => api.voiceStatus({}) })
  const refresh = () => void queries.invalidateQueries({ queryKey: keys.voice })

  if (view.isError) {
    return (
      <section aria-label="Dictation" className="flex flex-col gap-3.5">
        <Head />
        <div className="flex flex-col gap-1.5 rounded-md bg-danger-tint px-4 py-3 text-sm" role="alert">
          <span className="font-medium text-danger">Couldn't read this machine's dictation settings</span>
          <span className="text-fg-1">{message(view.error)}</span>
        </div>
        <div>
          <Button variant="primary" onClick={() => void view.refetch()}>
            Retry
          </Button>
        </div>
      </section>
    )
  }
  if (!view.data) {
    return (
      <section aria-label="Dictation" className="flex flex-col gap-3.5" aria-busy="true">
        <Head />
        <div className="flex flex-col gap-2">
          <Skeleton className="h-16" />
          <Skeleton className="h-16" />
        </div>
      </section>
    )
  }
  const settings = view.data.settings
  const save = (next: VoiceSettings) =>
    api.setVoiceSettings(next).then(refresh, (failure: unknown) => toast(message(failure), 'danger'))
  const scribe = settings.engine === 'elevenlabs'
  const status = localStatus(local.data?.helper, local.data?.model)
  const keyText = view.data.key_env ? (
    <>
      Set by <code className="font-mono">SILT_ELEVENLABS_KEY</code> in the daemon's environment.
    </>
  ) : view.data.key ? (
    "Kept in this machine's keyring."
  ) : (
    KEY_TEXT
  )

  return (
    <section aria-label="Dictation" className="flex flex-col gap-3.5">
      <Head />
      {view.data.offline && scribe && (
        <div className="flex items-start gap-3 rounded-md border border-accent bg-accent-tint px-4 py-3">
          <div className="flex min-w-0 flex-1 flex-col gap-1">
            <span className="text-sm font-medium text-fg-1">Offline is on</span>
            <span className="text-xs text-fg-2">
              So dictation through ElevenLabs is off, and the microphone says so. Choose On this machine to dictate while offline,
              or turn Offline off in{' '}
              <Link
                to="/settings/$section"
                params={{ section: 'network' }}
                className="text-accent-fg underline underline-offset-2"
              >
                Network
              </Link>
              .
            </span>
          </div>
        </div>
      )}
      <section aria-label="engine" role="radiogroup" className="flex flex-col gap-2">
        <h3 className="text-sm font-medium text-fg-1">Engine</h3>
        <EngineCard
          engine="local"
          chosen={!scribe}
          title="On this machine"
          about="English only. A 103 MB speech model, downloaded once. Your voice never leaves this machine."
          status={status && <Tag tone={status.tone}>{status.text}</Tag>}
          onChoose={() => void save({ ...settings, engine: 'local' })}
        />
        <EngineCard
          engine="elevenlabs"
          chosen={scribe}
          title="ElevenLabs Scribe"
          about="About 90 languages, and more accurate. Your voice goes to ElevenLabs as you talk, billed to your ElevenLabs account by the hour of audio."
          hosts="api.elevenlabs.io"
          status={view.data.offline && scribe ? <Tag tone="warn">Off while offline</Tag> : undefined}
          onChoose={() => void save({ ...settings, engine: 'elevenlabs' })}
        />
      </section>
      {scribe && (
        <>
          <section aria-label="ElevenLabs" className="overflow-hidden rounded-md border border-line bg-surface-1">
            <h3 className="px-3 pt-2.5 pb-1.5 font-medium">ElevenLabs</h3>
            <ul>
              <Line
                label="API key"
                text={keyText}
                control={view.data.key_env ? null : <KeyField kept={view.data.key} onKept={refresh} />}
              />
              <Line
                label="Language"
                text="Detecting works for most speech. Choosing one helps with short phrases and accents."
                control={
                  <Select
                    aria-label="language"
                    value={settings.language ?? ''}
                    onChange={(event) => void save({ ...settings, language: event.target.value || null })}
                  >
                    <option value="">Detect from what you say</option>
                    {LANGUAGES.map(([code, name]) => (
                      <option key={code} value={code}>
                        {name}
                      </option>
                    ))}
                  </Select>
                }
              />
            </ul>
          </section>
          <p className="text-xs text-fg-2">
            Silt never sees or keeps your audio: your browser streams it straight to ElevenLabs, with a token that works once.
            ElevenLabs keeps audio and transcripts under{' '}
            <a
              className="text-accent-fg underline underline-offset-2"
              href="https://elevenlabs.io/privacy-policy"
              target="_blank"
              rel="noreferrer"
            >
              its own terms
            </a>{' '}
            unless your account has zero retention, an enterprise feature. Scribe Live, the model used, is set by Silt.
          </p>
        </>
      )}
      <Workspaces view={view.data} />
    </section>
  )
}
