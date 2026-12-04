//! The accessibility tree of a desktop's programs, over AT-SPI2: read into
//! [`Node`]s, and acted on through each node's Action, EditableText,
//! Value or Selection interface (ADR 0161). The virtual desktop's
//! accessibility bus is a socket the daemon reaches from outside its
//! sandbox, as it does the X display's.
//!
//! Every program on the desktop is untrusted: each call has a timeout, a
//! tree read stops at a node budget and a deadline, and handles are parsed
//! as D-Bus names and paths before they're used.

use std::fmt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::str::FromStr;
use std::time::{Duration, Instant};

use atspi::proxy::accessible::AccessibleProxyBlocking;
use atspi::proxy::action::ActionProxyBlocking;
use atspi::proxy::component::ComponentProxyBlocking;
use atspi::proxy::editable_text::EditableTextProxyBlocking;
use atspi::proxy::selection::SelectionProxyBlocking;
use atspi::proxy::text::TextProxyBlocking;
use atspi::proxy::value::ValueProxyBlocking;
use atspi::{CoordType, Interface, InterfaceSet, State, StateSet};
use zbus::blocking::Connection;
use zbus::blocking::proxy::Builder;
use zbus::names::OwnedUniqueName;
use zbus::proxy::CacheProperties;
use zbus::proxy::Defaults;
use zbus::zvariant::OwnedObjectPath;

/// How long one call may take: a program that hangs can't hold the agent.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a whole tree read may take before it returns what it has.
const READ_DEADLINE: Duration = Duration::from_secs(8);
/// The most characters of a value read.
const MAX_VALUE: usize = 500;

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";

/// Action names, most specific first, that each verb runs.
const CLICK: &[&str] = &["click", "press", "activate", "jump", "toggle", "open"];
const SELECT: &[&str] = &["select", "activate", "click", "press"];
const EXPAND: &[&str] = &["expand or contract", "expand", "open", "toggle", "press", "activate", "click"];
const COLLAPSE: &[&str] = &["expand or contract", "collapse", "close", "toggle", "press", "activate", "click"];

#[derive(Debug, thiserror::Error)]
pub enum AtspiError {
    #[error("cannot reach the accessibility bus: {0}")]
    Socket(#[from] std::io::Error),
    #[error("the accessibility bus failed: {0}")]
    Bus(#[from] zbus::Error),
    #[error("{0:?} isn't an accessibility handle")]
    BadHandle(String),
    #[error("this node can't {0}")]
    Unsupported(&'static str),
    #[error("{0:?} isn't a number this node's value can take")]
    NotANumber(String),
    #[error("the program refused to {0}")]
    Refused(&'static str),
}

/// A node as AT-SPI2 names it: the program's bus name and the object's
/// path, written `:1.4/org/a11y/atspi/accessible/12`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Handle {
    bus: OwnedUniqueName,
    path: OwnedObjectPath,
}

impl fmt::Display for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.bus, self.path.as_str())
    }
}

impl FromStr for Handle {
    type Err = AtspiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let bad = || AtspiError::BadHandle(s.to_owned());
        let at = s.find('/').ok_or_else(bad)?;
        let bus = OwnedUniqueName::try_from(&s[..at]).map_err(|_| bad())?;
        let path = OwnedObjectPath::try_from(&s[at..]).map_err(|_| bad())?;
        Ok(Self { bus, path })
    }
}

/// A rectangle in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Bounds {
    pub const fn centre(self) -> (i32, i32) {
        (self.x + self.width / 2, self.y + self.height / 2)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub handle: Handle,
    /// AT-SPI2's role name, such as `push button`.
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    pub bounds: Option<Bounds>,
    /// The states a model acts on, such as `focused` or `checked`.
    pub states: Vec<&'static str>,
    pub children: Vec<Node>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act<'a> {
    Click,
    Focus,
    SetValue(&'a str),
    Select,
    Expand,
    Collapse,
}

/// What acting came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Acted {
    Done,
    /// The node offers no way to do it but a click, at this point on the
    /// screen, which the caller sends as input.
    ClickAt(i32, i32),
}

/// A program on the accessibility bus that has windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// Its name as it publishes it, such as `Firefox`.
    pub name: String,
    pub windows: Vec<String>,
    pub active: bool,
}

/// A connection to a desktop's accessibility bus.
pub struct Accessibility {
    conn: Connection,
}

impl Accessibility {
    pub fn connect(socket: &Path) -> Result<Self, AtspiError> {
        let stream = UnixStream::connect(socket)?;
        let conn = zbus::blocking::connection::Builder::async_io_unix_stream(stream).method_timeout(CALL_TIMEOUT).build()?;
        Ok(Self { conn })
    }

    /// The accessibility bus of the session this process runs in, as the
    /// session bus's `org.a11y.Bus` names it: the person's own, where every
    /// program they run publishes its tree.
    pub fn session() -> Result<Self, AtspiError> {
        let session = zbus::blocking::connection::Builder::session()?.method_timeout(CALL_TIMEOUT).build()?;
        let reply = session.call_method(Some("org.a11y.Bus"), "/org/a11y/bus", Some("org.a11y.Bus"), "GetAddress", &())?;
        let address: String = reply.body().deserialize()?;
        let conn = zbus::blocking::connection::Builder::address(address.as_str())?.method_timeout(CALL_TIMEOUT).build()?;
        Ok(Self { conn })
    }

    /// The programs with windows, each with its windows' titles and
    /// whether one of them is the active window. A program that doesn't
    /// answer is left out.
    pub fn apps(&self) -> Result<Vec<App>, AtspiError> {
        let deadline = Instant::now() + READ_DEADLINE;
        let root: AccessibleProxyBlocking<'static> = self.proxy(&self.registry()?)?;
        let mut apps = Vec::new();
        for app in root.get_children()? {
            if Instant::now() > deadline {
                break;
            }
            let Some(app) = handle_of(&app) else { continue };
            let Ok(proxy) = self.proxy::<AccessibleProxyBlocking<'static>>(&app) else { continue };
            let (Ok(name), Ok(windows)) = (proxy.name(), proxy.get_children()) else { continue };
            let (mut titles, mut active) = (Vec::new(), false);
            for window in windows.iter().filter_map(handle_of) {
                let Ok(window) = self.proxy::<AccessibleProxyBlocking<'static>>(&window) else { continue };
                let Ok(states) = window.get_state() else { continue };
                if states.contains(State::Defunct) {
                    continue;
                }
                active |= states.contains(State::Active);
                titles.extend(window.name().ok().filter(|title| !title.is_empty()));
            }
            if !name.is_empty() && (active || !titles.is_empty()) {
                apps.push(App { name, windows: titles, active });
            }
        }
        Ok(apps)
    }

    /// The program whose window is active, as far as the tree tells.
    pub fn active_app(&self) -> Result<Option<String>, AtspiError> {
        Ok(self.apps()?.into_iter().find(|app| app.active).map(|app| app.name))
    }

    fn proxy<P>(&self, handle: &Handle) -> Result<P, AtspiError>
    where
        P: From<zbus::Proxy<'static>> + Defaults,
    {
        Ok(Builder::<P>::new(&self.conn)
            .destination(handle.bus.clone())?
            .path(handle.path.clone())?
            .cache_properties(CacheProperties::No)
            .build()?)
    }

    fn registry(&self) -> Result<Handle, AtspiError> {
        let bus = self.conn.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &REGISTRY,
        )?;
        let owner: String = bus.body().deserialize()?;
        format!("{owner}{ROOT}").parse()
    }

    /// The active window's tree; or, when no window is active, every
    /// window's, under the desktop.
    pub fn tree(&self, limit: usize) -> Result<Node, AtspiError> {
        let mut read = Read { budget: limit, deadline: Instant::now() + READ_DEADLINE };
        let desktop = self.registry()?;
        let root: AccessibleProxyBlocking<'static> = self.proxy(&desktop)?;
        let mut windows = Vec::new();
        for app in root.get_children()? {
            let Some(app) = handle_of(&app) else { continue };
            // A program that doesn't answer is left out, not the desktop.
            let Ok(children) = self.proxy::<AccessibleProxyBlocking<'static>>(&app).and_then(|a| Ok(a.get_children()?)) else {
                continue;
            };
            windows.extend(children.iter().filter_map(handle_of));
        }
        let mut active = None;
        for window in &windows {
            let proxy: AccessibleProxyBlocking<'static> = self.proxy(window)?;
            if proxy.get_state().is_ok_and(|s| s.contains(State::Active)) {
                active = Some(window.clone());
                break;
            }
        }
        if let Some(window) = active
            && let Some(node) = self.node(&window, true, &mut read)
        {
            return Ok(node);
        }
        let mut children = Vec::new();
        for window in &windows {
            children.extend(self.node(window, true, &mut read));
        }
        Ok(Node {
            handle: desktop,
            role: "desktop frame".to_owned(),
            name: "Desktop".to_owned(),
            value: None,
            bounds: None,
            states: Vec::new(),
            children,
        })
    }

    /// A node and what of it shows, or `None` for one that's gone, hidden
    /// or past the budget.
    fn node(&self, handle: &Handle, top: bool, read: &mut Read) -> Option<Node> {
        if read.budget == 0 || Instant::now() > read.deadline {
            return None;
        }
        read.budget -= 1;
        let proxy: AccessibleProxyBlocking<'static> = self.proxy(handle).ok()?;
        let states = proxy.get_state().ok()?;
        if states.contains(State::Defunct) || !(top || states.contains(State::Showing)) {
            return None;
        }
        let role = proxy.get_role().ok()?.name().to_owned();
        let name = proxy.name().unwrap_or_default();
        let interfaces = proxy.get_interfaces().unwrap_or_default();
        let value = self.value(handle, interfaces, states);
        let bounds = interfaces
            .contains(Interface::Component)
            .then(|| self.proxy::<ComponentProxyBlocking<'static>>(handle).ok()?.get_extents(CoordType::Screen).ok())
            .flatten()
            .map(|(x, y, width, height)| Bounds { x, y, width, height });
        let mut children = Vec::new();
        for child in proxy.get_children().unwrap_or_default() {
            if let Some(child) = handle_of(&child) {
                children.extend(self.node(&child, false, read));
            }
        }
        Some(Node { handle: handle.clone(), role, name, value, bounds, states: state_names(states), children })
    }

    /// A slider's number, or an editable field's text; a label's text is
    /// its name already.
    fn value(&self, handle: &Handle, interfaces: InterfaceSet, states: StateSet) -> Option<String> {
        let text = if interfaces.contains(Interface::Value) {
            let n = self.proxy::<ValueProxyBlocking<'static>>(handle).ok()?.current_value().ok()?;
            format!("{n}")
        } else if interfaces.contains(Interface::Text) && states.contains(State::Editable) {
            self.proxy::<TextProxyBlocking<'static>>(handle).ok()?.get_text(0, -1).ok()?
        } else {
            return None;
        };
        Some(text.chars().take(MAX_VALUE).collect())
    }

    pub fn act(&self, handle: &Handle, act: Act<'_>) -> Result<Acted, AtspiError> {
        let node: AccessibleProxyBlocking<'static> = self.proxy(handle)?;
        let interfaces = node.get_interfaces()?;
        let states = node.get_state()?;
        match act {
            Act::Click => self.run_action(handle, interfaces, CLICK),
            Act::Focus => {
                if !interfaces.contains(Interface::Component) {
                    return Err(AtspiError::Unsupported("take focus"));
                }
                let focused = self.proxy::<ComponentProxyBlocking<'static>>(handle)?.grab_focus()?;
                if focused { Ok(Acted::Done) } else { Err(AtspiError::Refused("take focus")) }
            }
            Act::SetValue(value) => {
                if interfaces.contains(Interface::EditableText) {
                    let set = self.proxy::<EditableTextProxyBlocking<'static>>(handle)?.set_text_contents(value)?;
                    return if set { Ok(Acted::Done) } else { Err(AtspiError::Refused("set its text")) };
                }
                if interfaces.contains(Interface::Value) {
                    let n: f64 = value.trim().parse().map_err(|_| AtspiError::NotANumber(value.to_owned()))?;
                    self.proxy::<ValueProxyBlocking<'static>>(handle)?.set_current_value(n)?;
                    return Ok(Acted::Done);
                }
                Err(AtspiError::Unsupported("take a value"))
            }
            Act::Select => {
                if let Some(parent) = handle_of(&node.parent()?) {
                    let index = node.get_index_in_parent()?;
                    let selection = self.proxy::<AccessibleProxyBlocking<'static>>(&parent)?.get_interfaces()?;
                    if selection.contains(Interface::Selection) && index >= 0 {
                        let selected = self.proxy::<SelectionProxyBlocking<'static>>(&parent)?.select_child(index)?;
                        if selected {
                            return Ok(Acted::Done);
                        }
                    }
                }
                self.run_action(handle, interfaces, SELECT)
            }
            Act::Expand | Act::Collapse if !states.contains(State::Expandable) && !states.contains(State::Expanded) => {
                Err(AtspiError::Unsupported("expand or collapse"))
            }
            Act::Expand if states.contains(State::Expanded) => Ok(Acted::Done),
            Act::Collapse if states.contains(State::Expandable) && !states.contains(State::Expanded) => Ok(Acted::Done),
            Act::Expand => self.run_action(handle, interfaces, EXPAND),
            Act::Collapse => self.run_action(handle, interfaces, COLLAPSE),
        }
    }

    /// Runs the first of `names` the node offers, else its only action,
    /// else asks for a click at its centre.
    fn run_action(&self, handle: &Handle, interfaces: InterfaceSet, names: &[&str]) -> Result<Acted, AtspiError> {
        if interfaces.contains(Interface::Action) {
            let action: ActionProxyBlocking<'static> = self.proxy(handle)?;
            let offered: Vec<String> =
                (0..action.n_actions()?).map(|i| action.get_name(i).unwrap_or_default().to_lowercase()).collect();
            let index = names
                .iter()
                .find_map(|name| offered.iter().position(|o| o == name))
                .or_else(|| (offered.len() == 1).then_some(0));
            if let Some(index) = index.and_then(|i| i32::try_from(i).ok())
                && action.do_action(index)?
            {
                return Ok(Acted::Done);
            }
        }
        if interfaces.contains(Interface::Component) {
            let (x, y, width, height) = self.proxy::<ComponentProxyBlocking<'static>>(handle)?.get_extents(CoordType::Screen)?;
            if width > 0 && height > 0 {
                let (x, y) = Bounds { x, y, width, height }.centre();
                return Ok(Acted::ClickAt(x, y));
            }
        }
        Err(AtspiError::Unsupported("be acted on that way"))
    }
}

struct Read {
    budget: usize,
    deadline: Instant,
}

fn handle_of(object: &atspi::ObjectRefOwned) -> Option<Handle> {
    if object.is_null() {
        return None;
    }
    Some(Handle { bus: object.name()?.to_owned().into(), path: object.path().to_owned().into() })
}

/// The states worth a model's attention, in a fixed order.
fn state_names(states: StateSet) -> Vec<&'static str> {
    let mut names = Vec::new();
    let mut add = |on: bool, name| {
        if on {
            names.push(name);
        }
    };
    add(states.contains(State::Focused), "focused");
    add(states.contains(State::Checked), "checked");
    add(states.contains(State::Indeterminate), "mixed");
    add(states.contains(State::Pressed), "pressed");
    add(states.contains(State::Selected), "selected");
    add(states.contains(State::Expanded), "expanded");
    add(states.contains(State::Expandable) && !states.contains(State::Expanded), "collapsed");
    add(!states.contains(State::Enabled) && !states.contains(State::Sensitive), "disabled");
    add(states.contains(State::Editable), "editable");
    add(states.contains(State::ReadOnly), "read-only");
    add(states.contains(State::Required), "required");
    add(states.contains(State::InvalidEntry), "invalid");
    add(states.contains(State::Modal), "modal");
    add(states.contains(State::Busy), "busy");
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_are_a_bus_name_and_a_path() {
        let handle: Handle = ":1.4/org/a11y/atspi/accessible/12".parse().expect("a handle");
        assert_eq!(handle.to_string(), ":1.4/org/a11y/atspi/accessible/12");
        for bad in ["", ":1.4", "/org/a11y", "org.a11y.Bus/root", ":1.4/a//b", ":1.4/a b"] {
            assert!(bad.parse::<Handle>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn states_a_model_reads() {
        let states: StateSet =
            [State::Enabled, State::Sensitive, State::Focused, State::Expandable, State::Showing].into_iter().collect();
        assert_eq!(state_names(states), ["focused", "collapsed"]);
        assert_eq!(state_names(StateSet::from(State::Showing)), ["disabled"]);
    }
}
