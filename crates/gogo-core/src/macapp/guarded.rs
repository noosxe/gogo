//! For what the desktop app looks at by itself: files read with a size limit, and programs
//! run with a time limit. A bundle, a prefix and the files
//! next to it can hold anything, and a check must end.

use std::io::{self, Read, Seek as _, SeekFrom};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};

/// The largest settings or state file that is read; gogo's own are a few KiB.
pub const MAX_CONFIG: u64 = 1 << 20;

/// What is kept of each output stream of a program.
const MAX_OUTPUT: u64 = 64 << 10;

/// The regular file at `path`, never a link, and never waiting for a pipe.
fn open(path: &Path) -> io::Result<(std::fs::File, u64)> {
    open_with(path, rustix::fs::OFlags::NOFOLLOW)
}

fn open_with(path: &Path, more: rustix::fs::OFlags) -> io::Result<(std::fs::File, u64)> {
    let flags = more | rustix::fs::OFlags::NONBLOCK;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(flags.bits() as i32)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok((file, meta.len()))
}

/// The file at `path`: an error for a link, for anything but a regular file and for one
/// larger than [`MAX_CONFIG`].
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    read_up_to(path, MAX_CONFIG)
}

/// [`read`], with a limit of its own.
pub fn read_up_to(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    whole(open(path)?.0, max)
}

/// The file at `path`, or the one it links to: a player may keep a game's files
/// elsewhere. An error for anything but a regular file and for one larger than `max`.
pub fn read_linked(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    whole(open_with(path, rustix::fs::OFlags::empty())?.0, max)
}

fn whole(file: std::fs::File, max: u64) -> io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    file.take(max + 1).read_to_end(&mut raw)?;
    if raw.len() as u64 > max {
        return Err(io::Error::other("too large"));
    }
    Ok(raw)
}

/// Whether the file at `path` starts with `start`; nothing more of it is read. Links and
/// other files, as for [`read`], don't.
pub fn starts_with(path: &Path, start: &[u8]) -> bool {
    let mut head = vec![0; start.len()];
    open(path).is_ok_and(|(mut file, _)| file.read_exact(&mut head).is_ok()) && head == start
}

/// The first and the last `max` bytes of the file at `path`, on lines of their own; all
/// of a shorter one. Links and other files as for [`read`].
pub fn read_ends(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let (mut file, len) = open(path)?;
    let mut raw = Vec::new();
    if len <= 2 * max {
        file.take(2 * max).read_to_end(&mut raw)?;
        return Ok(raw);
    }
    (&mut file).take(max).read_to_end(&mut raw)?;
    raw.push(b'\n');
    file.seek(SeekFrom::Start(len - max))?;
    file.take(max).read_to_end(&mut raw)?;
    Ok(raw)
}

/// Run `cmd` like [`Command::output`], for at most `limit`: then it and the children it
/// started are killed, and the error is [`io::ErrorKind::TimedOut`]. They get a process
/// group of their own, so nothing else can be hit.
pub fn output(cmd: &mut Command, limit: Duration) -> io::Result<Output> {
    let until = Instant::now() + limit;
    let mut child = cmd
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = drain(child.stdout.take().expect("piped"));
    let stderr = drain(child.stderr.take().expect("piped"));
    let pid = Pid::from_child(&child);
    let left = || until.saturating_duration_since(Instant::now());
    // Looked at without reaping it: until `wait`, its id and its group's stay its own.
    let look = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
    let exited = loop {
        match waitid(WaitId::Pid(pid), look) {
            Ok(None) if !left().is_zero() => std::thread::sleep(Duration::from_millis(10)),
            Ok(None) => break false,
            Ok(Some(_)) => break true,
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => break false,
        }
    };
    // A child it left behind can hold its output open.
    let read = exited
        .then(|| {
            Some((
                stdout.recv_timeout(left()).ok()?,
                stderr.recv_timeout(left()).ok()?,
            ))
        })
        .flatten();
    if read.is_none() {
        let _ = kill_process_group(pid, Signal::KILL);
    }
    let status = child.wait()?;
    let (stdout, stderr) = read.ok_or(io::ErrorKind::TimedOut)?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Read all of `pipe` on a thread, so that its writer never waits, and keep the start.
fn drain(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<Vec<u8>> {
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let _ = (&mut pipe).take(MAX_OUTPUT).read_to_end(&mut kept);
        let _ = io::copy(&mut pipe, &mut io::sink());
        let _ = tell.send(kept);
    });
    told
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str, limit: Duration) -> io::Result<Output> {
        output(Command::new("/bin/sh").args(["-c", script]), limit)
    }

    #[test]
    fn a_program_that_ends_gives_its_output() {
        let long = Duration::from_secs(20);
        let out = sh("echo out; echo err >&2; exit 3", long).unwrap();
        assert_eq!((&*out.stdout, &*out.stderr), (&b"out\n"[..], &b"err\n"[..]));
        assert_eq!(out.status.code(), Some(3));
        // More than a pipe holds, and more than is kept.
        let out = sh("head -c 300000 /dev/zero", long).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len() as u64, MAX_OUTPUT);
    }

    #[test]
    fn a_program_out_of_time_is_stopped_with_its_children() {
        let dir = tempfile::tempdir().unwrap();
        let pids = dir.path().join("pids");
        let said = pids.display();
        for script in [
            format!("sleep 300 & echo $! $$ > '{said}'; wait"),
            // It is gone, and its child still holds the output.
            format!("sleep 300 & echo $! $$ > '{said}'"),
        ] {
            let started = Instant::now();
            let e = sh(&script, Duration::from_secs(2)).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::TimedOut);
            assert!(started.elapsed() < Duration::from_secs(60));
            for pid in std::fs::read_to_string(&pids).unwrap().split_whitespace() {
                let pid = Pid::from_raw(pid.parse().unwrap()).unwrap();
                let gone = || rustix::process::test_kill_process(pid).is_err();
                let until = Instant::now() + Duration::from_secs(10);
                while !gone() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(gone(), "{script}: {pid:?} still runs");
            }
        }
    }

    #[test]
    fn only_a_small_regular_file_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::write(at("file"), "text").unwrap();
        assert_eq!(read(&at("file")).unwrap(), b"text");
        std::os::unix::fs::symlink(at("file"), at("link")).unwrap();
        // Opened without care, a pipe nobody writes to never answers.
        assert!(
            Command::new("mkfifo")
                .arg(at("pipe"))
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(at("large"), vec![b'x'; MAX_CONFIG as usize + 1]).unwrap();
        for name in ["link", "pipe", "large", "."] {
            assert!(read(&at(name)).is_err(), "{name}");
        }
        // A game's file may be a link, to a file.
        std::os::unix::fs::symlink(at("pipe"), at("to-pipe")).unwrap();
        assert_eq!(read_linked(&at("link"), 4).unwrap(), b"text");
        assert!(read_linked(&at("link"), 3).is_err());
        for name in ["to-pipe", "pipe", "."] {
            assert!(read_linked(&at(name), 4).is_err(), "{name}");
        }
        let gone = read(&at("gone")).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_long_file_is_read_at_its_ends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        std::fs::write(&path, "abcdef").unwrap();
        assert_eq!(read_ends(&path, 3).unwrap(), b"abcdef");
        assert_eq!(read_ends(&path, 2).unwrap(), b"ab\nef");
    }
}
