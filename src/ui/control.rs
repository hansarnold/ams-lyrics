use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use tracing::{info, warn};
use zbus::{connection, interface, Connection, Proxy};

pub const CONTROL_BUS_NAME: &str = "io.github.hansarnold.AmsLyrics";
pub const CONTROL_OBJECT_PATH: &str = "/io/github/hansarnold/AmsLyrics";
pub const CONTROL_INTERFACE: &str = "io.github.hansarnold.AmsLyrics";

const CONTROL_CALL_TIMEOUT: Duration = Duration::from_secs(3);

/// Control commands accepted by a running `ams-lyrics` instance over Session D-Bus or `SIGUSR1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlEvent {
    ToggleLock,
    Unlock,
    ToggleVisible,
    ShowAndUnlock,
    Quit,
}

impl ControlEvent {
    /// D-Bus method name on [`CONTROL_INTERFACE`].
    pub fn method_name(self) -> &'static str {
        match self {
            ControlEvent::ToggleLock => "ToggleLock",
            ControlEvent::Unlock => "Unlock",
            ControlEvent::ToggleVisible => "ToggleVisible",
            ControlEvent::ShowAndUnlock => "ShowAndUnlock",
            ControlEvent::Quit => "Quit",
        }
    }
}

struct ControlInterface {
    event_tx: mpsc::UnboundedSender<ControlEvent>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
}

impl ControlInterface {
    fn dispatch(&self, event: ControlEvent) {
        let _ = self.event_tx.send(event);
        (self.repaint_cb)();
    }
}

#[interface(name = "io.github.hansarnold.AmsLyrics")]
impl ControlInterface {
    async fn toggle_lock(&self) {
        self.dispatch(ControlEvent::ToggleLock);
    }

    async fn unlock(&self) {
        self.dispatch(ControlEvent::Unlock);
    }

    async fn toggle_visible(&self) {
        self.dispatch(ControlEvent::ToggleVisible);
    }

    async fn show_and_unlock(&self) {
        self.dispatch(ControlEvent::ShowAndUnlock);
    }

    async fn quit(&self) {
        self.dispatch(ControlEvent::Quit);
    }
}

async fn start_control_bus(
    event_tx: mpsc::UnboundedSender<ControlEvent>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
) -> Result<Connection> {
    let iface = ControlInterface {
        event_tx,
        repaint_cb,
    };

    let conn = connection::Builder::session()
        .context("Failed to connect to session D-Bus (is DBUS_SESSION_BUS_ADDRESS set?)")?
        .name(CONTROL_BUS_NAME)
        .with_context(|| format!("Failed to acquire control bus name '{CONTROL_BUS_NAME}'"))?
        .serve_at(CONTROL_OBJECT_PATH, iface)?
        .build()
        .await
        .context("Failed to start ams-lyrics D-Bus control service")?;

    Ok(conn)
}

/// Spawn the background control service thread that serves [`CONTROL_BUS_NAME`] on Session D-Bus
/// and also listens for `SIGUSR1` (`pkill -USR1 ams-lyrics` compatibility).
pub fn spawn_control_service(
    event_tx: mpsc::UnboundedSender<ControlEvent>,
    repaint_cb: Arc<dyn Fn() + Send + Sync>,
) {
    std::thread::Builder::new()
        .name("ams-lyrics-control".to_string())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("Failed to create tokio runtime for control service");
            rt.block_on(async move {
                let conn = match start_control_bus(event_tx.clone(), Arc::clone(&repaint_cb)).await
                {
                    Ok(c) => {
                        info!(
                            "Control service listening on session D-Bus as '{}' ({})",
                            CONTROL_BUS_NAME, CONTROL_OBJECT_PATH
                        );
                        Some(c)
                    }
                    Err(err) => {
                        warn!(
                            "Failed to register D-Bus control service '{}': {err}",
                            CONTROL_BUS_NAME
                        );
                        None
                    }
                };

                match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::user_defined1())
                {
                    Ok(mut sig) => {
                        while sig.recv().await.is_some() {
                            let _ = event_tx.send(ControlEvent::ToggleLock);
                            repaint_cb();
                        }
                    }
                    Err(err) => {
                        warn!("Failed to register SIGUSR1 listener: {err}");
                    }
                }

                // Keep the D-Bus connection alive even if the signal stream terminates.
                if let Some(_conn) = conn {
                    std::future::pending::<()>().await;
                }
            });
        })
        .expect("Failed to spawn ams-lyrics control thread");
}

/// Send a control command to an already-running `ams-lyrics` instance over Session D-Bus.
///
/// Returns `Ok(true)` if an existing instance handled the command, or `Ok(false)` if no instance
/// currently owns [`CONTROL_BUS_NAME`].
pub fn send_control_command(cmd: ControlEvent) -> Result<bool> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("Failed to create tokio runtime for D-Bus control client")?;
    rt.block_on(async move {
        tokio::time::timeout(CONTROL_CALL_TIMEOUT, send_control_command_async(cmd))
            .await
            .with_context(|| {
                format!(
                    "Timed out calling {}.{} on session D-Bus",
                    CONTROL_INTERFACE,
                    cmd.method_name()
                )
            })?
    })
}

pub async fn send_control_command_async(cmd: ControlEvent) -> Result<bool> {
    let conn = Connection::session()
        .await
        .context("Failed to connect to session D-Bus")?;
    send_control_command_on_connection(&conn, cmd).await
}

async fn send_control_command_on_connection(conn: &Connection, cmd: ControlEvent) -> Result<bool> {
    let dbus_proxy = Proxy::new(
        conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await?;

    let has_owner: bool = dbus_proxy
        .call("NameHasOwner", &(CONTROL_BUS_NAME,))
        .await
        .context("Failed to query session D-Bus NameHasOwner")?;

    if !has_owner {
        return Ok(false);
    }

    let proxy = Proxy::new(
        conn,
        CONTROL_BUS_NAME,
        CONTROL_OBJECT_PATH,
        CONTROL_INTERFACE,
    )
    .await?;

    match proxy.call::<_, _, ()>(cmd.method_name(), &()).await {
        Ok(()) => Ok(true),
        Err(zbus::Error::MethodError(name, _, _))
            if name.as_str() == "org.freedesktop.DBus.Error.ServiceUnknown"
                || name.as_str() == "org.freedesktop.DBus.Error.NameHasNoOwner" =>
        {
            Ok(false)
        }
        Err(err) => Err(err).with_context(|| {
            format!(
                "Failed to invoke {}.{} on session D-Bus",
                CONTROL_INTERFACE,
                cmd.method_name()
            )
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use zbus::names::{BusName, InterfaceName};
    use zbus::object_server::Interface;
    use zbus::zvariant::ObjectPath;

    use super::*;

    #[test]
    fn test_dbus_names_and_paths_are_valid() {
        assert!(BusName::try_from(CONTROL_BUS_NAME).is_ok());
        assert!(ObjectPath::try_from(CONTROL_OBJECT_PATH).is_ok());
        assert!(InterfaceName::try_from(CONTROL_INTERFACE).is_ok());
    }

    #[test]
    fn test_control_event_method_names() {
        assert_eq!(ControlEvent::ToggleLock.method_name(), "ToggleLock");
        assert_eq!(ControlEvent::Unlock.method_name(), "Unlock");
        assert_eq!(ControlEvent::ToggleVisible.method_name(), "ToggleVisible");
        assert_eq!(ControlEvent::ShowAndUnlock.method_name(), "ShowAndUnlock");
        assert_eq!(ControlEvent::Quit.method_name(), "Quit");
    }

    #[tokio::test]
    async fn test_control_interface_dispatches_all_events_and_wakes_repaint() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let repaint_calls = Arc::new(AtomicUsize::new(0));
        let repaint_counter = Arc::clone(&repaint_calls);
        let repaint_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            repaint_counter.fetch_add(1, Ordering::SeqCst);
        });

        let iface = ControlInterface {
            event_tx: tx,
            repaint_cb,
        };

        iface.toggle_lock().await;
        iface.unlock().await;
        iface.toggle_visible().await;
        iface.show_and_unlock().await;
        iface.quit().await;

        assert_eq!(rx.try_recv().ok(), Some(ControlEvent::ToggleLock));
        assert_eq!(rx.try_recv().ok(), Some(ControlEvent::Unlock));
        assert_eq!(rx.try_recv().ok(), Some(ControlEvent::ToggleVisible));
        assert_eq!(rx.try_recv().ok(), Some(ControlEvent::ShowAndUnlock));
        assert_eq!(rx.try_recv().ok(), Some(ControlEvent::Quit));
        assert!(rx.try_recv().is_err());
        assert_eq!(repaint_calls.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn test_control_interface_introspection_exposes_expected_methods() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let iface = ControlInterface {
            event_tx: tx,
            repaint_cb: Arc::new(|| {}),
        };

        let mut xml = String::new();
        iface.introspect_to_writer(&mut xml, 0);

        assert!(xml.contains("io.github.hansarnold.AmsLyrics"), "xml: {xml}");
        assert!(xml.contains("name=\"ToggleLock\""), "xml: {xml}");
        assert!(xml.contains("name=\"Unlock\""), "xml: {xml}");
        assert!(xml.contains("name=\"ToggleVisible\""), "xml: {xml}");
        assert!(xml.contains("name=\"ShowAndUnlock\""), "xml: {xml}");
        assert!(xml.contains("name=\"Quit\""), "xml: {xml}");
    }
}
