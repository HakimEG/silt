//! The ADRs' index, built from each record's own header so that adding one
//! edits no shared file (ADR 0148).

use std::collections::{BTreeMap, BTreeSet};

/// The record a new one is copied from, which the index leaves out.
pub const TEMPLATE: &str = "0000-template.md";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AdrError {
    #[error("docs/adr/{file} should start with `# {number:04}: <title>`")]
    BadHeading { file: String, number: u16 },
    #[error("docs/adr/{file} has no `- Status:` line")]
    NoStatus { file: String },
    #[error(
        "docs/adr/{first} and docs/adr/{second} are both ADR {number:04}: claim the next number on your issue (docs/adr/README.md)"
    )]
    Duplicate { number: u16, first: String, second: String },
}

/// One record, as its header says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub number: u16,
    pub file: String,
    pub title: String,
    /// The first word or two of its `Status`, such as `accepted` or `superseded by 0114`.
    pub status: String,
    /// The records its `Amended by` lines name.
    pub amended_by: Vec<u16>,
    /// The records its `Amends` and `Reverses` lines name.
    pub amends: Vec<u16>,
}

/// The number a record's file name starts with: `0009-sync-and-handoff.md` is 9.
/// `None` for the template and any file that isn't a record.
pub fn number_of(file: &str) -> Option<u16> {
    if file == TEMPLATE || !file.ends_with(".md") {
        return None;
    }
    let digits = file.get(..4)?;
    if file.as_bytes().get(4) != Some(&b'-') || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// The records `text` links to, as `[ADR 0017](…)`.
fn linked_adrs(text: &str) -> impl Iterator<Item = u16> + '_ {
    text.match_indices("[ADR ").filter_map(|(at, _)| {
        let digits = text.get(at + 5..at + 9)?;
        let linked = text.get(at + 9..at + 11) == Some("](");
        (linked && digits.chars().all(|c| c.is_ascii_digit())).then(|| digits.parse().ok()).flatten()
    })
}

impl Record {
    /// Reads the record in `docs/adr/{file}`, numbered `number`.
    pub fn parse(file: &str, number: u16, markdown: &str) -> Result<Record, AdrError> {
        let mut lines = markdown.lines();
        let title = lines
            .next()
            .and_then(|heading| heading.strip_prefix(&format!("# {number:04}: ")))
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .ok_or_else(|| AdrError::BadHeading { file: file.to_owned(), number })?
            .to_owned();
        let header: Vec<&str> = lines.take_while(|line| !line.starts_with("## ")).collect();
        let status = header
            .iter()
            .find_map(|line| line.strip_prefix("- Status:"))
            .map(|status| {
                let status = status.trim();
                let end = [" (", ". ", ";"].iter().filter_map(|stop| status.find(stop)).min().unwrap_or(status.len());
                status[..end].trim_end_matches('.').to_owned()
            })
            .ok_or_else(|| AdrError::NoStatus { file: file.to_owned() })?;
        let amended_by = header
            .iter()
            .filter_map(|line| line.strip_prefix("- Amended by:"))
            .filter_map(|line| linked_adrs(line).next())
            .collect();
        let amends = header
            .iter()
            .filter_map(|line| ["- Amends:", "- Reverses:", "- Reverses part of:"].iter().find_map(|key| line.strip_prefix(key)))
            .flat_map(linked_adrs)
            .collect();
        Ok(Record { number, file: file.to_owned(), title, status, amended_by, amends })
    }

    /// Its status, and every record that amends it: those its `Amended by`
    /// lines name, and those whose `Amends` lines name it.
    fn status_cell(&self, records: &[Record]) -> String {
        let mut by: BTreeSet<u16> = self.amended_by.iter().copied().collect();
        by.extend(records.iter().filter(|other| other.amends.contains(&self.number)).map(|other| other.number));
        by.remove(&self.number);
        if by.is_empty() {
            return self.status.clone();
        }
        let by: Vec<String> = by.iter().map(|number| format!("{number:04}")).collect();
        format!("{}; amended by {}", self.status, by.join(", "))
    }
}

/// Every record of `files` (each a file name under `docs/adr/` and its text),
/// in number order. Fails on two records with one number.
pub fn records(files: &[(String, String)]) -> Result<Vec<Record>, AdrError> {
    let mut by_number: BTreeMap<u16, Record> = BTreeMap::new();
    for (file, markdown) in files {
        let Some(number) = number_of(file) else { continue };
        let record = Record::parse(file, number, markdown)?;
        if let Some(other) = by_number.get(&number) {
            let (first, second) =
                if other.file < record.file { (&other.file, &record.file) } else { (&record.file, &other.file) };
            return Err(AdrError::Duplicate { number, first: first.clone(), second: second.clone() });
        }
        by_number.insert(number, record);
    }
    Ok(by_number.into_values().collect())
}

/// The index as a Markdown table, each record linked by its file.
pub fn table(records: &[Record]) -> String {
    let cell = |text: &str| text.replace('|', "\\|");
    let mut out = String::from("| Record | Decision | Status |\n|---|---|---|\n");
    for record in records {
        out.push_str(&format!(
            "| [{:04}]({}) | {} | {} |\n",
            record.number,
            record.file,
            cell(&record.title),
            cell(&record.status_cell(records))
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, text: &str) -> (String, String) {
        (name.to_owned(), text.to_owned())
    }

    #[test]
    fn a_record_is_read_from_its_header() {
        let record = Record::parse(
            "0014-live.md",
            14,
            "# 0014: Live | agents\n\n- Status: accepted. Scope reduced by ADR 0006\n- Date: 2026-10-20\n\
             - Amended by: [ADR 0017](0017-acp.md): the harness goes\n- Amended by: [ADR 0081](0081-rooms.md)\n\n\
             ## Context\n- Amended by: [ADR 0099](x.md)\n",
        )
        .expect("a record");
        assert_eq!(record.title, "Live | agents");
        assert_eq!(record.status, "accepted");
        assert_eq!(record.amended_by, [17, 81]);
        let amending = Record::parse(
            "0090-later.md",
            90,
            "# 0090: Later\n\n- Status: proposed\n- Reverses: [ADR 0014](0014-live.md) (rooms, as ADR 0006 said). Amends [ADR 0081](0081-rooms.md)\n",
        )
        .expect("a record");
        assert_eq!(amending.amends, [14, 81]);
        assert_eq!(
            table(&[record, amending]),
            "| Record | Decision | Status |\n|---|---|---|\n\
             | [0014](0014-live.md) | Live \\| agents | accepted; amended by 0017, 0081, 0090 |\n\
             | [0090](0090-later.md) | Later | proposed |\n"
        );
        let superseded = Record::parse("0003-x.md", 3, "# 0003: X\n\n- Status: superseded by 0114\n").expect("a record");
        assert_eq!(superseded.status, "superseded by 0114");
    }

    #[test]
    fn a_number_must_match_and_be_used_once() {
        assert_eq!(number_of("0009-sync.md"), Some(9));
        for other in [TEMPLATE, "README.md", "0009sync.md", "009-x.md", "0009-x.txt"] {
            assert_eq!(number_of(other), None, "{other}");
        }
        assert_eq!(
            records(&[file("0140-a.md", "# 0141: A\n\n- Status: accepted\n")]),
            Err(AdrError::BadHeading { file: "0140-a.md".to_owned(), number: 140 })
        );
        assert_eq!(
            records(&[file("0140-a.md", "# 0140: A\n\n- Date: today\n")]),
            Err(AdrError::NoStatus { file: "0140-a.md".to_owned() })
        );
        let error = records(&[
            file("0140-the-sandbox.md", "# 0140: The sandbox\n\n- Status: accepted\n"),
            file("0140-agents-versions.md", "# 0140: Versions\n\n- Status: accepted\n"),
            file(TEMPLATE, "# NNNN: Title\n"),
        ])
        .expect_err("two records are 0140");
        assert_eq!(
            error,
            AdrError::Duplicate {
                number: 140,
                first: "0140-agents-versions.md".to_owned(),
                second: "0140-the-sandbox.md".to_owned()
            }
        );
    }
}
