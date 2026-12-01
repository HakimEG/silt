# 0157: Re-enable Antigravity asks, plan usage and Auto judge

- Status: accepted
- Date: 2026-12-01
- Reverses: [ADR 0156](0156-no-automated-antigravity-on-personal-sign-ins.md) (re-enables Antigravity in `silt_ask`, `agy -p /usage` plan usage polling, and Auto's judge)
- Amends: [ADR 0095](0095-an-agent-s-plan-usage-in-the-composer.md) (restores Antigravity plan usage through `agy -p /usage`), [ADR 0120](0120-agents-ask-other-agents.md) (restores Antigravity in `silt_ask` by default), [ADR 0132](0132-auto-for-agents-without-an-auto-mode.md) (restores Antigravity as Auto's judge)

## Context
[ADR 0156](0156-no-automated-antigravity-on-personal-sign-ins.md) disabled three Antigravity (`agy`) features—default access in `silt_ask`, background `agy -p /usage` plan usage polling, and running `agy` as Auto's judge—because Google's earlier Clause 6 and consumer FAQ prohibited third-party harnesses from delegating subtasks to `agy` or wrapping headless `agy -p` on personal Google sign-ins.

On December 1, 2026, Google rewrote Clause 6 of the [Google Antigravity Additional Terms of Service](https://antigravity.google/terms/):
- **Explicitly permitted:** *"running the unmodified Antigravity harness through its supported interfaces—such as wrapping it with a third-party UI (e.g., via agent client protocol), calling it as a tool or subagent from another harness, using the Antigravity CLI in headless mode, or configuring it through supported customization and extension mechanisms (such as custom agents, MCP servers, skills, rules, hooks, plugins, or supported prompt extensions)—is permitted."*
- **Still prohibited:** (a) using Antigravity OAuth tokens or credentials directly outside the official Antigravity runtime, (b) modifying or bypassing the runtime or repurposing `agy` as a raw model proxy for an external agent loop, and (c) sharing, pooling, or reselling individual entitlements across multiple users.
- **Enforcement scope:** *"Violations may result in suspension of your Antigravity access with an appeal path for re-enablement. This will have no impact on your broader Google account."*

Silt always runs the unmodified official `agy` binary (`agy acp` and `agy`), delegates login to `agy acp --login`, never reads or refreshes Antigravity OAuth tokens directly, and never repurposes `agy` as a raw model proxy for an external agent loop. All three disabled features invoke unmodified `agy` strictly through supported ACP and headless CLI interfaces:
1. **`silt_ask` (ADR 0120)** calls `agy acp` as a tool/subagent from another harness.
2. **Plan usage (ADR 0095)** invokes `agy --gemini_dir <home> -p /usage --output-format json` in headless mode without touching OAuth credentials.
3. **Auto's judge (ADR 0132)** runs `agy acp` over ACP as a short-lived tool/subagent session.

## Decision
**Re-enable Antigravity in `silt_ask` by default.**
- Remove the special-case exclusion for `agy` in `silt_askable`, `silt_ask`, and ask follow-ups (`crates/silt-daemon/src/asks.rs`).
- Workspace agent and ask rules (`Settings › Workspaces`) still govern whether agents may ask `agy`, just as for every other agent.

**Restore Antigravity plan usage polling via `agy -p /usage --output-format json`.**
- Restore `Provider::Antigravity`, `UsageError::Outdated`, the daemon's 3-minute cached `ask_antigravity` helper, `'agy'` in `UsageRing`, and `agy` in Settings › Network's **Plan usage** row.
- Keep the `"modelProvider": "gemini"` check (`antigravity-cli/settings.json`) so API-key mode still skips plan-usage polling without spawning `agy`.

**Re-enable Antigravity as Auto's permission judge.**
- Remove the daemon and web UI refusals on `agy` as Auto's judge (`crates/silt-daemon/src/judges.rs`, `web/src/rules.ts`, `AutoSettings.tsx`, `AutoJudge.tsx`, `Agent.tsx`).
- An Antigravity thread on Auto uses its own agent by default (`Judge::Thread`), and any thread or workspace may choose Antigravity as its judge whenever workspace rules allow it.

**Update the documentation and keep the account-sharing/pooling warning.**
- Link the guides and ADRs to the updated [Antigravity Additional Terms](https://antigravity.google/terms/).
- Keep the explicit warning against sharing or pooling personal Google accounts across users or rotating multiple consumer accounts across workspace homes on one machine, which remains prohibited under Clause 6.

## Consequences
- Antigravity regains parity with Claude Code, Codex and GitHub Copilot across `silt_ask`, the composer's plan-usage ring, and Auto's judge.
- Silt stays within Clause 6 by continuing to invoke only unmodified `agy` over ACP and headless CLI without reading Antigravity OAuth tokens directly or acting as a raw model proxy.
- Workspaces using Antigravity with a Gemini API key (`"modelProvider": "gemini"`) continue to skip plan-usage polling cleanly.
