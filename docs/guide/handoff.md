# Hand off a thread to another machine

Start a task on your laptop, then finish it on your workstation. The other machine picks up the code, the conversation and the agent's own session, so the agent remembers everything it did.

Both machines need to be signed in to the same server, as the same person. Run `silt auth login --server <url>` on each.

## On the first machine
Work as usual, through Silt:

```sh
silt claude
```

When you stop, everything is already recorded: the conversation, each file the agent or you changed, and any commits. Commits that only this machine has go to the server with the thread. Note the thread's id from `silt log`:

```sh
silt log
```

### Large files stay until you hand them off
A file over 8 MiB that the thread's agent writes or you change doesn't upload by itself. It stays on the machine that made it, while the conversation and the other files reach the server at once. The thread says what's only there: the Handoff section of its Details tab lists the files with their size ("2 files · 21 MB"), and the Changes tab notes it.

Hand off sends them, so another machine can resume the thread whole:

```sh
silt handoff <thread>
```

The button in the Handoff section does the same, and shows each file's progress. A Hand off goes on in the background, can be stopped, and picks up where it was the next time. A file over the server's size limit stays on this machine, and the thread says so. A file that changed or went before it was uploaded loses that version, which the thread lists as not kept. That's kept for good: the machine tells the server at its next push, and from then on diffs mark that version `not kept`, its file page says where it changed, and reverting or forking to a turn that had it names it and writes back the rest.

Large attachments to the conversation, such as screenshots and videos, don't wait: they upload in the background after it. Screenshots of a computer are the exception: they stay on the machine that took them unless the workspace syncs them ([workspaces](workspaces.md)).

### Disk used by recorded files
Each machine keeps copies of the files its threads record, within a budget of 20 GiB. Over it, the daemon removes the copies the server has, those read longest ago first, and fetches one again when a checkout, a fork, a revert or a file page needs it. Copies the server doesn't have yet stay, but for older versions of a large file that no Hand off would send, since a newer one replaced them. Set the budget in GiB in `storage.json` in Silt's data directory:

```json
{ "blob_budget_gib": 50 }
```

Or set it in **Settings › Storage**, which shows how much the copies take of the budget, when the daemon last looked, and, on request, why each is kept: held for Hand off, not on a server yet, and the like. Its **Free space now**, like `silt daemon evict`, does it at once; the daemon itself looks every few hours.

## On the other machine
In a clone of the same repository, continue the thread:

```sh
silt resume <thread>
```

Silt does three things:
- It makes a checkout of the thread under Silt's data directory, with its files as they were left.
- It restores the agent's session there.
- It starts the agent, which continues where it stopped.

Files still only on the first machine are left as they are on disk. The thread's Details tab lists them under "Waiting for content", with why, and writes each once it arrives.

With `--here` it uses your clone instead, if its working tree is clean. With `--agent codex`, or any other agent, the conversation goes on in that agent. It gets its own session translated from the conversation, or a new one primed with it.

The web UI does the same from a thread's page. In the server's web app, "Continue on" starts the thread on one of your machines that's online.

## While both machines have it
Only one machine at a time works in a thread. When the second machine resumes it, it takes the thread over. If the first machine records anything afterwards, that goes into a fork, so nothing is lost and nothing is mixed. `silt log` marks a thread that moved elsewhere as `moved`.

## Trying something else instead
To keep the original as it is, fork it rather than resume it:

```sh
silt fork <thread>
```

`silt fork --turn 3` starts from where its third turn ended. Bring the source's newer work into the fork with `silt pull`. Offer the fork's work back with `silt mr create`, and its owner approves or declines it.

See the [command-line reference](../reference/cli.md) for every option.
