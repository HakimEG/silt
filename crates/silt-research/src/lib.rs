//! Deep research (ADR 0164): pure types, isolation partitioning, report schema
//! and Markdown export, clean HTML-to-Markdown extraction, deterministic
//! citation/quote verification, and stage prompts.
//!
//! Pure crate: no I/O, compiles to `wasm32-unknown-unknown`.

pub mod extract;
pub mod isolation;
pub mod model;
pub mod prompts;
pub mod report;
pub mod verify;

pub use extract::{
    ExtractedPage, extract_arxiv_id, extract_doi, extract_domain, extract_json_block, html_to_clean_markdown, make_excerpt,
};
pub use isolation::{IsolationError, IsolationInput, PartitionedTask, partition_sub_questions};
pub use model::{
    Effort, EvidenceNote, RelatedReport, ResearchApproveInput, ResearchPlan, ResearchRole, ResearchRunView, ResearchStage,
    ResearchStartInput, SourceKind, SourceRecord, SourceScope, SourceStatus, SubQuestion, VerificationStats, WorkerIsolation,
    WorkerState, WorkerView,
};
pub use prompts::{critic_prompt, planner_prompt, worker_prompt, writer_prompt};
pub use report::{
    ChartBar, ChartLegendItem, ChartPanel, ClaimAudit, ClaimVerdict, CoverageStatus, PlanCoverage, ReportBlock,
    ReportDiagramFormat, ReportDocument, ReportListItem, ReportSection, ReportSourceReviewed, ReportSourceUsed,
    fallback_report_from_prose, report_example_json, report_schema_json, report_slug, report_to_markdown, validate_report,
};
pub use verify::{
    CriticClaimVerdict, CriticCoverageVerdict, CriticOutput, VerificationSummary, apply_critic_verdicts,
    apply_deterministic_checks, normalize_for_match, quote_matches,
};

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn sample_sq(id: &str, question: &str, sources: Vec<SourceScope>, counter_check: bool) -> SubQuestion {
        SubQuestion {
            id: id.into(),
            question: question.into(),
            sources,
            counter_check,
            enabled: true,
            isolation: WorkerIsolation::WebSandboxed,
        }
    }

    #[test]
    fn hybrid_sub_question_splits_into_offline_local_and_sandboxed_web() {
        let sqs = vec![sample_sq("q1", "Compare silt-crdt with Loro", vec![SourceScope::Repo, SourceScope::Web], true)];
        let tasks = partition_sub_questions(
            &sqs,
            IsolationInput {
                sandbox_available: true,
                sandbox_required_by_policy: true,
                allow_unisolated_web: false,
                local_only: false,
                offline: false,
                has_repo: true,
            },
        )
        .expect("partition succeeds");

        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].isolation, WorkerIsolation::LocalOffline);
        assert_eq!(tasks[0].sources, vec![SourceScope::Repo]);
        assert!(!tasks[0].counter_check);
        assert_eq!(tasks[1].isolation, WorkerIsolation::WebSandboxed);
        assert_eq!(tasks[1].sources, vec![SourceScope::Web]);
        assert!(tasks[1].counter_check);
    }

    #[test]
    fn local_only_and_offline_strip_web_automatically() {
        let sqs = vec![sample_sq("q1", "Audit CRDT performance", vec![SourceScope::Web, SourceScope::Repo], false)];
        let tasks = partition_sub_questions(
            &sqs,
            IsolationInput {
                sandbox_available: false,
                sandbox_required_by_policy: true,
                allow_unisolated_web: false,
                local_only: true,
                offline: false,
                has_repo: true,
            },
        )
        .expect("local_only drops web without failing sandbox check");

        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].isolation, WorkerIsolation::LocalOffline);
        assert_eq!(tasks[0].sources, vec![SourceScope::Repo]);
    }

    #[test]
    fn web_workers_leave_the_sandbox_only_when_the_person_allows_it_and_nothing_requires_it() {
        let sqs = vec![sample_sq("q1", "Survey benchmarks", vec![SourceScope::Web], false)];
        let input = |sandbox_available, sandbox_required_by_policy, allow_unisolated_web| IsolationInput {
            sandbox_available,
            sandbox_required_by_policy,
            allow_unisolated_web,
            local_only: false,
            offline: false,
            has_repo: false,
        };
        let isolation = |input| partition_sub_questions(&sqs, input).map(|tasks| tasks[0].isolation);
        assert_eq!(isolation(input(true, false, true)), Ok(WorkerIsolation::WebSandboxed), "the sandbox wins where there is one");
        assert_eq!(isolation(input(false, false, false)), Err(IsolationError::SandboxRequiredForWeb));
        assert_eq!(isolation(input(false, true, true)), Err(IsolationError::SandboxRequiredByPolicy));
        assert_eq!(isolation(input(false, false, true)), Ok(WorkerIsolation::WebUnsandboxed));
    }

    #[test]
    fn html_to_clean_markdown_strips_boilerplate_and_detects_challenges() {
        let html = r#"<html><head><title>Loro &amp; CRDTs</title><style>body{color:red}</style></head>
            <body><nav>Home | About</nav><script>alert(1)</script>
            <h1>Loro 1.0</h1><p>Fast <code>wasm32</code> engine.</p>
            <ul><li>Shallow snapshots</li><li>Fugue text</li></ul>
            <footer>Copyright</footer></body></html>"#;
        let extracted = html_to_clean_markdown(html);
        assert_eq!(extracted.title, "Loro & CRDTs");
        assert_eq!(extracted.status_hint, SourceStatus::Ok);
        assert!(extracted.markdown.contains("# Loro 1.0"));
        assert!(extracted.markdown.contains("`wasm32`"));
        assert!(extracted.markdown.contains("- Shallow snapshots"));
        assert!(!extracted.markdown.contains("alert(1)"));
        assert!(!extracted.markdown.contains("Home | About"));

        let cf = r#"<html><head><title>Just a moment...</title></head><body><div id="cf-challenge">Verify you are human</div></body></html>"#;
        let blocked = html_to_clean_markdown(cf);
        assert_eq!(blocked.status_hint, SourceStatus::Blocked);
        assert!(blocked.markdown.is_empty());

        let paywall = r#"<html><head><title>Paid Post</title></head><body><p>Preview paragraph. Subscribe to continue reading this article.</p></body></html>"#;
        let gated = html_to_clean_markdown(paywall);
        assert_eq!(gated.status_hint, SourceStatus::Paywalled);
    }

    #[test]
    fn url_doi_arxiv_and_json_extractors() {
        assert_eq!(extract_domain("https://www.Nature.com/articles/s41586?a=1"), "nature.com");
        assert_eq!(extract_doi("See https://doi.org/10.1038/s41586-025-00001-2."), Some("10.1038/s41586-025-00001-2".into()));
        assert_eq!(extract_arxiv_id("Survey at https://arxiv.org/abs/2506.12594v2"), Some("2506.12594v2".into()));
        assert_eq!(extract_arxiv_id("Paper arXiv:2506.12594."), Some("2506.12594".into()));

        let fenced = "Here is the plan:\n```json\n{\"refined_question\":\"x\",\"sub_questions\":[]}\n```\nDone.";
        assert_eq!(extract_json_block(fenced), Some("{\"refined_question\":\"x\",\"sub_questions\":[]}"));
        let raw = "Sure: {\"a\": 1, \"b\": {\"c\": \"}\"}} trailing";
        assert_eq!(extract_json_block(raw), Some("{\"a\": 1, \"b\": {\"c\": \"}\"}}"));
    }

    #[test]
    fn report_example_validates_and_exports_markdown() {
        let example_str = serde_json::to_string(&report_example_json()).unwrap();
        let doc = validate_report(&example_str).expect("example report is valid");
        let md = report_to_markdown(&doc);
        assert!(md.contains("# CRDT text engines for Silt"));
        assert!(md.contains("[^s1]"));
        assert!(md.contains("## Sources used in the report"));
        assert_eq!(report_slug("CRDT Text Engines: 2026 Audit!"), "crdt-text-engines-2026-audit");
    }

    #[test]
    fn report_validator_rejects_bad_payloads() {
        assert!(validate_report("{}").is_err());
        assert!(validate_report(r#"{"title":"Hi","sections":[]}"#).is_err());
        assert!(
            validate_report(
                r#"{"title":"Hi","sections":[{"id":"a","heading":"One","blocks":[]},{"id":"a","heading":"Two","blocks":[]}]}"#
            )
            .is_err()
        );
        assert!(
            validate_report(
                r#"{"title":"Hi","sections":[{"id":"a","heading":"One","blocks":[{"type":"chart","title":"C","panels":[]}]}]}"#
            )
            .is_err()
        );
    }

    #[test]
    fn deterministic_checks_and_critic_never_upgrade_broken_claims() {
        let mut doc = validate_report(&serde_json::to_string(&report_example_json()).unwrap()).unwrap();
        doc.claims = vec![
            ClaimAudit {
                id: "c1".into(),
                claim: "silt-wasm is 148 KB gzipped".into(),
                source_ids: vec!["s1".into()],
                verdict: ClaimVerdict::Unverified,
                quote: Some("silt-wasm bundle size is 148 KB gzipped".into()),
                quote_matched: false,
                note: None,
            },
            ClaimAudit {
                id: "c2".into(),
                claim: "Fabricated benchmark figure".into(),
                source_ids: vec!["s99".into()],
                verdict: ClaimVerdict::Unverified,
                quote: Some("phantom quote".into()),
                quote_matched: false,
                note: None,
            },
            ClaimAudit {
                id: "c3".into(),
                claim: "Paywalled claim".into(),
                source_ids: vec!["s3".into()],
                verdict: ClaimVerdict::Unverified,
                quote: None,
                quote_matched: false,
                note: None,
            },
        ];

        let ledger = vec![
            SourceRecord {
                id: "s1".into(),
                url: "repo://crates/silt-crdt/src/lib.rs".into(),
                final_url: None,
                domain: "crates/silt-crdt".into(),
                title: "lib.rs".into(),
                kind: SourceKind::Repo,
                status: SourceStatus::Ok,
                http_status: None,
                fetched_ms: 100,
                blob_hash: None,
                bytes: 50,
                excerpt: "silt-wasm bundle size is 148 KB gzipped.".into(),
                reason: None,
                worker_id: Some("w1".into()),
            },
            SourceRecord {
                id: "s3".into(),
                url: "https://example.com/paywalled".into(),
                final_url: None,
                domain: "example.com".into(),
                title: "Paid article".into(),
                kind: SourceKind::Web,
                status: SourceStatus::Paywalled,
                http_status: Some(402),
                fetched_ms: 100,
                blob_hash: None,
                bytes: 0,
                excerpt: String::new(),
                reason: Some("paywalled".into()),
                worker_id: Some("w2".into()),
            },
        ];
        let mut cached = BTreeMap::new();
        cached.insert("s1".into(), "Measurements show silt-wasm bundle size is 148 KB gzipped on release.".into());

        let mut summary = apply_deterministic_checks(&mut doc, &ledger, &cached);
        assert_eq!(doc.claims[0].verdict, ClaimVerdict::Verified);
        assert!(doc.claims[0].quote_matched);
        assert_eq!(doc.claims[1].verdict, ClaimVerdict::Broken);
        assert_eq!(doc.claims[2].verdict, ClaimVerdict::Unverified);
        assert_eq!(summary.broken_source_ids, vec!["s99".to_owned()]);
        assert_eq!(summary.stats.verified, 1);
        assert_eq!(summary.stats.broken, 1);
        assert_eq!(summary.stats.unverified, 1);

        // Critic attempts to mark broken c2 as Verified — must be refused!
        apply_critic_verdicts(
            &mut doc,
            CriticOutput {
                claims: vec![
                    CriticClaimVerdict { id: "c1".into(), verdict: ClaimVerdict::Partial, note: Some("needs date".into()) },
                    CriticClaimVerdict { id: "c2".into(), verdict: ClaimVerdict::Verified, note: None },
                ],
                plan_coverage: vec![CriticCoverageVerdict { id: "q1".into(), status: CoverageStatus::Covered, note: None }],
            },
            &mut summary.stats,
        );
        assert_eq!(doc.claims[0].verdict, ClaimVerdict::Partial);
        assert_eq!(doc.claims[1].verdict, ClaimVerdict::Broken);
        assert_eq!(summary.stats.partial, 1);
        assert_eq!(summary.stats.broken, 1);
        assert_eq!(summary.stats.questions_covered, 1);
    }

    #[test]
    fn fallback_report_from_prose_produces_valid_report() {
        let doc = fallback_report_from_prose(
            "Fallback audit",
            "## Overview\n\nFirst paragraph.\n\n- Bullet one\n- Bullet two\n",
            Effort::Quick,
            &[],
            &[],
        );
        let serialized = serde_json::to_string(&doc).unwrap();
        let validated = validate_report(&serialized).expect("fallback report validates");
        assert_eq!(validated.sections.len(), 1);
        assert_eq!(validated.sections[0].heading, "Overview");
        assert_eq!(validated.sections[0].blocks.len(), 2);
    }
}
