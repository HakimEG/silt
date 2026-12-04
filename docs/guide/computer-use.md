# Computer use: agents that see and drive a desktop

An agent can work with a desktop as you would: take screenshots, move the pointer, click, scroll and type. It can check that the app it built opens and works, or use a program that has no command line. Each thread gets a virtual desktop of its own, so the agent works on your screen only if you let it, [app by app](#your-own-desktop) ([ADR 0161](../adr/0161-computer-use.md)).

Computer use is off until a workspace's rules turn it on:

```sh
silt workspace policy Work --computer virtual
```

The next agent started in the workspace gets the computer tools. For now, the virtual desktop runs on Linux, which needs Xvfb (the `xvfb` package on Debian and Ubuntu) and bubblewrap.

## The desktop
The desktop starts on the agent's first computer call. It is a 1280×800 screen in a sandbox of its own:
- **Its own home.** It has a home folder of its own, kept with the thread, so a browser's profile on it stays with the thread. Your home folder and Silt's data aren't there.
- **The checkout, read-only.** It shows the thread's checkout, so it can open what the agent built but can't change it.
- **The thread's network.** It reaches the same network as the workspace's rules give its agents.

The agent's own sandbox never gets the desktop's display. It reaches the desktop only through the computer tools, which Silt runs outside both sandboxes.

To start a program on the desktop, such as a browser or the app it built, the agent uses the `launch` tool, then takes a screenshot to see its window.

## Your own desktop
An agent can also use apps on your own screen, when the virtual desktop isn't enough: an app that runs only there, or one you're signed in to. It's off unless a workspace's rules allow it:

```sh
silt workspace policy Work --computer host
```

This reaches only agents that run outside Silt's sandbox. A run in the sandbox never gets your desktop, and Silt refuses it if it asks. For now it works on Linux with X11; Silt's daemon reaches the display `DISPLAY` names, so start it from your desktop session.

- **You choose the apps.** The agent asks for the apps it needs, and a card in the thread lists the apps open on your screen, with those it asked for ticked. You allow them for that run only. Terminals and Silt itself are never offered.
- **Nothing else.** Windows of apps you didn't allow are black in its screenshots, as is any part of an allowed window that another covers, and they refuse its input. It types only into an allowed app's window that has the focus.
- **One run at a time.** While one run drives your desktop, another that asks is told to wait, on every Silt on the machine.
- **You can take it back.** Press Stop in the thread, or hold Esc for a second on your keyboard. Silt's own key presses can't set it off or hold it back. Its next call is refused, and it has to ask you again.

The agent can't start programs on your desktop: ask it to tell you what to open.

## Each model's own format
Models are trained on their makers' computer-use tools, so Silt offers each family's format under a server of its own, `computer`:
- **Claude** gets Claude's computer toolset: `screenshot`, `left_click`, `type`, `key` and the rest, in screenshot pixels.
- **GPT** models get OpenAI's single `computer` tool, which batches actions and ends with a screenshot.
- **Gemini** gets Gemini's actions, each with its intent, on a grid of 0 to 999.
- **Every other model** gets Silt's own format, which offers the same.

Silt picks the format from the agent: Claude Code gets Claude's, Codex OpenAI's, Gemini CLI and Antigravity Gemini's, and the rest Silt's. To choose one for every agent in a workspace, use `silt workspace policy Work --computer-profile agnostic`, or `claude`, `openai` or `gemini`, or `auto` to go back to Silt's choice.

## The rules every call follows
- **Look before acting.** The agent's first input waits for a screenshot. If the screen changed since it last looked, its input is refused until it looks again, so it never clicks on something that has moved.
- **A failure stops the rest.** When one action in a call fails, the input after it isn't sent, and the agent is told so.
- **You can take over.** While you have control of the desktop, the agent's input is refused, and it's told to wait. Its screenshots still work.
- **Stopping ends everything on it.** Stopping the desktop ends every program on it. The agent's next computer call starts a fresh one.
