# 0163: Send now leaves background work running

- Status: accepted
- Date: 2026-12-02
- Amends: [ADR 0138](0138-enter-steers-mid-turn.md) (what Send now stops)
- Builds on: [ADR 0111](0111-steering-without-stopping.md) (steering an agent that doesn't take steers)

## Context
ADR 0138 made Send now, beside a steer waiting for the agent's next step, stop the turn with the same cancel as the stop button, and send the steer as the turn ends. For an agent on ACP v2, that cancel goes to the agent's session and then to each subagent session still running, because a subagent left in the background outlives its parent's cancel.

So pressing Send now to get a correction in sooner also stopped every subagent the agent had left working in the background. It happened with three at once. The person only meant to get the steer in sooner, not to stop the work the agent had handed off.

Claude's adapter (0.109.0) already spares background work on a cancel: it runs Claude Code with `perTaskStopAffordance`, so the interrupt leaves background tasks running, and lists them for the client to stop one at a time. Silt was the one stopping them.

## Decision
**Send now stops the turn only.** It sends `session/cancel` to the agent's session and no other, and answers pending permission requests and questions as any cancel must. Subagents and commands in the background go on, as far as the agent spares them. The agent isn't marked stopped, so when one of them ends, the agent can go on about it.

**Stopping the agent still stops everything.** The stop button and Esc keep cancelling the subagents running in the background too, as before.

**A steer to an agent that doesn't take steers interrupts the same way.** ADR 0111's cancel and re-prompt, which a queued prompt's Send now also goes through, stops only the turn.

**It's a command of its own.** `silt_acp::Command::Interrupt` beside `Cancel`; `POST /api/threads/{id}/agent/interrupt` and `/app/api/threads/{id}/agent/interrupt`; and `RemoteCommand::Interrupt` for the hosted app, which needs `send prompts` as `Cancel` does. That's a wire change: `PROTOCOL` goes to 30.

## Consequences
- A subagent or command the turn waits on in the foreground still ends with the turn: Claude Code's interrupt ends foreground work. Keeping it needs the adapter's `backgroundTasks` before the interrupt (the patch in `docs/research/claude-agent-acp/`), or a steer sent at priority `now`, which the pinned adapter doesn't let a client choose.
- A background subagent is still stopped only with the whole agent. Stopping one on its own would need its own control.
- A machine on protocol 29 can't read `Interrupt`, so every machine and the server update together.
