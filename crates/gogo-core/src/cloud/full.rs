//! A full download of a game's cloud saves on demand (design 22 §7.5):
//! `<data_root>/cloud-saves/full/<gogid>/<UTC timestamp>/` with every stored
//! file gunzipped under `files/` and a `backup.json` beside it.
//!
//! It only reads: nothing is written to the cloud, to a save dir, to the
//! game or to the sync record, and no save location is resolved, so the
//! whole container is covered. Nothing prunes these folders (the per-run
//! backups are pruned under `backups/<gogid>/` only).
//!
//! A run is written to `<timestamp>.partial/` and renamed when every file is
//! there, so a folder with a plain timestamp is always complete.
//!
//! No lock is taken: nothing is shared with a sync, and an object that changes
//! under the run fails its MD5 and is told as changed. The dirs are 0700 and
//! the files 0600.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use md5::Digest;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::auth::{CloudAuth, CloudToken};
use super::error::CloudError;
use super::http::StorageClient;
use super::locations::{Game, Lane, Layout};
use super::pull::{Fill, gunzip_to, next_batch};
use super::remote_config::{self, RemoteConfigError};
use super::status::Emit;
use super::storage::{self, Entry, Object};
use super::write::{self, Expect, WriteError};
use crate::engine::FreeSpace;
use crate::engine::events::{ProgressEvent, step};
use crate::fmt::human_size;
use crate::macapp::launch::GameDirs;

/// The manifest file beside `files/`.
pub const MANIFEST: &str = "backup.json";
/// The dir of a backup that holds the save files.
pub const FILES: &str = "files";
/// What an unfinished backup's dir ends in.
pub const PARTIAL: &str = ".partial";
/// A run leaves at least this much of the disk free…
const KEEP_FREE: u64 = 1 << 30;
/// …and at least this part (one in so many) of what was free when it began.
const KEEP_FREE_PART: u64 = 20;

/// `<record_dir>/full/<gogid>`.
pub fn game_dir(record_dir: &Path, gogid: u64) -> PathBuf {
    record_dir.join("full").join(gogid.to_string())
}

/// The game to back up: a built one as it is, else any gogid with the dirs
/// it would have (its client credentials then come from a fetched build
/// manifest, design 22 §2.2).
pub fn game(gogid: &str, lane: Lane) -> Result<Game, CloudError> {
    match Game::find(gogid, lane) {
        Err(CloudError::NotBuilt(_)) => {}
        found => return found,
    }
    let dirs = GameDirs::for_game(gogid).map_err(|e| CloudError::Game(e.to_string()))?;
    let game = Game {
        gogid: gogid.to_string(),
        layout: Layout {
            lane,
            prefix: dirs.prefix.clone(),
            game_files: dirs.root.join("game"),
        },
        root: dirs.root,
    };
    game.id()
        .map_err(|_| CloudError::Game(format!("{gogid} isn't a GOG product id")))?;
    Ok(game)
}

pub struct Inputs<'a> {
    pub game: &'a Game,
    pub auth: &'a CloudAuth<'a>,
    pub storage: &'a StorageClient,
    /// For the remote config (gogo's own client and UA).
    pub http: &'a reqwest::Client,
    pub config_base: &'a str,
    pub cache_dir: &'a Path,
    /// `<data_root>/cloud-saves` ([`super::record::default_dir`]).
    pub record_dir: &'a Path,
    /// What is free where the backup goes ([`crate::engine::Fs4FreeSpace`]).
    pub space: &'a dyn FreeSpace,
}

#[derive(Debug, Clone)]
pub struct Options {
    /// List only: no dir, no download.
    pub dry_run: bool,
    pub now: jiff::Timestamp,
    /// Looked at before each batch of downloads: once cancelled, the run ends
    /// and its folder stays `.partial`.
    pub cancel: CancellationToken,
    /// The most the listing may hold to download, in stored bytes: more and
    /// nothing is downloaded ([`CloudError::Refused`]). For a frontend whose
    /// user agreed to a size.
    pub max_bytes: Option<u64>,
}

/// A file that couldn't be saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    pub name: String,
    pub reason: String,
}

/// What a backup did, or would do.
#[derive(Debug, Default, Serialize)]
pub struct Report {
    pub gogid: String,
    pub dry_run: bool,
    /// GOG's remote config says the game has no cloud saves on any
    /// platform: nothing was listed.
    pub no_cloud_saves: bool,
    /// Files the cloud holds, deletion markers apart.
    pub files: usize,
    /// Their stored (compressed) size: what a backup downloads.
    pub bytes: u64,
    /// Deletion markers in the listing; named in the manifest only.
    pub deleted: usize,
    pub saved: usize,
    pub failed: Vec<Failure>,
    /// The backup's folder; the `.partial` one when it isn't complete.
    pub dir: Option<PathBuf>,
    pub complete: bool,
    /// The run was cancelled before the last file.
    pub cancelled: bool,
    /// Why the run stopped before the last file.
    pub stopped: Option<String>,
    pub warnings: Vec<String>,
    #[serde(skip)]
    pub error: Option<CloudError>,
    /// A failed file was a corrupt object (exit 5).
    #[serde(skip)]
    corrupt: bool,
}

impl Report {
    /// The exit class (design 22 §5.1, §5.3): what stopped the run, else 130
    /// cancelled, 5 a corrupt object, 1 incomplete (a file was skipped).
    pub fn exit_code(&self) -> i32 {
        match &self.error {
            Some(e) => e.exit_code(),
            None if self.cancelled => 130,
            None if self.corrupt => 5,
            None if !self.failed.is_empty() => 1,
            None => 0,
        }
    }

    /// Whether the cloud holds nothing at all: no file and no deletion
    /// marker, so no folder is written.
    pub fn is_empty(&self) -> bool {
        self.files == 0 && self.deleted == 0
    }
}

#[derive(Serialize)]
struct Manifest<'a> {
    schema: u32,
    gogid: &'a str,
    taken: String,
    complete: bool,
    files: &'a [ManifestFile],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum FileState {
    Saved,
    /// A deletion marker: its content is empty, no file is written.
    Deleted,
    Failed,
    /// The run stopped before it.
    Missing,
}

#[derive(Debug, Serialize)]
struct ManifestFile {
    /// `<location>/<path>`, as the cloud names it.
    name: String,
    state: FileState,
    /// MD5 and size of the stored gzip object.
    stored_md5: String,
    stored_bytes: u64,
    /// Server time of the upload.
    uploaded: Option<String>,
    /// The file's own mtime, as the uploading client saw it.
    modified: Option<String>,
    /// MD5 and size of the saved file.
    md5: Option<String>,
    size: Option<u64>,
}

impl ManifestFile {
    fn of(e: &Entry) -> ManifestFile {
        ManifestFile {
            name: e.name.clone(),
            state: if e.is_tombstone() {
                FileState::Deleted
            } else {
                FileState::Missing
            },
            stored_md5: e.hash.clone(),
            stored_bytes: e.bytes,
            uploaded: e.last_modified.clone(),
            modified: None,
            md5: None,
            size: None,
        }
    }
}

/// What the cloud holds for the game.
struct Found {
    token: CloudToken,
    client_id: String,
    entries: Vec<Entry>,
}

/// The credentials, the token and the listing; `None` when GOG says the game
/// has no cloud saves.
async fn find(
    inputs: &Inputs<'_>,
    warnings: &mut Vec<String>,
    emit: Emit<'_>,
) -> Result<Option<Found>, CloudError> {
    let game = inputs.game;
    let gogid = game.id()?;
    let installed = crate::gog::content::load(&game.root)
        .ok()
        .flatten()
        .and_then(|c| c.build_id);
    let creds = inputs.auth.credentials(game, installed.as_deref()).await?;
    // A game that isn't set up has no client id of its own to hold them to.
    if let Ok(id) = game.client_id()
        && id != creds.client_id
    {
        return Err(CloudError::ClientIdMismatch { gogid });
    }
    emit(&ProgressEvent::WorkStarted {
        step: step::CLOUD_CONFIG.into(),
    });
    let config = remote_config::get_in(
        inputs.cache_dir,
        inputs.http,
        inputs.config_base,
        &creds.client_id,
    )
    .await;
    emit(&ProgressEvent::WorkDone {
        step: step::CLOUD_CONFIG.into(),
    });
    match config {
        Ok((cfg, _)) if !cfg.any_cloud_storage() => return Ok(None),
        Ok(_) => {}
        Err(RemoteConfigError::Status { status: 404, .. }) => return Ok(None),
        // The listing is what counts; the config only spares a game that
        // has no cloud saves.
        Err(e) => warnings.push(format!("{e}; listing the cloud saves anyway")),
    }
    emit(&ProgressEvent::WorkStarted {
        step: step::CLOUD_TOKEN.into(),
    });
    let token = inputs.auth.token(gogid, &creds).await;
    emit(&ProgressEvent::WorkDone {
        step: step::CLOUD_TOKEN.into(),
    });
    let token = token?;
    emit(&ProgressEvent::WorkStarted {
        step: step::CLOUD_LISTING.into(),
    });
    let listing = storage::list(inputs.storage, &token, &creds.client_id).await;
    emit(&ProgressEvent::WorkDone {
        step: step::CLOUD_LISTING.into(),
    });
    let mut entries = listing?.entries;
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Some(Found {
        token,
        client_id: creds.client_id,
        entries,
    }))
}

/// Back up the whole cloud container of `inputs.game`. An error before the
/// first download is `Err`; one during the downloads is in the report, with
/// the files saved until then.
pub async fn run(
    inputs: &Inputs<'_>,
    opts: &Options,
    emit: Emit<'_>,
) -> Result<Report, CloudError> {
    let gogid = inputs.game.id()?;
    let mut report = Report {
        gogid: inputs.game.gogid.clone(),
        dry_run: opts.dry_run,
        ..Report::default()
    };
    let Some(found) = find(inputs, &mut report.warnings, emit).await? else {
        report.no_cloud_saves = true;
        report.complete = !opts.dry_run;
        return Ok(report);
    };
    let live = found.entries.iter().filter(|e| !e.is_tombstone());
    report.files = live.clone().count();
    report.bytes = live
        .map(|e| e.bytes.min(storage::MAX_OBJECT_GZIP))
        .fold(0u64, u64::saturating_add);
    report.deleted = found.entries.len() - report.files;
    if opts.dry_run {
        return Ok(report);
    }
    if report.is_empty() {
        report.complete = true;
        return Ok(report);
    }
    if opts.max_bytes.is_some_and(|max| report.bytes > max) {
        return Err(CloudError::Refused(format!(
            "the cloud now holds {} to download, more than was agreed: nothing was downloaded",
            human_size(report.bytes)
        )));
    }
    if opts.cancel.is_cancelled() {
        report.cancelled = true;
        return Ok(report);
    }
    let root = game_root(inputs.record_dir, gogid)?;
    let mut room = Room::at(&root, inputs.space, &mut report.warnings);
    // The saved files are larger than what is downloaded: a lower bound.
    if room.left().is_some_and(|left| left < report.bytes) {
        return Err(disk(
            &root,
            format!(
                "not enough free space: more than {} are needed, and {} are to stay free",
                human_size(report.bytes),
                human_size(room.keep)
            ),
        ));
    }
    let dirs = Dirs::new(root, opts.now)?;
    report.dir = Some(dirs.partial.clone());
    let mut files: Vec<ManifestFile> = found.entries.iter().map(ManifestFile::of).collect();
    if report.files > 0 {
        let run = Run {
            inputs,
            found: &found,
            dirs: &dirs,
            cancel: &opts.cancel,
        };
        run.download(&mut files, &mut room, &mut report, emit).await;
    }
    finish(&dirs, opts.now, &files, &mut report);
    Ok(report)
}

fn disk(path: &Path, reason: impl std::fmt::Display) -> CloudError {
    CloudError::Disk {
        path: path.display().to_string(),
        reason: reason.to_string(),
    }
}

/// `<record_dir>/full/<gogid>`, made 0700. The data dir may be reached through
/// links; nothing below it is.
fn game_root(record_dir: &Path, gogid: u64) -> Result<PathBuf, CloudError> {
    std::fs::create_dir_all(record_dir).map_err(|e| disk(record_dir, e))?;
    let base = record_dir.canonicalize().map_err(|e| disk(record_dir, e))?;
    let root = game_dir(&base, gogid);
    write::open_private_dir(&root, &base).map_err(|e| disk(&root, e))?;
    Ok(root)
}

/// A run's folder: `<root>/<stamp>.partial`, renamed to `<root>/<stamp>`.
struct Dirs {
    root: PathBuf,
    partial: PathBuf,
    complete: PathBuf,
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::File::open(dir).and_then(|d| d.sync_all())
}

impl Dirs {
    /// Make a run's `.partial` dir in `root`: a name neither a finished nor
    /// an unfinished backup has.
    fn new(root: PathBuf, now: jiff::Timestamp) -> Result<Dirs, CloudError> {
        let stamp = now.strftime("%Y%m%dT%H%M%SZ").to_string();
        let mut n = 1;
        loop {
            let name = if n == 1 {
                stamp.clone()
            } else {
                format!("{stamp}-{n}")
            };
            n += 1;
            let complete = root.join(&name);
            let partial = root.join(format!("{name}{PARTIAL}"));
            if complete.symlink_metadata().is_ok() {
                continue;
            }
            match std::fs::DirBuilder::new().mode(0o700).create(&partial) {
                // Another run may have finished under the name just now.
                Ok(()) if complete.symlink_metadata().is_ok() => {
                    let _ = std::fs::remove_dir(&partial);
                }
                Ok(()) => {
                    sync_dir(&root).map_err(|e| disk(&root, e))?;
                    return Ok(Dirs {
                        root,
                        partial,
                        complete,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(disk(&partial, e)),
            }
        }
    }
}

/// How much a run may still write before the disk gets too full.
struct Room {
    /// Bytes of the files saved so far.
    written: u64,
    /// The most they may come to; `None` when the free space isn't known.
    budget: Option<u64>,
    /// What stays free.
    keep: u64,
}

impl Room {
    fn at(path: &Path, space: &dyn FreeSpace, warnings: &mut Vec<String>) -> Room {
        let (budget, keep) = match space.available_bytes(path) {
            Ok(free) => {
                let keep = KEEP_FREE.max(free / KEEP_FREE_PART);
                (Some(free.saturating_sub(keep)), keep)
            }
            Err(e) => {
                let warning =
                    format!("the free space couldn't be read ({e}); the disk is not watched");
                tracing::warn!("{warning}");
                warnings.push(warning);
                (None, 0)
            }
        };
        Room {
            written: 0,
            budget,
            keep,
        }
    }

    fn left(&self) -> Option<u64> {
        self.budget.map(|b| b.saturating_sub(self.written))
    }
}

/// Writes through to `out`, at most `left` bytes.
struct Capped<'a> {
    out: &'a mut dyn Write,
    left: u64,
    full: bool,
}

impl Write for Capped<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() as u64 > self.left {
            self.full = true;
            return Err(std::io::ErrorKind::StorageFull.into());
        }
        let n = self.out.write(buf)?;
        self.left -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.out.flush()
    }
}

/// Why one file wasn't saved.
enum Problem {
    /// This file's fault: the run goes on.
    Skip { reason: String, corrupt: bool },
    /// Anything else (network, auth, a full disk): the run stops.
    Stop(CloudError),
}

fn skip(reason: impl Into<String>) -> Problem {
    Problem::Skip {
        reason: reason.into(),
        corrupt: false,
    }
}

fn damaged(reason: String) -> Problem {
    Problem::Skip {
        reason,
        corrupt: true,
    }
}

/// The name's parts, `/` and `\` both separating, as plain file names. A part
/// the filesystem itself rejects (too long, say) shows when it is written.
fn parts(name: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = name.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
    let plain = |p: &&str| *p != "." && *p != ".." && !p.contains('\0');
    (!parts.is_empty() && parts.iter().all(plain)).then_some(parts)
}

/// What [`save`] wrote.
struct Saved {
    md5: String,
    size: u64,
    mtime_error: Option<String>,
}

fn from_write(e: WriteError) -> Problem {
    match e {
        // A link in the way, or a name that clashes with another file's (or
        // its case).
        WriteError::Path { .. } | WriteError::Changed { .. } => {
            skip("its name clashes with another file's")
        }
        WriteError::Name { reason, .. } => skip(format!("not a usable file name ({reason})")),
        WriteError::Io { path, reason } => Problem::Stop(CloudError::Disk { path, reason }),
    }
}

/// Gunzip a verified object to `files/<name>` below the run's dir: never
/// through a link, never over a file already there.
fn save(dirs: &Dirs, name: &str, object: &Object, room: &mut Room) -> Result<Saved, Problem> {
    let parts = parts(name).ok_or_else(|| skip("not a usable file name"))?;
    let (leaf, parents) = parts.split_last().expect("not empty");
    let mut dir = dirs.partial.join(FILES);
    dir.extend(parents);
    let dir = write::open_private_dir(&dir, &dirs.partial).map_err(from_write)?;
    let mut md5 = md5::Md5::new();
    let mut failed = None;
    let mut full = false;
    let left = room.left().unwrap_or(u64::MAX);
    let written = dir.replace(
        OsStr::new(leaf),
        Expect::Absent,
        object.local_last_modified,
        None,
        &mut |out| {
            let mut capped = Capped {
                out,
                left,
                full: false,
            };
            let done = gunzip_to(name, &object.gzip, &mut capped, &mut md5);
            full = capped.full;
            done.map_err(|f| {
                failed = Some(f);
                WriteError::Io {
                    path: name.to_string(),
                    reason: "not written".into(),
                }
            })
        },
        &|| false,
    );
    if full {
        return Err(Problem::Stop(disk(
            &dirs.partial,
            format!(
                "stopped before filling the disk ({} are to stay free); the unfinished \
                 backup holds {}",
                human_size(room.keep),
                human_size(room.written)
            ),
        )));
    }
    match (failed, written) {
        (Some(Fill::Corrupt(reason)), _) => Err(damaged(reason)),
        (Some(Fill::Disk(e)), _) => Err(Problem::Stop(disk(&dirs.partial, e))),
        (None, Err(e)) => Err(from_write(e)),
        (None, Ok(w)) => {
            room.written = room.written.saturating_add(w.size);
            Ok(Saved {
                md5: crate::fmt::md5_hex(md5),
                size: w.size,
                mtime_error: w.mtime_error,
            })
        }
    }
}

/// The downloads of one run.
struct Run<'a> {
    inputs: &'a Inputs<'a>,
    found: &'a Found,
    dirs: &'a Dirs,
    cancel: &'a CancellationToken,
}

impl Run<'_> {
    /// What a download that failed comes to. A corrupt answer is listed again
    /// first (`relisted`, once per batch): an object that changed since the
    /// listing isn't a damaged one.
    async fn fetch_problem(
        &self,
        entry: &Entry,
        error: CloudError,
        relisted: &mut Option<HashMap<String, String>>,
    ) -> Problem {
        match error {
            CloudError::Corrupt { reason, .. } => {
                if relisted.is_none() {
                    let found = self.found;
                    match storage::list(self.inputs.storage, &found.token, &found.client_id).await {
                        Ok(l) => {
                            *relisted =
                                Some(l.entries.into_iter().map(|e| (e.name, e.hash)).collect());
                        }
                        Err(e) => return Problem::Stop(e),
                    }
                }
                let now = relisted.as_ref().and_then(|l| l.get(&entry.name));
                if now == Some(&entry.hash) {
                    damaged(reason)
                } else {
                    skip("changed during the backup")
                }
            }
            e @ (CloudError::ObjectName { .. } | CloudError::Storage { status: 404, .. }) => {
                skip(e.to_string())
            }
            e => Problem::Stop(e),
        }
    }

    async fn download(
        &self,
        files: &mut [ManifestFile],
        room: &mut Room,
        report: &mut Report,
        emit: Emit<'_>,
    ) {
        let (inputs, found) = (self.inputs, self.found);
        let mut wanted: VecDeque<(usize, Entry)> = found
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.is_tombstone())
            .map(|(i, e)| (i, e.clone()))
            .collect();
        let (total, bytes_total) = (report.files as u64, report.bytes);
        let (mut done, mut bytes) = (0u64, 0u64);
        while !wanted.is_empty() {
            if self.cancel.is_cancelled() {
                report.cancelled = true;
                report.stopped = Some("cancelled".into());
                break;
            }
            let batch = next_batch(&mut wanted);
            let fetched = futures::future::join_all(batch.into_iter().map(|(i, e)| async move {
                let r =
                    storage::fetch_object(inputs.storage, &found.token, &found.client_id, &e).await;
                (i, e, r)
            }))
            .await;
            let mut stop = None;
            let mut relisted = None;
            for (i, e, result) in fetched {
                let saved = match result {
                    Err(err) => Err(self.fetch_problem(&e, err, &mut relisted).await),
                    Ok(object) => {
                        if let Some(raw) = &object.bad_local_last_modified {
                            report.warnings.push(format!(
                                "{}: the uploader's time {raw:?} isn't usable; not set",
                                e.name
                            ));
                        }
                        save(self.dirs, &e.name, &object, room)
                            .map(|s| (s, object.local_last_modified))
                    }
                };
                match saved {
                    Ok((saved, modified)) => {
                        report.saved += 1;
                        report.warnings.extend(saved.mtime_error);
                        let f = &mut files[i];
                        f.state = FileState::Saved;
                        f.md5 = Some(saved.md5);
                        f.size = Some(saved.size);
                        f.modified =
                            modified.map(|t| crate::time::secs_z(crate::time::from_system(t)));
                    }
                    Err(Problem::Skip { reason, corrupt }) => {
                        files[i].state = FileState::Failed;
                        report.corrupt |= corrupt;
                        report.failed.push(Failure {
                            name: e.name.clone(),
                            reason,
                        });
                    }
                    // The rest of the batch is already here: keep what can be.
                    Err(Problem::Stop(err)) => {
                        stop.get_or_insert(err);
                        continue;
                    }
                }
                done += 1;
                bytes += e.bytes;
                emit(&ProgressEvent::WorkProgress {
                    step: step::DOWNLOADING_SAVES.into(),
                    files: Some(done),
                    files_total: Some(total),
                    bytes: Some(bytes),
                    bytes_total: Some(bytes_total),
                });
            }
            if let Some(e) = stop {
                report.stopped = Some(e.to_string());
                report.error = Some(e);
                break;
            }
        }
        emit(&ProgressEvent::WorkDone {
            step: step::DOWNLOADING_SAVES.into(),
        });
    }
}

/// Rename `from` to `to`, never over something there.
fn rename_new(from: &Path, to: &Path) -> std::io::Result<()> {
    use rustix::fs::{CWD, RenameFlags};
    use rustix::io::Errno;
    match rustix::fs::renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        // A filesystem that has no such rename: look, then rename.
        Err(Errno::NOSYS | Errno::INVAL | Errno::OPNOTSUPP) => {
            if to.symlink_metadata().is_ok() {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            std::fs::rename(from, to)
        }
        Err(e) => Err(e.into()),
    }
}

fn write_manifest(dir: &Path, json: &[u8]) -> Result<(), CloudError> {
    let path = dir.join(MANIFEST);
    write::open_private_dir(dir, dir)
        .and_then(|d| {
            d.replace(
                OsStr::new(MANIFEST),
                Expect::Absent,
                None,
                None,
                &mut |out| {
                    out.write_all(json).map_err(|e| WriteError::Io {
                        path: path.display().to_string(),
                        reason: e.to_string(),
                    })
                },
                &|| false,
            )
        })
        .map(|_| ())
        .map_err(|e| disk(&path, e))
}

/// Write the manifest, and give a complete backup its final name.
fn finish(dirs: &Dirs, now: jiff::Timestamp, files: &[ManifestFile], report: &mut Report) {
    let complete = report.error.is_none() && !report.cancelled && report.failed.is_empty();
    let manifest = Manifest {
        schema: 1,
        gogid: &report.gogid,
        taken: crate::time::secs_z(now),
        complete,
        files,
    };
    let json = serde_json::to_vec_pretty(&manifest).expect("a manifest serializes");
    let mut ended = write_manifest(&dirs.partial, &json);
    if complete && ended.is_ok() {
        ended = rename_new(&dirs.partial, &dirs.complete).map_err(|e| disk(&dirs.complete, e));
        if ended.is_ok() {
            report.dir = Some(dirs.complete.clone());
            // The backup is whole and named; only its durability is in doubt.
            if let Err(e) = sync_dir(&dirs.root) {
                report.warnings.push(format!(
                    "{}: the rename may not be on disk yet ({e})",
                    dirs.root.display()
                ));
            }
        }
    }
    match ended {
        Ok(()) => report.complete = complete,
        Err(e) => {
            report.stopped.get_or_insert_with(|| e.to_string());
            report.error.get_or_insert(e);
        }
    }
}

#[cfg(test)]
mod tests;
