//! Accessibility snapshots as the model reads them: one line a node, each
//! with a ref it can act on, and diffs of what an action changed.
//!
//! Unnamed layout nodes (a box, a panel) are left out, with their children
//! listed in their place: they hold nothing to read or act on, and toolkits
//! nest them deeply.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::computer::AxNode;

/// The most nodes a snapshot lists, so one deep tree can't flood the
/// model's context.
pub const MAX_NODES: usize = 2000;

/// The most lines a diff lists before it asks for a new snapshot.
pub const MAX_DIFF: usize = 100;

/// Roles that only lay out their children.
const LAYOUT: &[&str] = &["filler", "panel", "section", "invalid", "unknown", "redundant object"];

/// A rendered snapshot and the backend handle behind each ref: `r1` is
/// `handles[0]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshot {
    pub text: String,
    pub handles: Vec<String>,
}

/// Whether a node gets a line and a ref.
fn shown(node: &AxNode) -> bool {
    !(node.name.is_empty() && node.value.is_none() && LAYOUT.contains(&node.role.as_str()))
}

/// What a node's line says, without its ref or indent.
fn line(node: &AxNode) -> String {
    let mut out = format!("{} {:?}", node.role, node.name);
    if let Some(value) = &node.value {
        let _ = write!(out, " value={value:?}");
    }
    if !node.states.is_empty() {
        let _ = write!(out, " ({})", node.states.join(", "));
    }
    out
}

/// The shown nodes in document order, each with its depth among shown
/// nodes and the handle of its nearest shown ancestor, at most
/// [`MAX_NODES`]; and whether any were left out for that limit.
fn flatten(root: &AxNode) -> (Vec<(&AxNode, usize, Option<&str>)>, bool) {
    fn walk<'a>(
        node: &'a AxNode,
        depth: usize,
        parent: Option<&'a str>,
        out: &mut Vec<(&'a AxNode, usize, Option<&'a str>)>,
        cut: &mut bool,
    ) {
        if out.len() >= MAX_NODES {
            *cut = true;
            return;
        }
        let root = out.is_empty();
        let (depth, parent) = if root || shown(node) {
            out.push((node, depth, parent));
            (depth + 1, Some(node.handle.as_str()))
        } else {
            (depth, parent)
        };
        for child in &node.children {
            walk(child, depth, parent, out, cut);
        }
    }
    let (mut out, mut cut) = (Vec::new(), false);
    walk(root, 0, None, &mut out, &mut cut);
    (out, cut)
}

pub fn snapshot(root: &AxNode) -> Snapshot {
    let (nodes, cut) = flatten(root);
    let mut out = Snapshot::default();
    for (node, depth, _) in nodes {
        out.handles.push(node.handle.clone());
        let indent = "  ".repeat(depth);
        let _ = writeln!(out.text, "{indent}- {} [r{}]", line(node), out.handles.len());
    }
    if cut {
        out.text.push_str("… more nodes not listed: act on what's listed, or close what you don't need.\n");
    }
    out
}

/// Whether `handle` is a node of `root`'s tree.
pub fn contains(root: &AxNode, handle: &str) -> bool {
    root.handle == handle || root.children.iter().any(|child| contains(child, handle))
}

/// What changed from `before` to `after`, one line a node, or `None` when
/// nothing did. Nodes keep the refs they have in `refs`; new ones get the
/// next free refs, so earlier refs still act on the same nodes.
pub fn diff(before: &AxNode, after: &AxNode, refs: &mut Vec<String>) -> Option<String> {
    let (old, _) = flatten(before);
    let (new, _) = flatten(after);
    let old_lines: HashMap<&str, String> = old.iter().map(|(n, _, _)| (n.handle.as_str(), line(n))).collect();
    let new_handles: std::collections::HashSet<&str> = new.iter().map(|(n, _, _)| n.handle.as_str()).collect();
    let mut index: HashMap<String, usize> = refs.iter().enumerate().map(|(i, h)| (h.clone(), i + 1)).collect();
    let mut ref_of = |handle: &str, refs: &mut Vec<String>| {
        *index.entry(handle.to_owned()).or_insert_with(|| {
            refs.push(handle.to_owned());
            refs.len()
        })
    };
    let mut lines = Vec::new();
    for (node, _, parent) in &new {
        let now = line(node);
        match old_lines.get(node.handle.as_str()) {
            Some(was) if *was == now => {}
            Some(was) => {
                let r = ref_of(&node.handle, refs);
                lines.push(format!("~ {now} [r{r}], was {was}"));
            }
            None => {
                let r = ref_of(&node.handle, refs);
                let within = parent.map(|p| format!(" in r{}", ref_of(p, refs))).unwrap_or_default();
                lines.push(format!("+ {now} [r{r}]{within}"));
            }
        }
    }
    for (node, _, _) in &old {
        if !new_handles.contains(node.handle.as_str()) {
            let r = index.get(&node.handle).map(|r| format!(" [r{r}]")).unwrap_or_default();
            lines.push(format!("- {}{r}", line(node)));
        }
    }
    if lines.is_empty() {
        return None;
    }
    let more = lines.len().saturating_sub(MAX_DIFF);
    lines.truncate(MAX_DIFF);
    let mut text = lines.join("\n");
    text.push('\n');
    if more > 0 {
        let _ = writeln!(text, "… {more} more changes: take a new snapshot.");
    }
    Some(text)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn node(handle: &str, role: &str, name: &str, children: Vec<AxNode>) -> AxNode {
        AxNode {
            handle: handle.to_owned(),
            role: role.to_owned(),
            name: name.to_owned(),
            value: None,
            bounds: None,
            states: Vec::new(),
            children,
        }
    }

    fn dialog(label: &str, extra: Vec<AxNode>) -> AxNode {
        let mut field = node(":1.4", "entry", "File name", vec![]);
        field.value = Some("q3.csv".to_owned());
        field.states = vec!["focused".to_owned()];
        let mut body = vec![field, node(":1.5", "push button", "Save", vec![]), node(":1.6", "label", label, vec![])];
        body.extend(extra);
        node(":1.1", "dialog", "Export", vec![node(":1.2", "filler", "", body)])
    }

    #[test]
    fn renders_with_refs_and_without_layout_nodes() {
        let s = snapshot(&dialog("Ready", vec![]));
        assert_eq!(
            s.text,
            "- dialog \"Export\" [r1]\n  - entry \"File name\" value=\"q3.csv\" (focused) [r2]\n  - push button \"Save\" [r3]\n  - label \"Ready\" [r4]\n"
        );
        assert_eq!(s.handles, [":1.1", ":1.4", ":1.5", ":1.6"]);
        assert!(contains(&dialog("Ready", vec![]), ":1.2"), "a layout node is still in the tree");
    }

    #[test]
    fn a_root_is_listed_even_when_it_only_lays_out() {
        let s = snapshot(&node("d", "filler", "", vec![node("b", "push button", "OK", vec![])]));
        assert_eq!(s.text, "- filler \"\" [r1]\n  - push button \"OK\" [r2]\n");
    }

    #[test]
    fn diffs_keep_refs_and_number_new_nodes_after_them() {
        let before = dialog("Ready", vec![]);
        let mut refs = snapshot(&before).handles;
        assert_eq!(diff(&before, &before, &mut refs), None);

        let after = dialog("Saved", vec![node(":1.9", "push button", "Open", vec![])]);
        let text = diff(&before, &after, &mut refs).expect("changed");
        assert_eq!(text, "~ label \"Saved\" [r4], was label \"Ready\"\n+ push button \"Open\" [r5] in r1\n");
        assert_eq!(refs.len(), 5);

        let gone = node(":1.1", "dialog", "Export", vec![]);
        let text = diff(&after, &gone, &mut refs).expect("changed");
        assert!(text.contains("- push button \"Open\" [r5]"), "{text}");
        assert_eq!(refs.len(), 5, "removed nodes keep their refs, which then go stale");
    }

    #[test]
    fn long_diffs_are_cut() {
        let before = node("root", "frame", "App", vec![]);
        let after = node(
            "root",
            "frame",
            "App",
            (0..MAX_DIFF + 7).map(|i| node(&format!("n{i}"), "label", "x", vec![])).collect(),
        );
        let text = diff(&before, &after, &mut Vec::new()).expect("changed");
        assert!(text.ends_with("… 7 more changes: take a new snapshot.\n"), "{text}");
    }
}
