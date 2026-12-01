# 0156: No automated Antigravity runs on personal sign-ins

- Status: superseded by 0157
- Date: 2026-11-30
- Amends: [ADR 0095](0095-an-agent-s-plan-usage-in-the-composer.md) (Antigravity plan usage is not polled through `agy -p /usage`), [ADR 0120](0120-agents-ask-other-agents.md) (Antigravity is excluded from asks by default unless using a Gemini API key or opted in), [ADR 0132](0132-auto-for-agents-without-an-auto-mode.md) (Antigravity is not run as Auto's judge)
- Reversed by: [ADR 0157](0157-re-enable-antigravity-asks-usage-and-auto-judge.md): Re-enable Antigravity asks, plan usage and Auto judge following Google's December 1, 2026 update to Clause 6 of the [Antigravity Additional Terms](https://antigravity.google/terms/)

## Context
Google's Antigravity Additional Terms (Clause 6) and FAQ restrict using third-party tools or harnesses against personal Google sign-ins (Free, Google AI Pro and Ultra):
- another coding agent delegating subtasks to `agy` (over MCP, `agy -p` or `agy acp`) is not allowed on a consumer login, even with human approval;
- wrapping headless `agy -p` inside a third-party app is not supported on a consumer login, even for `/usage`;
- Google told external ACP clients (as in [T3 Code #43026](https://github.com/pingdotgg/t3code/pull/43026)) that Antigravity supports only interactive ACP for external clients and that plan limits should wait until ACP exposes them.

Silt already runs the unmodified `agy` binary (`agy acp` and `agy`), identifies honestly as `silt` in ACP `clientInfo`, delegates login to `agy acp --login`, never extracts or refreshes OAuth tokens, and reads Antigravity's index and transcripts read-only. Three features, however, start `agy` without a direct human prompt:
1. **`silt_ask` (ADR 0120)** let any agent delegate to `agy` by default;
2. **Plan usage (ADR 0095)** polled `agy --gemini_dir <home> -p /usage --output-format json` in the background;
3. **Auto's judge (ADR 0132)** spawned a background `agy acp` session per permission check on an Antigravity thread on Auto, or whenever Antigravity was picked as another thread's judge.

For third-party orchestration, Google points to a Gemini API key (`"modelProvider": "gemini"` in `~/.gemini/antigravity-cli/settings.json` with `GEMINI_API_KEY` and `/logout` to clear cached consumer OAuth) or Gemini Enterprise / Vertex AI.

## Decision
**Exclude Antigravity from `silt_ask` by default unless it uses a Gemini API key.**
- When a workspace leaves `asks.agents` unset (the default), `silt_askable` omits `agy` and `silt_ask` (and follow-ups) refuse it unless `antigravity-cli/settings.json` sets `"modelProvider": "gemini"`.
- The refusal names the reason and points to Gemini API-key mode or explicit opt-in.
- Explicitly naming `agy` in the workspace's `asks.agents` (Settings › Workspaces › **Agents they may ask**) opts it back in, for Gemini Enterprise / Vertex AI or future policy changes.

**Stop polling `agy -p /usage` for Antigravity's plan usage.**
- `Provider::for_agent("agy")` returns `None`, `ask_antigravity` is removed, the composer does not request Antigravity's usage, and Settings › Network lists only Claude Code, Codex and GitHub Copilot.
- Plan limits for Antigravity can return if Antigravity exposes them natively over ACP (or Google publishes a supported external-client interface).

**Do not run Antigravity as Auto's judge.**
- The daemon refuses to select `agy` as a judge (`set_judge`) and refuses to spawn `agy` in `judge_for`, falling back to asking the person with a card explaining why.
- Settings › Auto and the permissions menu mark Antigravity unavailable as a judge; an Antigravity thread on Auto can still choose another allowed agent (such as Claude Code, Codex or a local model) to judge its commands.

**Document the personal sign-in caveats.**
- The guides explain the default restrictions, the `GEMINI_API_KEY` (`"modelProvider": "gemini"` + `/logout`) setup, and not splitting multiple personal Google accounts across per-workspace environment variables on one machine.

## Consequences
- Personal Google sign-ins stay on human-driven interactive `agy acp` and `silt agy` sessions without background `agy -p` polling, agent-to-agent delegation, or hidden Auto judge sessions.
- Antigravity's composer shows no plan-usage ring for now, matching Gemini CLI, OpenCode and T3 Code.
- Switching an Antigravity thread to Auto without picking another judge asks the person for commands instead of judging them with `agy`.
- Workspaces configured with `GEMINI_API_KEY` (`"modelProvider": "gemini"`) keep `silt_ask` with Antigravity automatically; Enterprise/Vertex users can opt in under Settings › Workspaces.
