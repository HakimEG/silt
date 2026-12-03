# 0160: A WSL distribution comes up as a machine does, and the launch shows what answers

- Status: accepted
- Date: 2026-12-01
- Amends: [ADR 0064](0064-the-desktop-app-starts-every-backend.md) (how a distribution is started at launch), [ADR 0108](0108-machines-over-ssh.md) (the backend last shown opens first)
- Builds on: [ADR 0045](0045-windows-natively-and-in-wsl.md) (WSL's distributions as backends)

## Context
The desktop app opens on the backend it last showed, and waits for it. A WSL distribution whose VM is down takes seconds to come up: on one Windows machine, 6.4 s from launch to a thread after `wsl --shutdown`, of which about 4.2 s was WSL booting its VM and the distribution, against 0.6 s for This computer, which had started in 26 ms. All that time the window showed "Finding the Silt daemon…", and "Show This computer instead" only once the distribution failed.

A machine over SSH can also be slow, and ADR 0108 gave it states the page shows: connecting with its step, connected, or failed with a reason. Switching to one keeps the window where it is until it answers. A distribution had none of that: Runs on said only "WSL", and picking one that wasn't up dropped the window to the starting page.

## Decision
**A distribution comes up as a machine connects.** The app brings it up in steps: WSL boots the distribution (`wsl.exe -d <name> --exec true`), then `silt open --no-browser` starts its daemon in the person's login shell, as before. `__siltBackends` gives it a machine's `state`, `step` and `reason`: `connecting` with `starting the distribution` or `starting Silt`, `connected`, `failed` with why, or `idle` once its daemon stops answering. Runs on, the foot of the sidebar and Settings › Machines show them as they show a machine's.
- One bring-up runs per distribution at a time; the launch, the window and All machines' gathering wait on the same one. A distribution whose UI answers where it last was is connected at once.
- Every distribution is brought up at launch, the one shown included, so each says how it stands. ADR 0064 started each but the shown one with `silt daemon start`.
- Picking a distribution that isn't up keeps the window on the machine it shows, which says "Starting WSL: <name>… <step>", and switches once it answers; a failure says why in a toast, as for a machine.

**At launch, the backend last shown opens only if it answers at once.** A distribution does when its UI answers where it last was, within 500 ms, checked while the window starts. A machine over SSH never does, as none is connected at launch. Otherwise the window shows This computer, and the other backend comes up beside it: a distribution as above, a machine connecting as when picked. The window doesn't switch to it once it's up; the person picks it.
- The backend last shown stays the one kept in `backend`, so the next launch tries it first again.
- A `silt://open/` link still waits for the backend it names: the person asked for it.

## Consequences
- After a boot, the window shows This computer's threads in well under a second whichever backend was last shown, and the distribution's in Runs on once it's up.
- Someone who works only in a distribution picks it after each cold launch. On a warm one, its UI answers where it last was and it opens as before.
- A distribution without `silt` shows as couldn't start, with why, rather than being left alone silently.
- Booting a distribution is its own step, which costs a `wsl.exe` round trip, about 75 ms, when it already runs.

## Alternatives considered
- **Switching to the distribution once it's up, unless the person did something meanwhile.** It saves a click for someone who works only in WSL, but moves the window under someone who just started reading.
- **Keeping the starting page, with "Show This computer now" from the start.** The smallest change, but it still asks every launch.
