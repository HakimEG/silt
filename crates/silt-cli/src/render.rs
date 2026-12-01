use std::fmt::Write;

use silt_daemon::protocol::{
    BlameLine, CommentLocation, CommentView, HistoryPage, InFlight, MrDetails, MrSummary, SearchResult, ShowLine, ThreadSummary,
};

/// Text that came from other people, fit for a terminal: control characters
/// other than newline and tab could move the cursor, rewrite what was
/// printed before or set the window's title.
pub fn safe(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t')).collect()
}

/// The last 12 hex digits: UUIDv7 ids share their leading time digits.
pub(crate) fn short(id: &str) -> &str {
    &id[id.len().saturating_sub(12)..]
}

fn clip(text: &str, max: usize) -> String {
    let single_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= max {
        return single_line;
    }
    let clipped: String = single_line.chars().take(max).collect();
    format!("{clipped}…")
}

pub fn threads(threads: &[ThreadSummary]) -> String {
    let mut out = String::new();
    if threads.is_empty() {
        out.push_str("no threads yet; start one with `silt claude`\n");
        return out;
    }
    for thread in threads {
        let fork = thread.forked_from.as_deref().map(|from| format!(" fork of {}", short(from))).unwrap_or_default();
        let kept = if thread.local_only { ", this machine only" } else { "" };
        let _ = writeln!(
            out,
            "{}  {:<6} {:>4} msgs {:>5} edits  {}  ({}{kept}){fork}",
            short(&thread.id),
            thread.location,
            thread.messages,
            thread.edits,
            thread.title.as_deref().unwrap_or("untitled"),
            thread.repo,
        );
    }
    out
}

pub fn show(lines: &[ShowLine]) -> String {
    let mut out = String::new();
    for line in lines {
        let _ = match line {
            ShowLine::Entry { kind, text } => match kind.as_str() {
                "user" => writeln!(out, "\n> {}", text.trim()),
                "wake" | "notice" => writeln!(out, "\n» {}", text.trim()),
                "assistant" => writeln!(out, "{}", text.trim()),
                "thinking" => writeln!(out, "  (thinking) {}", clip(text, 160)),
                "tool_result" => writeln!(out, "    ↳ {}", clip(text, 160)),
                other => writeln!(out, "[{other}] {}", clip(text, 160)),
            },
            ShowLine::ToolCall { name, input, .. } => writeln!(out, "  ⚙ {name} {}", clip(input, 140)),
            ShowLine::Edits { tool_use_id, files, shared } => {
                let who = match shared {
                    Some(shared) if shared.others => format!("  ✎ by another agent ({}):", shared.agents.join(", ")),
                    Some(shared) => format!("  ✎ by one of these agents ({}):", shared.agents.join(", ")),
                    None if tool_use_id.is_some() => "    ✎".to_owned(),
                    None => "  ✎ outside tool calls:".to_owned(),
                };
                let files: Vec<String> =
                    files.iter().map(|file| format!("{} +{} -{}", file.path, file.inserted, file.deleted)).collect();
                writeln!(out, "{who} {}", files.join(", "))
            }
            ShowLine::Compaction { summary } => match summary {
                Some(summary) => writeln!(out, "── context compacted: {} ──", clip(summary, 120)),
                None => writeln!(out, "── context compacted ──"),
            },
            ShowLine::Turn { mark } if mark == "PromptSubmitted" => writeln!(out, "\n────────"),
            ShowLine::Turn { .. } => Ok(()),
            ShowLine::Segment { label } => writeln!(out, "\n═══ {label} ═══"),
            ShowLine::Event { text } => writeln!(out, "\n⇄ {text}"),
        };
    }
    out
}

/// Phones on the local network, as `silt lan status` shows them.
pub fn lan(view: &silt_daemon::lan::LanView) -> String {
    use silt_daemon::lan::LanState;
    let mut out = String::new();
    let state = match view.state {
        LanState::Off => "off: phones on this network can't reach this machine (`silt lan on`)".to_owned(),
        LanState::On => format!("on, at https://{}:{}", view.host, view.port),
        LanState::NoNetwork => format!("on, at https://{}:{}, but this machine isn't on a local network", view.host, view.port),
        LanState::PortTaken => format!("off: another program is using port {} (set SILT_LAN_PORT to a free one)", view.port),
        LanState::Failed => format!("off: {}", view.error.as_deref().unwrap_or("it failed to start")),
    };
    out.push_str(&format!("phones on this network: {state}\n"));
    if view.state != LanState::Off {
        if !view.addresses.is_empty() {
            out.push_str(&format!("also at:     {}\n", view.addresses.join(", ")));
        }
        if let Some(fingerprint) = &view.fingerprint {
            out.push_str(&format!("certificate: {fingerprint}\n"));
        }
        if let Some(trust) = &view.trust_url {
            out.push_str(&format!("trust it at: {trust}\n"));
        }
    }
    if view.phones.is_empty() {
        out.push_str("no phones paired (`silt lan pair`)\n");
    }
    for phone in &view.phones {
        let online = if phone.online { "online" } else { "offline" };
        let notifies = if phone.notifies { ", notified" } else { "" };
        out.push_str(&format!("{}  {} ({online}{notifies})\n", phone.id, phone.name));
    }
    out
}

/// A QR code for `text`, drawn with half blocks for a terminal.
pub fn qr(text: &str) -> String {
    match qrcode::QrCode::new(text.as_bytes()) {
        Ok(code) => code
            .render::<qrcode::render::unicode::Dense1x2>()
            .dark_color(qrcode::render::unicode::Dense1x2::Light)
            .light_color(qrcode::render::unicode::Dense1x2::Dark)
            .build(),
        Err(_) => String::new(),
    }
}

pub fn inbox(notifications: &[silt_daemon::protocol::InboxEntry]) -> String {
    if notifications.is_empty() {
        return "nothing new\n".into();
    }
    let mut out = String::new();
    for notification in notifications {
        let mark = if notification.read { " " } else { "•" };
        let _ = writeln!(out, "{mark} {:>4}  {}", notification.id, notification.text);
    }
    out.push_str("mark them read with `silt inbox read <id>…` or `silt inbox read --all`\n");
    out
}

pub fn search(hits: &[SearchResult]) -> String {
    let mut out = String::new();
    if hits.is_empty() {
        out.push_str("no matches\n");
    }
    for hit in hits {
        let who = match (&hit.owner, &hit.status) {
            (Some(owner), Some(status)) => format!("{owner}, {status}  "),
            _ => String::new(),
        };
        let mut place = hit.turn.map(|turn| format!("turn {turn}  ")).unwrap_or_default();
        if hit.before_compaction {
            place.push_str("[before compaction]  ");
        }
        let _ = writeln!(out, "{}  {who}{place}{:<11} {}", short(&hit.thread), hit.kind, clip(&hit.snippet, 160));
    }
    out
}

pub fn history(page: &HistoryPage) -> String {
    let mut out = format!("thread {}: {} entries\n", page.thread, page.total);
    for entry in &page.entries {
        let origin = match entry.origin.as_str() {
            "own" => String::new(),
            other => format!(" ({other} from {})", short(&entry.thread)),
        };
        let rewound = if entry.rewound { " (rewound)" } else { "" };
        let _ = writeln!(out, "[{}] {}{origin}{rewound}: {}", entry.index, entry.kind, clip(entry.text.trim(), 200));
    }
    out
}

pub fn comment_location(location: &CommentLocation) -> String {
    match location {
        CommentLocation::Lines { path, start, end, outdated, before } => {
            let span = |start: usize, end: usize| if start == end { format!("{start}") } else { format!("{start}-{end}") };
            let note = match (outdated, before) {
                (true, Some(before)) => format!(" (deleted: lines {} at the base)", span(before.start, before.end)),
                (true, None) => " (outdated: the lines were deleted)".to_owned(),
                (false, _) => String::new(),
            };
            format!("{path}:{}{note}", span(*start, *end))
        }
        CommentLocation::Entry { index, excerpt } => format!("entry {index} ({})", clip(excerpt, 60)),
        CommentLocation::Doc { artifact, outdated: true, .. } => format!("doc {artifact} (outdated: the text was deleted)"),
        CommentLocation::Doc { artifact, excerpt, .. } => format!("doc {artifact} (\"{}\")", clip(excerpt, 60)),
        CommentLocation::Cell { artifact, outdated: true, .. } => format!("sheet {artifact} (outdated: the cell was taken out)"),
        CommentLocation::Cell { artifact, sheet, address, .. } => format!("sheet {artifact}, sheet {} {address}", sheet + 1),
        CommentLocation::Element { artifact, anchor } => format!("page {artifact}, {}", clip(anchor, 60)),
        CommentLocation::Unknown => "an unknown place".into(),
    }
}

pub fn comments(comments: &[CommentView]) -> String {
    let mut out = String::new();
    if comments.is_empty() {
        out.push_str("no comments\n");
    }
    for comment in comments {
        let resolved = match (comment.resolved, comment.sent) {
            (true, _) => " [resolved]",
            (false, true) => " [sent to the agent]",
            (false, false) => "",
        };
        let _ = writeln!(
            out,
            "{}  {}  {}{resolved}\n    {}",
            comment.id,
            comment.by,
            comment_location(&comment.location),
            comment.text
        );
        for reply in &comment.replies {
            let _ = writeln!(out, "      ↳ {} {}: {}", reply.id, reply.by, reply.text);
        }
    }
    out
}

pub fn in_flight(found: &[InFlight]) -> String {
    let mut out = String::new();
    if found.is_empty() {
        out.push_str("no other thread is changing this\n");
    }
    for item in found {
        let owner = if item.owner.is_empty() { "you" } else { item.owner.as_str() };
        let _ = writeln!(out, "{}  {owner:<10} {}", short(&item.thread), item.files.join(", "));
    }
    out
}

pub fn blame(lines: &[BlameLine]) -> String {
    const PROMPT_CHARS: usize = 32;
    let mut out = String::new();
    for line in lines {
        let who = match (&line.thread, line.turn) {
            (Some(thread), Some(turn)) => format!("{} t{turn}", short(thread)),
            (Some(thread), None) => short(thread).to_owned(),
            (None, _) => line
                .commit
                .as_deref()
                .map_or_else(|| "not committed".to_owned(), |commit| commit[..commit.len().min(8)].to_owned()),
        };
        let author = line.author.as_deref().unwrap_or("");
        let prompt: String = line.prompt.as_deref().unwrap_or("").chars().take(PROMPT_CHARS).collect();
        let _ = writeln!(out, "{:>4} {who:<16} {author:<12} {prompt:<PROMPT_CHARS$} | {}", line.line, line.text);
    }
    out
}

pub fn merge_requests(requests: &[MrSummary]) -> String {
    let mut out = String::new();
    if requests.is_empty() {
        out.push_str("no merge requests\n");
    }
    for request in requests {
        let _ = writeln!(
            out,
            "{}  {} → {}  {}  ({})",
            request.id,
            short(&request.fork),
            short(&request.target),
            request.title,
            shown_status(request)
        );
    }
    out
}

/// The status, with what a reviewer asked to change while it's open.
fn shown_status(request: &MrSummary) -> String {
    match &request.changes_requested {
        Some(reason) if request.updated_since => format!("changes requested, updated since: {reason}"),
        Some(reason) => format!("changes requested: {reason}"),
        None => request.status.clone(),
    }
}

pub fn merge_request(details: &MrDetails) -> String {
    let request = &details.mr;
    let mut out = format!(
        "merge request {} ({})\n{}\nfrom fork {} into {}\n\n{}\n",
        request.id,
        shown_status(request),
        request.title,
        request.fork,
        request.target,
        request.summary.trim()
    );
    if let Some(guide) = &details.guide {
        let _ = write!(out, "\n── change guide, by {} ──\n{}\n", guide.by, guide.text.trim());
    }
    if !details.conflicts.is_empty() {
        out.push_str("\nconflict hints (the merge keeps both sides; check these):\n");
        for conflict in &details.conflicts {
            let _ = writeln!(out, "  ! {conflict}");
        }
        for binary in &details.binary_conflicts {
            let side = match binary.kept {
                Some(silt_daemon::protocol::MrSide::Fork) => "the fork's",
                Some(silt_daemon::protocol::MrSide::Target) => "the target's",
                None => continue,
            };
            let _ = writeln!(out, "  {}: the merge kept {side}", binary.path);
        }
    }
    out.push_str("\n── changes ──\n");
    out.push_str(&details.diff);
    out.push_str("\n── the fork's conversation ──\n");
    out.push_str(&show(&details.conversation));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_controls_from_others_are_dropped() {
        let planted = "title\x1b]0;owned\x07\x1b[2J\r\u{9b}31m\nnext\tline";
        assert_eq!(safe(planted), "title]0;owned[2J31m\nnext\tline");
    }

    #[test]
    fn clipping_keeps_short_text_and_flattens_lines() {
        assert_eq!(clip("a\n  b", 10), "a b");
        assert_eq!(clip("abcdef", 3), "abc…");
    }
}
