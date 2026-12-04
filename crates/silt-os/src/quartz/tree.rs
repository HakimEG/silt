//! The accessibility tree of a Mac app as Silt reads it: AXUIElement's
//! roles in the words AT-SPI2 uses, so one snapshot format reads alike on
//! every desktop, and handles that find an element again.

use std::fmt;
use std::str::FromStr;

/// An element, as the process that owns it and the child indices leading
/// to it from that app's root. AXUIElementRefs can't be written down, so
/// the path is walked again to act on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handle {
    pub pid: i32,
    pub path: Vec<usize>,
}

impl Handle {
    pub fn child(&self, index: usize) -> Self {
        let mut path = self.path.clone();
        path.push(index);
        Self { pid: self.pid, path }
    }
}

impl fmt::Display for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/", self.pid)?;
        for (at, index) in self.path.iter().enumerate() {
            if at > 0 {
                f.write_str(".")?;
            }
            write!(f, "{index}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} isn't an accessibility ref of this desktop")]
pub struct BadHandle(pub String);

impl FromStr for Handle {
    type Err = BadHandle;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || BadHandle(s.to_owned());
        let (pid, path) = s.split_once('/').ok_or_else(bad)?;
        let pid = pid.parse().ok().filter(|pid| *pid > 0).ok_or_else(bad)?;
        let path = if path.is_empty() {
            Vec::new()
        } else {
            path.split('.').map(str::parse).collect::<Result<_, _>>().map_err(|_| bad())?
        };
        Ok(Self { pid, path })
    }
}

/// AXUIElement's role, such as `AXButton`, in AT-SPI2's words, such as
/// `push button`. Containers that only lay out their children become
/// `panel`, which snapshots leave out when unnamed. A role with no
/// counterpart is its own name in words: `AXDateField` is `date field`.
pub fn role(ax_role: &str, subrole: Option<&str>) -> String {
    let named = match (ax_role, subrole) {
        (_, Some("AXSecureTextField")) => "password text",
        (_, Some("AXSearchField")) => "entry",
        ("AXButton", Some("AXCloseButton" | "AXMinimizeButton" | "AXZoomButton" | "AXFullScreenButton")) => "push button",
        ("AXApplication", _) => "application",
        ("AXWindow" | "AXSheet" | "AXDrawer", _) => "frame",
        ("AXDialog", _) => "dialog",
        ("AXButton", _) => "push button",
        ("AXCheckBox", Some("AXToggle" | "AXSwitch")) => "toggle button",
        ("AXCheckBox", _) => "check box",
        ("AXRadioButton", _) => "radio button",
        ("AXPopUpButton" | "AXComboBox", _) => "combo box",
        ("AXMenuButton", _) => "push button",
        ("AXTextField", _) => "entry",
        ("AXTextArea", _) => "text",
        ("AXStaticText", _) => "label",
        ("AXLink", _) => "link",
        ("AXImage", _) => "image",
        ("AXMenuBar", _) => "menu bar",
        ("AXMenuBarItem" | "AXMenu", _) => "menu",
        ("AXMenuItem", _) => "menu item",
        ("AXToolbar", _) => "tool bar",
        ("AXTabGroup", _) => "page tab list",
        ("AXTable" | "AXGrid", _) => "table",
        ("AXOutline", _) => "tree table",
        ("AXRow", _) => "table row",
        ("AXCell", _) => "table cell",
        ("AXColumn", _) => "table column header",
        ("AXList", _) => "list",
        ("AXSlider", _) => "slider",
        ("AXIncrementor" | "AXStepper", _) => "spin button",
        ("AXProgressIndicator" | "AXBusyIndicator", _) => "progress bar",
        ("AXScrollBar", _) => "scroll bar",
        ("AXHeading", _) => "heading",
        ("AXWebArea", _) => "document web",
        ("AXDisclosureTriangle", _) => "toggle button",
        (
            "AXGroup" | "AXSplitGroup" | "AXScrollArea" | "AXLayoutArea" | "AXLayoutItem" | "AXMatte" | "AXGrowArea"
            | "AXSplitter" | "AXRadioGroup",
            _,
        ) => "panel",
        ("AXUnknown" | "", _) => "unknown",
        (other, _) => return words(other.strip_prefix("AX").unwrap_or(other)),
    };
    named.to_owned()
}

/// `DateField` as `date field`.
fn words(camel: &str) -> String {
    let mut out = String::with_capacity(camel.len() + 4);
    for (at, c) in camel.chars().enumerate() {
        if c.is_uppercase() && at > 0 {
            out.push(' ');
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// What an element's attributes say of its state, in AT-SPI2's words.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Flags {
    pub focused: bool,
    pub enabled: Option<bool>,
    pub selected: bool,
    pub expanded: Option<bool>,
    /// A check box's or radio button's `AXValue`: 1 checked, 2 mixed.
    pub checked: Option<i64>,
}

pub fn states(flags: Flags) -> Vec<String> {
    let mut states = Vec::new();
    let mut add = |state: &str| states.push(state.to_owned());
    if flags.focused {
        add("focused");
    }
    if flags.enabled == Some(false) {
        add("disabled");
    }
    if flags.selected {
        add("selected");
    }
    match flags.expanded {
        Some(true) => add("expanded"),
        Some(false) => add("collapsed"),
        None => {}
    }
    match flags.checked {
        Some(1) => add("checked"),
        Some(2) => add("indeterminate"),
        _ => {}
    }
    states
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_round_trip_and_reject_what_is_not_one() {
        let handle = Handle { pid: 812, path: vec![0, 3, 12] };
        assert_eq!(handle.to_string(), "812/0.3.12");
        assert_eq!("812/0.3.12".parse(), Ok(handle.clone()));
        assert_eq!(handle.child(4).to_string(), "812/0.3.12.4");
        let root = Handle { pid: 9, path: vec![] };
        assert_eq!(root.to_string(), "9/");
        assert_eq!("9/".parse(), Ok(root));
        for bad in ["", "812", "0/1", "-4/1", "x/1", "812/1..2", "812/a", ":1.40/org/a11y"] {
            assert!(bad.parse::<Handle>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn roles_read_as_at_spi_s() {
        assert_eq!(role("AXButton", None), "push button");
        assert_eq!(role("AXTextField", Some("AXSecureTextField")), "password text");
        assert_eq!(role("AXCheckBox", Some("AXSwitch")), "toggle button");
        assert_eq!(role("AXGroup", None), "panel", "left out of snapshots when unnamed");
        assert_eq!(role("AXDateField", None), "date field");
        assert_eq!(role("AXValueIndicator", None), "value indicator");
        assert_eq!(role("", None), "unknown");
    }

    #[test]
    fn states_say_what_the_flags_do() {
        let flags = Flags { focused: true, enabled: Some(false), checked: Some(1), expanded: Some(false), selected: false };
        assert_eq!(states(flags), ["focused", "disabled", "collapsed", "checked"]);
        assert!(states(Flags { enabled: Some(true), ..Flags::default() }).is_empty());
    }
}
