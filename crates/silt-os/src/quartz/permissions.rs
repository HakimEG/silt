//! The privacy permissions (TCC) driving the desktop needs, and how to say
//! which are missing and where the person grants them.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// Capturing the screen.
    ScreenRecording,
    /// Posting input and reading other apps' accessibility trees.
    Accessibility,
}

impl Permission {
    /// Its pane in System Settings.
    pub const fn pane(self) -> &'static str {
        match self {
            Permission::ScreenRecording => "Screen & System Audio Recording",
            Permission::Accessibility => "Accessibility",
        }
    }

    /// The URL that opens its pane.
    pub const fn url(self) -> &'static str {
        match self {
            Permission::ScreenRecording => "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture",
            Permission::Accessibility => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility",
        }
    }

    const fn needed_for(self) -> &'static str {
        match self {
            Permission::ScreenRecording => "to see the screen",
            Permission::Accessibility => "to click and type, read apps' accessibility trees, and stop when you hold Escape",
        }
    }
}

/// What's granted, as `CGPreflightScreenCaptureAccess` and
/// `AXIsProcessTrusted` say. Accessibility covers posting events and
/// listening to them, so the Escape watch needs no Input Monitoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Granted {
    pub screen_recording: bool,
    pub accessibility: bool,
}

impl Granted {
    pub fn missing(self) -> Option<Missing> {
        let missing: Vec<Permission> =
            [(self.screen_recording, Permission::ScreenRecording), (self.accessibility, Permission::Accessibility)]
                .into_iter()
                .filter(|(granted, _)| !granted)
                .map(|(_, permission)| permission)
                .collect();
        (!missing.is_empty()).then_some(Missing(missing))
    }
}

/// Permissions not granted yet, said as the person reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing(pub Vec<Permission>);

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Silt can't drive this Mac's desktop until it's allowed in System Settings → Privacy & Security: ")?;
        for (at, permission) in self.0.iter().enumerate() {
            if at > 0 {
                f.write_str("; ")?;
            }
            write!(f, "{} ({})", permission.pane(), permission.needed_for())?;
        }
        f.write_str(
            ". Allow the app that started Silt's daemon: Silt, or your terminal if you started `silt` in one. macOS applies \
             Screen & System Audio Recording only once that app is quit and opened again.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_missing_is_said_with_where_to_grant_it() {
        let all = Granted { screen_recording: true, accessibility: true };
        assert_eq!(all.missing(), None);
        let both = Granted { screen_recording: false, accessibility: false }.missing().expect("missing");
        assert_eq!(both.0, [Permission::ScreenRecording, Permission::Accessibility]);
        assert!(
            both.to_string().contains("Privacy & Security: Screen & System Audio Recording (to see the screen); Accessibility")
        );
        let said = Granted { screen_recording: false, ..all }.missing().expect("missing").to_string();
        assert!(!said.contains("Accessibility ("), "only what's missing: {said}");
        assert!(Permission::Accessibility.url().ends_with("Privacy_Accessibility"));
    }
}
