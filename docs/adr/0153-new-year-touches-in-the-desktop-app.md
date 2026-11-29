# 0153: New Year touches in the desktop app

- Status: accepted
- Date: 2026-11-29
- Amends: [ADR 0133](0133-december-decorations-in-the-desktop-app.md) (Christmas ends on 30 December, New Year follows, and the tree leaves phones)

## Context
ADR 0133 decorates the desktop app from 1 December to 6 January with Christmas touches, and leaves more seasons to their own decisions. New Year falls inside that season, and people asked for something for it too. Its touches have to fit the same setting and keep the same rules: drawn over the theme in its own colours, never in the way, and still with less motion.

## Decision
**The season has two parts.** Auto still runs from 1 December to 6 January by the machine's calendar: Christmas to 30 December, New Year from 31 December. Always follows the same dates and shows Christmas the rest of the year. There's no new setting: Seasonal touches names the part that's showing, and Falling snow becomes Falling snow and confetti, the same stored `snow` switch, so `appearance.json` doesn't change.

**New Year's touches take Christmas's places.** Streamers hang under each page's header, with a sparkle in `--warn` where each pair meets; a party hat sits on the workspace's tile; confetti rests on the composer and above the machine footer; and on the empty New thread screen, fireworks are drawn as a branch graph, with confetti falling behind them. Rockets fork off `main` and burst into rings of commits, over a tag for the year. They take the same five tones as the lights and baubles, and keep ADR 0133's rules: drawn on top, no pointer events, `aria-hidden`, nothing that signals state decorated, nothing falling where there's something to read.

**The tag and the burst mark the year's turn.** On 31 December the tag names the coming year and is dashed, a tag not yet pushed; from 1 January it's solid. The fireworks go off once a year: at local midnight if New thread is open, otherwise the first time it opens in the new year. Which year they last went off for is kept in the browser's storage, since it's a matter of one window's show, not a setting; where storage is cleared they go off again, which is harmless. With less motion they don't animate and the tag simply turns solid.

**The starting page lights the bursts.** While it connects, one burst lights after another, as the baubles do; if it can't connect they go dark. It already has the tones and the Seasonal touches choice from ADR 0133, so the `silt://theme/` link doesn't change.

**Neither the tree nor the fireworks show at phone width.** There the header sits too close to the question above which they're drawn, and cuts them off; the tree was clipped there already.

**Gilt ships beside them, off unless picked.** Gilt Light is champagne and ink; Gilt Dark a midnight sky with gold, with firework colours for state and raspberry keywords in code. Both pass `silt theme check`, as every bundled theme must.

## Consequences
- Christmas's touches end a day earlier than before, on 30 December.
- A desktop window open at midnight on 31 December wakes once, then redraws the fireworks for a couple of seconds.
- Each new season still needs its own decision; the season's dates now live in one function, `seasonOf`, and the starting page's copy of them.
