//! The desktop's reduced-motion preference (design 25 §9): on Linux the XDG settings
//! portal's `org.freedesktop.appearance` `reduced-motion`, read at start and followed
//! while the window is open. Elsewhere there is none yet.
//!
//! It is read on a thread of its own, so a portal that is slow or missing never holds up
//! the window. Without a session bus, a portal or the key, there is no preference.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// The preference as last heard.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReducedMotion(Arc<AtomicBool>);

impl ReducedMotion {
    /// Whether the desktop asks for reduced motion.
    pub(crate) fn asked(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Takes what was heard. Returns whether it changed anything.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn hear(&self, reduced: bool) -> bool {
        self.0.swap(reduced, Ordering::SeqCst) != reduced
    }

    /// Follows the desktop's preference, calling `wake` each time it changes.
    #[cfg(target_os = "linux")]
    pub(crate) fn watch(wake: impl Fn() + Send + 'static) -> ReducedMotion {
        let preference = ReducedMotion::default();
        let heard = preference.clone();
        let watching = std::thread::Builder::new()
            .name("desktop-settings".to_owned())
            .spawn(move || {
                let followed = portal::session().and_then(|bus| {
                    portal::follow(&bus, &|reduced| {
                        if heard.hear(reduced) {
                            wake();
                        }
                    })
                });
                // The error itself can carry the other side's words: it is not logged.
                if followed.is_err() {
                    tracing::debug!("the desktop's motion preference is not followed");
                }
            });
        if let Err(e) = watching {
            tracing::warn!("the desktop's motion preference is not read: {e}");
        }
        preference
    }

    /// There is no preference to read here yet.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn watch(_wake: impl Fn() + Send + 'static) -> ReducedMotion {
        ReducedMotion::default()
    }
}

#[cfg(target_os = "linux")]
mod portal {
    use std::time::Duration;

    use zbus::blocking::connection::Builder;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedValue, Value};

    pub(super) const DESTINATION: &str = "org.freedesktop.portal.Desktop";
    pub(super) const PATH: &str = "/org/freedesktop/portal/desktop";
    pub(super) const INTERFACE: &str = "org.freedesktop.portal.Settings";
    pub(super) const NAMESPACE: &str = "org.freedesktop.appearance";
    pub(super) const KEY: &str = "reduced-motion";

    /// How long a call to the portal may take.
    const TIMEOUT: Duration = Duration::from_secs(5);

    /// The session bus, with calls that don't wait for ever.
    pub(super) fn session() -> zbus::Result<Connection> {
        Builder::session()?.method_timeout(TIMEOUT).build()
    }

    /// Whether `value` asks for reduced motion: 1, however many variants it is wrapped
    /// in. Anything else, an unknown number included, is no preference.
    pub(super) fn reduced(value: &Value<'_>) -> bool {
        match value {
            Value::U32(asked) => *asked == 1,
            Value::Value(inner) => reduced(inner),
            _ => false,
        }
    }

    /// Tells the preference as it is, then every change, until the connection ends.
    pub(super) fn follow(bus: &Connection, tell: &dyn Fn(bool)) -> zbus::Result<()> {
        let portal = Proxy::new(bus, DESTINATION, PATH, INTERFACE)?;
        // Listening before reading: no change falls between the two.
        let changes =
            portal.receive_signal_with_args("SettingChanged", &[(0, NAMESPACE), (1, KEY)])?;
        let ask = &(NAMESPACE, KEY);
        // `Read` is the older call, which wraps the value once more.
        let now: zbus::Result<OwnedValue> = portal
            .call("ReadOne", ask)
            .or_else(|_| portal.call("Read", ask));
        match now {
            Ok(value) => tell(reduced(&value)),
            // A change may still come.
            Err(_) => tracing::debug!("the desktop states no motion preference"),
        }
        for message in changes {
            let body = message.body();
            // One that is not shaped like a setting says nothing; the next may.
            let Ok((_, _, value)) = body.deserialize::<(String, String, OwnedValue)>() else {
                continue;
            };
            tell(reduced(&value));
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    use std::time::Duration;

    use zbus::blocking::connection::Builder;
    use zbus::zvariant::{OwnedValue, Value};

    use super::*;

    #[test]
    fn only_one_asks_for_reduced_motion() {
        assert!(portal::reduced(&Value::U32(1)));
        assert!(portal::reduced(&Value::Value(Box::new(Value::U32(1)))));
        for other in [
            Value::U32(0),
            Value::U32(2),
            Value::I32(1),
            Value::Bool(true),
            Value::from("1"),
        ] {
            assert!(!portal::reduced(&other), "{other:?}");
        }
    }

    #[test]
    fn hearing_the_same_again_changes_nothing() {
        let preference = ReducedMotion::default();
        assert!(!preference.hear(false));
        assert!(preference.hear(true) && preference.asked());
        assert!(!preference.hear(true));
    }

    /// A settings portal that says `0`.
    struct Portal;

    #[zbus::interface(name = "org.freedesktop.portal.Settings")]
    impl Portal {
        fn read_one(&self, namespace: &str, key: &str) -> zbus::fdo::Result<OwnedValue> {
            if (namespace, key) != (portal::NAMESPACE, portal::KEY) {
                return Err(zbus::fdo::Error::Failed("no such setting".to_owned()));
            }
            Ok(OwnedValue::from(0_u32))
        }
    }

    /// The code that talks to the portal, over a connection of its own with no bus.
    #[test]
    fn the_preference_is_read_and_then_followed() {
        let (ours, theirs) = UnixStream::pair().expect("a socket pair");
        let (tell, told) = mpsc::channel();
        let serving = std::thread::spawn(move || {
            Builder::async_io_unix_stream(theirs)
                .server(zbus::Guid::generate())?
                .p2p()
                .serve_at(portal::PATH, Portal)?
                .build()
        });
        let bus = Builder::async_io_unix_stream(ours)
            .p2p()
            .build()
            .expect("a connection");
        let server = serving
            .join()
            .expect("no panic")
            .expect("the other end of it");
        std::thread::spawn(move || {
            let _ = portal::follow(&bus, &|reduced| {
                let _ = tell.send(reduced);
            });
        });
        let heard = || told.recv_timeout(Duration::from_secs(10)).expect("heard");
        assert!(!heard(), "as read");

        // One of the wrong shape first: the following goes on.
        let odd = (portal::NAMESPACE, portal::KEY);
        let change = (portal::NAMESPACE, portal::KEY, Value::U32(1));
        server
            .emit_signal(
                None::<&str>,
                portal::PATH,
                portal::INTERFACE,
                "SettingChanged",
                &odd,
            )
            .expect("a signal");
        server
            .emit_signal(
                None::<&str>,
                portal::PATH,
                portal::INTERFACE,
                "SettingChanged",
                &change,
            )
            .expect("a signal");

        assert!(heard(), "as changed");
    }
}
