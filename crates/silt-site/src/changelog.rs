//! The changelog's entries, one file each under `changes/`, folded into
//! `CHANGELOG.md`'s `[Unreleased]` section (ADR 0148). Each change adds its
//! own file, so two pull requests never edit the same lines.

use std::fmt;

/// The heading of the section fragments fold into.
pub const UNRELEASED: &str = "## [Unreleased]";

/// A section of a release, as Keep a Changelog names and orders them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Added,
    Changed,
    Deprecated,
    Removed,
    Fixed,
    Security,
}

impl Kind {
    pub const ALL: [Kind; 6] = [Kind::Added, Kind::Changed, Kind::Deprecated, Kind::Removed, Kind::Fixed, Kind::Security];

    fn from_suffix(suffix: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.suffix() == suffix)
    }

    /// The part of a fragment's file name that names its section.
    pub fn suffix(self) -> &'static str {
        match self {
            Kind::Added => "added",
            Kind::Changed => "changed",
            Kind::Deprecated => "deprecated",
            Kind::Removed => "removed",
            Kind::Fixed => "fixed",
            Kind::Security => "security",
        }
    }

    fn heading(self) -> String {
        format!("### {self}")
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Kind::Added => "Added",
            Kind::Changed => "Changed",
            Kind::Deprecated => "Deprecated",
            Kind::Removed => "Removed",
            Kind::Fixed => "Fixed",
            Kind::Security => "Security",
        };
        f.write_str(name)
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ChangelogError {
    #[error(
        "changes/{file} isn't named <issue>-<slug>.<kind>.md, with <kind> one of added, changed, deprecated, removed, fixed or security"
    )]
    BadName { file: String },
    #[error("changes/{file} should hold one list item, starting with `- `")]
    NotAnEntry { file: String },
    #[error("CHANGELOG.md has no `{UNRELEASED}` section")]
    NoUnreleased,
}

/// One entry of the changelog: `changes/<issue>-<slug>.<kind>.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fragment {
    /// The issue, or the pull request, the change was made for.
    pub issue: u32,
    pub slug: String,
    pub kind: Kind,
    /// The list item as it reads in the changelog, from its `- `.
    pub entry: String,
}

impl Fragment {
    /// Reads the fragment in the file named `file` under `changes/`.
    pub fn parse(file: &str, text: &str) -> Result<Fragment, ChangelogError> {
        let bad_name = || ChangelogError::BadName { file: file.to_owned() };
        let stem = file.strip_suffix(".md").ok_or_else(bad_name)?;
        let (name, suffix) = stem.rsplit_once('.').ok_or_else(bad_name)?;
        let kind = Kind::from_suffix(suffix).ok_or_else(bad_name)?;
        let (issue, slug) = name.split_once('-').ok_or_else(bad_name)?;
        let slug_ok = !slug.is_empty() && slug.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if issue.is_empty() || !issue.chars().all(|c| c.is_ascii_digit()) || !slug_ok {
            return Err(bad_name());
        }
        let issue = issue.parse().map_err(|_| bad_name())?;
        let entry = text.trim();
        let items = entry.lines().filter(|line| line.starts_with("- ") || line.starts_with("* ")).count();
        if !entry.starts_with("- ") || items != 1 {
            return Err(ChangelogError::NotAnEntry { file: file.to_owned() });
        }
        Ok(Fragment { issue, slug: slug.to_owned(), kind, entry: entry.to_owned() })
    }
}

/// Newest issue first, as the changelog lists its entries.
fn newest_first(fragments: &[Fragment]) -> Vec<&Fragment> {
    let mut sorted: Vec<&Fragment> = fragments.iter().collect();
    sorted.sort_by(|a, b| b.issue.cmp(&a.issue).then_with(|| a.slug.cmp(&b.slug)));
    sorted
}

/// `changelog` with `fragments` at the top of their sections of
/// `[Unreleased]`, each section made where it's missing, in Keep a
/// Changelog's order.
pub fn fold(changelog: &str, fragments: &[Fragment]) -> Result<String, ChangelogError> {
    let lines: Vec<&str> = changelog.lines().collect();
    let start = lines.iter().position(|line| line.trim_end() == UNRELEASED).ok_or(ChangelogError::NoUnreleased)?;
    let end = lines.iter().skip(start + 1).position(|line| line.starts_with("## ")).map_or(lines.len(), |at| at + start + 1);

    // The section as its `###` blocks, each a heading and the lines under it;
    // the first is `## [Unreleased]` and what comes before any `###`.
    let mut blocks: Vec<Vec<String>> = Vec::new();
    for line in &lines[start..end] {
        if line.starts_with("### ") || blocks.is_empty() {
            blocks.push(Vec::new());
        }
        if let Some(block) = blocks.last_mut() {
            block.push((*line).to_owned());
        }
    }
    let heading_of = |block: &Vec<String>| block.first().map(|line| line.trim_end().to_owned()).unwrap_or_default();
    let sorted = newest_first(fragments);
    for kind in Kind::ALL {
        let entries: Vec<String> = sorted
            .iter()
            .filter(|fragment| fragment.kind == kind)
            .flat_map(|fragment| fragment.entry.lines().map(str::to_owned))
            .collect();
        if entries.is_empty() {
            continue;
        }
        let heading = kind.heading();
        let at = match blocks.iter().position(|block| heading_of(block) == heading) {
            Some(at) => at,
            None => {
                let later: Vec<String> = Kind::ALL.iter().filter(|other| **other > kind).map(|other| other.heading()).collect();
                let at = blocks.iter().position(|block| later.contains(&heading_of(block))).unwrap_or(blocks.len());
                blocks.insert(at, vec![heading]);
                at
            }
        };
        blocks[at].splice(1..1, entries);
    }

    let mut out: Vec<String> = lines[..start].iter().map(|line| (*line).to_owned()).collect();
    let count = blocks.len();
    for (index, mut block) in blocks.into_iter().enumerate() {
        while block.len() > 1 && block.last().is_some_and(|line| line.trim().is_empty()) {
            block.pop();
        }
        out.extend(block);
        if index + 1 < count || end < lines.len() {
            out.push(String::new());
        }
    }
    out.extend(lines[end..].iter().map(|line| (*line).to_owned()));
    let mut folded = out.join("\n");
    if changelog.ends_with('\n') {
        folded.push('\n');
    }
    Ok(folded)
}

/// The `[Unreleased]` section of `changelog`, from its heading to the next release.
pub fn unreleased(changelog: &str) -> Result<String, ChangelogError> {
    let start = changelog
        .match_indices(UNRELEASED)
        .find(|(at, _)| *at == 0 || changelog[..*at].ends_with('\n'))
        .map(|(at, _)| at)
        .ok_or(ChangelogError::NoUnreleased)?;
    let rest = &changelog[start..];
    let end = rest.match_indices("\n## ").next().map_or(rest.len(), |(at, _)| at + 1);
    Ok(rest[..end].trim_end().to_owned() + "\n")
}

/// `fragments` alone, under their sections' headings, as the nightly's notes list them.
pub fn entries(fragments: &[Fragment]) -> String {
    let sorted = newest_first(fragments);
    let mut out = String::new();
    for kind in Kind::ALL {
        let of_kind: Vec<&&Fragment> = sorted.iter().filter(|fragment| fragment.kind == kind).collect();
        if of_kind.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&kind.heading());
        out.push('\n');
        for fragment in of_kind {
            out.push_str(&fragment.entry);
            out.push('\n');
        }
    }
    out
}

/// The protocol version `CHANGELOG.md` says, from its `Protocol version N.` line.
pub fn protocol_version(changelog: &str) -> Option<u32> {
    changelog.lines().find_map(|line| line.trim().strip_prefix("Protocol version ")?.strip_suffix('.')?.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANGELOG: &str = "# Changelog\n\nIntro.\n\n## [Unreleased]\n\nNo releases yet.\n\n### What Silt does so far\nProtocol version 7.\n- Recording.\n\n### Added\n- Old feature.\n\n### Fixed\n- Old fix.\n\n## [0.1.0]\n\n### Added\n- First.\n";

    fn fragment(file: &str, entry: &str) -> Fragment {
        Fragment::parse(file, entry).expect("a fragment")
    }

    #[test]
    fn a_fragment_is_named_by_its_issue_slug_and_section() {
        let parsed = fragment("323-antigravity-usage.added.md", "- Plan usage for Antigravity.\n  - Turned off in Settings.\n");
        assert_eq!(parsed.issue, 323);
        assert_eq!(parsed.slug, "antigravity-usage");
        assert_eq!(parsed.kind, Kind::Added);
        assert_eq!(parsed.entry, "- Plan usage for Antigravity.\n  - Turned off in Settings.");
        for bad in
            ["antigravity.added.md", "323-x.new.md", "323-x.added.txt", "323-.fixed.md", "32a-x.fixed.md", "323-Big.fixed.md"]
        {
            assert_eq!(Fragment::parse(bad, "- x"), Err(ChangelogError::BadName { file: bad.to_owned() }), "{bad}");
        }
        for bad in ["Plain text.", "- One.\n- Two.", ""] {
            assert!(matches!(Fragment::parse("1-x.fixed.md", bad), Err(ChangelogError::NotAnEntry { .. })), "{bad:?}");
        }
    }

    #[test]
    fn folding_nothing_leaves_the_changelog_as_it_is() {
        assert_eq!(fold(CHANGELOG, &[]).expect("folds"), CHANGELOG);
        let repository = include_str!("../../../CHANGELOG.md");
        assert_eq!(fold(repository, &[]).expect("folds"), repository);
    }

    #[test]
    fn fragments_go_on_top_of_their_sections_newest_issue_first() {
        let folded = fold(
            CHANGELOG,
            &[
                fragment("40-older.added.md", "- Older."),
                fragment("41-newer.added.md", "- Newer.\n  - With a detail."),
                fragment("12-fix.fixed.md", "- A fix."),
            ],
        )
        .expect("folds");
        assert!(
            folded.contains("### Added\n- Newer.\n  - With a detail.\n- Older.\n- Old feature.\n\n### Fixed\n- A fix.\n- Old fix.\n\n## [0.1.0]\n\n### Added\n- First.\n"),
            "{folded}"
        );
    }

    #[test]
    fn a_missing_section_is_made_in_keep_a_changelogs_order() {
        let folded =
            fold(CHANGELOG, &[fragment("5-renamed.changed.md", "- Renamed."), fragment("6-hole.security.md", "- A hole.")])
                .expect("folds");
        assert!(
            folded.contains(
                "- Old feature.\n\n### Changed\n- Renamed.\n\n### Fixed\n- Old fix.\n\n### Security\n- A hole.\n\n## [0.1.0]"
            ),
            "{folded}"
        );
        let last = fold("## [Unreleased]\n\n### Added\n- One.\n", &[fragment("2-fix.fixed.md", "- Two.")]).expect("folds");
        assert_eq!(last, "## [Unreleased]\n\n### Added\n- One.\n\n### Fixed\n- Two.\n");
    }

    #[test]
    fn the_unreleased_section_and_the_nightlys_entries() {
        let folded = fold(CHANGELOG, &[fragment("9-new.added.md", "- New.")]).expect("folds");
        let section = unreleased(&folded).expect("a section");
        assert!(section.starts_with("## [Unreleased]\n\nNo releases yet.") && section.ends_with("- Old fix.\n"), "{section}");
        assert!(!section.contains("[0.1.0]"));
        assert_eq!(unreleased("# Changelog\n"), Err(ChangelogError::NoUnreleased));
        assert_eq!(
            entries(&[fragment("3-a.fixed.md", "- A."), fragment("4-b.added.md", "- B."), fragment("5-c.added.md", "- C.")]),
            "### Added\n- C.\n- B.\n\n### Fixed\n- A.\n"
        );
    }

    #[test]
    fn the_changelog_says_the_protocol_version_silt_speaks() {
        assert_eq!(protocol_version(CHANGELOG), Some(7));
        let repository = include_str!("../../../CHANGELOG.md");
        assert_eq!(
            protocol_version(repository),
            Some(silt_proto::PROTOCOL),
            "CHANGELOG.md's `Protocol version` line should say silt_proto::PROTOCOL"
        );
    }
}
