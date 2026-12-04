//! The sandbox a thread's virtual desktop runs in: its X server and what
//! the agent launches on it (ADR 0161). It is never the agent's own
//! sandbox, which gets no display.

use std::path::PathBuf;

use crate::sandbox::{Mounts, SYSTEM};
use crate::{ALWAYS_BLOCKED, Mount, MountKind, Reach, SandboxPlan};

/// Where X servers keep their sockets, inside the desktop's sandbox.
pub const X11_SOCKETS: &str = "/tmp/.X11-unix";

/// Where the desktop's D-Bus buses keep their sockets, inside its sandbox:
/// [`SESSION_BUS`] and [`A11Y_BUS`].
pub const DESKTOP_BUSES: &str = "/run/silt-desktop";
/// The session bus's socket in [`DESKTOP_BUSES`].
pub const SESSION_BUS: &str = "session";
/// The accessibility (AT-SPI2) bus's socket in [`DESKTOP_BUSES`].
pub const A11Y_BUS: &str = "a11y";

/// Where a desktop's things are on this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DesktopPaths {
    /// The person's home, which the desktop never sees.
    pub home: Option<PathBuf>,
    /// The desktop's own home, shown in place of the person's, so what
    /// its programs keep (a browser's profile) stays with the thread.
    pub desktop_home: PathBuf,
    /// The folder shown as [`X11_SOCKETS`]: the X server's socket appears
    /// in it outside the sandbox, where the daemon connects.
    pub sockets: PathBuf,
    /// The folder shown as [`DESKTOP_BUSES`], where the daemon reaches the
    /// accessibility bus as it does the X socket.
    pub buses: PathBuf,
    /// The thread's checkout, read-only, so a launched program can open
    /// what the agent built.
    pub checkout: PathBuf,
    /// Silt's own data, hidden wherever it is.
    pub data_dir: Option<PathBuf>,
    /// The X server and what else the desktop runs that lives outside the
    /// system's folders.
    pub read_only: Vec<PathBuf>,
}

/// The desktop's sandbox: the system read-only; a home and an X socket
/// folder of its own; the checkout read-only; Silt's data and the person's
/// home out of sight; and the network the thread's `reach` allows its
/// agent, which a browser on the desktop follows too.
pub fn desktop_plan(paths: &DesktopPaths, reach: &Reach) -> SandboxPlan {
    let mut mounts = Mounts::default();
    for dir in SYSTEM {
        mounts.at(MountKind::ReadOnly, dir.into());
    }
    for dir in ["/tmp", "/var/tmp", "/run"] {
        mounts.at(MountKind::Tmpfs, dir.into());
    }
    if let Some(home) = &paths.home {
        mounts.add(Mount { kind: MountKind::ReadWrite, path: home.clone(), source: Some(paths.desktop_home.clone()) });
    }
    if let Some(data) = &paths.data_dir {
        mounts.at(MountKind::Hide, data.clone());
    }
    // After the home, which would otherwise cover what lives in it.
    for path in &paths.read_only {
        mounts.at(MountKind::ReadOnly, path.clone());
    }
    mounts.at(MountKind::ReadOnly, paths.checkout.clone());
    mounts.add(Mount { kind: MountKind::ReadWrite, path: X11_SOCKETS.into(), source: Some(paths.sockets.clone()) });
    mounts.add(Mount { kind: MountKind::ReadWrite, path: DESKTOP_BUSES.into(), source: Some(paths.buses.clone()) });
    if reach.gpu {
        mounts.at(MountKind::Device, "/dev/dri".into());
        mounts.at(MountKind::ReadOnly, "/sys".into());
    }
    SandboxPlan {
        mounts: mounts.0,
        network: reach.network,
        blocked: ALWAYS_BLOCKED.iter().map(|range| (*range).to_owned()).collect(),
        allowed: reach.ranges.clone(),
        ports: Vec::new(),
        nested: false,
        cwd: paths.checkout.clone(),
        relays: Vec::new(),
        sockets: Vec::new(),
        gateway_port: None,
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::Network;

    fn paths() -> DesktopPaths {
        DesktopPaths {
            home: Some("/home/ana".into()),
            desktop_home: "/home/ana/.local/share/silt/desktops/t1/home".into(),
            sockets: "/home/ana/.local/share/silt/desktops/t1/x11".into(),
            buses: "/home/ana/.local/share/silt/desktops/t1/bus".into(),
            checkout: "/home/ana/work/api/.silt/checkouts/t1".into(),
            data_dir: Some("/home/ana/.local/share/silt".into()),
            read_only: vec!["/home/ana/.local/bin/Xvfb".into()],
        }
    }

    #[test]
    fn the_desktop_sees_its_own_home_and_socket_but_not_the_person_s_or_silt_s() {
        let plan = desktop_plan(&paths(), &Reach::default());
        let shown = |path: &str| plan.mounts.iter().rev().find(|mount| Path::new(path).starts_with(&mount.path)).cloned();
        let home = shown("/home/ana/.ssh/id_ed25519").expect("the home is mounted");
        assert_eq!((home.kind, home.source), (MountKind::ReadWrite, Some(paths().desktop_home)), "its own home instead");
        let sockets = shown("/tmp/.X11-unix/X0").expect("the sockets are mounted");
        assert_eq!((sockets.kind, sockets.source), (MountKind::ReadWrite, Some(paths().sockets)));
        let buses = shown("/run/silt-desktop/a11y").expect("the buses are mounted");
        assert_eq!((buses.kind, buses.source), (MountKind::ReadWrite, Some(paths().buses)), "after /run's own tmpfs");
        assert_eq!(plan.sees(Path::new("/home/ana/work/api/.silt/checkouts/t1/src/main.rs")), Some(false), "read-only");
        assert_eq!(plan.sees(Path::new("/usr/bin/Xvfb")), Some(false));
        assert_eq!(plan.sees(Path::new("/home/ana/.local/bin/Xvfb")), Some(false));
        let data = plan
            .mounts
            .iter()
            .position(|mount| mount.kind == MountKind::Hide && mount.path == Path::new("/home/ana/.local/share/silt"));
        let socket = plan.mounts.iter().position(|mount| mount.path == Path::new(X11_SOCKETS));
        assert!(data.is_some() && data < socket, "Silt's data is hidden, and the socket folder comes after");
        assert!(plan.sockets.is_empty() && plan.ports.is_empty() && !plan.nested, "no run channel, ports or nesting");
    }

    /// The agent drives the desktop only through Silt's tools (ADR 0093).
    #[test]
    fn the_agent_s_own_sandbox_never_sees_the_desktop_s_socket() {
        let run = crate::RunPaths {
            home: Some("/home/ana".into()),
            checkout: "/home/ana/work/api/.silt/checkouts/t1".into(),
            data_dir: Some("/home/ana/.local/share/silt".into()),
            scratch: "/home/ana/.local/share/silt/runs/t1-1".into(),
            silt: "/usr/bin/silt".into(),
            ..crate::RunPaths::default()
        };
        let plan = crate::plan(&run, &Reach::default());
        assert_eq!(plan.sees(&paths().sockets.join("X0")), None);
        assert_eq!(plan.sees(Path::new("/tmp/.X11-unix/X0")), None, "its /tmp is its own, empty");
        assert_eq!(plan.sees(&paths().buses.join(A11Y_BUS)), None, "nor the accessibility bus");
        assert_eq!(plan.sees(&Path::new(DESKTOP_BUSES).join(A11Y_BUS)), None);
    }

    #[test]
    fn the_desktop_has_the_network_its_thread_allows() {
        let reach = Reach { network: Network::Full, ranges: vec!["10.1.0.0/16".into()], ..Reach::default() };
        let plan = desktop_plan(&paths(), &reach);
        assert_eq!((plan.network, plan.allowed), (Network::Full, vec!["10.1.0.0/16".to_owned()]));
        assert_eq!(desktop_plan(&paths(), &Reach::default()).network, Reach::default().network);
    }
}
