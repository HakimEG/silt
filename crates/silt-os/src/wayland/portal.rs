//! The portal session that shares windows and allows input: one
//! org.freedesktop.portal.RemoteDesktop session with ScreenCast sources,
//! whose dialog the person answers. With a restore token from an earlier
//! session the portal may skip the dialog (persist mode 2, "until
//! revoked"); the token is single-use, and each start hands back the next.

use std::os::fd::OwnedFd;

use ashpd::desktop::remote_desktop::{ConnectToEISOptions, DeviceType, RemoteDesktop, SelectDevicesOptions};
use ashpd::desktop::screencast::{CursorMode, OpenPipeWireRemoteOptions, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, Session};
use futures_util::StreamExt as _;

#[derive(Debug, thiserror::Error)]
pub enum PortalError {
    #[error("this desktop has no screen-sharing portal (xdg-desktop-portal): {0}")]
    Unavailable(String),
    #[error(
        "this desktop's portal can't share single windows with remote control (RemoteDesktop {0}); GNOME 46 and \
         KDE Plasma 6 can"
    )]
    Unsupported(String),
    #[error("the person didn't share any window or allow input in the portal's dialog")]
    Declined,
    #[error("the portal refused: {0}")]
    Refused(String),
}

/// One window the person shared, as the portal describes its stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedWindow {
    /// The PipeWire node its frames come from.
    pub node: u32,
    /// Matches the EIS region its pointer moves in, where the portal says.
    pub mapping_id: Option<String>,
}

/// A started session: what was shared, and the connections for frames
/// and input. Dropping it closes the session.
pub struct Shared {
    session: Session<RemoteDesktop>,
    pub windows: Vec<SharedWindow>,
    /// For the next start, to skip the dialog.
    pub restore_token: Option<String>,
    pub pipewire: Option<OwnedFd>,
    pub eis: Option<OwnedFd>,
}

/// Asks the person, through the portal's dialog, to share windows and
/// allow input, or restores what `restore_token` names without asking.
/// Must run in a Tokio runtime, which keeps the session's D-Bus connection.
pub async fn share(restore_token: Option<&str>) -> Result<Shared, PortalError> {
    let unavailable = |error: ashpd::Error| PortalError::Unavailable(error.to_string());
    let refused = |error: ashpd::Error| match error {
        ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled) => PortalError::Declined,
        error => PortalError::Refused(error.to_string()),
    };
    let remote_desktop = RemoteDesktop::new().await.map_err(unavailable)?;
    let screencast = Screencast::new().await.map_err(unavailable)?;
    // ConnectToEIS and restore tokens came in version 2.
    if remote_desktop.version() < 2 {
        return Err(PortalError::Unsupported(format!("version {}", remote_desktop.version())));
    }
    let sources = screencast.available_source_types().await.map_err(unavailable)?;
    if !sources.contains(SourceType::WINDOW) {
        return Err(PortalError::Unsupported("with no window sources".into()));
    }
    let cursor = match screencast.available_cursor_modes().await {
        Ok(modes) if modes.contains(CursorMode::EMBEDDED) => CursorMode::EMBEDDED,
        _ => CursorMode::HIDDEN,
    };
    let session = remote_desktop.create_session(Default::default()).await.map_err(refused)?;
    let devices = SelectDevicesOptions::default()
        .set_devices(DeviceType::KEYBOARD | DeviceType::POINTER)
        .set_persist_mode(PersistMode::ExplicitlyRevoked)
        .set_restore_token(restore_token);
    remote_desktop.select_devices(&session, devices).await.map_err(refused)?;
    // Persistence for a remote desktop session is set on SelectDevices
    // only, as the portal's documentation requires.
    let sources = SelectSourcesOptions::default().set_sources(SourceType::WINDOW).set_multiple(true).set_cursor_mode(cursor);
    screencast.select_sources(&session, sources).await.map_err(refused)?;
    let started = remote_desktop.start(&session, None, Default::default()).await.map_err(refused)?;
    let started = started.response().map_err(refused)?;
    let windows: Vec<SharedWindow> = started
        .streams()
        .iter()
        .filter(|stream| stream.source_type().is_none_or(|kind| kind == SourceType::WINDOW))
        .map(|stream| SharedWindow { node: stream.pipe_wire_node_id(), mapping_id: stream.mapping_id().map(str::to_owned) })
        .collect();
    let allowed = started.devices();
    if windows.is_empty() || !allowed.contains(DeviceType::POINTER) || !allowed.contains(DeviceType::KEYBOARD) {
        let _ = session.close().await;
        return Err(PortalError::Declined);
    }
    let eis = remote_desktop.connect_to_eis(&session, ConnectToEISOptions::default()).await.map_err(refused)?;
    let pipewire = screencast.open_pipe_wire_remote(&session, OpenPipeWireRemoteOptions::default()).await.map_err(refused)?;
    Ok(Shared {
        session,
        windows,
        restore_token: started.restore_token().map(str::to_owned),
        pipewire: Some(pipewire),
        eis: Some(eis),
    })
}

impl Shared {
    /// Resolves once the session ends: the person stopped sharing from the
    /// compositor's own indicator, or the compositor ended it.
    pub async fn closed(&self) {
        match self.session.receive_closed().await {
            Ok(mut closed) => {
                closed.next().await;
            }
            Err(_) => std::future::pending().await,
        }
    }

    pub async fn close(&self) {
        let _ = self.session.close().await;
    }
}
