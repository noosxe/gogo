//! gogo-core — frontend-agnostic core of gogo: GOG authentication, catalog access,
//! the chunked download engine, and local state (`docs/design/01-architecture.md` §1).
//!
//! Frontends (CLI now, TUI in v2) call plan/execute and consume the typed
//! `ProgressEvent` stream — nothing in this crate knows a terminal exists.

pub mod app;
pub mod auth;
pub mod carry;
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

    /// Run `body` in a child process of this test binary, once under each of `umasks`, and
    /// fail unless it passes. A process-wide umask can't be changed in a test of its
    /// own without racing the other test threads of `cargo test`; in a child process of
    /// its own it is safe under that and under nextest alike. Call it first in a test,
    /// with the test's full name (`state::tests::a_test`): the child runs that one test
    /// again, finds `GOGO_UMASK_CHILD` set, sets the umask and runs `body` itself. The
    /// child is killed after a minute.
    pub fn with_umasks(test: &str, umasks: &[rustix::fs::RawMode], body: impl Fn()) {
        use std::io::Read as _;
        const CHILD: &str = "GOGO_UMASK_CHILD";
        const LIMIT: std::time::Duration = std::time::Duration::from_secs(60);
        if std::env::var_os(CHILD).is_some() {
            for &umask in umasks {
                rustix::process::umask(rustix::fs::Mode::from_raw_mode(umask));
                body();
            }
            return;
        }
        // The child gets the environment as it is at the spawn, so no other test is
        // changing it then.
        let mut child = {
            let _env = env_lock();
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([test, "--exact", "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap()
        };
        let read = |mut pipe: Box<dyn std::io::Read + Send>| {
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = pipe.read_to_string(&mut text);
                text
            })
        };
        let out = read(Box::new(child.stdout.take().unwrap()));
        let err = read(Box::new(child.stderr.take().unwrap()));
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if started.elapsed() > LIMIT {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let text = format!("{}{}", out.join().unwrap(), err.join().unwrap());
        let ok = status.is_some_and(|s| s.success());
        // A name that matched nothing exits 0 too: the one test must have run.
        assert!(
            ok && text.contains("test result: ok. 1 passed"),
            "{test} under umasks {umasks:?}{}:\n{text}",
            if status.is_none() {
                ", killed after 60 s"
            } else {
                ""
            }
        );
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
