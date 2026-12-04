# 0164: Deep research

- Status: accepted
- Date: 2026-12-04
- Builds on: [ADR 0059](0059-chats-without-a-project.md) (chats without a project), [ADR 0065](0065-workspaces.md) (workspaces and org policy), [ADR 0076](0076-artifact-types-slides-canvases-and-data-pages.md) (typed artifacts), [ADR 0077](0077-docs-and-sheets-edited-together.md) (collaborative `doc` artifacts), [ADR 0093](0093-silt-sandboxes-the-agents-it-starts.md) (Silt's sandbox), [ADR 0104](0104-one-plugin-model.md) (Wasm plugins), [ADR 0120](0120-agents-ask-other-agents.md) (agents ask other agents), [ADR 0132](0132-auto-for-agents-without-an-auto-mode.md) (auxiliary verifier sessions over ACP), [ADR 0134](0134-no-telemetry-and-an-offline-switch.md) (offline switch), [ADR 0157](0157-re-enable-antigravity-asks-usage-and-auto-judge.md) (unmodified ACP agent parity)

## Context
People use Silt both for open-ended technical investigations in a repository (comparing libraries, auditing protocols, designing a subsystem against the codebase) and for standalone research in a chat (evaluating hardware, surveying literature, comparing tools).

Running those investigations in a single normal agent turn hits four structural limits documented across 2025–2026 deep research evaluations:
- **Context pollution and sequential bottlenecks.** Reading dozens of full webpages, PDFs, or source files inside one context window causes raw boilerplate to drown out key facts ("noise domination"), triggers premature compaction, and executes sub-questions serially instead of in parallel.
- **No upfront alignment on scope and compute.** Multi-step research consumes roughly 10–15× the tokens of a normal turn and runs for minutes rather than seconds. Without a brief plan pause, an agent can spend twenty minutes investigating the wrong angle or redundant sources.
- **Fluent reports hide citation and recall failures.** Evaluations (DeepResearch Bench, GroundLM, Tow Center) show that executive formatting does not predict attribution accuracy: early misunderstandings propagate through a single trajectory, citations misattribute claims, inline URLs break, and reports omit substantive counter-evidence due to anchoring and homogeneity bias.
- **Indirect prompt injection across web and private tools.** Giving one agent simultaneous access to untrusted public webpages and authenticated workspace plugins, credentials, or writable repositories allows instructions hidden in retrieved pages to hijack tool calls or exfiltrate private data.

Silt already has the primitives a reliable deep research system needs:
- **Multi-agent ACP hosting** (ADR 0120, ADR 0132, ADR 0157): the daemon starts isolated sessions across any unmodified ACP agent and model the workspace allows on the person's own sign-ins, with no extra LLM API keys.
- **Process and network sandboxing** (ADR 0093, ADR 0106) and **capability-bound Wasm plugins** (ADR 0104): the daemon can confine web-reading workers so they hold no credentials, no mutating plugins, and no access to private data.
- **Threads, artifacts, CRDT docs, and FTS5 search** (ADR 0059, ADR 0076, ADR 0077): asynchronous runs, cross-machine handoff, live steering, sharing, and a searchable library of past research reports.

## Decision

### 1. Architecture: a Silt-orchestrated five-stage pipeline over ACP
Silt orchestrates deep research in the daemon using an explicit **Orchestrator-Worker-Writer-Verifier** state machine, keeping reading parallel and isolated while keeping synthesis unified and post-hoc verification independent.

A new pure crate, **`silt-research`** (no I/O, built for `wasm32`), owns the Sans-I/O state machine, plan/brief/ledger/audit/report schemas, effort budgets, isolation partitioning, HTML-to-Markdown readability extractor, citation/quote verifier, and Markdown exporter. The daemon (`silt-daemon::research` and `silt-daemon::fetch`) drives the I/O: ACP sessions, clean page fetching, deterministic URL/DOI checks, and checkpoint persistence.

Every deep research run executes up to five stages:

1. **Scope and plan (`scoping` → `awaiting_plan`).**
   - A Lead session reads the user's prompt, attachments, and (in project threads) the repository layout and relevant past Silt reports. It reads no untrusted public webpages at this stage.
   - It produces a structured `ResearchPlan`: refined research question, 3–10 concrete sub-questions (each tagged with its source class — `web`, `repo`, `attachments`, `past_reports`, or named read-only plugin — and whether it is a counter-evidence / dissenting-view check), effort tier, and model assignments.
   - By default (**Review plan first**), the run pauses in `awaiting_plan`, surfacing in **Needs you**. The person can edit, toggle, or add sub-questions, adjust effort or max concurrency, steer the plan via the composer, or click **Start research**. Turning off plan review proceeds straight to stage 2.

2. **Parallel isolated investigation (`investigating`).**
   - The daemon spawns parallel Worker sessions over ACP (up to the effort and workspace concurrency cap), each as a child thread in the parent's family (reusing ADR 0120's nested ask model so each worker's transcript stays inspectable and stoppable in the sidebar).
   - Worker and verifier sessions obey workspace and organization agent rules (`policy.agents` and `policy.research.agents`) uniformly across every installed ACP agent (ADR 0157).
   - Each worker starts in an isolated context window with *only* its sub-question brief and its allowed source class. It never sees raw webpages fetched by other workers.
   - Workers fetch webpages through `silt_research_fetch` (recording normalized Markdown snapshots in Silt's **Source Ledger** as BLAKE3 blobs), read chunks via `silt_research_read_source`, persist structured notes via `silt_research_note`, and finish with a tight **Finding Brief** (1,000–2,000 tokens).
   - At any point during investigation, the person can **Steer** the run or press **Synthesize now** to move straight to drafting with the evidence already gathered.

3. **Unified single-agent synthesis (`synthesizing`).**
   - Reading is parallel; writing is coupled. One Writer session (on the Lead's agent and model) receives the approved plan, every condensed Finding Brief, and the Source Ledger index (IDs, titles, URLs, domains, fetch times, excerpts, and blocked/paywalled notices).
   - Because what it reads came from the web, the Writer never runs in the parent thread: it runs in an isolated fork of its own, offline in Silt's sandbox, with no Silt tools (section 3).
   - It produces a single coherent **Research Report** (`kind: "report"` artifact), citing sources strictly by ledger ID and surfacing gaps or conflicting evidence explicitly. Where architecture comparisons or empirical figures help the reader, the Writer embeds framed inline diagrams (Mermaid or sanitized inline SVG figures with headlines and captions) and interactive multi-panel charts directly in the report body.

4. **Deterministic grounding and independent critic verification (`verifying`).**
   - **Pass A — Deterministic verification (daemon, no LLM):**
     - Validates that every inline citation resolves to a recorded ledger source (zero fabricated citation IDs).
     - Verifies URL reachability and records HTTP status from cached fetches or live checks (respecting `SILT_OFFLINE` and Settings › Network).
     - Validates academic DOIs and arXiv IDs against authoritative metadata APIs (CrossRef / arXiv) when online.
     - Runs normalized substring and token-overlap quote checks against the cached BLAKE3 source snapshots held in the ledger.
   - **Pass B — Independent Claim-to-Source Critic (ACP session, skipped on `quick`):**
     - Runs in a fresh verifier session (like ADR 0132's Auto judge: no worker reasoning traces — preventing hallucination propagation), isolated and offline like the Writer. Defaults to a *different* allowed agent/model family when more than one is configured, otherwise the Lead's model.
     - Receives each cited claim paired *only* with its bound cached source passages, grading each claim as `verified`, `partial`, `contradicted`, `unverified` (source paywalled/blocked/unavailable), or `broken` (404 / unresolvable), and audits plan sub-question coverage (`covered`, `partial`, `gap`).

5. **Done (`done`).**
   - The verified `report` artifact opens beside the conversation and enters the Artifacts gallery and search index so later threads and agents can reuse completed reports via `silt_research_search`.

### 2. Effort routing and budgets
Every run picks an effort tier:

| Tier | Parallel workers | Verification | Typical runtime |
|---|---|---|---|
| **Quick** | 1–2 | Deterministic URL/DOI/quote checks | 1–3 min |
| **Standard** *(default)* | 3–5 | Deterministic + Independent Critic | 4–12 min |
| **Thorough** | 6–10 (capped by concurrency limit) | Deterministic + Cross-model Critic + counter-evidence sub-question | 12–30 min |

If one worker fails, times out, or hits its model plan limit, the run preserves all completed worker briefs and cached sources so the person can **Retry worker**, **Switch model**, or **Synthesize with remaining**.

Run state is checkpointed to `$SILT_HOME/research/<id>.json` after every stage and worker completion. On daemon restart, active runs read as stopped with all completed briefs intact.

### 3. Retrieval, source ledger, and least-privilege isolation
Deep research applies CaMeL-inspired separation between untrusted web content and private local/enterprise data. A run's own threads (its web workers, local workers, Writer and Critic) are **isolated**: each has a role the daemon keeps in `$SILT_HOME/research/threads.json`, so it stays isolated after its run ends or the daemon restarts, should anyone resume it.

- **Who reads what.**
  - **Public web workers** read untrusted pages, so they hold nothing private. They run in Silt's sandbox (ADR 0093) with network `full` (which never reaches loopback, private ranges or cloud metadata), an **empty scratch folder** as their checkout, and none of the machine the person handed other threads: no extra folders, ports, address ranges, devices, GPU, Docker or ssh-agent. The gateway adds **none of the workspace's credentials**, the workspace's environment variables are left out, and the person's agent memory is neither mounted nor told to them. Of plugins they reach only the workspace's chosen search plugin, if any.
  - **Local workers** read the repository (under `Preset::Plan`) and attachments, never anything from the web, with network `none` in the sandbox and no plugins.
  - **The Writer and Critic** read what the workers brought back, the web's included, so each runs in an isolated fork, in the sandbox with network `none`, with no Silt tools and no plugins: everything they need is in their prompt.
  - The **Planner** reads only the question and the titles of past reports, so it may run in the parent thread.
  - Only structured, provenance-tagged Finding Briefs and notes cross from workers to the Writer.
- **What an isolated thread reaches of Silt.** Its MCP server lists only its role's tools (web worker: `silt_research_fetch`, `silt_research_read_source`, `silt_research_note`; local worker: `silt_research_note`; Writer and Critic: none), with none of history, peers, asks, skills, memory or artifacts. The daemon holds it to the same: a request carrying an isolated thread's run token is answered only for its hooks' capture, its one plugin, its role and the ledger's tools. Forked threads also start without their parent's conversation.
- **The ledger's tools check the caller's part.** `silt_research_fetch` and `silt_research_read_source` answer only a web worker whose turn is running in a run still investigating, and `silt_research_note` only a running worker. A thread that started a run cannot fetch through the daemon, which would reach the web past its own sandbox.
- **Without a sandbox.** Where this machine can't make Silt's sandbox (native Windows, or no bubblewrap), web workers don't run unless the person ticks **Run this research outside the sandbox** on the plan card, which warns that its web workers, Writer and Critic would run as them, able to read their files. A run an agent started with `silt_research` never offers this, nor does a workspace whose rules keep web research in the sandbox (`research.sandbox_web_workers`, org-enforceable) or require Silt's sandbox for every agent. **Run with repo & attachments only** is always offered. Where the sandbox exists, it is always used: there is no setting to turn it off.
- **Offline and Local-only workspaces (ADR 0092, ADR 0134).**
  - When `SILT_OFFLINE=1` or the workspace is **Local only**, `Web` and online DOI lookups are disabled automatically; deep research still runs over the repository, attached files, and past Silt reports using local models.
- **Silt Source Ledger and clean fetching.**
  - Web workers get scoped research MCP tools:
    - `silt_research_fetch(url)`: fetches through the daemon with `Accept: text/markdown, text/html;q=0.9`, stripping HTML boilerplate into clean Markdown, caching the snapshot as a BLAKE3 blob, and assigning a stable source ID (`s1`, `s2`, …). Never bypasses CAPTCHAs or bot-walls; blocked or paywalled responses are recorded honestly as `blocked` / `paywalled`.
    - `silt_research_read_source(id, offset?, limit?)`: progressive disclosure over large cached pages.
    - `silt_research_note(finding)`: persists distilled findings and verbatim quotes bound to source IDs.
  - The fetcher refuses non-HTTP schemes, embedded credentials, and every private, loopback, link-local, CGNAT, documentation, multicast or metadata address, including IPv6 forms of private IPv4 (mapped, compatible, NAT64, 6to4). It resolves names through a resolver of its own that refuses a name with any such address, and connects only to the addresses it checked, redirects included, so a name rebinding between the check and the connection or a redirect to a private name gets nowhere. It uses no proxy, which would resolve and connect past that check.

### 4. Where Deep Research lives in Silt
- **Added from the composer's `+` menu everywhere.**
  - In **New chat** (`/chat`), **New thread** (`/`), and any existing thread, clicking the composer's **`+`** button offers **`Deep research`** beside `Attach files` and `Slash commands`.
  - Picking **`Deep research`** inserts a compact removable pill in the composer footer (`Deep research · Standard ▾ ×`). Clicking it opens an options popover for effort, sources, `Review plan first`, and agent routing. Removing it with `×` returns the composer to a normal prompt.
  - Sending a question with the pill starts a run, and is how the person **adds Deep Research to the thread**: from then on the thread's agent has the research tools (section 4's last part). A thread it was never added to gets none of them.
- **Thread conversation and sidebar.**
  - The plan approval card sits inline in the conversation using Silt's amber-bordered plan card pattern and appears in **Needs you**.
  - During execution, a compact **Research progress card** shows the four stages, live worker rows (agent mark, sub-question, isolation badge, sources count, elapsed time, status), live source totals, and **Synthesize now** / **Stop** controls.
  - Worker child threads fold into one expandable row beneath the parent thread in the sidebar.
- **The `report` artifact kind — editorial reading with verifiable grounding.**
  - `report` is a typed JSON artifact (`silt_proto::artifact_types::TYPES`) validated by `silt-research` — safe by construction (no arbitrary HTML/JS execution) and served identically by the daemon, the hosted server, and read-only links with **no wire protocol bump**.
  - **Calm editorial toolbar:** report title and version on the left; **`Contents ▾`** (dropdown outline + plan coverage checklist), compact verification pill (`34/38 verified ▾` opening the on-demand Claim Audit drawer), **`Share & export ▾`** (copy link, Markdown download, **Save to `docs/research/`**), and primary **`Create ▾`** menu to spin off derivative Silt artifacts (`Slide deck` → `slides`, `Data page` → `data`, `Interactive webpage` → `html`, `Spreadsheet` → `sheet`, or `Edit collaboratively` → `doc`).
  - **Editorial prose with inline visuals and quiet citations:** single-column centered reading measure (`~760 px`), quiet inline `⌄` citation disclosures (expanding bound source cards and verbatim cached quotes directly beneath the paragraph), framed inline diagrams (Mermaid / sanitized SVG), interactive multi-panel horizontal bar charts (Nous chart tokens, hover-to-compare across panels), comparison tables, and collapsible **`Sources used in the report`** and **`Sources reviewed but not used`** lists at the bottom.
- **Settings › Research, MCP tools, and CLI.**
  - **Settings › Research** sits under Workspace beside **Auto** and **Plugins** with per-workspace cards and org-policy locks (Lead/Workers/Verifier agents, default effort, max parallel workers, web search plugin, **Keep web research in the sandbox**, and whether agents may invoke `silt_research`).
  - **Only in a thread the person added Deep Research to** do agents get `silt_research`, `silt_research_status` and `silt_research_search` over MCP, with a sentence on them in the server's instructions (governed by workspace policy, counting as a command like `silt_ask`). Everywhere else they are neither listed nor answered, so an agent can't start research the person didn't ask for, and its context holds no tools it can't use. Which threads have it is kept per machine; a client already running hears `notifications/tools/list_changed` on its next call once the thread's tools change.
  - CLI: `silt research "<question>" [--effort quick|standard|thorough] [--chat] [--skip-plan]`.

### 5. Crate boundaries
- **`silt-research` (new pure crate):** Sans-I/O state machine, plan/brief/ledger/audit/report types and validator, isolation partitioner, HTML-to-Markdown extractor, deterministic quote matcher, Markdown exporter, and prompt builders.
- **`silt-workspace` (pure):** optional `ResearchPolicy` (org-cappable) and `ResearchDefaults` on `Policy` and `Defaults`.
- **`silt-proto` (pure):** `"report"` in `artifact_types::TYPES`, validated by `silt-research`.
- **`silt-daemon`:** `research.rs` (ACP orchestrator + checkpoints), `fetch.rs` (clean fetcher + BLAKE3 cache + deterministic URL/DOI verifier), `/api/research/*` routes, and `BusEvent::Research`.
- **`silt-mcp` & `silt-cli`:** MCP tools and `silt research` command.
- **`web/`:** `+` menu entry + removable pill/popover (`DeepResearchChip`), inline plan/progress/error cards (`ResearchCards`), editorial `ReportView` artifact viewer, and `Settings › Research` (`ResearchSettings`).

## Consequences
- **No new LLM API keys required.** Deep research runs on whatever ACP agents the person already signed into (and `local` models offline), governed uniformly by workspace and organization agent policies (ADR 0157).
- **No wire protocol break.** `report` artifacts use existing artifact blobs and `ResearchPolicy` / `ResearchDefaults` are optional workspace fields safely ignored by older machines.
- **Stronger isolation than single-agent browsing.** Splitting sandboxed public-web workers from offline read-only repo workers, and running the Writer and Critic offline, prevents untrusted public pages from accessing private code, plugins, credentials or history, within ADR 0106's boundary. What remains is the report itself: it holds what the web said, so the person, and any agent in the parent thread that reads it, should read it as such.
- **Web research needs a sandbox, or the person's say-so.** On a machine without one, web research runs only when the person allows it for that run, and never when an agent started it.
- **Behind a mandatory proxy** `silt_research_fetch` can't reach the web, as it uses none.
- **Honest coverage limits.** Paywalled sites, authenticated SaaS platforms, and CAPTCHA/bot-walled domains are never bypassed; they are recorded as `paywalled`/`blocked` and disclosed under **Sources reviewed but not used**.
