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

This reaches only agents that run outside Silt's sandbox. A run in the sandbox never gets your desktop, and Silt refuses it if it asks. For now it works on Linux, with X11 or [Wayland](#on-wayland); Silt's daemon reaches the display `DISPLAY` or `WAYLAND_DISPLAY` names, so start it from your desktop session.

- **You choose the apps.** The agent asks for the apps it needs, and a card in the thread lists the apps open on your screen, with those it asked for ticked. You allow them for that run only. Terminals and Silt itself are never offered.
- **Nothing else.** Windows of apps you didn't allow are black in its screenshots, as is any part of an allowed window that another covers, and they refuse its input. It types only into an allowed app's window that has the focus.
- **One run at a time.** While one run drives your desktop, another that asks is told to wait, on every Silt on the machine.
- **You can take it back.** Press Stop in the thread's Computer tab, which shows the apps it may use, or hold Esc for a second on your keyboard. Silt's own key presses can't set it off or hold it back. Its next call is refused, and it has to ask you again.

The agent can't start programs on your desktop: ask it to tell you what to open.

### On Wayland
A Wayland desktop lets no program read other windows or send them input, so Silt asks your desktop's screen-sharing portal (xdg-desktop-portal) instead ([ADR 0165](../adr/0165-your-own-wayland-desktop-through-the-portal.md)). Once you allow apps on the card, the portal's own dialog asks you to **pick the windows to share** and to allow remote control. Pick the windows of the apps you allowed. Silt remembers that choice for the same apps, so the dialog doesn't ask again until you allow a different set, or revoke it in your desktop's settings.

It works where the portal offers remote control with single windows and input over EIS: GNOME 46 or later, and KDE Plasma 6. Sway, Hyprland and other wlroots desktops don't offer remote control through the portal yet. It also needs PipeWire's library (`libpipewire-0.3`), which every desktop that shares screens has; Silt loads it only when it needs it.

The rules differ from X11's, because Wayland tells Silt less:
- **Only the windows you picked.** The agent's screenshots show those windows side by side and nothing else: not your desktop, other windows, or a window lying over a picked one.
- **Clicks only on a picked window,** but Silt can't see a window that lies over it there, such as a popup of another app, which would take the click. When a click makes another app's window active, Silt stops the agent's input until it looks again, and tells it why.
- **Keys only to an allowed app,** when your desktop's accessibility tree says its window is active. Apps that publish no tree leave Silt unable to tell, and then it sends no keys: on GNOME, `gsettings set org.gnome.desktop.interface toolkit-accessibility true` turns the trees on. It types the characters your keyboard layout has keys for, and on desktops with EIS's text input, any text.
- **A locked screen blocks it.** While your screen is locked, Silt neither reads nor types, so nothing reaches the unlock prompt. The agent is told to wait.
- **Taking it back.** Stop in the thread's Computer tab works as on X11, and so does stopping the share from your desktop's own indicator (GNOME's top bar, Plasma's tray). Holding Esc doesn't: Wayland doesn't let Silt see your keys. Where the portal offers global shortcuts (Plasma 6, GNOME 48), Silt asks to bind **Ctrl+Alt+Esc** to stop the agent, and your desktop may let you pick other keys.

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
