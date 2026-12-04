//! Structured `report` artifact schema, validator, and Markdown exporter (ADR 0164).
//!
//! A `report` artifact is safe by construction (no arbitrary HTML/JS execution):
//! editorial prose, inline citation links, Mermaid/sanitized SVG figures,
//! interactive multi-panel charts, tables, and collapsible source ledgers.

use std::collections::HashSet;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::{Effort, SourceKind, SourceStatus};

pub const MAX_SECTIONS: usize = 40;
pub const MAX_BLOCKS_PER_SECTION: usize = 60;
pub const MAX_SOURCES: usize = 500;
pub const MAX_CLAIMS: usize = 500;
pub const MAX_DIAGRAM_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ClaimVerdict {
    Verified,
    Partial,
    Contradicted,
    #[default]
    Unverified,
    Broken,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum CoverageStatus {
    #[default]
    Covered,
    Partial,
    Gap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct PlanCoverage {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub status: CoverageStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum ReportDiagramFormat {
    #[default]
    Mermaid,
    Svg,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ChartLegendItem {
    pub label: String,
    /// `accent`, `series`, `best`, or `muted` (mapped to Nous tokens by the viewer).
    #[serde(default = "default_series_tone")]
    pub tone: String,
}

fn default_series_tone() -> String {
    "series".to_owned()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ChartBar {
    pub label: String,
    pub value: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    #[serde(default = "default_series_tone")]
    pub tone: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ChartPanel {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    pub bars: Vec<ChartBar>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReportListItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub citations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ReportBlock {
    Paragraph {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        citations: Vec<String>,
    },
    List {
        #[serde(default)]
        ordered: bool,
        items: Vec<ReportListItem>,
    },
    Diagram {
        title: String,
        #[serde(default)]
        format: ReportDiagramFormat,
        source: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sources: Vec<String>,
    },
    Chart {
        title: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        legend: Vec<ChartLegendItem>,
        panels: Vec<ChartPanel>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sources: Vec<String>,
    },
    Table {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        headers: Vec<String>,
        rows: Vec<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        caption: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sources: Vec<String>,
    },
    Callout {
        title: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tone: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReportSection {
    pub id: String,
    pub heading: String,
    #[serde(default = "default_level")]
    pub level: u8,
    pub blocks: Vec<ReportBlock>,
}

fn default_level() -> u8 {
    2
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReportSourceUsed {
    pub id: String,
    pub title: String,
    pub domain: String,
    pub url: String,
    #[serde(default)]
    pub kind: SourceKind,
    #[serde(default)]
    pub status: SourceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(default)]
    pub fetched_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReportSourceReviewed {
    pub id: String,
    pub title: String,
    pub domain: String,
    pub url: String,
    #[serde(default)]
    pub kind: SourceKind,
    #[serde(default)]
    pub status: SourceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ClaimAudit {
    pub id: String,
    pub claim: String,
    #[serde(default)]
    pub source_ids: Vec<String>,
    #[serde(default)]
    pub verdict: ClaimVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quote: Option<String>,
    #[serde(default)]
    pub quote_matched: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Top-level JSON document stored in a `kind: "report"` artifact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ReportDocument {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub effort: Effort,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verifier_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan_coverage: Vec<PlanCoverage>,
    pub sections: Vec<ReportSection>,
    #[serde(default)]
    pub sources_used: Vec<ReportSourceUsed>,
    #[serde(default)]
    pub sources_reviewed: Vec<ReportSourceReviewed>,
    #[serde(default)]
    pub claims: Vec<ClaimAudit>,
}

fn id_ok(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Validates a `report` artifact's JSON payload on both daemon and server.
pub fn validate_report(text: &str) -> Result<ReportDocument, String> {
    let report: ReportDocument =
        serde_json::from_str(text).map_err(|error| format!("a report artifact's content doesn't fit its schema: {error}"))?;
    if report.title.trim().is_empty() {
        return Err("a report artifact needs a title".into());
    }
    if report.sections.is_empty() {
        return Err("a report artifact needs at least one section".into());
    }
    if report.sections.len() > MAX_SECTIONS {
        return Err(format!("a report artifact has at most {MAX_SECTIONS} sections"));
    }
    if report.sources_used.len() + report.sources_reviewed.len() > MAX_SOURCES {
        return Err(format!("a report artifact lists at most {MAX_SOURCES} sources"));
    }
    if report.claims.len() > MAX_CLAIMS {
        return Err(format!("a report artifact tracks at most {MAX_CLAIMS} claims"));
    }
    let mut section_ids = HashSet::new();
    for (idx, section) in report.sections.iter().enumerate() {
        if !id_ok(&section.id) || !section_ids.insert(section.id.as_str()) {
            return Err(format!("section {} has an invalid or duplicate id {:?}", idx + 1, section.id));
        }
        if section.heading.trim().is_empty() {
            return Err(format!("section {} has no heading", idx + 1));
        }
        if section.blocks.len() > MAX_BLOCKS_PER_SECTION {
            return Err(format!("section {} has more than {MAX_BLOCKS_PER_SECTION} blocks", idx + 1));
        }
        for (b_idx, block) in section.blocks.iter().enumerate() {
            match block {
                ReportBlock::Diagram { source, .. } => {
                    if source.len() > MAX_DIAGRAM_BYTES {
                        return Err(format!("section {} block {} diagram exceeds 256 KiB", idx + 1, b_idx + 1));
                    }
                }
                ReportBlock::Chart { panels, .. } => {
                    if panels.is_empty() {
                        return Err(format!("section {} block {} chart needs at least one panel", idx + 1, b_idx + 1));
                    }
                    for panel in panels {
                        for bar in &panel.bars {
                            if !bar.value.is_finite() {
                                return Err(format!("section {} block {} chart has a non-finite value", idx + 1, b_idx + 1));
                            }
                        }
                    }
                }
                ReportBlock::Table { headers, .. } => {
                    if headers.is_empty() {
                        return Err(format!("section {} block {} table needs headers", idx + 1, b_idx + 1));
                    }
                }
                ReportBlock::Paragraph { .. } | ReportBlock::List { .. } | ReportBlock::Callout { .. } => {}
            }
        }
    }
    let mut source_ids = HashSet::new();
    for source in &report.sources_used {
        if !id_ok(&source.id) || !source_ids.insert(source.id.as_str()) {
            return Err(format!("invalid or duplicate source id {:?}", source.id));
        }
    }
    for source in &report.sources_reviewed {
        if !id_ok(&source.id) || !source_ids.insert(source.id.as_str()) {
            return Err(format!("invalid or duplicate reviewed source id {:?}", source.id));
        }
    }
    Ok(report)
}

/// Safe filename slug for saving a report into `docs/research/<slug>.md`.
pub fn report_slug(title: &str) -> String {
    let mut out = String::new();
    for ch in title.trim().chars().flat_map(char::to_lowercase) {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 64 {
            break;
        }
    }
    let trimmed = out.trim_end_matches('-');
    if trimmed.is_empty() { "research-report".to_owned() } else { trimmed.to_owned() }
}

/// Renders a `ReportDocument` into clean, commit-ready footnoted Markdown.
pub fn report_to_markdown(report: &ReportDocument) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# {}\n", report.title.trim());
    if let Some(summary) = report.summary.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let _ = writeln!(out, "> {summary}\n");
    }
    let verified = report.claims.iter().filter(|c| c.verdict == ClaimVerdict::Verified).count();
    if !report.claims.is_empty() {
        let _ = write!(out, "_Verification: {verified}/{} claims verified", report.claims.len());
        if let Some(verifier) = &report.verifier_model {
            let _ = write!(out, " · checked by {verifier}");
        }
        let _ = writeln!(out, "_\n");
    }

    let claim_map: std::collections::HashMap<&str, &ClaimAudit> =
        report.claims.iter().map(|claim| (claim.id.as_str(), claim)).collect();
    let format_citations = |ids: &[String]| -> String {
        if ids.is_empty() {
            return String::new();
        }
        let mut refs = Vec::new();
        for cid in ids {
            if let Some(claim) = claim_map.get(cid.as_str()) {
                for sid in &claim.source_ids {
                    let tag = format!("[^{sid}]");
                    if !refs.contains(&tag) {
                        refs.push(tag);
                    }
                }
            } else {
                let tag = format!("[^{cid}]");
                if !refs.contains(&tag) {
                    refs.push(tag);
                }
            }
        }
        if refs.is_empty() { String::new() } else { format!(" {}", refs.join("")) }
    };

    for section in &report.sections {
        let hashes = "#".repeat(usize::from(section.level.clamp(2, 4)));
        let _ = writeln!(out, "{hashes} {}\n", section.heading.trim());
        for block in &section.blocks {
            match block {
                ReportBlock::Paragraph { text, citations } => {
                    let _ = writeln!(out, "{}{}\n", text.trim(), format_citations(citations));
                }
                ReportBlock::List { ordered, items } => {
                    for (idx, item) in items.iter().enumerate() {
                        let prefix = if *ordered { format!("{}. ", idx + 1) } else { "- ".to_owned() };
                        let cites = format_citations(&item.citations);
                        if let Some(lead) = item.lead.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                            let _ = writeln!(out, "{prefix}**{lead}:** {}{cites}", item.text.trim());
                        } else {
                            let _ = writeln!(out, "{prefix}{}{cites}", item.text.trim());
                        }
                    }
                    out.push('\n');
                }
                ReportBlock::Diagram { title, format, source, caption, .. } => {
                    let _ = writeln!(out, "### {title}\n");
                    match format {
                        ReportDiagramFormat::Mermaid => {
                            let _ = writeln!(out, "```mermaid\n{}\n```\n", source.trim());
                        }
                        ReportDiagramFormat::Svg => {
                            let _ = writeln!(out, "```svg\n{}\n```\n", source.trim());
                        }
                    }
                    if let Some(caption) = caption.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        let _ = writeln!(out, "_{caption}_\n");
                    }
                }
                ReportBlock::Chart { title, panels, caption, .. } => {
                    let _ = writeln!(out, "### {title}\n");
                    for panel in panels {
                        let _ = writeln!(out, "**{}**", panel.title);
                        let _ = writeln!(out, "| Item | Value |");
                        let _ = writeln!(out, "|---|---|");
                        for bar in &panel.bars {
                            let val = bar.display.clone().unwrap_or_else(|| format!("{}", bar.value));
                            let _ = writeln!(out, "| {} | {} |", bar.label, val);
                        }
                        out.push('\n');
                    }
                    if let Some(caption) = caption.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        let _ = writeln!(out, "_{caption}_\n");
                    }
                }
                ReportBlock::Table { title, headers, rows, caption, .. } => {
                    if let Some(title) = title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        let _ = writeln!(out, "**{title}**\n");
                    }
                    let _ = writeln!(out, "| {} |", headers.join(" | "));
                    let _ = writeln!(out, "|{}|", vec!["---"; headers.len()].join("|"));
                    for row in rows {
                        let _ = writeln!(out, "| {} |", row.join(" | "));
                    }
                    out.push('\n');
                    if let Some(caption) = caption.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        let _ = writeln!(out, "_{caption}_\n");
                    }
                }
                ReportBlock::Callout { title, text, .. } => {
                    let _ = writeln!(out, "> **{title}:** {}\n", text.trim());
                }
            }
        }
    }

    if !report.sources_used.is_empty() {
        let _ = writeln!(out, "## Sources used in the report\n");
        for src in &report.sources_used {
            let _ = writeln!(out, "[^{}]: **{}** — [{}]({})", src.id, src.domain, src.title, src.url);
        }
        out.push('\n');
    }

    if !report.sources_reviewed.is_empty() {
        let _ = writeln!(out, "## Sources reviewed but not used\n");
        for src in &report.sources_reviewed {
            let reason = src.reason.as_deref().map(|r| format!(" ({r})")).unwrap_or_default();
            let _ = writeln!(out, "- **{}** — [{}]({}){reason}", src.domain, src.title, src.url);
        }
        out.push('\n');
    }

    out
}

pub fn report_schema_json() -> Value {
    json!({
        "type": "object",
        "required": ["title", "sections"],
        "properties": {
            "title": {"type": "string"},
            "summary": {"type": "string"},
            "effort": {"type": "string", "enum": ["quick", "standard", "thorough"]},
            "plan_coverage": {"type": "array"},
            "sections": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["id", "heading", "blocks"],
                    "properties": {
                        "id": {"type": "string"},
                        "heading": {"type": "string"},
                        "level": {"type": "integer"},
                        "blocks": {"type": "array"}
                    }
                }
            },
            "sources_used": {"type": "array"},
            "sources_reviewed": {"type": "array"},
            "claims": {"type": "array"}
        }
    })
}

pub fn report_example_json() -> Value {
    json!({
        "title": "CRDT text engines for Silt",
        "summary": "Keep silt-crdt and add shallow-snapshot checkpoints rather than migrating to an external container CRDT.",
        "effort": "standard",
        "plan_coverage": [
            {"id": "q1", "question": "Audit crates/silt-crdt wasm size and anchors", "status": "covered"}
        ],
        "sections": [
            {
                "id": "summary",
                "heading": "Executive summary",
                "level": 2,
                "blocks": [
                    {
                        "type": "paragraph",
                        "text": "Keeping crates/silt-crdt keeps silt-wasm at 148 KB gzipped while preserving ADR 0066 anchors.",
                        "citations": ["c1"]
                    },
                    {
                        "type": "chart",
                        "title": "wasm32 bundle size across Rust CRDTs",
                        "legend": [
                            {"label": "Silt current", "tone": "accent"},
                            {"label": "Candidates", "tone": "series"}
                        ],
                        "panels": [
                            {
                                "title": "wasm32 Bundle Size (KB gzipped)",
                                "scale": "0-700 KB",
                                "max": 700,
                                "bars": [
                                    {"label": "silt-crdt", "value": 148, "display": "148 KB", "tone": "accent"},
                                    {"label": "Loro 1.x", "value": 482, "display": "482 KB", "tone": "series"}
                                ]
                            }
                        ],
                        "caption": "Silt stays 3.2x smaller than full container CRDT runtimes.",
                        "sources": ["s1", "s2"]
                    }
                ]
            }
        ],
        "sources_used": [
            {"id": "s1", "title": "crates/silt-crdt/src/lib.rs", "domain": "crates/silt-crdt", "url": "repo://crates/silt-crdt/src/lib.rs", "kind": "repo", "status": "ok"},
            {"id": "s2", "title": "Loro 1.0 release notes", "domain": "loro.dev", "url": "https://loro.dev/blog/loro-1-0", "kind": "web", "status": "ok", "http_status": 200}
        ],
        "sources_reviewed": [],
        "claims": [
            {"id": "c1", "claim": "silt-wasm stays at 148 KB gzipped", "source_ids": ["s1"], "verdict": "verified", "quote_matched": true}
        ]
    })
}

/// Builds a valid `ReportDocument` from plain Markdown prose when a Lead Writer
/// agent ignores the JSON schema instruction, preserving the Source Ledger and
/// plan coverage so the run still produces an editorial report artifact.
pub fn fallback_report_from_prose(
    title: &str,
    prose: &str,
    effort: Effort,
    ledger: &[crate::model::SourceRecord],
    plan_questions: &[crate::model::SubQuestion],
) -> ReportDocument {
    let mut sections: Vec<ReportSection> = Vec::new();
    let mut current_heading = "Findings".to_owned();
    let mut current_blocks: Vec<ReportBlock> = Vec::new();
    let mut current_para = String::new();
    let mut current_list: Vec<ReportListItem> = Vec::new();
    let mut current_ordered = false;

    let flush_para = |para: &mut String, blocks: &mut Vec<ReportBlock>| {
        let text = para.trim();
        if !text.is_empty() {
            blocks.push(ReportBlock::Paragraph { text: text.to_owned(), citations: Vec::new() });
        }
        para.clear();
    };
    let flush_list = |list: &mut Vec<ReportListItem>, ordered: bool, blocks: &mut Vec<ReportBlock>| {
        if !list.is_empty() {
            blocks.push(ReportBlock::List { ordered, items: std::mem::take(list) });
        }
    };

    for raw_line in prose.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            flush_para(&mut current_para, &mut current_blocks);
            flush_list(&mut current_list, current_ordered, &mut current_blocks);
            continue;
        }
        if let Some(rest) = line.strip_prefix("## ").or_else(|| line.strip_prefix("### ")) {
            flush_para(&mut current_para, &mut current_blocks);
            flush_list(&mut current_list, current_ordered, &mut current_blocks);
            if !current_blocks.is_empty() {
                let id = format!("sec-{}", sections.len() + 1);
                sections.push(ReportSection {
                    id,
                    heading: current_heading.clone(),
                    level: 2,
                    blocks: std::mem::take(&mut current_blocks),
                });
            }
            current_heading = rest.trim().to_owned();
            continue;
        }
        if let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            flush_para(&mut current_para, &mut current_blocks);
            if current_ordered && !current_list.is_empty() {
                flush_list(&mut current_list, true, &mut current_blocks);
            }
            current_ordered = false;
            current_list.push(ReportListItem { lead: None, text: item.trim().to_owned(), citations: Vec::new() });
            continue;
        }
        if !current_list.is_empty() {
            flush_list(&mut current_list, current_ordered, &mut current_blocks);
        }
        if !current_para.is_empty() {
            current_para.push(' ');
        }
        current_para.push_str(line);
    }
    flush_para(&mut current_para, &mut current_blocks);
    flush_list(&mut current_list, current_ordered, &mut current_blocks);
    if !current_blocks.is_empty() {
        let id = format!("sec-{}", sections.len() + 1);
        sections.push(ReportSection { id, heading: current_heading, level: 2, blocks: current_blocks });
    }
    if sections.is_empty() {
        sections.push(ReportSection {
            id: "sec-1".into(),
            heading: "Findings".into(),
            level: 2,
            blocks: vec![ReportBlock::Paragraph {
                text: if prose.trim().is_empty() {
                    "No report text was returned by the writer.".into()
                } else {
                    prose.trim().to_owned()
                },
                citations: Vec::new(),
            }],
        });
    }

    let mut sources_used = Vec::new();
    let mut sources_reviewed = Vec::new();
    for rec in ledger {
        if rec.status == SourceStatus::Ok {
            sources_used.push(ReportSourceUsed {
                id: rec.id.clone(),
                title: rec.title.clone(),
                domain: rec.domain.clone(),
                url: rec.url.clone(),
                kind: rec.kind,
                status: rec.status,
                http_status: rec.http_status,
                fetched_ms: rec.fetched_ms,
                excerpt: if rec.excerpt.is_empty() { None } else { Some(rec.excerpt.clone()) },
            });
        } else {
            sources_reviewed.push(ReportSourceReviewed {
                id: rec.id.clone(),
                title: rec.title.clone(),
                domain: rec.domain.clone(),
                url: rec.url.clone(),
                kind: rec.kind,
                status: rec.status,
                reason: rec.reason.clone(),
            });
        }
    }

    let plan_coverage = plan_questions
        .iter()
        .filter(|q| q.enabled)
        .map(|q| PlanCoverage { id: q.id.clone(), question: q.question.clone(), status: CoverageStatus::Covered, note: None })
        .collect();

    ReportDocument {
        title: if title.trim().is_empty() { "Deep research report".into() } else { title.trim().to_owned() },
        summary: None,
        effort,
        duration_ms: 0,
        lead_model: None,
        verifier_model: None,
        run_id: None,
        plan_coverage,
        sections,
        sources_used,
        sources_reviewed,
        claims: Vec::new(),
    }
}
