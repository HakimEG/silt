# Computer use: agents that see and drive a desktop

An agent can work with a desktop as you would: take screenshots, move the pointer, click, scroll and type. It can check that the app it built opens and works, or use a program that has no command line. Each thread gets a virtual desktop of its own, so the agent works on your screen only if you let it, [app by app](#your-own-desktop) ([ADR 0161](../adr/0161-computer-use.md)).

Computer use is off until a workspace's rules turn it on:

```sh
silt workspace policy Work --computer virtual
```

The next agent started in the workspace gets the computer tools. For now, the virtual desktop runs on Linux, which needs Xvfb (the `xvfb` package on Debian and Ubuntu) and bubblewrap. For the accessibility tree (below), it also needs D-Bus and AT-SPI2 (`dbus-daemon` and `at-spi2-core`).

## The desktop
The desktop starts on the agent's first computer call. It is a 1280×800 screen in a sandbox of its own:
- **Its own home.** It has a home folder of its own, kept with the thread, so a browser's profile on it stays with the thread. Your home folder and Silt's data aren't there.
- **The checkout, read-only.** It shows the thread's checkout, so it can open what the agent built but can't change it.
- **The thread's network.** It reaches the same network as the workspace's rules give its agents.

The agent's own sandbox never gets the desktop's display. It reaches the desktop only through the computer tools, which Silt runs outside both sandboxes.

To start a program on the desktop, such as a browser or the app it built, the agent uses the `launch` tool, then takes a screenshot to see its window.

## The accessibility tree
Besides pixels, every agent gets the `ax` tool, whatever its format. It reads the window as screen readers do: the buttons, fields, labels and check boxes the program publishes, each on a line with a short ref.

```text
- frame "Counter" [r1]
  - text "Note" value="draft" (editable) [r2]
  - button "Count" [r3]
  - label "clicks: 0" [r4]
```

The agent acts on a ref instead of a point: `click`, `focus`, `set_value`, `select`, `expand` or `collapse`. Each action answers with what it changed, so the agent rarely needs another screenshot:

```text
~ label "clicks: 1" [r4], was label "clicks: 0"
```

- **Refs are checked first.** Before acting, Silt finds the ref in the window as it is now. If the node is gone, nothing is done and the agent is told to look again.
- **A click when there's no other way.** When a node offers no action for what's asked, Silt clicks its centre.
- **Toolkits publish trees on the desktop's own bus.** GTK, Qt, Firefox, Chromium and Electron programs launched on the desktop are told to publish theirs. A program that publishes none can still be driven by screenshots.

## Watching and stepping in
A thread's **Computer** tab, beside Changes and Details, shows its desktop live while it runs, and the agent's computer steps in its latest turn that used them.
- **Take over** gives you the desktop: your clicks, scrolling and keys on the live view go to it, and the agent's input is refused until you hand it back with **Return control**.
- **Stop** ends the desktop and every program on it.
- **Start it now** starts the desktop before the agent's first computer call. When a desktop couldn't start, the tab says why, and **Try again** starts it again.

The live view is on the machine that runs the agent: the hosted app lists the steps only.

## Your own desktop
An agent can also use apps on your own screen, when the virtual desktop isn't enough: an app that runs only there, or one you're signed in to. It's off unless a workspace's rules allow it:

```sh
silt workspace policy Work --computer host
```

This reaches only agents that run outside Silt's sandbox. A run in the sandbox never gets your desktop, and Silt refuses it if it asks. For now it works on Linux with X11, where Silt's daemon reaches the display `DISPLAY` names, so start it from your desktop session, and on macOS ([below](#on-a-mac)).

- **You choose the apps.** The agent asks for the apps it needs, and a card in the thread lists the apps open on your screen, with those it asked for ticked. You allow them for that run only. Terminals and Silt itself are never offered.
- **Nothing else.** Windows of apps you didn't allow are black in its screenshots, as is any part of an allowed window that another covers, and they refuse its input. It types only into an allowed app's window that has the focus.
- **One run at a time.** While one run drives your desktop, another that asks is told to wait, on every Silt on the machine.
- **You can take it back.** Press Stop in the thread's Computer tab, which shows the apps it may use, or hold Esc for a second on your keyboard. Silt's own key presses can't set it off or hold it back. Its next call is refused, and it has to ask you again.

The agent can't start programs on your desktop: ask it to tell you what to open.

### On a Mac
On macOS 14 or later, your own desktop is the only one: there's no virtual desktop on a Mac yet, so agents there get the computer tools only when a workspace allows `host`.

- **Two permissions.** macOS asks, the first time an agent asks for your desktop, for **Screen & System Audio Recording** (to see the screen) and **Accessibility** (to click and type, read apps' accessibility trees, and see Esc held). Until both are on, the agent is told which are missing. Allow them in System Settings → Privacy & Security, for the app that started Silt's daemon: Silt, or your terminal if you started `silt` in one. macOS applies Screen & System Audio Recording only after that app is quit and opened again.
- **Apps by name or bundle id.** The card lists apps by name, such as Safari; an agent may also ask by bundle id, such as `com.apple.Safari`. Terminals, Script Editor, Automator, System Settings and Silt are never offered.
- **Only allowed apps are captured.** The screen is captured with only the allowed apps' windows in it, so other windows never leave macOS, and the parts of them another window covers are black as on Linux.
- **Accessibility, app by app.** On a Mac the agent can also read the accessibility tree of the allowed app that has the focus, and act on it.
- **The main display.** Only the display with the menu bar is captured and driven.

## Each model's own format
Models are trained on their makers' computer-use tools, so Silt offers each family's format under a server of its own, `computer`:
- **Claude** gets Claude's computer toolset: `screenshot`, `left_click`, `type`, `key` and the rest, in screenshot pixels.
- **GPT** models get OpenAI's single `computer` tool, which batches actions and ends with a screenshot.
- **Gemini** gets Gemini's actions, each with its intent, on a grid of 0 to 999.
- **Every other model** gets Silt's own format, which offers the same.

Silt picks the format from the agent: Claude Code gets Claude's, Codex OpenAI's, Gemini CLI and Antigravity Gemini's, and the rest Silt's. To choose one for every agent in a workspace, use `silt workspace policy Work --computer-profile agnostic`, or `claude`, `openai` or `gemini`, or `auto` to go back to Silt's choice.

## The rules every call follows
- **Look before acting.** The agent's first input waits for a screenshot. If the screen changed since it last looked, its input is refused until it looks again, so it never clicks on something that has moved.
- **Loops are pointed out.** Clicks near one spot that leave the screen unchanged, or `ax` actions on one ref that change neither the screen nor the tree, earn a hint to try something else.
- **A failure stops the rest.** When one action in a call fails, the input after it isn't sent, and the agent is told so.
- **You can take over.** While you have control of the desktop, the agent's input is refused, and it's told to wait. Its screenshots still work.
- **Stopping ends everything on it.** Stopping the desktop ends every program on it. The agent's next computer call starts a fresh one.
