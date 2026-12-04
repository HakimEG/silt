//! Whether the person's screen is locked. While it is, the compositor shows
//! the lock screen, so input would go to the unlock prompt: nothing is
//! sent, and nothing is captured. GNOME and KDE set logind's `LockedHint`
//! on the session and answer the screensaver interfaces; any of them saying
//! locked is enough.

use std::time::Duration;

use zbus::blocking::Connection;
use zbus::zvariant::OwnedObjectPath;

const CALL_TIMEOUT: Duration = Duration::from_secs(1);

/// Asks the session bus's screensavers and logind.
pub struct LockWatch {
    session: Option<Connection>,
    system: Option<Connection>,
}

impl LockWatch {
    pub fn new() -> Self {
        let timed = |builder: zbus::Result<zbus::blocking::connection::Builder<'static>>| {
            builder.and_then(|builder| builder.method_timeout(CALL_TIMEOUT).build()).ok()
        };
        Self {
            session: timed(zbus::blocking::connection::Builder::session()),
            system: timed(zbus::blocking::connection::Builder::system()),
        }
    }

    /// Locked, unlocked, or none when nothing answered.
    pub fn locked(&self) -> Option<bool> {
        let mut answers = Vec::new();
        if let Some(session) = &self.session {
            for (name, path, interface) in [
                ("org.gnome.ScreenSaver", "/org/gnome/ScreenSaver", "org.gnome.ScreenSaver"),
                ("org.freedesktop.ScreenSaver", "/org/freedesktop/ScreenSaver", "org.freedesktop.ScreenSaver"),
            ] {
                let active = session.call_method(Some(name), path, Some(interface), "GetActive", &());
                answers.extend(active.ok().and_then(|reply| reply.body().deserialize::<bool>().ok()));
            }
        }
        if let Some(system) = &self.system {
            answers.extend(logind_locked(system));
        }
        if answers.is_empty() { None } else { Some(answers.contains(&true)) }
    }
}

impl Default for LockWatch {
    fn default() -> Self {
        Self::new()
    }
}

/// The `LockedHint` of this user's graphical session.
fn logind_locked(system: &Connection) -> Option<bool> {
    const LOGIN: &str = "org.freedesktop.login1";
    let property = |path: &str, interface: &str, name: &str| {
        system
            .call_method(Some(LOGIN), path, Some("org.freedesktop.DBus.Properties"), "Get", &(interface, name))
            .ok()
            .and_then(|reply| reply.body().deserialize::<zbus::zvariant::OwnedValue>().ok())
    };
    let session: OwnedObjectPath = match std::env::var("XDG_SESSION_ID") {
        Ok(id) if !id.is_empty() => {
            let reply = system.call_method(
                Some(LOGIN),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "GetSession",
                &id,
            );
            reply.ok()?.body().deserialize().ok()?
        }
        _ => {
            let display = property("/org/freedesktop/login1/user/self", "org.freedesktop.login1.User", "Display")?;
            let (_, path): (String, OwnedObjectPath) = display.try_into().ok()?;
            path
        }
    };
    let hint = property(session.as_str(), "org.freedesktop.login1.Session", "LockedHint")?;
    bool::try_from(hint).ok()
}
