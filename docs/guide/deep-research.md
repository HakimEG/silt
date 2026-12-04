# Deep research

Deep research answers an open-ended question from many sources: it plans the question as sub-questions, investigates them in parallel, writes one report that cites what it read, and checks those citations. It runs on the agents you already use, with no API keys of its own. The decision behind it is [ADR 0164](https://github.com/Urcra/silt/blob/main/docs/adr/0164-deep-research.md).

## Starting a run
In New chat, New thread or any thread, open the composer's **+** menu and pick **Deep research**. A pill shows in the composer; click it to choose:
- the effort: **Quick**, **Standard** or **Thorough**, which sets how many workers run and whether a second agent checks the report;
- the sources: the web, the repository, attached files and past reports;
- whether to **Review plan first**, on by default.

Then type your question and send it. From the terminal, `silt research "<question>"` does the same.

With **Review plan first**, the run stops at its plan: you can edit, turn off or add sub-questions, change the effort, or ask for another plan, then **Start research**. Workers show in a card in the thread as they go; what you type in its steering box reaches them, **Synthesize now** writes the report with what they found so far, and **Stop** ends the run.

The report opens beside the conversation. Its claims link to the sources they cite, with a quote from each, and the verification pill shows how many held up.

## Your agent's research tools
Starting a run in a thread is how you add Deep research to it. From then on that thread's agent can start research itself (`silt_research`), follow a run (`silt_research_status`) and find past reports in the workspace (`silt_research_search`). In a thread you never added it to, the agent has none of these tools.

A workspace can refuse agents starting research at all: in Settings › Research, turn off **Agents may start research**.

## What each part of a run can reach
Reading the web is where a page can try to talk an agent into something, so a run keeps what reads the web apart from what is yours:
- **Web workers** run in [Silt's sandbox](sandbox.md) with the internet but none of your workspace: an empty folder instead of your repository, no plugins but the search plugin you chose, none of the workspace's credentials or variables, none of your agents' memory, and of Silt's tools only those that fetch a page, read it and note a finding.
- **Local workers** read your repository and attachments with no network, and never see what came from the web.
- **The writer and the checking agent** read what the workers found, so they run in the sandbox with no network and no tools.

Silt fetches pages for the web workers itself. It reaches only public addresses, never this machine, its networks or a cloud's metadata, and records a page behind a paywall or a bot check as such rather than getting past it.

## Without a sandbox
On a machine without Silt's sandbox, such as Windows outside WSL or Linux without bubblewrap (`silt access doctor` says), web workers don't run by themselves. The plan card offers:
- **Run with repo & attachments only**, which leaves the web out;
- **Run this research outside the sandbox**, which you tick yourself. Its web workers, writer and checking agent then run as you, able to read your files, while they read untrusted pages.

A run your agent started never runs outside the sandbox, and neither does any run in a workspace with **Keep web research in the sandbox** on, which an org's policy can require.

## Offline and Local only
With the [offline switch](network.md#offline) on, or in a Local only workspace, the web is left out and research runs over your repository, attachments and past reports, on local models where the workspace says so.
