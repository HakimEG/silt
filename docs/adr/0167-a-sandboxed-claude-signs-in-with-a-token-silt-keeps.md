# 0167: A sandboxed Claude signs in with a token Silt keeps

- Status: accepted
- Date: 2026-12-04
- Amends: [ADR 0093](0093-silt-sandboxes-the-agents-it-starts.md) (the agent's own model reached through the gateway), [ADR 0056](0056-signing-an-agent-in-from-the-web-ui.md) (the sign-in a card runs)

## Context
Silt's sandbox hides the agent's stored sign-in (ADR 0093): Claude Code's `~/.claude/.credentials.json` never enters it. The gateway adds the agent's model key instead, but only a key the run has in a variable, such as `ANTHROPIC_API_KEY`.

So Claude Code signed in with a subscription couldn't work in a sandbox at all:
- it saw no sign-in, and asked for one;
- the card's sign-in (ADR 0056) ran `auth login`, which stores the sign-in in the same hidden file;
- the agent, started again, saw no sign-in still, and the card came back. Signing in from a terminal did the same.

The two ways out ([#147](https://github.com/Urcra/silt/issues/147)) were requiring an API key in a sandbox, or the gateway holding the subscription's token. Most people use Claude Code on a subscription, so requiring a key would leave the sandbox to the few who pay by the token.

Claude's login token is short-lived and refreshed by Claude Code itself, rewriting `.credentials.json`. Holding it in the gateway would mean Silt refreshing it, through Claude's OAuth client, outside anything Claude Code documents. Claude Code also makes a long-lived token for this: `claude setup-token` signs in the same way and prints a token valid for a year, meant for `CLAUDE_CODE_OAUTH_TOKEN`.

## Decision
**A sandboxed Claude signs in with a long-lived token that Silt keeps outside the sandbox, and the gateway adds it.**
- **The card's subscription sign-in runs `setup-token`** for a run in Silt's sandbox (`--cli setup-token` on Claude's adapter), rather than `auth login`. It shows the same link and takes the same pasted code.
- **Silt reads the token from what it prints** and keeps it in its data folder, as `kept-sign-ins/<agent>`, readable by the person alone, as Claude Code keeps its own sign-in. No sandbox sees Silt's data folder. The card never shows the token.
- **Once kept, the agent starts again**, and every sandboxed Claude run after it uses the token: the gateway adds it to requests to `api.anthropic.com`, and the sandbox holds `CLAUDE_CODE_OAUTH_TOKEN` set to a placeholder, as for any model key.
- **A key the run has of its own wins:** with `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN` or `CLAUDE_CODE_OAUTH_TOKEN` in its environment, the kept token isn't used.
- **Outside the sandbox nothing changes:** Claude Code reads its own sign-in, and the card runs `auth login`.
- **An agent says whether it signs in this way** (`Agent::kept_sign_in`, the variable its token goes in). Only Claude does for now.

## Consequences
- A subscription works in Silt's sandbox, and the agent never holds the token.
- The token lasts a year, so Silt refreshes nothing. When it expires or is revoked, Claude asks for a sign-in again, and the card makes a new one.
- A long-lived token is limited to inference: features of Claude Code that need a full sign-in, such as Remote Control, aren't there in a sandboxed run.
- Signing in from a terminal still doesn't reach a sandboxed run. The card's sign-in, or a key in the workspace's environment, does.
- The token is kept in a file, not the system's keyring, which isn't there on every machine Silt runs on (WSL, servers without a desktop).
