//! `game.remove` and `apps.prune_orphaned` (design 26 §4.5), as `apps remove` and
//! `apps prune --orphaned` do them: gogo-core says what goes and refuses a running
//! game. A plan writes nothing; an interrupted move is finished only by the run.
//!
//! Saves that rollbacks set aside are always kept (#834).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use gogo::linuxapp::snapshots::Backends;
use gogo::linuxapp::{game, relocate};
use gogo::macapp::MacAppError;
use gogo::macapp::apps::{self, App};
use gogo_gui_model::{ErrorView, Plan, PlanStep, StepKind};

use super::super::{errors, text};
use super::counted;
use super::snapshots::{job_line, job_path, said, step};

pub(super) const ACTIONS: &[&str] = &["game.remove", "apps.prune_orphaned"];

/// One game the user agreed to remove.
#[derive(Debug, Clone)]
pub(super) struct Target {
    pub id: u64,
    pub title: String,
    /// Where the card said it is.
    pub root: PathBuf,
    /// The card said it can't be reached, so only the records of it go.
    unreachable: bool,
    /// The card said only a link goes.
    link: bool,
    /// Taken because its menu entry is gone.
    pruned: bool,
    /// A digest of what the card showed of it.
    seen: u64,
}

impl Target {
    fn of(app: &App, id: u64, keep_override: bool, pruned: bool) -> Target {
        Target {
            id,
            title: title_of(app),
            root: app.root.clone(),
            unreachable: app.unreachable,
            link: app.root.is_symlink(),
            pruned,
            seen: seen(app, keep_override),
        }
    }

    /// Whether `app` is still what the card showed.
    fn is(&self, app: &App, keep_override: bool) -> bool {
        app.root == self.root
            && app.unreachable == self.unreachable
            && app.root.is_symlink() == self.link
            && (!self.pruned || app.orphaned())
            && seen(app, keep_override) == self.seen
    }
}

/// A digest of all the card says of a game, and of what is behind its figures.
fn seen(app: &App, keep_override: bool) -> u64 {
    let mut steps = Vec::new();
    let mut warnings = Vec::new();
    lines(app, keep_override, &mut steps, &mut warnings);
    let mut digest = DefaultHasher::new();
    for step in &steps {
        (&step.text, step.bytes).hash(&mut digest);
    }
    warnings.hash(&mut digest);
    app.bytes.hash(&mut digest);
    if let Some(s) = &app.snapshots {
        let newest: Vec<u32> = s.newest.iter().map(|(id, ..)| *id).collect();
        (s.count, newest, s.space_bytes).hash(&mut digest);
        (&s.saves_aside, &s.saves_aside_bytes).hash(&mut digest);
    }
    digest.finish()
}

pub(super) struct Planned {
    pub targets: Vec<Target>,
    pub plan: Plan,
    pub inputs: u64,
}

fn read(gogid: &str) -> Result<Option<App>, ErrorView> {
    apps::get(gogid, &gogo::state::logs_root()).map_err(|e| {
        tracing::warn!("{}", errors::logged(&e));
        ErrorView::failed("Can't be done now", "The game could not be read.")
    })
}

/// The game's title, which is typed to confirm: one with nothing to type would leave a
/// hold.
fn title_of(app: &App) -> String {
    app.title
        .as_deref()
        .map(|title| errors::path(&text::line(title)))
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| format!("game {}", app.gogid))
}

fn shown(path: &Path) -> String {
    errors::path(&path.display().to_string())
}

fn delete(text: String, bytes: Option<u64>) -> PlanStep {
    PlanStep {
        kind: StepKind::Delete,
        text,
        bytes,
    }
}

/// What goes and what stays of one game.
fn lines(app: &App, keep_override: bool, steps: &mut Vec<PlanStep>, warnings: &mut Vec<String>) {
    let title = title_of(app);
    if app.unreachable {
        warnings.push(format!(
            "{title}: its folder at {} can't be reached, so only gogo's records of it go; \
             its files and snapshots stay.",
            shown(&app.root)
        ));
    } else if app.root.is_symlink() {
        steps.push(delete(
            format!(
                "{title}: the link at {}, not what it points at",
                shown(&app.root)
            ),
            None,
        ));
    } else {
        steps.push(delete(
            format!(
                "{title}: the game's folder with its prefix and saves, {}",
                shown(&app.root)
            ),
            Some(app.bytes),
        ));
        if app.linux {
            let kept: Vec<String> = gogo::macapp::rebuild::kept(&app.root)
                .iter()
                .map(|path| shown(path))
                .collect();
            if !kept.is_empty() {
                warnings.push(format!(
                    "{title}: earlier versions of its files go with the folder, and may hold \
                     saves: {}.",
                    kept.join(", ")
                ));
            }
        }
    }
    if let Some(note) = app.snapshots.as_ref().and_then(|s| s.remove_note()) {
        steps.push(delete(format!("{title}: {}", said(&note)), None));
    }
    if app.desktop_present {
        steps.push(delete(format!("{title}: its menu entry"), None));
    }
    if app.logs.is_some() {
        steps.push(delete(format!("{title}: its launch logs"), None));
    }
    if app.override_file.is_some() {
        steps.push(if keep_override {
            step(
                StepKind::Info,
                format!("{title}: your settings for it are kept"),
            )
        } else {
            delete(format!("{title}: your settings for it"), None)
        });
    }
    if let Some(aside) = app
        .snapshots
        .as_ref()
        .and_then(|s| s.saves_aside.first())
        .and_then(|d| d.parent())
    {
        steps.push(step(
            StepKind::Info,
            format!(
                "{title}: saves set aside by rollbacks are kept in {}",
                shown(aside)
            ),
        ));
    }
}

fn bytes_of(app: &App) -> u64 {
    if app.unreachable || app.root.is_symlink() {
        0
    } else {
        app.bytes
    }
}

fn planned(
    apps: &[App],
    verb: &str,
    question: String,
    subject: String,
    keep: bool,
    pruned: bool,
) -> Planned {
    let mut steps = Vec::new();
    let mut warnings = Vec::new();
    for app in apps {
        lines(app, keep, &mut steps, &mut warnings);
    }
    warnings.push("This can't be undone.".to_string());
    let freed: u64 = apps.iter().map(bytes_of).sum();
    let targets: Vec<Target> = apps
        .iter()
        .filter_map(|app| Some(Target::of(app, app.gogid.parse().ok()?, keep, pruned)))
        .collect();
    let mut digest = DefaultHasher::new();
    keep.hash(&mut digest);
    for target in &targets {
        (target.id, &target.root, target.seen).hash(&mut digest);
    }
    Planned {
        targets,
        plan: Plan {
            verb: verb.to_string(),
            title: question,
            subject,
            steps,
            download: None,
            disk_delta: i64::try_from(freed).ok().map(|b| -b),
            free: None,
            warnings,
            reversible: false,
        },
        inputs: digest.finish(),
    }
}

/// What removing `gogid` would delete. Blocks.
pub(super) fn plan_remove(gogid: &str, keep_override: bool) -> Result<Planned, ErrorView> {
    let Some(app) = read(gogid)?.filter(|app| app.linux || app.unreachable) else {
        return Err(ErrorView::usage(
            "Not set up on this machine",
            "There is nothing to remove.",
        ));
    };
    if !app.unreachable {
        game::refuse_running(gogid, &app.root, &app.prefix).map_err(|e| {
            tracing::debug!("{}", errors::logged(&e));
            ErrorView::usage("The game is running", "Quit it first.")
        })?;
    }
    let title = title_of(&app);
    Ok(planned(
        std::slice::from_ref(&app),
        "Remove",
        format!("Remove {title}?"),
        title,
        keep_override,
        false,
    ))
}

/// Every Linux game whose menu entry is gone, but for the `busy` ones. Blocks.
pub(super) fn plan_prune(
    keep_override: bool,
    busy: &dyn Fn(u64) -> bool,
) -> Result<Planned, ErrorView> {
    let mut apps = apps::list(&gogo::state::logs_root()).map_err(|e| {
        tracing::warn!("{}", errors::logged(&e));
        ErrorView::failed("Can't be done now", "The games could not be read.")
    })?;
    apps.retain(|app| app.linux && app.orphaned());
    let before = apps.len();
    apps.retain(|app| app.gogid.parse().is_ok_and(|id| !busy(id)));
    let left = before - apps.len();
    if apps.is_empty() {
        return Err(ErrorView::usage(
            "Nothing to prune",
            if left == 0 {
                "No game here has lost its menu entry."
            } else {
                "The games that lost their menu entry are busy."
            },
        ));
    }
    let count = apps.len();
    let games = if count == 1 { "game" } else { "games" };
    let mut planned = planned(
        &apps,
        "Prune",
        format!("Remove {count} {games} whose menu entry is gone?"),
        String::new(),
        keep_override,
        true,
    );
    if left > 0 {
        planned
            .plan
            .warnings
            .push(format!("{left} more are busy and are left alone."));
    }
    Ok(planned)
}

/// Remove `target` as agreed, and say what the user should still know. Blocks.
pub(super) fn run(
    target: &Target,
    keep_override: bool,
    backends: &Backends,
) -> Result<Vec<String>, MacAppError> {
    // Else a removal could miss the copy an interrupted move left.
    let mut lines: Vec<String> = relocate::recover_all()
        .iter()
        .map(|l| job_line(l))
        .collect();
    let gogid = target.id.to_string();
    let app = apps::get(&gogid, &gogo::state::logs_root())?;
    let Some(app) = app.filter(|app| target.is(app, keep_override)) else {
        return Err(MacAppError::Apps(
            "the game is not as the card showed it any more: try again".to_string(),
        ));
    };
    let removed = apps::remove_with(&app, keep_override, backends)?;
    if removed.snapshots > 0 {
        lines.push(format!(
            "Deleted {}",
            counted(removed.snapshots, "snapshot")
        ));
    }
    if let Some(dir) = &removed.snapshots_left {
        lines.push(format!("Snapshots left at {}", job_path(dir)));
    }
    if let Some(dir) = &removed.left_behind {
        lines.push(format!("Files left at {}", job_path(dir)));
    }
    Ok(lines)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::core::local_tests::{isolated_in, root};

    fn read_10() -> App {
        read("10").expect("readable").expect("a game")
    }

    fn game() {
        let dir = root().join("games/10");
        std::fs::create_dir_all(dir.join("prefix")).expect("a prefix");
        std::fs::write(
            dir.join("gogo-launch.toml"),
            format!(
                "schema = {}\ngogid = \"10\"\ntitle = \"\"\nruntime = \"ge-proton\"\n\
                 renderer = \"wined3d\"\nexe = 'C:\\GOG\\Game\\game.exe'\n\
                 workdir = 'C:\\GOG\\Game'\n[gogo]\npath = \"/usr/bin/gogo\"\nstate = \"/nowhere\"\n",
                gogo::macapp::launch::SCHEMA
            ),
        )
        .expect("gogo-launch.toml");
        std::fs::write(dir.join("launch.sh"), "#!/bin/sh\n").expect("a launcher");
    }

    #[test]
    fn a_game_that_is_no_longer_as_the_card_showed_it_stays() {
        if !isolated_in(
            "core::actions::remove::tests",
            "a_game_that_is_no_longer_as_the_card_showed_it_stays",
            false,
        ) {
            return;
        }
        game();
        let backends = Backends::real();
        let dir = root().join("games/10");
        // No title to type: the game's number stands for it.
        let planned = plan_remove("10", false).expect("a plan");
        assert_eq!(planned.plan.subject, "game 10");
        let target = planned.targets[0].clone();
        assert!(target.is(&read_10(), false));

        let aside = root().join("saves-aside/10/now");
        std::fs::create_dir_all(&aside).expect("saves aside");
        assert!(run(&target, false, &backends).is_err());
        assert!(dir.is_dir(), "nothing went");
        assert_ne!(
            plan_remove("10", false).expect("a plan").inputs,
            planned.inputs
        );

        // A prune takes only what still has no menu entry.
        let pruned = plan_prune(false, &|_| false).expect("a plan").targets;
        let entry = gogo::linuxapp::game::desktop_path("10");
        std::fs::create_dir_all(entry.parent().expect("a folder")).expect("the folder");
        std::fs::write(entry, "[Desktop Entry]\n").expect("a menu entry");
        assert!(run(&pruned[0], false, &backends).is_err());
        assert!(dir.is_dir());
    }

    #[test]
    fn a_disk_that_came_back_is_not_deleted_on_a_card_that_kept_its_files() {
        if !isolated_in(
            "core::actions::remove::tests",
            "a_disk_that_came_back_is_not_deleted_on_a_card_that_kept_its_files",
            false,
        ) {
            return;
        }
        let away = root().join("away/10");
        let record = root().join("game-locations");
        std::fs::create_dir_all(&record).expect("the records");
        std::fs::write(record.join("10"), format!("{}\n", away.display())).expect("a record");
        let planned = plan_remove("10", false).expect("a plan");
        assert!(planned.plan.warnings[0].contains("can't be reached"));
        // Mounted again.
        std::fs::create_dir_all(away.join("prefix")).expect("the files");
        assert!(run(&planned.targets[0], false, &Backends::real()).is_err());
        assert!(away.join("prefix").is_dir());
    }
}
