# Harnesses for agents on local models, compared with Silt's (ADR 0092)

Researched 2026-12-04. The questions: how does Silt's local model harness (`silt-llm`, the daemon's gateway, the `local` agent) compare with the other harnesses people use for local models? What tools does each give the model, and should a model do as well in Silt as it does elsewhere, such as under Unsloth?

Nothing here was run on a GPU: Silt's side is from reading its code, the others' from their documentation. llama.cpp's flags were checked against its server README that day; the rest is from the sources at the end. Claims marked *(unverified)* come from secondary sources or from memory.

## Silt's harness, as it is
- **The runtime (`silt-llm`, `crates/silt-daemon/src/gateway.rs`).**
  - Models come from Hugging Face's GGUF search. Every file is pinned by the SHA-256 the Hub keeps for it.
  - `context_to_fit` sizes the context from the GGUF header: KV bytes per token = layers × KV heads × (key + value) × 2, as f16. It sums the devices' total memory and halves from 131k until weights, KV cache and 1 GiB fit in nine tenths of it.
  - `llama-server` starts with `--jinja -ngl 999 -c <context>` on loopback with a per-start key. `Installed::flags` exists, but nothing sets it.
  - One model is loaded at a time (`schedule.rs`). A swap waits for the loaded model's requests, and the model unloads after ten idle minutes.
  - The gateway forwards OpenAI's chat API and Anthropic's Messages API with a token per run. Claude Code's `local:` runs get `ANTHROPIC_BASE_URL`, `CLAUDE_CODE_AUTO_COMPACT_WINDOW` and `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC`.
- **The agent (`silt-local`).**
  - It speaks OpenAI chat, streamed, with native `tool_calls` only. Malformed arguments or unknown tools are reported back to the model. A call the server didn't parse, left as text in the answer, ends the turn.
  - It makes at most 40 model calls per turn. It sends no sampling parameters.
  - The system prompt is two sentences, and the seven tool definitions add a few hundred tokens.
  - It compacts after a step whose usage reaches four fifths of the context. The same model summarizes everything before the latest prompt, and the summary is appended to the system prompt.
  - Reasoning (`reasoning_content`) is shown as thoughts but isn't kept in the history.

## The others
- **llama.cpp itself** has become a harness of its own in 2026.
  - `--jinja` is on by default. It has per-model tool-call parsers, a generic JSON fallback, and lazy grammars that constrain decoding once a call starts.
  - `--fit` (on by default) fits whatever the user didn't set to the devices' *free* memory. It shrinks the context and moves MoE experts to the CPU. `llama-fit-params` prints the result without loading.
  - Router mode (`--models-dir`, `--models-max`, `--models-memory-margin`) loads and unloads models by LRU and memory.
  - `--reasoning-preserve` (on by default) keeps reasoning across turns for templates that support it.
  - `--tools` gives the built-in web UI an agent, and `--tools-runtime docker:<image>|ssh:<host>` runs its tools elsewhere.
- **Unsloth.**
  - Its dynamic GGUF quants (UD-…) are what Silt's guide recommends. It names UD-Q2_K_XL as the least for tool calling.
  - Unsloth Studio and `unsloth run` serve them through `llama-server` on OpenAI, Anthropic and Responses endpoints, with three additions:
    - context and sampling picked per model when none are given;
    - "self-healing" tool calls, which repair calls that leak into the answer as XML (their test: XML leaks went from 10/10 to 0/10 with Qwen3.5-4B);
    - server-side tools (code execution, web search), which must be turned off with `--disable-tools` for an outside agent, or they swallow its calls.
  - `unsloth start <agent>` launches Claude Code, Codex, OpenCode, DeepSeek Harness and others against it. It isn't an agent loop of its own.
- **DeepSeek Harness (`dsh`).** DeepSeek's own MIT-licensed agent, on npm since 2026-08-10 and still a developer preview.
  - It brings no runtime: a local model is a custom OpenAI-compatible endpoint, with switches for what each gateway refuses (developer role, `max_tokens` field, thinking format).
  - It prunes tool results deterministically before summarizing, and compacts on an overflow error as well as by pressure.
  - Its sandbox has Landlock, bwrap, Seatbelt, Windows ACL and SSH backends.
- **Ollama and LM Studio** are runtimes with launchers (`ollama launch`) and Anthropic endpoints.
  - Ollama's default context goes by VRAM tier (4k below 24 GB), and it truncates past it silently.
  - LM Studio falls back to a prompt-defined text format (`[TOOL_REQUEST]…[END_TOOL_REQUEST]`) for models without native tool calls, and estimates memory before loading (`lms load --estimate-only`).
- **Goose** embeds llama.cpp since April 2026. It sizes the context from free memory, and gives models without native tool calls an emulated shell-only tool.
- **Aider and mini-swe-agent** use no tool-calling API.
  - Aider has the model write edits in a text format (SEARCH/REPLACE and others) and sends a ranked repository map.
  - mini-swe-agent parses one bash command per answer, and is the scaffold behind SWE-bench's bash-only board.
- **llama-agent** (a llama.cpp fork) is closest to `local` in size.
  - Its tools are bash, read, write, edit, glob and update_plan.
  - It compacts at about 75% into a structured summary it keeps updating, and compacts and retries on overflow.
  - It stops repeated identical tool calls.

## The tools each gives the model
| Harness | Tools |
|---|---|
| Silt's `local` | `read_file`, `list`, `glob`, `grep`, `edit` (exact, unique match), `write`, `run` (shell, last 64 KB kept) |
| Claude Code (on Silt's gateway, Unsloth's or any other) | Bash with background shells, Read, Write, Edit, Glob, Grep, WebFetch, WebSearch, a todo list, subagents (Task), NotebookEdit, plan mode, skills, MCP servers. The exact set changes by release; WebSearch is Anthropic's server tool, so it doesn't work on a local model |
| Unsloth Studio's own chat | Code execution (Python, Bash) and web search, run by the server. With `--disable-tools`, the outside agent's tools instead |
| DeepSeek Harness | Files, search (ripgrep), `str_replace_editor`, a persistent bash or pwsh, web, todo, ask the user, subagents, background jobs, skills, MCP, plan mode, computer use, programmatic tool calling. Its benchmark profile is a persistent shell and `read_image` only |
| OpenCode | read, write, edit, patch, glob, grep, shell, webfetch, websearch, question, skill, subagent, sessions, worktrees |
| Codex CLI | shell, `apply_patch`, `update_plan`, `view_image`, web search *(unverified for late 2026)* |
| llama.cpp `--tools` | `read_file`, `file_glob_search`, `grep_search`, `exec_shell_command`, `write_file`, `edit_file`, `get_info` |
| llama-agent | bash, read, write, edit, glob, `update_plan` |
| mini-swe-agent | bash only, parsed from text |
| Aider | none: edit formats and a repository map |

Silt's set is the common core, the same as llama.cpp's own. It has no todo or plan tool, no subagents, no web tools (deliberately, for Local only), no patch tool, and no persistent shell: each `run` starts a new `sh`, so `cd` and exported variables don't carry over.

## Should a model do as well in Silt?
**The model's own output can be the same.** Silt runs the same `llama-server` Unsloth runs, on the same GGUF files. What differs is how the server is set up, and today Silt sets up less:
- **Sampling.** Silt passes none, so llama.cpp's generic defaults apply. Unsloth applies the model maker's, such as Qwen's temperature 0.6, top_k 20, min_p 0 for thinking. Wrong sampling shows as loops and malformed calls, more on small quants ([#563](https://github.com/Urcra/silt/issues/563)).
- **Context.** For hybrid models such as Qwen 3.5 and 3.6, Silt's estimate counts every layer as full attention. With an f16 KV cache, it starts them with a fraction of the context Unsloth's settings give on the same card ([#560](https://github.com/Urcra/silt/issues/560), [#561](https://github.com/Urcra/silt/issues/561)).
- **MoE models larger than the GPU** run under Unsloth with experts on the CPU (`--fit`). In Silt they are "too big" ([#560](https://github.com/Urcra/silt/issues/560)).
- **Tool calls that leak as text** are repaired by Unsloth. In Silt they end the turn; a fixed chat template is the cure Silt plans ([#138](https://github.com/Urcra/silt/issues/138)).

**Claude Code through Silt and through Unsloth is the same harness.** With the server set up alike, its results should match. One difference costs speed, not quality: Silt doesn't set `CLAUDE_CODE_ATTRIBUTION_HEADER=0`, so every request misses the prompt cache, which Unsloth measured as about 90% slower ([#562](https://github.com/Urcra/silt/issues/562)).

**Silt's `local` against Claude Code:**
- Published comparisons in 2026 found a minimal harness close to the large ones on the same local model:
  - mini-swe-agent and Claude Code were within about 5 points on SWE-bench Verified with Qwen 3.6 35B-A3B and Qwen 3.8 27B, while Claude Code's first request was about 17k tokens against 1.4k (arXiv 2610.04433, from a summary);
  - structured tools helped consistently, and context compression and general subagents sometimes hurt (arXiv 2609.32459).
- `local` is that kind of harness. On a local GPU, a prompt about a tenth the size reads much faster.
- Two bugs keep it short of that on long tasks today:
  - **A long turn can't compact,** so it fails once its tool loop fills the context ([#558](https://github.com/Urcra/silt/issues/558)).
  - **Reasoning is dropped between tool calls,** which models trained to keep it (gpt-oss, DeepSeek V3.2 and later, GLM, Kimi K2 thinking) handle poorly ([#559](https://github.com/Urcra/silt/issues/559)).
- With those fixed and the server set up as above, `local` should come within a few points of Claude Code on the same model for coding tasks, and be faster. That is an expectation from the comparisons above, not a measurement: [#142](https://github.com/Urcra/silt/issues/142), real hardware, should measure it.

## Smaller findings, not filed yet
- `edit` takes only an exact match. Aider, OpenCode and Codex fall back to whitespace-tolerant matching, which local models need more often.
- `grep` and `glob` skip a fixed list of folders, not what `.gitignore` says. The `ignore` crate would do that, as ripgrep does.
- Nothing stops a model repeating the same call until the 40-step limit.
- `run` kills only `sh` at a timeout or cancel, not the processes it started. The daemon's `silt_os::kill_tree` would kill them all.
- Whether a path is outside the project is decided when a call is planned, not when it writes, so a link swapped in between isn't caught.
- The system prompt names no working directory, OS or date, and doesn't read the project's `AGENTS.md` or `CLAUDE.md`. Adding them once at a session's start keeps the prompt prefix cacheable.
- Router mode could later replace Silt's own swapping, once `--fit` decides placement.

## Sources
- llama.cpp: [server README](https://github.com/ggml-org/llama.cpp/blob/master/tools/server/README.md) (`--fit`, router mode, `--jinja`, `--reasoning-preserve`, `--tools`, `--tools-runtime`), [function calling](https://github.com/ggml-org/llama.cpp/blob/master/docs/function-calling.md), [Anthropic Messages API](https://huggingface.co/blog/ggml-org/anthropic-messages-api-in-llamacpp)
- Unsloth: [Claude Code guide](https://unsloth.ai/docs/basics/claude-code) (attribution header, `--disable-tools`, sampling), [Studio chat](https://unsloth.ai/docs/new/studio/chat) (self-healing tool calls), [API](https://unsloth.ai/docs/basics/api), [`unsloth start`](https://unsloth.ai/docs/integrations/unsloth-start), [Dynamic GGUFs](https://unsloth.ai/docs/basics/unsloth-dynamic-2.0-ggufs), [Codex](https://unsloth.ai/docs/basics/codex)
- DeepSeek Harness: [repository](https://github.com/deepseek-ai/deepseek-harness) (README, `docs/tool-catalog.md`, `docs/agent-lifecycle.md`, `docs/user/guide/providers.md`), [DeepSeek's Anthropic API](https://api-docs.deepseek.com/guides/anthropic_api)
- Ollama: [launch](https://ollama.com/blog/launch), [Claude Code](https://docs.ollama.com/integrations/claude-code), [context length](https://docs.ollama.com/context-length), [streaming tool calls](https://ollama.com/blog/streaming-tool)
- LM Studio: [0.4.0](https://lmstudio.ai/blog/0.4.0), [Claude Code](https://lmstudio.ai/docs/integrations/claude-code), [tool use](https://lmstudio.ai/llms-full.txt)
- Agents: [OpenCode tools](https://opencode.ai/docs/tools/), [Goose's built-in inference](https://goose-docs.ai/blog/2026/04/24/use-goose-with-built-in-local-inference), [Goose toolshim](https://goose-docs.ai/docs/guides/tool-shim), [Aider edit formats](https://aider.chat/docs/more/edit-formats.html), [Aider repo map](https://aider.chat/docs/repomap.html), [Aider on Ollama](https://aider.chat/docs/llms/ollama.html), [mini-swe-agent](https://github.com/SWE-agent/mini-swe-agent), [llama-agent](https://github.com/gary149/llama-agent), [OpenHands on local models](https://docs.openhands.dev/openhands/usage/llms/local-llms.md), [Hugging Face: local agents](https://huggingface.co/docs/hub/agents-local)
- Comparisons: [What does a harness buy? (summary)](https://dev.to/gabrielanhaia/same-model-different-coding-agent-harness-scores-mostly-held-cost-moved-up-to-3x-31o1), [Beyond the Model](https://arxiv.org/abs/2609.32459), [LEGO-RL](https://arxiv.org/pdf/2608.17393)
