# Architecture decision records

Each record says why Silt is built the way it is: the context, the decision and its consequences. A later record that changes an earlier one says so in its header (`Amends`), and the earlier one points back (`Amended by`). [How Silt is built](../architecture.md) names the record behind each part.

## Adding one
1. **Claim its number on the issue you're working from**, before writing it: a comment with a line `Claims ADR NNNN`, taking the number after every record on `main`, every record an open pull request adds, and every claim so far. `scripts/adr-number.sh claim <issue>` does it all; `scripts/adr-number.sh next` only prints the number, and `scripts/adr-number.sh check <number> <issue>` says whether the issue holds the claim. Where `gh` can't comment, as in a Claude Code cloud session, take `next`, comment on the issue with the GitHub tools, then `check`. When two claims meet, the earlier comment keeps the number and the other claims again. An issue can claim several.
2. Copy [0000-template.md](0000-template.md) to `NNNN-<title>.md`, and name the record `# NNNN: <title>`.
3. Name the records it changes in its `Amends` line. Their `Amended by` lines pointing back are welcome but not needed: the index takes both.

The docs site's index of every record, with its status and what amends it, is built from their headers by `cargo run -p silt-site`, into `target/site/adr/index.html`, so adding a record edits no shared file. The build fails on two records with one number, or a record whose heading's number isn't its file's ([ADR 0148](0148-changelog-entries-and-adr-numbers-without-conflicts.md)).
