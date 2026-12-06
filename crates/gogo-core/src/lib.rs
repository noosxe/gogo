//! gogo-core — frontend-agnostic core of gogo: GOG authentication, catalog access,
//! the chunked download engine, and local state (`docs/design/01-architecture.md` §1).
//!
//! Frontends (CLI now, TUI in v2) call plan/execute and consume the typed
//! `ProgressEvent` stream — nothing in this crate knows a terminal exists.

pub mod app;
pub mod auth;
pub mod cloud;
pub mod config;
pub mod engine;
pub mod fmt;
pub mod gog;
pub mod linuxapp;
pub mod macapp;
pub mod redact;
pub mod search;
pub mod snapshot;
pub mod state;
pub mod time;

#[cfg(test)]
pub(crate) mod test_util {
    /// Serializes tests that mutate process env (`GOGO_HOME`).
    pub fn env_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A temporary folder that is 0700 whatever the umask (a 002 one makes 0775,
    /// which gogo refuses as a place for its files).
    pub fn private_tmp() -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt as _;
        tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

    /// A tracing writer that keeps what it is given.
    #[derive(Clone, Default)]
    pub struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl Captured {
        pub fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }

        /// Run `f` with what it logs on this thread kept here.
        pub fn during<T>(&self, f: impl FnOnce() -> T) -> T {
            let subscriber = tracing_subscriber::fmt()
                .with_writer(self.clone())
                .with_ansi(false)
                .finish();
            tracing::subscriber::with_default(subscriber, f)
        }
    }

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Captured {
            self.clone()
        }
    }
}
/// Convenience re-exports for consumers of the library.
pub mod prelude {
    pub use crate::app::AppContext;
    pub use crate::config::Config;
    pub use crate::engine::events::ProgressEvent;
}
