# 0161: Computer use, with each model family's format mirrored through MCP

- Status: accepted
- Date: 2026-12-01
- Amends: [ADR 0007](0007-agent-session-capture.md) (the tools Silt gives agents: a second MCP server), [ADR 0012](0012-agent-adapters-and-repo-conventions.md) (each adapter writes it), [ADR 0065](0065-workspaces.md) (rules for computer use), [ADR 0093](0093-silt-sandboxes-the-agents-it-starts.md) (a desktop in a sandbox of its own, and no display in the agent's)
- Builds on: [ADR 0016](0016-untrusted-peer-content.md), [ADR 0018](0018-daemon-optional-capture.md), [ADR 0045](0045-windows-natively-and-in-wsl.md), [ADR 0092](0092-local-models.md), [ADR 0121](0121-videos-and-images-without-a-size-limit.md)

## Context
People want agents in Silt to see and drive a computer:
- test the GUI app they just built;
- use a web app or a desktop app that has no API.

It should work for every agent Silt starts (Claude Code, Codex, Gemini CLI, Copilot, OpenCode, Antigravity and ACP agents), not only one vendor's.

**Each provider trained its models on a format of its own.** The research is in [docs/research/computer-use.md](../research/computer-use.md):
- **Anthropic:** `computer_toolset_20260801`, 17 member tools in screenshot pixels, with a strict halt rule after a failure.
- **OpenAI:** `{"type": "computer"}`, one call carrying a batch of `actions[]`, answered with one screenshot.
- **Google:** the Interactions API's `computer_use`, with an `intent` on every action and coordinates on a normalized grid.
- **Open-weight models** differ again: absolute pixels, or a 0–1000 grid.

A model does best in the format it was trained on, so each family should get its own. A model with none should get a format with the same features.

**The constraint that shapes the design.** Silt doesn't build these agents' API requests: each CLI does. So Silt can't declare a provider's native tool. It can only add MCP tools, as it does with `silt mcp` (ADR 0007, ADR 0012). The one agent whose requests Silt builds is `local` (ADR 0092).

**Two more constraints:**
- **Pixels are untrusted input.** A page or an email on screen can carry instructions (ADR 0016).
- **The agent's sandbox has no display.** ADR 0093 lets no host socket into it, and a display socket would be one: it reaches other windows' input and the clipboard.

## Decision

### Each family's format, mirrored through MCP
Silt adds a second MCP server, `computer`, beside `silt`, to every agent it starts in a thread that added computer use, in a workspace that allows it.
- **It is a second server, not more tools on `silt`,** so that:
  - the tools read as the native ones do (`mcp__computer__left_click`);
  - the server is absent when computer use is off;
  - its tool list never changes during a run, which keeps the prompt cache.
- **Its tools follow a profile, chosen once per run.** A profile mirrors one family's native format through MCP: the tool names, the parameters, the coordinate space and the failure rules.

  | Profile | Mirrors | Tools | Coordinates | Answers |
  |---|---|---|---|---|
  | Claude | `computer_toolset_20260801` | the 17 members, with their parameters | pixels of the last screenshot | one result per call; after a failure, every later call gets `Not executed: an earlier computer action in this turn failed.` |
  | OpenAI | `{"type": "computer"}` | one `computer` tool taking `actions[]` | pixels | the batch runs in order, then one screenshot |
  | Gemini | `computer_use` (desktop) | its actions, each with `intent` | normalized, 0–999 | text and an image, as `function_result` has |
  | Agnostic | microsoft/Hybrid-Computer-Use | `gui` and `ax`, batched up to 64 actions with waits inside the call | pixels, or accessibility refs | `{ok, code, hint, completed, windows, diff \| image}` |

- **Every profile also gets the `ax` tool:** accessibility refs and diffs. The research found it cuts steps for every family, and an extra tool doesn't break a native vocabulary.
- **How the profile is chosen:**
  - by the model's family when Silt knows the model;
  - otherwise by the agent: `claude` gets Claude, `codex` gets OpenAI, `gemini` and `agy` get Gemini, and every other agent gets Agnostic;
  - a workspace setting can override either.
- **What mirroring can't bring** is what each provider does on its side: Anthropic's image validation and injection classifiers, OpenAI's and Google's safety checks. Silt's grants stand in for the checks (below). Screenshots are sized below every provider's limit, so nothing has to be rejected.
- **The `local` agent gets the real thing later.** Its requests are Silt's, so it can be given computer tools directly, in the grid its model was trained on, once it has vision ([#493](https://github.com/Urcra/silt/issues/493)).
- **Rejected: rewriting requests in the gateway.** The gateway already terminates TLS for model APIs, so it could inject the provider's native tool into the CLI's requests and run the calls itself. The CLI would then never see those calls, which breaks its transcript, its loop and Silt's capture of it.

### One driver: a pure core and backends
- **`silt-computer`, a new pure crate**, holds everything that doesn't touch the OS:
  - the action list;
  - the coordinate pipeline (physical size, origin, DPI scale, canvas, grid, zoom offset);
  - the four profiles: their schemas, parsing calls into actions, and shaping answers;
  - the rules below;
  - settling by difference hash, accessibility refs and diffs, and loop hints.
- **The backends sit behind one trait** (capture, inject, accessibility tree, windows), in `silt-os` as ADR 0045 requires. Linux X11 comes first: `x11rb` for XTest and capture, `atspi` for AT-SPI2. Wayland, macOS and Windows follow.
- **Calls to one desktop queue in order.** After a failed action, or once the screen changed since the model last looked, input is refused until the model takes a screenshot, a zoom or an accessibility snapshot.
  - The Claude profile refuses with its exact halt text.
  - The same rule covers CLIs that send MCP calls in parallel.
- **Screenshots are PNG,** at most 1280×800 by default.

### Two computers: a virtual desktop first, then the person's own
- **A virtual desktop per thread.** The daemon starts it in a sandbox of its own: Xvfb, a window manager, a session bus and the accessibility bus. It follows the thread's reach rules (network, folders), and its checkout is read-only.
- **The agent never holds a display.** It reaches the desktop only through `computer`'s tools over its run's channel. `launch {command}` starts a program on the desktop, and it is a command under the preset like any other (ADR 0114).
- **The person's own desktop is the second backend**, behind the same trait. It comes with:
  - one lock per machine;
  - an allowlist of apps, granted per run; input to other windows is refused, and they are blacked out in captures;
  - a stop the agent can't intercept.

  It isn't offered to a sandboxed run.
- **The person can watch and step in.** The thread's Computer panel shows a live view, Take over / Return control (the agent's input is refused meanwhile) and Stop. The live view is the daemon's only: the server never touches agents.

### Rules and grants
- **Each thread turns it on** (amended 2026-12-04, before release). Computer use is off in a thread until the person adds it, from the composer's + menu or with `silt thread computer`. The thread keeps the choice with its agent's run, as it keeps its sandbox choice (ADR 0140), and every run in it follows it: a run from the web UI, its restarts, a terminal's `silt claude` and `silt resume`, and Silt's own agent's tools.
  - The workspace's `computer` rule says what its threads may turn on; it no longer turns the tools on by itself. A thread can't add it where the rule is off, and a thread that added it gets nothing while the rule is off.
  - The CLI's own computer use (`computer_builtin`) needs the thread's choice too: it drives the person's real desktop, so it is the last that should turn on unasked.
  - A running agent keeps the tool list it started with; the choice applies at its next start, which resumes its session. Removing it takes effect at once all the same: a call from a run in a thread that removed it is refused, though the run still lists the tools until it restarts.
  - Why: Claude's and Gemini's formats bring about 19 tools, which sat in every thread's list whether it needed a desktop or not.
- **Workspace rules** (ADR 0065), which an org can only make stricter:
  - `computer`: off, virtual or host, what a thread may turn on; off by default;
  - `computer_profile`: auto, or one profile;
  - `computer_builtin`: off by default;
  - `computer_sync_screenshots`: off by default.
- **Using a desktop is a grant the person gives in Silt's UI,** bound to the hash of its canonical request as plugin approvals are (ADR 0093):
  - the virtual desktop once per run or per thread;
  - the person's desktop per app.
- **Inside a granted desktop, actions don't ask one by one.** Asking per click would make the feature unusable, and the grant names the desktop and apps the clicks can reach. Screenshots, zooms and accessibility reads count as reads; input counts as execute.

### A CLI's own computer use, as an option
Claude Code's `computer-use` MCP server and Copilot's `/computer` are previews of the CLIs' own computer use. With `computer_builtin` on, Silt leaves `computer` out and lets the CLI use its own.
- Codex's lives in its desktop app only, so Codex shows as unsupported.
- These drive the person's real desktop under the CLI's own rules, so the option needs an unsandboxed run, and the settings say so.

### Screenshots stay on their machine
A screenshot can show anything on screen, and `silt-redact` only redacts text.
- **Kept locally.** Images from `computer` tools and from the CLIs' own computer use are kept as local blobs (ADR 0121).
- **Synced as a stub.** The synced transcript carries the hash, size, dimensions and the machine that has the image.
  - Another machine shows "kept on <machine>".
  - A restore there writes a text placeholder.
- **This is done in the shared capture step,** so it holds without a daemon (ADR 0018).
- **Opting in.** A workspace can sync screenshots like any image with `computer_sync_screenshots`.
- **Version bump.** The stub is new on the wire, so `silt_proto::PROTOCOL` goes up with it.

## Consequences
- **Every agent Silt starts can use a computer** in the format nearest its training. A new agent or model family needs a profile mapping, not a new driver.
- **Images reach agents.** `silt mcp` gains image results, and `silt-acp` stops dropping images from tool output. `silt_show` and other tools can use that too.
- **The agent's sandbox stays as ADR 0093 left it.** The desktop is a second sandbox Silt runs, and computer use doesn't need the agent unsandboxed, except for the CLIs' own computer use, which is opt-in.
- **Two kinds of sandbox to maintain:** the agent's and the desktop's, which are similar but separate.
- **Some of it rests on facts only a live run can confirm:**
  - whether Codex passes MCP images to its model;
  - Copilot's minimum version;
  - Gemini's grid divisor.

  [#494](https://github.com/Urcra/silt/issues/494) checks them with the real CLIs.
- **Mirroring is approximate.** A model's native harness may do things MCP can't express: OpenAI's single trailing screenshot is an answer to one call, not a turn, and Gemini's `navigate` needs a browser. Where they differ, the profile follows the native semantics as closely as one MCP call allows, and the difference is documented.
- **Screenshots of one machine's runs aren't visible on others by default.** A handed-off thread shows stubs.
- **macOS and Windows** need their own backends, with their own permission prompts (TCC, UIPI). Until then, computer use is Linux only.
