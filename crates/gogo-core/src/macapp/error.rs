//! `MacAppError` taxonomy (`docs/design/10` §4): every variant maps to exit 7
//! (`07` §2 normative table).

use std::path::PathBuf;

use thiserror::Error;

use crate::fmt::{visible, visible_lines};

#[derive(Debug, Error)]
pub enum MacAppError {
    /// Recipe-consumption failure (design 11): discovery/selection issues in
    /// pinned mode, applied-step failures, unfetchable pinned slugs.
    #[error("recipe: {0}")]
    Recipe(String),
    #[error(
        "no usable Wine runtime found (tried: {}); remedies: `brew install wine`, \
         or mount the GPTK dmg and pass `--runtime gptk --runtime-path <dir>`, \
         or pass `--runtime path --runtime-path <dir>`",
        visible(tried.trim_end())
    )]
    RuntimeNotFound { tried: String },

    #[error(
        "runtime at {} is not runnable: {}",
        visible(&path.to_string_lossy()),
        visible(reason.trim_end())
    )]
    RuntimeInvalid { path: PathBuf, reason: String },

    #[error(
        "installer exited {exit}{kept}{last}",
        kept = kept(.bundle.as_deref(), .logs),
        last = last_lines(.tail)
    )]
    InstallerFailed {
        exit: i32,
        /// The partial bundle; `None` once it is deleted, with the logs.
        bundle: Option<PathBuf>,
        /// `run_silent`'s log dir (#56).
        logs: PathBuf,
        /// The Inno log's last lines ("" without one).
        tail: String,
    },

    #[error(
        "no launchable entry point under {dir}: no goggame-*.info with a runnable \
         file task (.lnk-only tasks are not supported yet)"
    )]
    EntryPointNotFound { dir: PathBuf },

    #[error("{path} already exists — pass --yes to overwrite it")]
    BundleExists { path: PathBuf },

    #[error("codesign failed: {stderr}")]
    Codesign { stderr: String },

    /// Runtime catalog probe/discovery failure (design 12 §3): API unreachable
    /// after retries, unparseable, or entry not downloadable.
    #[error("runtime catalog unreachable: {detail}")]
    CatalogUnreachable { detail: String },

    #[error("download failed: {url}: {reason}")]
    RuntimeDownloadFailed { url: String, reason: String },

    /// A pinned file that upstream deleted (#1188): only a new pin helps.
    #[error(
        "the pinned version ({file}) is no longer available upstream ({url}); a newer gogo \
         may pin one that is"
    )]
    PinGone { url: String, file: String },

    #[error(
        "runtime {id} checksum mismatch — expected sha256:{expected}, got sha256:{actual}; \
         the archive was discarded (retry, or pin a version with --runtime-version)"
    )]
    RuntimeChecksumMismatch {
        id: String,
        expected: String,
        actual: String,
    },

    /// A compat DB / user override file (`compat.rs`) that can't be used.
    /// The reason can quote the file, over several lines.
    #[error("compat file {}: {}", visible(&path.to_string_lossy()), visible_lines(reason))]
    Compat { path: PathBuf, reason: String },

    /// `--portable` (#84): what a self-contained bundle can't carry or do.
    #[error("--portable: {0}")]
    Portable(String),

    /// `gogo apps remove|prune`: a game that can't be removed right now, or one
    /// whose app is in two places.
    #[error("{0}")]
    Apps(String),

    /// A `library.dir` gogo won't use (design 05 §6), or a game's recorded
    /// dir a build can't use (design 18 §6.1).
    #[error("{path} can't take this game: {reason}")]
    Library { path: PathBuf, reason: String },

    /// A runtime or renderer of the wrong architecture for this Mac or for
    /// each other (#82).
    #[error("{0}")]
    Arch(String),

    /// umu-launcher can't be provisioned or run as configured (design 18
    /// §2.1): `[linux] umu` unset headless, no usable Python, no `umu-run`.
    #[error("umu: {0}")]
    Umu(String),

    /// Comet can't be provisioned or found as configured (design 23
    /// decision 4): `[linux] comet = "system"` with none on `PATH`, a
    /// `path:` that isn't an executable file, no way to run the release
    /// binary on NixOS.
    #[error("comet: {0}")]
    Comet(String),

    /// A Proton build that can't be placed or used (design 18 §1, §2.2).
    #[error("proton: {0}")]
    Proton(String),

    /// A DLC's offline installer that exited non-zero (design 19 §5).
    #[error(
        "the installer of DLC \"{title}\" ({id}) exited {exit}; its Inno log ({log}) and \
         Wine's ({wine}) are in {logs}{last}",
        wine = super::installer::WINE_LOG,
        last = last_lines(.tail)
    )]
    DlcInstallerFailed {
        id: u64,
        title: String,
        exit: i32,
        log: String,
        logs: PathBuf,
        tail: String,
    },

    /// A DLC installer that ran but left no `goggame-<id>.info` in the base
    /// game's dir: it ignored `/DIR=` (design 19 §11 Q5), or installed nothing.
    #[error(
        "the installer of DLC \"{title}\" ({id}) didn't install into the game's dir {dir}: {}",
        match .found {
            Some(p) => format!("its goggame-{id}.info is at {} instead", p.display()),
            None => format!("no goggame-{id}.info anywhere in the prefix"),
        }
    )]
    DlcNotInGameDir {
        id: u64,
        title: String,
        dir: PathBuf,
        found: Option<PathBuf>,
    },

    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

/// Where a failed installer's leftovers are.
fn kept(bundle: Option<&std::path::Path>, logs: &std::path::Path) -> String {
    let Some(bundle) = bundle else {
        return String::new();
    };
    format!(
        " — partial bundle kept at {}; Inno's log ({}) and Wine's ({}) are in {}",
        bundle.display(),
        super::installer::INNO_LOG,
        super::installer::WINE_LOG,
        logs.display()
    )
}

/// The Inno log tail of [`MacAppError::InstallerFailed`], on its own lines.
fn last_lines(tail: &str) -> String {
    if tail.is_empty() {
        String::new()
    } else {
        format!("\nlast lines of the Inno log:\n{tail}")
    }
}
