//! Apps' accessibility trees through AXUIElement, one app at a time: the
//! person's desktop shows an agent only the apps they allowed, and an
//! app's tree is reached from its process alone. Calls are made from one
//! thread at a time, behind the driver's lock.

use std::ptr::NonNull;

use objc2_application_services::{AXCopyMultipleAttributeOptions, AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{
    CFArray, CFBoolean, CFNumber, CFRetained, CFString, CFType, CGPoint, CGSize, kCFBooleanFalse, kCFBooleanTrue,
};
use silt_computer::OsRect;

use super::QuartzError;
use super::tree::{self, Flags, Handle};

/// How long one app may take to answer, so a hung app can't stall a call.
const TIMEOUT_SECONDS: f32 = 2.0;

/// A node, as [`tree`] reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub handle: Handle,
    pub role: String,
    pub name: String,
    pub value: Option<String>,
    /// In global points.
    pub bounds: Option<OsRect>,
    pub states: Vec<String>,
    pub children: Vec<Node>,
}

/// What [`act`] does to an element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act<'a> {
    Press,
    Focus,
    SetValue(&'a str),
    Select,
    Expand,
    Collapse,
}

const ATTRIBUTES: [&str; 12] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXPosition",
    "AXSize",
    "AXFocused",
    "AXEnabled",
    "AXSelected",
    "AXExpanded",
    "AXChildren",
];

fn check(error: AXError) -> Result<(), QuartzError> {
    if error == AXError::Success { Ok(()) } else { Err(QuartzError::Ax(error.0)) }
}

fn attribute(element: &AXUIElement, name: &'static str) -> Result<CFRetained<CFType>, QuartzError> {
    let mut value: *const CFType = std::ptr::null();
    // SAFETY: `value` is a valid out pointer; a value given back is +1.
    check(unsafe { element.copy_attribute_value(&CFString::from_static_str(name), NonNull::from(&mut value)) })?;
    let value = NonNull::new(value.cast_mut()).ok_or(QuartzError::Nothing("attribute"))?;
    // SAFETY: copied, so owned.
    Ok(unsafe { CFRetained::from_raw(value) })
}

fn app_element(pid: i32) -> CFRetained<AXUIElement> {
    // SAFETY: any pid makes an element; a gone one fails on use.
    let app = unsafe { AXUIElement::new_application(pid) };
    // SAFETY: sets this element's own timeout.
    let _ = unsafe { app.set_messaging_timeout(TIMEOUT_SECONDS) };
    app
}

/// The process of the app the keyboard's input goes to.
pub fn focused_app() -> Result<Option<i32>, QuartzError> {
    // SAFETY: the system-wide element needs nothing.
    let system = unsafe { AXUIElement::new_system_wide() };
    let focused = match attribute(&system, "AXFocusedApplication") {
        Ok(focused) => focused,
        Err(QuartzError::Ax(_) | QuartzError::Nothing(_)) => return Ok(None),
        Err(error) => return Err(error),
    };
    let Ok(focused) = focused.downcast::<AXUIElement>() else { return Ok(None) };
    let mut pid = 0;
    // SAFETY: `pid` is a valid out pointer.
    check(unsafe { focused.pid(NonNull::from(&mut pid)) })?;
    Ok(Some(pid))
}

/// The tree of the app `pid`, at most `most` nodes deep-first.
pub fn tree(pid: i32, most: usize) -> Result<Node, QuartzError> {
    let app = app_element(pid);
    let names: Vec<CFRetained<CFString>> = ATTRIBUTES.iter().map(|name| CFString::from_static_str(name)).collect();
    let names = CFArray::from_retained_objects(&names);
    let mut left = most;
    read(&app, Handle { pid, path: Vec::new() }, &names, &mut left)
}

fn read(element: &AXUIElement, handle: Handle, names: &CFArray<CFString>, left: &mut usize) -> Result<Node, QuartzError> {
    *left = left.saturating_sub(1);
    let mut values: *const CFArray = std::ptr::null();
    // SAFETY: the names are attribute names; `values` is a valid out pointer.
    check(unsafe {
        element.copy_multiple_attribute_values(
            names.as_opaque(),
            AXCopyMultipleAttributeOptions::empty(),
            NonNull::from(&mut values),
        )
    })?;
    let values = NonNull::new(values.cast_mut()).ok_or(QuartzError::Nothing("attributes"))?;
    // SAFETY: copied, so owned; an array with a value, or an error, per name.
    let values: CFRetained<CFArray<CFType>> = unsafe { CFRetained::cast_unchecked(CFRetained::from_raw(values)) };
    let value = |at: usize| values.get(at);
    let text = |at: usize| value(at).and_then(|value| value.downcast::<CFString>().ok()).map(|text| text.to_string());
    let flag = |at: usize| value(at).and_then(|value| value.downcast::<CFBoolean>().ok()).map(|flag| flag.as_bool());
    let number = |at: usize| value(at).and_then(|value| value.downcast::<CFNumber>().ok());
    let ax_role = text(0).unwrap_or_default();
    let role = tree::role(&ax_role, text(1).as_deref());
    let shown_value = text(4).or_else(|| number(4).and_then(|n| n.as_f64()).map(|n| n.to_string()));
    let (name, value_text) = match (text(2).filter(|t| !t.is_empty()).or_else(|| text(3).filter(|t| !t.is_empty())), shown_value)
    {
        (Some(name), value) => (name, value),
        // Static text holds its words as its value.
        (None, value) if ax_role == "AXStaticText" => (value.unwrap_or_default(), None),
        (None, value) => (String::new(), value),
    };
    let checked =
        matches!(ax_role.as_str(), "AXCheckBox" | "AXRadioButton").then(|| number(4).and_then(|n| n.as_i64())).flatten();
    let flags =
        Flags { focused: flag(7) == Some(true), enabled: flag(8), selected: flag(9) == Some(true), expanded: flag(10), checked };
    let bounds = match (point(value(5)), size(value(6))) {
        (Some(at), Some(extent)) => Some(OsRect { x: at.x, y: at.y, width: extent.width, height: extent.height }),
        _ => None,
    };
    let mut children = Vec::new();
    if let Some(kids) = value(11).and_then(|kids| kids.downcast::<CFArray>().ok()) {
        // SAFETY: AXChildren is an array of elements.
        let kids: CFRetained<CFArray<AXUIElement>> = unsafe { CFRetained::cast_unchecked(kids) };
        for (at, kid) in kids.iter().enumerate() {
            if *left == 0 {
                break;
            }
            if let Ok(node) = read(&kid, handle.child(at), names, left) {
                children.push(node);
            }
        }
    }
    let value = if checked.is_some() { None } else { value_text };
    Ok(Node { handle, role, name, value, bounds, states: tree::states(flags), children })
}

fn point(value: Option<CFRetained<CFType>>) -> Option<CGPoint> {
    let value = value?.downcast::<AXValue>().ok()?;
    let mut point = CGPoint::default();
    // SAFETY: `point` is a CGPoint, as the type asked for.
    unsafe { value.value(AXValueType::CGPoint, NonNull::from(&mut point).cast()) }.then_some(point)
}

fn size(value: Option<CFRetained<CFType>>) -> Option<CGSize> {
    let value = value?.downcast::<AXValue>().ok()?;
    let mut size = CGSize::default();
    // SAFETY: `size` is a CGSize, as the type asked for.
    unsafe { value.value(AXValueType::CGSize, NonNull::from(&mut size).cast()) }.then_some(size)
}

/// The element `handle` names, found again from its app.
fn find(handle: &Handle) -> Result<CFRetained<AXUIElement>, QuartzError> {
    let mut element = app_element(handle.pid);
    for at in &handle.path {
        let kids = attribute(&element, "AXChildren")?.downcast::<CFArray>().map_err(|_| QuartzError::Gone(handle.to_string()))?;
        // SAFETY: AXChildren is an array of elements.
        let kids: CFRetained<CFArray<AXUIElement>> = unsafe { CFRetained::cast_unchecked(kids) };
        element = kids.get(*at).ok_or_else(|| QuartzError::Gone(handle.to_string()))?;
    }
    Ok(element)
}

fn set(element: &AXUIElement, name: &'static str, value: &CFType) -> Result<(), QuartzError> {
    // SAFETY: a value of the attribute's type.
    check(unsafe { element.set_attribute_value(&CFString::from_static_str(name), value) })
}

fn perform(element: &AXUIElement, action: &'static str) -> Result<(), QuartzError> {
    // SAFETY: an action name.
    check(unsafe { element.perform_action(&CFString::from_static_str(action)) })
}

/// Acts on the element `handle` names.
pub fn act(handle: &Handle, act: Act<'_>) -> Result<(), QuartzError> {
    let element = find(handle)?;
    // SAFETY: the framework's own constants.
    let (yes, no) = unsafe { (kCFBooleanTrue, kCFBooleanFalse) };
    let (yes, no) = (yes.ok_or(QuartzError::Nothing("true"))?, no.ok_or(QuartzError::Nothing("false"))?);
    match act {
        Act::Press => perform(&element, "AXPress"),
        Act::Focus => set(&element, "AXFocused", yes),
        Act::SetValue(text) => set(&element, "AXValue", &CFString::from_str(text)),
        Act::Select => set(&element, "AXSelected", yes).or_else(|_| perform(&element, "AXPress")),
        Act::Expand => set(&element, "AXExpanded", yes).or_else(|_| perform(&element, "AXShowMenu")),
        Act::Collapse => set(&element, "AXExpanded", no).or_else(|_| perform(&element, "AXCancel")),
    }
}
