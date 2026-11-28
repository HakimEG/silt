# 0148: Changelog entries and ADR numbers without conflicts

- Status: accepted
- Date: 2026-11-28
- Builds on: [ADR 0130](0130-the-whole-gate-on-every-pull-request.md) (`/claude merge` gates the head merged with its base)

## Context
Most pull requests add a line to `CHANGELOG.md`, and the ones that make a decision add an ADR and a row to the table in `docs/adr/README.md`. Every changelog entry went at the top of the same `### Added`, `### Changed` or `### Fixed` list of `[Unreleased]`, and every ADR row at the end of the same table, so any two pull requests open at once conflicted there. In the 60 days to 2026-11-28, 45 of 153 merge commits resolved `CHANGELOG.md` by hand and 18 resolved the ADR index, more than any other file.

ADR numbers collided too. Each pull request took the next free number on `main`, so pull requests open together took the same one: 0130 to 0139 were each renumbered as they merged, and on 2026-11-28 three open pull requests added an ADR 0140 and two an 0143. Two files named `0140-…` don't conflict in git, so nothing caught it, and renumbering meant renaming the file and every `ADR 0140` that named it.

Generating the changelog or the index into a committed file would not help: the generated file conflicts the same way.

## Decision
**A changelog entry is a file of its own.** It is `changes/<issue>-<slug>.<kind>.md`, with `<kind>` one of Keep a Changelog's sections (added, changed, deprecated, removed, fixed, security), and it holds the one list item as it will read. `silt-site` folds the entries into `CHANGELOG.md`'s `[Unreleased]` section, each at the top of its section, newest issue first:
- `silt-site changelog` prints the section with them in;
- the docs site's Changelog page shows the same;
- the nightly release's notes list the entries added since the last nightly;
- `silt-site changelog --fold` writes them into `CHANGELOG.md` and removes their files at a release.

`CHANGELOG.md` keeps what was written before, and changes only at a release or when its summary does. A test holds its `Protocol version` line to `silt_proto::PROTOCOL`. A pull request that bumps the protocol edits both, and it would conflict with another bump in `silt-proto` anyway.

**The ADR index is built, not kept.** The docs site's `adr/index.html` is built from each record's header: its number, title and status, and as "amended by" both the records its `Amended by` lines name and the records whose `Amends` or `Reverses` lines name it. A new record needs no back-link for the index to be right. `docs/adr/README.md` keeps only how to add one. The site's build fails on two records with one number, or a record whose heading's number isn't its file's. The gate builds the site in its tests, and `/claude merge` gates the head merged with its base (ADR 0130), so a duplicate number is caught before it merges, even when each pull request alone is fine.

**An ADR's number is claimed on the issue it's written for.** It's a comment with a line `Claims ADR NNNN`, made before the record is written. The number comes after every record on `main`, every record an open pull request adds, and every claim so far. `scripts/adr-number.sh` takes it (`next`), claims it (`claim <issue>`), and says whether an issue holds a claim (`check <number> <issue>`). When two claims meet, the earlier comment keeps the number, and `claim` deletes its own comment and claims the next. An issue can claim several numbers, so one issue can lead to more than one record.

The numbers stay one sequence. Numbering ADRs by their issue would need no claim, but an issue that needs two records would have no second number.

## Consequences
- Two pull requests that each add a changelog entry or an ADR no longer conflict over them.
- On GitHub, `CHANGELOG.md` doesn't show the entries not yet folded. They're in `changes/`, and `silt-site changelog` or the docs site shows them in place.
- Numbers can be skipped, by a claim whose record never comes. Nothing reads meaning into a gap.
- Claiming needs GitHub: `gh` signed in, or the GitHub tools to comment where `gh` can't, as in a Claude Code cloud session. `next` and `check` only read.
- Pull requests open before this still edit `CHANGELOG.md` and the README's table, and still number by the old rule. Each moves its entry into `changes/` and claims its number when it next merges `main`.
