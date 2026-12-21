//! `game.move` (design 26 §4.5), as `linux-app move` does it: gogo-core plans, copies,
//! checks, records and refuses. A plan writes nothing that stays (core probes the
//! target). `--adopt` is not in the contract and stays with the CLI.
//!
//! Across filesystems the move deletes the game's snapshots, and the card's yes covers
//! exactly the ones it listed. The job can be cancelled while the data is copied and
//! compared; once the data is at the target it runs to its end.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use gogo::linuxapp::game;
use gogo::linuxapp::relocate as linux;
use gogo::linuxapp::snapshots::Backends;
use gogo::macapp::MacAppError;
use gogo::macapp::launch::{GameDirs, Library};
use gogo::macapp::relocate::{Faults, Method, MoveEvent, MoveOptions, SnapshotAction, Target};
use gogo_contract::PlanFacts;
use gogo_gui_model::{ErrorView, Plan, PromptAnswer, PromptSpec, StepKind, Wording};
use tokio_util::sync::CancellationToken;

use super::super::errors;
use super::super::meter::Counted;
use super::counted;
use super::snapshots::{failed, job_line, job_path, step};

pub(super) const ACTIONS: &[&str] = &["game.move"];

const CANT_PLAN: &str = "Can't be moved";

/// A confirmed move.
#[derive(Debug, Clone)]
pub(super) struct Move {
    target: Target,
    /// Where the card said the game is, and how it said it would go.
    from: PathBuf,
    method: Method,
    /// The snapshots the card said would be deleted.
    drop: Option<Vec<u32>>,
}

/// What planning came to.
pub(super) enum Computed {
    /// The folder is not chosen yet.
    Ask(PromptSpec),
    Card {
        agreed: Move,
        plan: Box<Plan>,
        facts: PlanFacts,
        inputs: u64,
    },
}

fn usage(why: &str) -> ErrorView {
    ErrorView::usage(CANT_PLAN, why)
}

/// The path a user typed or picked, `~` as their home.
fn typed(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    let path = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            PathBuf::from(errors::home()?).join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(text),
    };
    path.is_absolute().then_some(path)
}

fn shown(path: &Path) -> String {
    errors::path(&path.display().to_string())
}

/// What moving `gogid` would do. Blocks.
pub(super) fn plan(
    gogid: &str,
    title: &str,
    chosen: bool,
    answers: &[PromptAnswer],
    download_dir: &Path,
    backends: &Backends,
    faults: Faults,
) -> Result<Computed, ErrorView> {
    // The title is typed to confirm across filesystems: one with nothing to type
    // would leave a hold.
    let title = Some(errors::path(title))
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| format!("game {gogid}"));
    let target = if chosen {
        let Some(PromptAnswer::Text(folder)) = answers.last() else {
            return Ok(Computed::Ask(PromptSpec::Folder {
                wording: Wording {
                    title: "Move the game",
                    yes: "Continue",
                },
                label: format!("Folder to move {title} into"),
            }));
        };
        let folder = typed(folder).ok_or_else(|| usage("Give the folder's whole path."))?;
        match Library::resolve(&folder, Some(download_dir)).map_err(|e| failed(CANT_PLAN, &e))? {
            Some(library) => Target::Library(library),
            None => Target::Default,
        }
    } else {
        Target::Default
    };
    let dirs = GameDirs::for_game(gogid).map_err(|e| failed(CANT_PLAN, &e))?;
    if target.root(gogid) == dirs.root {
        return Err(usage("The game is already there."));
    }
    game::refuse_running(gogid, &dirs.root, &dirs.prefix).map_err(|e| {
        tracing::debug!("{}", errors::logged(&e));
        ErrorView::usage("The game is running", "Quit it first.")
    })?;
    let options = MoveOptions {
        faults,
        ..MoveOptions::default()
    };
    let planned =
        linux::plan_with(gogid, &target, &options, backends).map_err(|e| failed(CANT_PLAN, &e))?;

    let across = planned.method != Method::Rename;
    let size = gogo::fmt::human_size;
    let mut steps = vec![
        step(StepKind::Move, format!("From {}", shown(&planned.from))),
        step(StepKind::Move, format!("To {}", shown(&planned.to))),
        step(
            StepKind::Info,
            match planned.method {
                Method::Rename => format!("A rename: {}", size(planned.bytes)),
                Method::Reflink => format!("A copy that shares its data: {}", size(planned.bytes)),
                Method::Copy => format!("A copy: {}", size(planned.bytes)),
            },
        ),
    ];
    let mut warnings = Vec::new();
    let mut drop = None;
    if let Some(snapshots) = planned.snapshots.as_ref() {
        let count = snapshots.snapshots.len();
        let ids: Vec<u32> = snapshots.snapshots.iter().map(|s| s.id).collect();
        match snapshots.action {
            SnapshotAction::Carry => steps.push(step(
                StepKind::Move,
                format!("Its {} with it", counted(count, "snapshot")),
            )),
            SnapshotAction::Drop => {
                let ids_said: Vec<String> = ids.iter().map(u32::to_string).collect();
                steps.push(step(
                    StepKind::Delete,
                    format!(
                        "Snapshot{} {}, which can't cross filesystems",
                        if count == 1 { "" } else { "s" },
                        ids_said.join(", ")
                    ),
                ));
                drop = Some(ids);
            }
            SnapshotAction::None => {}
        }
    }
    if across {
        warnings.push("The copy is checked before the old place is deleted.".to_string());
        warnings.push(
            "It can be cancelled while it copies; once the data is in place it runs to its end."
                .to_string(),
        );
    }
    let mut digest = DefaultHasher::new();
    (&planned.from, &planned.to, planned.method.as_str(), &drop).hash(&mut digest);
    let facts = PlanFacts {
        crosses_filesystems: across,
        ..PlanFacts::changes()
    };
    let free = planned.to.ancestors().find(|d| d.is_dir()).and_then(|d| {
        gogo::engine::FreeSpace::available_bytes(&gogo::engine::Fs4FreeSpace, d).ok()
    });
    Ok(Computed::Card {
        agreed: Move {
            target,
            from: planned.from.clone(),
            method: planned.method,
            drop,
        },
        plan: Box::new(Plan {
            verb: "Move".to_string(),
            title: format!("Move {title}?"),
            subject: title,
            steps,
            download: None,
            disk_delta: None,
            free,
            warnings,
            reversible: !across,
        }),
        facts,
        inputs: digest.finish(),
    })
}

/// Where a running move is.
pub(super) struct Progress {
    pub fraction: f64,
    /// A cancel can still take it back.
    pub stoppable: bool,
    /// The bytes copied; the check of the copy counts none.
    pub counted: Counted,
}

/// Where a move is after `event`: the copy is the first half and counts its bytes, the
/// check of the copy is the second and counts none. `None` for a move of nothing.
fn progress_of(event: &MoveEvent) -> Option<Progress> {
    let (done, total, half, last, counted) = match *event {
        MoveEvent::Copying { done, total } => {
            (done, total, 0.0, false, Counted::Measured { done, total })
        }
        MoveEvent::Verifying { done, total } => (done, total, 0.5, done >= total, Counted::Nothing),
    };
    (total > 0).then(|| Progress {
        fraction: half + (done as f64 / total as f64).min(1.0) / 2.0,
        stoppable: !last,
        counted,
    })
}

/// Move as agreed, and say what the user should still know. `None`: stopped, and
/// nothing was moved. Blocks.
pub(super) fn run(
    agreed: &Move,
    gogid: &str,
    backends: &Backends,
    faults: Faults,
    stop: &CancellationToken,
    progress: &mut dyn FnMut(Progress),
) -> Result<Option<Vec<String>>, MacAppError> {
    let options = MoveOptions {
        stop: stop.clone(),
        drop_snapshots: agreed.drop.is_some(),
        // Only what the card listed: none listed, none dropped.
        confirmed: Some(agreed.drop.clone().unwrap_or_default()),
        no_copy: agreed.method == Method::Rename,
        faults,
    };
    // The card's yes was to this move: one that would go another way is not it.
    let now = linux::plan_with(gogid, &agreed.target, &options, backends)?;
    if now.from != agreed.from || now.method != agreed.method {
        return Err(MacAppError::Apps(
            "the move is not as the card showed it any more: try again".to_string(),
        ));
    }
    let moved = linux::move_game_with(gogid, &agreed.target, &options, backends, &mut |event| {
        if let Some(at) = progress_of(event) {
            progress(at);
        }
    });
    match moved {
        Ok(done) => {
            for warning in &done.warnings {
                tracing::warn!("{}", errors::log_line(warning));
            }
            let mut lines: Vec<String> = done.recovered.iter().map(|l| job_line(l)).collect();
            lines.extend(done.warnings.iter().map(|l| job_line(l)));
            lines.push(format!("Moved to {}", job_path(&done.plan.to)));
            Ok(Some(lines))
        }
        Err(e) if gogo::macapp::relocate::stopped(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::core::local_tests::{isolated_in, root, tree};

    #[test]
    fn the_copy_counts_its_bytes_and_the_check_counts_none() {
        let copying = progress_of(&MoveEvent::Copying { done: 3, total: 12 }).expect("some");
        assert_eq!(copying.counted, Counted::Measured { done: 3, total: 12 });
        assert_eq!(copying.fraction, 0.125);
        assert!(copying.stoppable);
        let checking = progress_of(&MoveEvent::Verifying { done: 6, total: 12 }).expect("some");
        assert_eq!(checking.counted, Counted::Nothing);
        assert_eq!(checking.fraction, 0.75);
        assert!(progress_of(&MoveEvent::Copying { done: 0, total: 0 }).is_none());
    }

    #[test]
    fn a_stopped_move_moves_nothing_and_a_card_for_another_move_is_refused() {
        if !isolated_in(
            "core::actions::relocate::tests",
            "a_stopped_move_moves_nothing_and_a_card_for_another_move_is_refused",
            false,
        ) {
            return;
        }
        let dir = root().join("games/10");
        std::fs::create_dir_all(dir.join("prefix")).expect("a prefix");
        std::fs::write(dir.join("gogo-launch.toml"), "").expect("a game");
        std::fs::write(dir.join("launch.conf"), "").expect("launch.conf");
        let library = root().parent().expect("the home").join("library");
        std::fs::create_dir_all(&library).expect("a library");
        let library = Library::resolve(&library, None)
            .expect("a usable folder")
            .expect("not the default");
        let across = Faults {
            across_filesystems: true,
            ..Faults::default()
        };
        // A copy or a reflink, as this disk has it.
        let target = Target::Library(library);
        let options = MoveOptions {
            faults: across,
            ..MoveOptions::default()
        };
        let planned = linux::plan_with("10", &target, &options, &Backends::real()).expect("a plan");
        let agreed = Move {
            target,
            from: planned.from,
            method: planned.method,
            drop: None,
        };
        let stop = CancellationToken::new();
        stop.cancel();
        let before = tree(&root().join("games"));
        let done = run(&agreed, "10", &Backends::real(), across, &stop, &mut |_| {});
        assert!(matches!(done, Ok(None)), "{done:?}");
        assert_eq!(tree(&root().join("games")), before);

        // A card that said rename, or another place to move from, covers no copy.
        let go = CancellationToken::new();
        for other in [
            Move {
                method: Method::Rename,
                ..agreed.clone()
            },
            Move {
                from: root().join("elsewhere/10"),
                ..agreed.clone()
            },
        ] {
            let done = run(&other, "10", &Backends::real(), across, &go, &mut |_| {});
            assert!(done.is_err(), "{done:?}");
            assert_eq!(tree(&root().join("games")), before);
        }

        // A title with nothing to type: the game's number is typed.
        let library = root().parent().expect("the home").join("library");
        let planned = plan(
            "10",
            "",
            true,
            &[PromptAnswer::Text(library.display().to_string())],
            &root().join("downloads"),
            &Backends::real(),
            across,
        );
        let Ok(Computed::Card { plan, .. }) = planned else {
            panic!("no card");
        };
        assert_eq!(plan.subject, "game 10");
    }
}
