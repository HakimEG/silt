# 0162: Snow on a quiet thread

- Status: accepted
- Date: 2026-12-01
- Amends: [ADR 0133](0133-december-decorations-in-the-desktop-app.md) (snow may fall over a thread left alone, and is wiped off on return)

## Context
ADR 0133 lets snow fall only where there's nothing to read yet: a thread stays still. People leave a thread open in the desktop app while they're away, often with the agent done and nothing to read. Snow piling up there while they're gone, and cleared when they come back, is a seasonal touch that fits the moment it shows: no one is reading.

## Decision
**Snow falls on a thread left alone.** In the Christmas part of the season (ADR 0153), with Seasonal touches showing and Falling snow on, a thread's screen starts snowing after three minutes without a pointer, a key, a scroll or a touch in the window, while no agent is working on the thread. Starting, working or streaming a reply counts as working; an agent waiting on the person does not, so a waiting permission or plan can be snowed on too. A hidden window counts as away, and the snow that would have fallen meanwhile is there when it shows again.

**It piles up on the composer.** Flakes fall from under the thread's header over the conversation and rest on the composer's top edge, and beside it on the bottom of the conversation's pane, in rolling drifts at most about 50 pixels deep. The pile fills in about twelve minutes; then it stops snowing and nothing is redrawn until the person returns.

**Coming back wipes it off.** The first input, or the agent starting to work, sends a blade across the pane from left to right in under a second, pushing the snow ahead of it and flinging it off; the falling flakes go with it. Then the thread is as it was.

**The rest of ADR 0133 holds.** It's drawn on a canvas over the layout, takes no pointer events and is hidden from screen readers, in white with a faint edge on a light ground. With less motion the pile builds without falling flakes and goes without a wipe. New Year's touches don't snow on threads.

## Consequences
- In December, a desktop app left open on a quiet thread snows until its pile is full: a canvas the size of the conversation redrawn each frame for about twelve minutes, then still. It stops while the window is hidden.
- The pile can cover the last lines of the conversation and a waiting card until the person returns; any input clears it.
- Falling snow off turns this off along with the rest of the falling snow; there's no separate switch.
