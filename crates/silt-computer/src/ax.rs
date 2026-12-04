//! Accessibility snapshots as the model reads them: one line a node, each
//! with a ref it can act on.

use std::fmt::Write as _;

use crate::computer::AxNode;

/// The most nodes a snapshot lists, so one deep tree can't flood the
/// model's context.
pub const MAX_NODES: usize = 2000;

/// A rendered snapshot and the backend handle behind each ref: `r1` is
/// `handles[0]`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshot {
    pub text: String,
    pub handles: Vec<String>,
}

pub fn snapshot(root: &AxNode) -> Snapshot {
    let mut out = Snapshot::default();
    walk(root, 0, &mut out);
    if count(root) > MAX_NODES {
        out.text.push_str("… more nodes not listed: snapshot a smaller part.\n");
    }
    out
}

fn count(node: &AxNode) -> usize {
    1 + node.children.iter().map(count).sum::<usize>()
}

fn walk(node: &AxNode, depth: usize, out: &mut Snapshot) {
    if out.handles.len() >= MAX_NODES {
        return;
    }
    out.handles.push(node.handle.clone());
    let r = out.handles.len();
    let indent = "  ".repeat(depth);
    let _ = write!(out.text, "{indent}- {} {:?} [r{r}]", node.role, node.name);
    if let Some(value) = &node.value {
        let _ = write!(out.text, " value={value:?}");
    }
    if !node.states.is_empty() {
        let _ = write!(out.text, " ({})", node.states.join(", "));
    }
    out.text.push('\n');
    for child in &node.children {
        walk(child, depth + 1, out);
    }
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

    #[test]
    fn renders_with_refs() {
        let mut field = node(":1.4", "entry", "File name", vec![]);
        field.value = Some("q3.csv".to_owned());
        field.states = vec!["focused".to_owned()];
        let root = node(":1.1", "dialog", "Export", vec![field, node(":1.5", "push button", "Save", vec![])]);
        let s = snapshot(&root);
        assert_eq!(
            s.text,
            "- dialog \"Export\" [r1]\n  - entry \"File name\" [r2] value=\"q3.csv\" (focused)\n  - push button \"Save\" [r3]\n"
        );
        assert_eq!(s.handles, [":1.1", ":1.4", ":1.5"]);
    }
}
