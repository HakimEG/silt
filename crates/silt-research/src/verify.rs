//! Deterministic citation, URL/DOI, and quote verification + independent
//! Critic verdict merging (ADR 0164).

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::model::{SourceRecord, SourceStatus, VerificationStats};
use crate::report::{ClaimVerdict, CoverageStatus, PlanCoverage, ReportDocument};

/// Summary returned after running deterministic verification checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerificationSummary {
    pub stats: VerificationStats,
    pub broken_source_ids: Vec<String>,
    pub unmatched_claim_ids: Vec<String>,
}

/// Normalizes text for deterministic quote comparison (lowercased ASCII words).
pub fn normalize_for_match(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_owned()
}

/// Whether `quote` is verifiably grounded in `source_text`:
/// exact normalized substring, or >= 85% token containment for longer quotes
/// where minor ellipses/punctuation were normalized.
pub fn quote_matches(quote: &str, source_text: &str) -> bool {
    let norm_quote = normalize_for_match(quote);
    if norm_quote.len() < 8 {
        return false;
    }
    let norm_source = normalize_for_match(source_text);
    if norm_source.contains(&norm_quote) {
        return true;
    }
    let q_words: Vec<&str> = norm_quote.split_whitespace().collect();
    if q_words.len() < 6 {
        return false;
    }
    let s_words: std::collections::HashSet<&str> = norm_source.split_whitespace().collect();
    let matched = q_words.iter().filter(|word| s_words.contains(**word)).count();
    matched * 100 >= q_words.len() * 85
}

/// Pass A deterministic verification:
/// - Ensures every cited source ID resolves in the Source Ledger (fabricated IDs -> `Broken`).
/// - Propagates `Broken` / `Paywalled` / `Blocked` ledger status onto claims.
/// - Checks every claimed verbatim quote against cached source text snapshots.
pub fn apply_deterministic_checks(
    report: &mut ReportDocument,
    ledger: &[SourceRecord],
    cached_texts: &BTreeMap<String, String>,
) -> VerificationSummary {
    let ledger_map: HashMap<&str, &SourceRecord> = ledger.iter().map(|src| (src.id.as_str(), src)).collect();
    let mut stats = VerificationStats::default();
    let mut broken_source_ids = Vec::new();
    let mut unmatched_claim_ids = Vec::new();

    // Update sources_used from the authoritative ledger.
    for src in &mut report.sources_used {
        if let Some(rec) = ledger_map.get(src.id.as_str()) {
            src.status = rec.status;
            src.http_status = rec.http_status;
            src.fetched_ms = rec.fetched_ms;
            if src.excerpt.is_none() && !rec.excerpt.is_empty() {
                src.excerpt = Some(rec.excerpt.clone());
            }
        }
        if src.url.starts_with("http://") || src.url.starts_with("https://") {
            stats.urls_checked += 1;
            if src.status == SourceStatus::Ok {
                stats.urls_ok += 1;
            } else if src.status == SourceStatus::Broken {
                broken_source_ids.push(src.id.clone());
            }
        }
    }

    for claim in &mut report.claims {
        stats.total_claims += 1;
        if claim.source_ids.is_empty() {
            claim.verdict = ClaimVerdict::Unverified;
            continue;
        }
        let mut any_ok = false;
        let mut any_broken = false;
        let mut all_gated = true;
        let mut quote_ok = false;

        for sid in &claim.source_ids {
            match ledger_map.get(sid.as_str()) {
                Some(rec) => match rec.status {
                    SourceStatus::Ok => {
                        any_ok = true;
                        all_gated = false;
                        if let Some(quote) = claim.quote.as_deref()
                            && let Some(body) = cached_texts.get(sid)
                            && quote_matches(quote, body)
                        {
                            quote_ok = true;
                        }
                    }
                    SourceStatus::Broken => {
                        any_broken = true;
                        all_gated = false;
                    }
                    SourceStatus::Paywalled | SourceStatus::Blocked => {}
                },
                None => {
                    // Fabricated source ID not present in the Source Ledger.
                    any_broken = true;
                    all_gated = false;
                    if !broken_source_ids.contains(sid) {
                        broken_source_ids.push(sid.clone());
                    }
                }
            }
        }

        if claim.quote.as_deref().is_some_and(|q| !q.trim().is_empty()) {
            stats.quotes_checked += 1;
            claim.quote_matched = quote_ok;
            if quote_ok {
                stats.quotes_matched += 1;
            } else {
                unmatched_claim_ids.push(claim.id.clone());
            }
        }

        if any_broken && !any_ok {
            claim.verdict = ClaimVerdict::Broken;
            if claim.note.is_none() {
                claim.note = Some("Cited source was unreachable (404) or missing from the source ledger.".into());
            }
        } else if all_gated {
            claim.verdict = ClaimVerdict::Unverified;
            if claim.note.is_none() {
                claim.note = Some("Source was paywalled or blocked; claim could not be verified against full text.".into());
            }
        } else if any_ok && (claim.quote.is_none() || quote_ok) {
            // Deterministically grounded (may still be refined by Pass B Critic).
            if claim.verdict == ClaimVerdict::Unverified {
                claim.verdict = ClaimVerdict::Verified;
            }
        } else if any_ok && !quote_ok {
            claim.verdict = ClaimVerdict::Partial;
            if claim.note.is_none() {
                claim.note = Some("Quote did not match cached source text verbatim.".into());
            }
        }
    }

    recount_stats(report, &mut stats);
    VerificationSummary { stats, broken_source_ids, unmatched_claim_ids }
}

/// Structured verdict JSON returned by the independent Critic session (Pass B).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriticOutput {
    #[serde(default)]
    pub claims: Vec<CriticClaimVerdict>,
    #[serde(default)]
    pub plan_coverage: Vec<CriticCoverageVerdict>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriticClaimVerdict {
    pub id: String,
    pub verdict: ClaimVerdict,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CriticCoverageVerdict {
    pub id: String,
    pub status: CoverageStatus,
    #[serde(default)]
    pub note: Option<String>,
}

/// Applies independent Critic verdicts onto a deterministically checked report.
/// Deterministic `Broken` failures are never upgraded to `Verified`.
pub fn apply_critic_verdicts(report: &mut ReportDocument, critic: CriticOutput, stats: &mut VerificationStats) {
    let claim_verdicts: HashMap<&str, &CriticClaimVerdict> = critic.claims.iter().map(|v| (v.id.as_str(), v)).collect();
    for claim in &mut report.claims {
        if claim.verdict == ClaimVerdict::Broken {
            continue;
        }
        if let Some(cv) = claim_verdicts.get(claim.id.as_str()) {
            claim.verdict = cv.verdict;
            if let Some(note) = &cv.note {
                claim.note = Some(note.clone());
            }
        }
    }
    let cov_map: HashMap<&str, &CriticCoverageVerdict> = critic.plan_coverage.iter().map(|v| (v.id.as_str(), v)).collect();
    for cov in &mut report.plan_coverage {
        if let Some(cv) = cov_map.get(cov.id.as_str()) {
            cov.status = cv.status;
            if let Some(note) = &cv.note {
                cov.note = Some(note.clone());
            }
        }
    }
    if report.plan_coverage.is_empty() && !critic.plan_coverage.is_empty() {
        report.plan_coverage = critic
            .plan_coverage
            .into_iter()
            .map(|cv| PlanCoverage { id: cv.id, question: String::new(), status: cv.status, note: cv.note })
            .collect();
    }
    recount_stats(report, stats);
}

fn recount_stats(report: &ReportDocument, stats: &mut VerificationStats) {
    stats.total_claims = report.claims.len() as u32;
    stats.verified = 0;
    stats.partial = 0;
    stats.contradicted = 0;
    stats.unverified = 0;
    stats.broken = 0;
    for claim in &report.claims {
        match claim.verdict {
            ClaimVerdict::Verified => stats.verified += 1,
            ClaimVerdict::Partial => stats.partial += 1,
            ClaimVerdict::Contradicted => stats.contradicted += 1,
            ClaimVerdict::Unverified => stats.unverified += 1,
            ClaimVerdict::Broken => stats.broken += 1,
        }
    }
    stats.questions_total = report.plan_coverage.len() as u32;
    stats.questions_covered = report.plan_coverage.iter().filter(|cov| cov.status == CoverageStatus::Covered).count() as u32;
}
