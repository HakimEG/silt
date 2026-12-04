# Computer use for agents

Researched 2026-12-01. The question: how can every agent Silt starts see and drive a computer (screenshots, pointer, keyboard and accessibility trees)? Each model should get the format it was trained on where it has one, and an agnostic format with the same features where it hasn't. This note condenses a longer external survey, checks its claims against primary sources, and draws the conclusions [ADR 0161](../adr/0161-computer-use.md) builds on.

Claims marked *(unverified)* come from the survey or secondary sources and weren't confirmed in a primary one. Benchmark figures are all of that kind: this note uses only the direction they point in.

## Verdicts

| Question | Answer |
|---|---|
| Can Silt give a model its provider's native computer tool? | **Only for agents whose API requests Silt builds**, which today means only the `local` agent. Claude Code, Codex, Gemini CLI, Copilot and the others build their own requests. Silt reaches them through MCP tools ([ADR 0007](../adr/0007-agent-session-capture.md), [ADR 0012](../adr/0012-agent-adapters-and-repo-conventions.md)). |
| Can it still give each family "its" format? | **Yes, mirrored through MCP.** The tool names, parameters, coordinate space and failure rules are copied from the native tool. What the model learned about the format carries over; the API-level extras (server-side safety checks, image-size validation) don't. |
| Do agent CLIs pass MCP image results to the model? | **Claude Code, Gemini CLI: yes. Copilot CLI: from v1.0.104, not with BYOK providers. Codex: unverified.** Live checks in [#494](https://github.com/Urcra/silt/issues/494). |
| Should screenshots be the main channel? | **No.** Accessibility refs and diffs, batched actions and settling before a screenshot cost far fewer steps and tokens. Screenshots are taken on demand. |
| Should the agent drive the person's desktop? | **Second.** A virtual desktop per thread, in a sandbox of its own, comes first. The person's desktop needs an app allowlist, a lock and a kill switch. |
| Are screenshots safe to sync? | **Not by default.** They can show anything on screen, and redaction only covers text. |

## The native formats, as of today

### Anthropic (checked on platform.claude.com and code.claude.com)
- **`computer_toolset_20260801` is GA.**
  - It is declared as `tools: [{"type": "computer_toolset_20260801"}]`, with no beta header, no `name` and no display size. `configs: {"zoom": {"enabled": false}}` turns zoom off.
  - It works with Fable 5.2, Mythos 5.2, Opus 5.5, Sonnet 5.5 and Haiku 5.5.
- **Its 17 member tools:** `screenshot`, `zoom`, `left_click`, `right_click`, `middle_click`, `double_click`, `triple_click`, `left_click_drag`, `mouse_move`, `left_mouse_down`, `left_mouse_up`, `cursor_position`, `scroll`, `type`, `key`, `hold_key`, `wait`.
- **Calls and their inputs.** The model answers with one `tool_use` block per action, each carrying `"toolset_name": "computer"`. The inputs are:
  - `coordinate: [x, y]`, and `start_coordinate` for a drag;
  - `region: [x0, y0, x1, y1]` for `zoom`;
  - `scroll_direction` and `scroll_amount`;
  - `text`, which carries the text for `type`, the key combination for `key`, and the modifiers held during a click or scroll;
  - `repeat` (1–100) for `key`;
  - `duration` (up to 300 s) for `hold_key` and `wait`.
- **Coordinates** are pixels of the full screenshot, with the origin at the top left. That holds after a `zoom` too.
- **The batch contract.** The calls run in order, and each gets a `tool_result` echoing `toolset_name`. After a failure, every remaining call gets `is_error: true` and exactly `Not executed: an earlier computer action in this turn failed.` A call left unanswered is a request error.
- **Images.** Screenshots must fit 2,576 px on the long edge and 4,784 visual tokens (⌈w/28⌉·⌈h/28⌉). Larger ones are **rejected, not downscaled**, so the coordinate grid can't shift silently. The recommended sizes are 1024×768 or 1280×720 for desktop apps and 1280×800 or 1366×768 for web apps, never above 1920×1080.
- **The older tool.** `computer_20251124` (beta `computer-use-2025-11-24`) is one `computer` tool with `input.action`, `display_width_px` and `display_height_px`. It still serves Opus 4.x and Claude 5.0/5.1, and the toolset models reject it except on Bedrock.
- **The browser toolset.** `browser_toolset_20260801` (`toolset_name: "browser"`) drives a client-hosted browser through accessibility refs as well as viewport coordinates.
- **Claude Code** has a built-in `computer-use` MCP server.
  - It is a research preview: macOS only, off by default (turned on in `/mcp`), interactive sessions only (not `-p`), claude.ai sign-in only.
  - It downscales Retina captures and keeps one session lock. It hides apps that weren't approved and leaves its own terminal out of screenshots.
  - Claude Code shows MCP image results inline from v2.1.283.
  - Nothing turns it on from outside: no flag, setting or variable, only `/mcp`, which keeps the choice per project. It can be kept off: a bare `mcp__computer-use` in `permissions.deny` matches all of its tools ([permissions](https://code.claude.com/docs/en/permissions)).

### OpenAI (checked on developers.openai.com)
The survey's OpenAI section describes an older shape.
- **The current tool** is `tools: [{"type": "computer"}]`, with no display or environment fields.
- **Calls.** The model returns `computer_call` items with `call_id`, a batched `actions[]` and `pending_safety_checks`.
- **Actions** use pixel `x`, `y`:
  - `click`, with `button` left, right, wheel, back or forward, and optional modifier `keys[]`;
  - `double_click`, `move`;
  - `drag`, with a `path` of at least 2 points;
  - `scroll`, with `scroll_x` and `scroll_y`;
  - `keypress`, with `keys[]`;
  - `type`, `wait`, `screenshot`.
- **The reply.** The client runs the batch and answers with a `computer_call_output` holding one trailing screenshot: `{"type": "computer_screenshot", "image_url": "data:image/png;base64,…", "detail": "original"}`.
- **Models.** The docs name `gpt-6.1-sol`, `gpt-6.2-sol` and `gpt-6.2-astra`. For Astra they recommend code execution over the computer tool.
- **Legacy:** `computer_use_preview`, with a single `action`, display fields and `truncation: "auto"`.
- **Safety checks** must be acknowledged by a person. Only the `malicious_instructions` code is confirmed; `irrelevant_domain` and `sensitive_domain` are *(unverified)*. Through MCP these checks don't exist at all, so Silt's own grants stand in for them.
- **The Codex CLI** has no computer use of its own: it is a plugin of the Codex desktop app (macOS, Windows), and a feature request for the CLI is open. MCP servers are configured as `[mcp_servers.<name>]`. Whether MCP image results reach the model is *(unverified)*.

### Google (checked on aistudio.google.com)
The survey's Gemini section describes a retired API. `gemini-2.5-computer-use-preview-10-2025` was shut down on 2026-07-28, and its `click_at`, `type_text_at` and `scroll_document` family is legacy.
- **The current tool** is on the Interactions API: `{"type": "computer_use", "environment": "browser" | "desktop" | "mobile"}`.
- **Actions** arrive as `function_call`s: `click`, `double_click`, `triple_click`, `middle_click`, `right_click`, `mouse_down`, `mouse_up`, `move`, `type`, `drag_and_drop`, `wait`, `press_key`, `key_down`, `key_up`, `hotkey`, `take_screenshot`, `scroll`, `navigate`, `go_back`, `go_forward`.
- **Every action carries an `intent`:** the model's one-line reason.
- **Coordinates** are on a normalized grid. The argument tables say integers 0–999, while the sample code and the reference repository divide by 1000. Silt divides by 1000 and clamps to 999, and [#494](https://github.com/Urcra/silt/issues/494) checks it.
- **Results** are `function_result` with text JSON and `{type: "image", mime_type, data}`.
- **Safety.** `safety_decision: require_confirmation` asks the person, and the client then sends a `safety_acknowledgement`.
- **Models:** `gemini-4-*`, `gemini-3.8-flash`, `gemini-3.5-flash-lite`.
- **The Gemini CLI** has an experimental browser agent on chrome-devtools-mcp, not desktop control. Its MCP docs say image results are supported.

### GitHub Copilot CLI (checked on docs.github.com)
- Computer use is a public preview: a bundled MCP plugin for macOS and Windows, turned on with `/computer on`.
  - Nothing turns it on from outside either: `/computer on` saves the preference. Its server is `computer-use`, and `--disable-mcp-server computer-use` keeps it off for a run; `--disable-builtin-mcps` doesn't ([command reference](https://docs.github.com/en/copilot/reference/cli-command-reference)).
- MCP image results didn't reach the model in v1.0.80. The maintainers say the fix ships in v1.0.104 (copilot-cli#4536).
- Images are dropped with BYOK providers (copilot-cli#4600).
- Copilot runs Claude, GPT and Gemini models, so its format follows the model, not the agent.

### Open-weight models
- **Qwen2.5-VL and UI-TARS-1.5** answer in absolute pixels of the image they were given. **Qwen3-VL** answers on a 0–1000 grid (checked in the Qwen3-VL technical report).
- **UI-TARS-1.5-7B** is Apache-2.0.
- **OmniParser v2**'s detector weights are AGPL-3.0. Its VM control API had CVE-2025-55322 (an unauthenticated bind to 0.0.0.0).
- **No common tool format.** Neither model family has one across providers, so through MCP they get Silt's agnostic format. In the `local` agent, whose requests Silt builds, they get the function their cookbooks declare, Qwen-Agent's `computer_use` (one `action` per call: `key`, `type`, `mouse_move`, the clicks, `left_click_drag` from the cursor, `scroll` in wheel notches with positive up, `wait`, `terminate`), on their own grid, with a screenshot after every call as their loop shows one each turn.
  - UI-TARS-1.5 answers in a text format of its own (`click(start_box='(x,y)')`); being Qwen2.5-VL underneath, it's given Qwen's function in pixels instead *(unverified with the real model)*.
  - Qwen2.5-VL's pixels are those of the image as its processor resized it, to multiples of 28. A 1280×800 screenshot is close to that already, so a click should land within about half a percent *(unverified with llama.cpp's resizing)*.

## What the survey gets right about the harness
The survey's evidence is benchmarks run by labs and vendors. The numbers are *(unverified)*, but the direction is consistent across all of them, and the reasoning stands on its own:
- **The loop is the cost.** Each step re-reads every screenshot still in context, so an unpruned loop grows quadratically. Pruning one screenshot per turn breaks the prompt cache, and on Claude 5.x it invalidates later thinking blocks.
  - Prefill dominates latency, not capture or input *(unverified, OSWorld-Human)*.
  - So: batch actions, wait inside a call, and keep the tool list byte-identical across turns.
- **The hybrid channel wins.** An accessibility tree with short refs, compact diffs after each action, and screenshots taken only on demand.
  - microsoft/Hybrid-Computer-Use (MIT; checked that it exists) reports higher scores with fewer steps and lower cost than a screenshot-per-action driver, across four model families *(unverified figures)*.
  - Its interface is two MCP tools, `ax` and `gui`. Both are batched, up to 64 actions, with in-call waits and a uniform status envelope.
- **Guard against stale state.** Before acting, resolve refs against the live tree and check the window geometry. If a dialog moved things, refuse the batch and return a fresh view rather than click blind.
- **Settle instead of sleeping.** Compare successive frames with a 64-bit difference hash (dHash) until a few bits of drift are all that's left. Treat repeated clicks near one spot on an unchanged frame as a loop, and say so.
- **Keep images lossless and small.** Use PNG, not JPEG: flat UI and small text suffer from JPEG artefacts. 1280×800 halves Claude's token count against 1080p and stays readable; `zoom` covers the dense parts.
- **Check outcomes programmatically** where possible: a file on disk, an accessibility state. A GUI has no exit code.
- **Separate the computer from the model.** One driver with a canonical action list, and thin per-family adapters on top. Anthropic's original demo ran its agent loop inside the desktop container and tied it to one SDK, which is the mistake to avoid.
- **Supervision is part of the product.** A live view, Take over / Return control, and a stop that the agent can't intercept.

## Platforms

| OS | Capture | Accessibility | Input | Traps |
|---|---|---|---|---|
| Linux, X11 or Xvfb | XGetImage or SHM | AT-SPI2 | XTest | Wait for the X server and window manager before the first capture |
| Linux, Wayland | xdg-desktop-portal ScreenCast (PipeWire) | AT-SPI2 | portal RemoteDesktop (libei) | XTest can't reach native Wayland surfaces. The portal asks for consent once, and a locked screen blocks it |
| macOS | ScreenCaptureKit | AXUIElement, AXObserver | CGEvent | Retina scale. `CGEventPostToPid` drops mouse events to Chromium and Electron apps *(unverified)*. TCC permissions |
| Windows | Windows.Graphics.Capture, DXGI duplication | UI Automation | `SendInput` | Declare PerMonitorV2 DPI awareness. UIPI drops input to elevated windows; the secure desktop and a locked session block it |

In Rust these are `x11rb` (XTest, SHM; no `unsafe` needed), `atspi` (on zbus), `ashpd` (portals), and Apple's and Microsoft's APIs behind `silt-os` ([ADR 0045](../adr/0045-windows-natively-and-in-wsl.md)).

**Coordinates go through one pipeline,** unit-tested at each scale:
1. Capture at physical size, and record the display's origin and DPI scale.
2. Downscale to the model's canvas.
3. Map the model's grid (pixels, or normalized 1000) back to the canvas, adding a zoom's crop offset.
4. Scale to the OS's units: logical points on macOS, physical pixels on Windows PerMonitorV2.

## Safety
- **Every pixel is untrusted input.** A page, an email or a PDF on screen can carry instructions. This is the same threat as [ADR 0016](../adr/0016-untrusted-peer-content.md) and [ADR 0093](../adr/0093-silt-sandboxes-the-agents-it-starts.md)'s threat model, so the same answers apply:
  - no credentials inside the sandbox (the gateway adds them);
  - egress by rule;
  - approvals the agent can't answer.
- **The desktop is its own sandbox.** The agent's sandbox gets no display socket. A display socket is a way out of the sandbox (input into other windows, the clipboard), so the agent reaches the desktop only through Silt's tools.
- **Driving the person's desktop is a different risk.** Every click lands in signed-in apps. That needs:
  - an app allowlist;
  - hiding or blacking out other windows in captures;
  - one session at a time;
  - a stop the agent can't intercept.

  Claude Code's and Codex's own local computer use do the same. Both refuse to drive terminals and themselves.
- **Screenshots can't be redacted** the way text is. They stay on the machine that took them unless a workspace opts in.

## Open questions
- Does Codex pass MCP image results to the model? Which Copilot version is the minimum in practice? ([#494](https://github.com/Urcra/silt/issues/494))
- Gemini's grid: is it divided by 999 or 1000? ([#494](https://github.com/Urcra/silt/issues/494))
- Copilot and OpenCode run many model families. Silt can choose the profile only when it knows the model; otherwise it falls back to the agnostic one.

## Sources
- Claude: [computer use tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/computer-use-tool), [browser use tool](https://platform.claude.com/docs/en/agents-and-tools/tool-use/browser-use-tool), [Claude Code computer use](https://code.claude.com/docs/en/computer-use), [Claude Code MCP](https://code.claude.com/docs/en/mcp)
- OpenAI: [computer use](https://developers.openai.com/api/docs/guides/tools-computer-use), [integration and migration](https://developers.openai.com/api/docs/guides/tools-computer-use-integration), [Codex MCP](https://learn.chatgpt.com/docs/extend/mcp?surface=cli), [openai/codex#20851](https://github.com/openai/codex/issues/20851)
- Google: [computer use](https://aistudio.google.com/docs/computer-use), [deprecations](https://aistudio.google.com/docs/deprecations), [google-gemini/computer-use-preview](https://github.com/google-gemini/computer-use-preview), [Gemini CLI MCP](https://geminicli.com/docs/tools/mcp-server/)
- GitHub: [Copilot CLI computer use](https://docs.github.com/en/copilot/how-tos/copilot-cli/use-copilot-cli/computer-use), [github/copilot-cli#4536](https://github.com/github/copilot-cli/issues/4536), [github/copilot-cli#4600](https://github.com/github/copilot-cli/issues/4600)
- Harnesses and models: [microsoft/Hybrid-Computer-Use](https://github.com/microsoft/Hybrid-Computer-Use), [trycua/cua](https://github.com/trycua/cua), [OSWorld-Verified](https://xlang.ai/blog/osworld-verified), [UI-TARS-1.5-7B](https://huggingface.co/ByteDance-Seed/UI-TARS-1.5-7B), [OmniParser releases](https://github.com/microsoft/OmniParser/releases), [CVE-2025-55322](https://osv.dev/vulnerability/CVE-2025-55322), [Qwen3-VL report](https://arxiv.org/abs/2511.21631)
- Protocols: [ACP tool calls](https://agentclientprotocol.com/protocol/tool-calls), [Playwright `ariaSnapshot`](https://playwright.dev/docs/api/class-locator)
