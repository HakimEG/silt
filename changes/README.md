# Changelog entries

Each user-visible change adds its entry here as a file of its own, rather than to `CHANGELOG.md`, so two pull requests never edit the same lines ([ADR 0148](../docs/adr/0148-changelog-entries-and-adr-numbers-without-conflicts.md)).

- Name it `<issue>-<slug>.<kind>.md`: the issue the change was made for (or its pull request), a few words in lower case joined by hyphens, and one of `added`, `changed`, `deprecated`, `removed`, `fixed` or `security`. For example `323-antigravity-usage.added.md`.
- Write in it the one list item as it will read in the changelog, starting with `- `, with any sub-items indented under it. Link docs from the repository's root, as `CHANGELOG.md` does: `[Auto](docs/guide/auto.md)`.
- A change to the sync protocol says so in bold, and bumps the `Protocol version` line in `CHANGELOG.md` with `silt_proto::PROTOCOL`.

`cargo run -p silt-site -- changelog` prints the `[Unreleased]` section with these entries in, newest issue first; the docs site's Changelog page shows the same, and the nightly release's notes list the entries added since the last nightly. At a release, `cargo run -p silt-site -- changelog --fold` writes them into `CHANGELOG.md` and removes their files.
