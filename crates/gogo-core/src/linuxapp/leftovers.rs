//! Stopping the processes left in a game's prefix with no launcher (design 18 §7.5):
//! what `linux-app doctor` reports and, on the command line, leaves to `kill`.
//!
//! A pid says nothing on its own, as the kernel gives it out again. Each process is
//! remembered with its start time, and signalled only through a handle opened before
//! it is checked to be that same process, still in the prefix.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::macapp::MacAppError;
use crate::macapp::launch::GameDirs;

use super::game;

/// How long a process gets to end by itself before it is killed, as the launcher's
/// teardown gives it.
pub const GRACE: Duration = Duration::from_secs(5);

const POLL: Duration = Duration::from_millis(100);

/// A process in a prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    pub pid: u32,
    pub name: String,
    /// Field 22 of `/proc/<pid>/stat`.
    pub started: String,
}

/// The processes of this machine, so that tests signal none.
pub trait Processes: Send + Sync {
    /// Those in `prefix` now, never this one.
    fn in_prefix(&self, prefix: &Path) -> Vec<Leftover>;

    /// Ask `process` to end, or `kill` it. Nothing happens unless it is still the
    /// same process and still in `prefix`.
    fn signal(&self, prefix: &Path, process: &Leftover, kill: bool);
}

/// The real ones. Linux only: elsewhere there are none.
pub struct System;

impl Processes for System {
    #[cfg(target_os = "linux")]
    fn in_prefix(&self, prefix: &Path) -> Vec<Leftover> {
        game::prefix_procs(prefix)
            .into_iter()
            .filter_map(|p| {
                Some(Leftover {
                    started: started(p.pid)?,
                    pid: p.pid,
                    name: p.name,
                })
            })
            .collect()
    }

    #[cfg(target_os = "linux")]
    fn signal(&self, prefix: &Path, process: &Leftover, kill: bool) {
        use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};
        let Some(pid) = i32::try_from(process.pid).ok().and_then(Pid::from_raw) else {
            return;
        };
        // The handle first: whatever has the pid now is what it stays tied to.
        let Ok(handle) = pidfd_open(pid, PidfdFlags::empty()) else {
            return;
        };
        let same = self
            .in_prefix(prefix)
            .iter()
            .any(|p| p.pid == process.pid && p.started == process.started);
        if same {
            let signal = if kill { Signal::KILL } else { Signal::TERM };
            let _ = pidfd_send_signal(&handle, signal);
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn in_prefix(&self, _: &Path) -> Vec<Leftover> {
        Vec::new()
    }

    #[cfg(not(target_os = "linux"))]
    fn signal(&self, _: &Path, _: &Leftover, _: bool) {}
}

/// The start time of a live process.
#[cfg(target_os = "linux")]
fn started(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, rest) = stat.rsplit_once(") ")?;
    let mut fields = rest.split_whitespace();
    if fields.next()? == "Z" {
        return None;
    }
    // State is field 3, so the start time is 18 further on.
    fields.nth(18).map(str::to_string)
}

/// The game's dirs, refused while its launcher or a one-off run lives: what runs
/// then isn't left over.
fn idle(gogid: &str) -> Result<GameDirs, MacAppError> {
    let dirs = GameDirs::for_game(gogid)?;
    if game::live_launcher(&dirs.root).is_some() || game::live_one_off(&dirs.root).is_some() {
        return Err(MacAppError::Apps(format!(
            "{gogid} is running: quit it first"
        )));
    }
    Ok(dirs)
}

/// What is left in the game's prefix. Reads only.
pub fn leftovers(gogid: &str, procs: &dyn Processes) -> Result<Vec<Leftover>, MacAppError> {
    let dirs = idle(gogid)?;
    Ok(procs.in_prefix(&dirs.prefix))
}

/// End the `agreed` processes of the game: ask, wait up to `grace`, then kill. Only
/// those; what turned up since is left alone. Returns the ones still there. Nothing
/// is killed if the game was started meanwhile: the new run may have taken up what
/// was left, as its wineserver.
pub fn stop(
    gogid: &str,
    agreed: &[Leftover],
    procs: &dyn Processes,
    grace: Duration,
) -> Result<Vec<Leftover>, MacAppError> {
    let dirs = idle(gogid)?;
    let there = || -> Vec<Leftover> {
        let now = procs.in_prefix(&dirs.prefix);
        let same = |a: &&Leftover| now.iter().any(|p| p.pid == a.pid && p.started == a.started);
        agreed.iter().filter(same).cloned().collect()
    };
    for kill in [false, true] {
        if kill {
            idle(gogid)?;
        }
        let left = there();
        if left.is_empty() {
            break;
        }
        for process in &left {
            procs.signal(&dirs.prefix, process, kill);
        }
        let until = Instant::now() + grace;
        while !there().is_empty() && Instant::now() < until {
            std::thread::sleep(POLL.min(grace));
        }
    }
    Ok(there())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    fn process(pid: u32, started: &str) -> Leftover {
        Leftover {
            pid,
            name: format!("made-up-{pid}"),
            started: started.to_string(),
        }
    }

    /// A made-up table. A process ends when asked, unless it is `stubborn`.
    struct Table {
        now: Mutex<Vec<Leftover>>,
        stubborn: u32,
        /// A game dir whose launcher starts as soon as anything is signalled.
        #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
        launches: Option<std::path::PathBuf>,
        signalled: Mutex<Vec<(u32, bool)>>,
    }

    impl Processes for Table {
        fn in_prefix(&self, _: &Path) -> Vec<Leftover> {
            self.now.lock().unwrap().clone()
        }

        fn signal(&self, _: &Path, process: &Leftover, kill: bool) {
            self.signalled.lock().unwrap().push((process.pid, kill));
            #[cfg(target_os = "linux")]
            if let Some(root) = &self.launches {
                launcher(root);
            }
            if kill || process.pid != self.stubborn {
                self.now.lock().unwrap().retain(|p| p.pid != process.pid);
            }
        }
    }

    /// A launcher with this test's own pid and start time, which is a live one.
    #[cfg(target_os = "linux")]
    fn launcher(game_root: &Path) {
        let launchers = game_root.join(".launchers");
        std::fs::create_dir_all(&launchers).unwrap();
        let me = std::process::id();
        std::fs::write(launchers.join(me.to_string()), started(me).unwrap()).unwrap();
    }

    #[test]
    fn only_the_agreed_processes_are_ended_and_a_reused_pid_is_not_one() {
        let _g = crate::test_util::env_lock();
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        std::fs::create_dir_all(&scratch).unwrap();
        let home = tempfile::tempdir_in(scratch).unwrap();
        // SAFETY: env mutation under the env mutex.
        unsafe { std::env::set_var("GOGO_HOME", home.path()) };
        let agreed = [process(10, "1"), process(11, "1"), process(12, "1")];
        let table = Table {
            // 12 is another process now; 13 turned up since.
            now: Mutex::new(vec![
                process(10, "1"),
                process(11, "1"),
                process(12, "9"),
                process(13, "1"),
            ]),
            stubborn: 11,
            launches: None,
            signalled: Mutex::default(),
        };
        let left = stop("10", &agreed, &table, Duration::from_millis(20));
        let seen = leftovers("10", &table);
        #[cfg(target_os = "linux")]
        let (running, meanwhile) = {
            let root = GameDirs::for_game("10").unwrap().root;
            // Started during the grace: asked to end, and then not killed.
            let table = Table {
                now: Mutex::new(vec![process(11, "1")]),
                stubborn: 11,
                launches: Some(root.clone()),
                signalled: Mutex::default(),
            };
            let stopped = stop("10", &agreed, &table, Duration::from_millis(20));
            let meanwhile = (stopped.is_err(), table.signalled.lock().unwrap().clone());
            // And while it lives nothing is listed or signalled at all.
            launcher(&root);
            let running = stop("10", &agreed, &table, Duration::ZERO).is_err()
                && leftovers("10", &table).is_err();
            (running, meanwhile)
        };
        unsafe { std::env::remove_var("GOGO_HOME") };
        assert!(left.unwrap().is_empty());
        assert_eq!(seen.unwrap(), [process(12, "9"), process(13, "1")]);
        assert_eq!(
            *table.signalled.lock().unwrap(),
            [(10, false), (11, false), (11, true)]
        );
        #[cfg(target_os = "linux")]
        {
            assert_eq!(meanwhile, (true, vec![(11, false)]));
            assert!(running);
        }
    }
}
