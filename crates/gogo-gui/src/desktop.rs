//! The desktop's portals: its folder chooser ([`FolderChooser`]) and its preferences
//! (design 25 §9). The preferences: on Linux the XDG settings portal's
//! `org.freedesktop.appearance` `reduced-motion`, `color-scheme` and `contrast`, read at start and
//! followed while the window is open. Elsewhere there are none yet.
//!
//! They are read on a thread of their own, so a portal that is slow or missing never holds
//! up the window. Without a session bus, a portal or a key, there is no preference.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use gogo_skin::Mode;

/// The `color-scheme` values that say something, as the portal numbers them.
const DARK: u8 = 1;
const LIGHT: u8 = 2;

/// One preference as heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) enum Preference {
    ReducedMotion(bool),
    Mode(Option<Mode>),
    HighContrast(bool),
}

#[derive(Debug, Default)]
struct Heard {
    reduced_motion: AtomicBool,
    high_contrast: AtomicBool,
    scheme: AtomicU8,
}

/// The preferences as last heard.
#[derive(Debug, Clone, Default)]
pub(crate) struct Desktop(Arc<Heard>);

impl Desktop {
    /// Whether the desktop asks for reduced motion.
    pub(crate) fn reduced_motion(&self) -> bool {
        self.0.reduced_motion.load(Ordering::SeqCst)
    }

    /// Whether the desktop asks for more contrast.
    pub(crate) fn high_contrast(&self) -> bool {
        self.0.high_contrast.load(Ordering::SeqCst)
    }

    /// The mode the desktop prefers, if it says.
    pub(crate) fn mode(&self) -> Option<Mode> {
        match self.0.scheme.load(Ordering::SeqCst) {
            DARK => Some(Mode::Dark),
            LIGHT => Some(Mode::Light),
            _ => None,
        }
    }

    /// Takes what was heard. Returns whether it changed anything.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn hear(&self, heard: Preference) -> bool {
        match heard {
            Preference::ReducedMotion(reduced) => {
                self.0.reduced_motion.swap(reduced, Ordering::SeqCst) != reduced
            }
            Preference::HighContrast(more) => {
                self.0.high_contrast.swap(more, Ordering::SeqCst) != more
            }
            Preference::Mode(mode) => {
                let scheme = match mode {
                    Some(Mode::Dark) => DARK,
                    Some(Mode::Light) => LIGHT,
                    None => 0,
                };
                self.0.scheme.swap(scheme, Ordering::SeqCst) != scheme
            }
        }
    }

    /// Follows the desktop's preferences, calling `wake` each time one changes.
    #[cfg(target_os = "linux")]
    pub(crate) fn watch(wake: impl Fn() + Send + 'static) -> Desktop {
        let desktop = Desktop::default();
        let heard = desktop.clone();
        let watching = std::thread::Builder::new()
            .name("desktop-settings".to_owned())
            .spawn(move || {
                let followed = portal::session().and_then(|bus| {
                    portal::follow(&bus, &|preference| {
                        if heard.hear(preference) {
                            wake();
                        }
                    })
                });
                // The error itself can carry the other side's words: it is not logged.
                if followed.is_err() {
                    tracing::debug!("the desktop's preferences are not followed");
                }
            });
        if let Err(e) = watching {
            tracing::warn!(
                "the desktop's preferences are not read: {}",
                crate::core::log_line(&e.to_string())
            );
        }
        desktop
    }

    /// There are no preferences to read here yet.
    #[cfg(not(target_os = "linux"))]
    pub(crate) fn watch(_wake: impl Fn() + Send + 'static) -> Desktop {
        Desktop::default()
    }
}

/// What a folder chooser came to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) enum Chosen {
    /// The folder's absolute path.
    Picked(String),
    /// The user closed the chooser without picking.
    Cancelled,
    /// There is no chooser to show: the path is typed instead.
    Unavailable,
}

pub(crate) type Done = Box<dyn FnOnce(Chosen) + Send>;

/// The desktop's own dialog for picking a folder, behind a trait so that tests open
/// none.
pub(crate) trait FolderChooser: Send {
    /// Returns at once; `done` hears what came of it, from any thread.
    fn choose(&self, title: String, done: Done);
}

/// The XDG FileChooser portal. Off Linux there is none yet.
pub(crate) struct PortalChooser;

impl FolderChooser for PortalChooser {
    fn choose(&self, title: String, done: Done) {
        let asking = std::thread::Builder::new()
            .name("folder-chooser".to_owned())
            .spawn(move || {
                #[cfg(target_os = "linux")]
                let chosen = portal::choose_folder(&title).unwrap_or_else(|_| {
                    tracing::debug!("the desktop shows no folder chooser");
                    Chosen::Unavailable
                });
                #[cfg(not(target_os = "linux"))]
                let chosen = {
                    let _ = title;
                    Chosen::Unavailable
                };
                done(chosen);
            });
        if let Err(e) = asking {
            tracing::warn!(
                "no folder chooser: {}",
                crate::core::log_line(&e.to_string())
            );
        }
    }
}

/// What the portal's answer (`code`, and the picked `uris`) comes to.
#[cfg(target_os = "linux")]
fn chosen(code: u32, uris: &[String]) -> Chosen {
    match code {
        0 => uris
            .first()
            .and_then(|uri| reqwest::Url::parse(uri).ok())
            .and_then(|url| url.to_file_path().ok())
            .and_then(|path| path.into_os_string().into_string().ok())
            .map_or(Chosen::Unavailable, Chosen::Picked),
        1 => Chosen::Cancelled,
        _ => Chosen::Unavailable,
    }
}

#[cfg(target_os = "linux")]
mod portal {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    use gogo_skin::Mode;
    use zbus::blocking::connection::Builder;
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    use super::{DARK, LIGHT, Preference};

    pub(super) const DESTINATION: &str = "org.freedesktop.portal.Desktop";
    pub(super) const PATH: &str = "/org/freedesktop/portal/desktop";
    pub(super) const INTERFACE: &str = "org.freedesktop.portal.Settings";
    pub(super) const NAMESPACE: &str = "org.freedesktop.appearance";
    pub(super) const MOTION: &str = "reduced-motion";
    pub(super) const SCHEME: &str = "color-scheme";
    pub(super) const CONTRAST: &str = "contrast";
    const FILE_CHOOSER: &str = "org.freedesktop.portal.FileChooser";
    const REQUEST: &str = "org.freedesktop.portal.Request";

    /// How long a call to the portal may take.
    const TIMEOUT: Duration = Duration::from_secs(5);

    /// How long the user may take to pick before the app gives the chooser up.
    const PICKING: Duration = Duration::from_secs(10 * 60);

    /// Asks for a folder over the session bus and waits for the user.
    pub(super) fn choose_folder(title: &str) -> zbus::Result<super::Chosen> {
        choose_on(&session()?, title, PICKING)
    }

    /// [`choose_folder`] over `bus`, waiting at most `patience` for the answer.
    pub(super) fn choose_on(
        bus: &Connection,
        title: &str,
        patience: Duration,
    ) -> zbus::Result<super::Chosen> {
        static ASKED: AtomicU32 = AtomicU32::new(0);
        // A connection with no bus (a test's) has no name.
        let sender = bus.unique_name().map_or_else(
            || "peer".to_owned(),
            |name| name.trim_start_matches(':').replace('.', "_"),
        );
        let token = format!(
            "gogo_{}_{}",
            std::process::id(),
            ASKED.fetch_add(1, Ordering::Relaxed)
        );
        // Listened to before asking: the answer can't slip past.
        let path = format!("{PATH}/request/{sender}/{token}");
        let mut request = Proxy::new(bus, DESTINATION, path.clone(), REQUEST)?;
        let mut responses = request.receive_signal("Response")?;
        let files = Proxy::new(bus, DESTINATION, PATH, FILE_CHOOSER)?;
        let options: HashMap<&str, Value<'_>> = HashMap::from([
            ("handle_token", Value::from(token.as_str())),
            ("directory", Value::from(true)),
        ]);
        let handle: OwnedObjectPath = files.call("OpenFile", &("", title, options))?;
        // An older portal names the request itself: listen where it says.
        if handle.as_str() != path {
            request = Proxy::new(bus, DESTINATION, handle.as_str().to_owned(), REQUEST)?;
            responses = request.receive_signal("Response")?;
        }
        let (tell, told) = mpsc::channel();
        std::thread::Builder::new()
            .name("folder-response".to_owned())
            .spawn(move || {
                let _ = tell.send(responses.next());
            })?;
        let Ok(response) = told.recv_timeout(patience) else {
            // Closes the dialog, and the connection ends the thread that listens.
            let _: zbus::Result<()> = request.call("Close", &());
            let _ = bus.clone().close();
            return Ok(super::Chosen::Unavailable);
        };
        let Some(response) = response else {
            return Ok(super::Chosen::Unavailable);
        };
        let (code, results): (u32, HashMap<String, OwnedValue>) = response.body().deserialize()?;
        let uris = results
            .get("uris")
            .and_then(|uris| uris.try_clone().ok())
            .and_then(|uris| Vec::<String>::try_from(uris).ok())
            .unwrap_or_default();
        Ok(super::chosen(code, &uris))
    }

    /// The session bus, with calls that don't wait for ever.
    pub(super) fn session() -> zbus::Result<Connection> {
        Builder::session()?.method_timeout(TIMEOUT).build()
    }

    /// The number `value` holds, however many variants it is wrapped in.
    fn number(value: &Value<'_>) -> Option<u32> {
        match value {
            Value::U32(number) => Some(*number),
            Value::Value(inner) => number(inner),
            _ => None,
        }
    }

    /// What the setting `key` says, if it is one of ours. A value that is not a number
    /// known for the key is no preference.
    pub(super) fn preference(key: &str, value: &Value<'_>) -> Option<Preference> {
        let number = number(value);
        match key {
            // Only 1 asks for it.
            MOTION => Some(Preference::ReducedMotion(number == Some(1))),
            // 0 states no preference, 1 asks for more contrast.
            CONTRAST => Some(Preference::HighContrast(number == Some(1))),
            SCHEME => Some(Preference::Mode(
                match number.and_then(|n| n.try_into().ok()) {
                    Some(DARK) => Some(Mode::Dark),
                    Some(LIGHT) => Some(Mode::Light),
                    _ => None,
                },
            )),
            _ => None,
        }
    }

    /// Tells each preference as it is, then every change, until the connection ends.
    pub(super) fn follow(bus: &Connection, tell: &dyn Fn(Preference)) -> zbus::Result<()> {
        let portal = Proxy::new(bus, DESTINATION, PATH, INTERFACE)?;
        // Listening before reading: no change falls between the two.
        let changes = portal.receive_signal_with_args("SettingChanged", &[(0, NAMESPACE)])?;
        for key in [MOTION, SCHEME, CONTRAST] {
            let ask = &(NAMESPACE, key);
            // `Read` is the older call, which wraps the value once more.
            let now: zbus::Result<OwnedValue> = portal
                .call("ReadOne", ask)
                .or_else(|_| portal.call("Read", ask));
            match now {
                Ok(value) => {
                    if let Some(preference) = preference(key, &value) {
                        tell(preference);
                    }
                }
                // A change may still come.
                Err(_) => tracing::debug!("the desktop states no {key}"),
            }
        }
        for message in changes {
            let body = message.body();
            // One that is not shaped like a setting says nothing; the next may.
            let Ok((_, key, value)) = body.deserialize::<(String, String, OwnedValue)>() else {
                continue;
            };
            if let Some(preference) = preference(&key, &value) {
                tell(preference);
            }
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

    use super::Preference::{HighContrast, Mode as Scheme, ReducedMotion};
    use super::*;

    #[test]
    fn only_known_numbers_say_anything() {
        let motion = |v: Value<'_>| portal::preference(portal::MOTION, &v);
        let scheme = |v: Value<'_>| portal::preference(portal::SCHEME, &v);
        assert_eq!(motion(Value::U32(1)), Some(ReducedMotion(true)));
        let wrapped = Value::Value(Box::new(Value::U32(1)));
        assert_eq!(motion(wrapped), Some(ReducedMotion(true)));
        assert_eq!(scheme(Value::U32(1)), Some(Scheme(Some(Mode::Dark))));
        assert_eq!(scheme(Value::U32(2)), Some(Scheme(Some(Mode::Light))));
        for other in [
            Value::U32(0),
            Value::U32(3),
            Value::U32(257),
            Value::I32(1),
            Value::Bool(true),
            Value::from("1"),
        ] {
            let said = format!("{other:?}");
            assert_eq!(scheme(other), Some(Scheme(None)), "{said}");
        }
        assert_eq!(motion(Value::U32(2)), Some(ReducedMotion(false)));
        let contrast = |v: Value<'_>| portal::preference(portal::CONTRAST, &v);
        assert_eq!(contrast(Value::U32(1)), Some(HighContrast(true)));
        assert_eq!(contrast(Value::U32(0)), Some(HighContrast(false)));
        assert_eq!(contrast(Value::I32(1)), Some(HighContrast(false)));
        assert_eq!(portal::preference("accent-color", &Value::U32(1)), None);
    }

    #[test]
    fn hearing_the_same_again_changes_nothing() {
        let desktop = Desktop::default();
        assert!(!desktop.hear(ReducedMotion(false)) && !desktop.hear(Scheme(None)));
        assert!(desktop.hear(ReducedMotion(true)) && desktop.reduced_motion());
        assert!(!desktop.hear(ReducedMotion(true)));
        assert!(!desktop.hear(HighContrast(false)));
        assert!(desktop.hear(HighContrast(true)) && desktop.high_contrast());
        assert!(!desktop.hear(HighContrast(true)));
        assert!(desktop.hear(Scheme(Some(Mode::Light))));
        assert!(!desktop.hear(Scheme(Some(Mode::Light))));
        assert_eq!(desktop.mode(), Some(Mode::Light));
    }

    /// A settings portal with motion at `0` and the scheme at dark.
    struct Portal;

    #[zbus::interface(name = "org.freedesktop.portal.Settings")]
    impl Portal {
        fn read_one(&self, namespace: &str, key: &str) -> zbus::fdo::Result<OwnedValue> {
            let value = match (namespace, key) {
                (portal::NAMESPACE, portal::MOTION) => 0_u32,
                (portal::NAMESPACE, portal::SCHEME) => 1_u32,
                (portal::NAMESPACE, portal::CONTRAST) => 0_u32,
                _ => return Err(zbus::fdo::Error::Failed("no such setting".to_owned())),
            };
            Ok(OwnedValue::from(value))
        }
    }

    /// The code that talks to the portal, over a connection of its own with no bus.
    #[test]
    fn the_preferences_are_read_and_then_followed() {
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
            let _ = portal::follow(&bus, &|preference| {
                let _ = tell.send(preference);
            });
        });
        let heard = || told.recv_timeout(Duration::from_secs(10)).expect("heard");
        assert_eq!(heard(), ReducedMotion(false), "as read");
        assert_eq!(heard(), Scheme(Some(Mode::Dark)), "as read");
        assert_eq!(heard(), HighContrast(false), "as read");

        let emit = |body: &(&str, &str, Value<'_>)| {
            server
                .emit_signal(
                    None::<&str>,
                    portal::PATH,
                    portal::INTERFACE,
                    "SettingChanged",
                    body,
                )
                .expect("a signal");
        };
        // One of the wrong shape first: the following goes on.
        server
            .emit_signal(
                None::<&str>,
                portal::PATH,
                portal::INTERFACE,
                "SettingChanged",
                &(portal::NAMESPACE, portal::MOTION),
            )
            .expect("a signal");
        emit(&(portal::NAMESPACE, portal::MOTION, Value::U32(1)));
        emit(&(portal::NAMESPACE, portal::SCHEME, Value::U32(2)));
        emit(&(portal::NAMESPACE, portal::CONTRAST, Value::U32(1)));

        assert_eq!(heard(), ReducedMotion(true), "as changed");
        assert_eq!(heard(), Scheme(Some(Mode::Light)), "as changed");
        assert_eq!(heard(), HighContrast(true), "as changed");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod chooser_tests {
    use std::collections::HashMap;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use zbus::blocking::Connection;
    use zbus::blocking::connection::Builder;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    use super::*;

    #[test]
    fn only_a_picked_local_folder_counts_as_chosen() {
        let uri = |uri: &str| vec![uri.to_owned()];
        assert_eq!(
            chosen(0, &uri("file:///games/My%20Library")),
            Chosen::Picked("/games/My Library".to_owned())
        );
        assert_eq!(chosen(1, &[]), Chosen::Cancelled);
        assert_eq!(chosen(2, &[]), Chosen::Unavailable);
        assert_eq!(chosen(0, &[]), Chosen::Unavailable);
        assert_eq!(
            chosen(0, &uri("https://example.com/x")),
            Chosen::Unavailable
        );
    }

    /// Where this portal puts its request, which is not where the token says.
    const ELSEWHERE: &str = "/org/freedesktop/portal/desktop/request/old/one";

    struct Files;

    #[zbus::interface(name = "org.freedesktop.portal.FileChooser")]
    impl Files {
        fn open_file(
            &self,
            _parent: &str,
            _title: &str,
            _options: HashMap<String, OwnedValue>,
        ) -> OwnedObjectPath {
            OwnedObjectPath::try_from(ELSEWHERE).expect("a path")
        }
    }

    /// The app's end and the portal's, with no bus between them.
    fn portal() -> (Connection, Connection) {
        let (ours, theirs) = UnixStream::pair().expect("a socket pair");
        let serving = std::thread::spawn(move || {
            Builder::async_io_unix_stream(theirs)
                .server(zbus::Guid::generate())?
                .p2p()
                .serve_at(super::portal::PATH, Files)?
                .build()
        });
        let bus = Builder::async_io_unix_stream(ours)
            .p2p()
            .build()
            .expect("a connection");
        let server = serving.join().expect("no panic").expect("the other end");
        (bus, server)
    }

    #[test]
    fn the_answer_is_heard_where_the_portal_says_it_will_be() {
        let (bus, server) = portal();
        let answering = std::thread::spawn(move || {
            // Until the app listens there.
            for _ in 0..100 {
                std::thread::sleep(Duration::from_millis(20));
                let results: HashMap<&str, Value<'_>> =
                    HashMap::from([("uris", Value::from(vec!["file:///games"]))]);
                let sent = server.emit_signal(
                    None::<&str>,
                    ELSEWHERE,
                    "org.freedesktop.portal.Request",
                    "Response",
                    &(0_u32, results),
                );
                if sent.is_err() {
                    return;
                }
            }
        });
        let chosen = super::portal::choose_on(&bus, "Pick", Duration::from_secs(10));
        assert_eq!(chosen.expect("asked"), Chosen::Picked("/games".to_owned()));
        let _ = bus.close();
        let _ = answering.join();
    }

    #[test]
    fn a_portal_that_never_answers_is_given_up() {
        let (bus, _server) = portal();
        let chosen = super::portal::choose_on(&bus, "Pick", Duration::from_millis(200));
        assert_eq!(chosen.expect("asked"), Chosen::Unavailable);
    }
}
