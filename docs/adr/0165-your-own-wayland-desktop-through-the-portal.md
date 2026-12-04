# 0165: Your own Wayland desktop, through the portal

- Status: accepted
- Date: 2026-12-04
- Amends: [ADR 0161](0161-computer-use.md) (the person's own desktop on Wayland, and its weaker guarantees)
- Builds on: [ADR 0045](0045-windows-natively-and-in-wsl.md) (platform code in `silt-os`), [ADR 0016](0016-untrusted-peer-content.md)

## Context
ADR 0161 lets an agent drive the person's own desktop app by app. On X11:
- input to other windows is refused;
- other windows are blacked out in captures;
- Escape held on a real keyboard stops it.

All three rest on what X11 tells any client: every window's place and stacking, and every key.

A Wayland compositor tells a client none of this. A program can only read the screen and send input through xdg-desktop-portal:
- `org.freedesktop.portal.RemoteDesktop`, with ScreenCast sources;
- frames over PipeWire, and input over EIS (`ConnectToEIS`).

The portal's own dialog asks the person what to share. XTest under XWayland reaches only X11 windows.

## Decision
- **Chosen when the session is Wayland:** `WAYLAND_DISPLAY` is set and `XDG_SESSION_TYPE` isn't `x11`.
- **One portal session per driving run.** It asks for:
  - window sources, never a monitor, since a monitor would hand over everything;
  - keyboard and pointer;
  - `persist_mode` 2.

  After Silt's card grants apps, the portal's dialog asks the person to pick those apps' windows. The restore token is kept in `$SILT_HOME` with the set of apps it was made for: the same set doesn't ask again, and another set does.
- **Capture is the picked windows, side by side.** Window streams have no screen position, so each is a tile, cropped by SPA's VideoCrop metadata. Nothing else on the screen is read, not even a window covering a picked one. That is stronger than X11's blackout.
- **The pointer moves only within a tile.** A tile maps to the EIS region whose `mapping_id` matches its stream, through the crop. This guarantee is weaker than X11's: Wayland gives no stacking order, so a window lying over the picked one at that point takes the click.
  - It is caught after the fact. After each press, if the accessibility tree's active window belongs to an app that wasn't granted, the button is released and the action fails. That halts input until the agent looks again, with a hint saying why.
  - Refusing a press when another app's window covers the point can't be done: Silt can't place a tile on the screen to compare.
- **Keys go only while a granted app's window is active,** by the person's AT-SPI tree, as X11 requires the focus.
  - Where the tree can't tell, no key is sent, and the agent is told why.
  - Text is typed with the keymap EIS sends, or through EI's text device where the compositor has one. A character no key types is refused, since a sender can't change the keymap.
- **A locked screen refuses capture and input,** by logind's `LockedHint` or the screensaver interfaces. Nothing reaches the unlock prompt.
- **Stopping it:**
  - Silt's Stop;
  - the compositor's sharing indicator, which closes the portal session;
  - a GlobalShortcuts binding, asking for Ctrl+Alt+Escape, where that portal exists.

  There is no Escape hold: Wayland lets no client see another's keys, and binding Escape would take it from every app.
- **The libraries:**
  - `ashpd` for the portals;
  - `reis` for EI;
  - `kbvm` for the keymap, pure Rust.

  libpipewire is loaded with `dlopen` when a session starts, as Chromium and Firefox load it. `pipewire-native` can't receive video yet. Linking the `pipewire` crate would stop `silt`, which is also the server's binary, from starting where PipeWire is missing. The FFI stays in `silt-os` behind a safe API, and a missing library is an error when a desktop is wanted, never at startup.

## Consequences
- **It works where the portal offers RemoteDesktop with window sources and `ConnectToEIS`:** GNOME 46 or later, and KDE Plasma 6. wlroots desktops (Sway, Hyprland) don't offer RemoteDesktop through the portal yet.
- **Two zbus versions in the tree:** `ashpd` 0.14 is on zbus 6, while `atspi` 0.30 is on zbus 5.
- **Keys need accessibility trees.** Apps that publish none, and Chromium and Electron apps until accessibility is on, leave Silt unable to tell where keys go, so it sends none.
- **What a headless test can't reach:** the portal's dialog, restore tokens and the stop shortcut need a person on a real session. Frames, the crop, EIS input and the keymap are tested against a headless mutter through its own RemoteDesktop and ScreenCast interfaces, which the portal's GNOME backend uses.
