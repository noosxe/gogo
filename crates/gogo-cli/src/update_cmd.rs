//! `gogo linux-app update <gogid>` (design 21 §7, §11g): the network side and the
//! output; the work is `gogo::linuxapp::update`.

use gog_warp::content_system::types::{Build, Manifest};
use gogo::engine::events::ProgressEvent;
use gogo::gog::builds::Listing;
use gogo::gog::depot::{self, DepotError, DepotEvent, DlcContext};
use gogo::gog::dlc_filter::DepotList;
use gogo::gog::{content, library};
use gogo::linuxapp::dlc as add;
use gogo::linuxapp::update;
use gogo::linuxapp::update_fetch::{self, Gog, PrepareError, Prepared, Source, Wanted};

use crate::dlc_cmd::{core, interactive, report, title_of};
use crate::{AppError, cli, depot_mode, depot_progress};

/// The flags of `linux-app update`.
pub struct Args {
    pub build: Option<String>,
    pub dry_run: bool,
    pub yes: bool,
    pub limit: Option<String>,
    pub disk_check: bool,
    pub no_snapshots: bool,
    pub json_progress: bool,
    pub json: bool,
}

/// The progress events of an update: NDJSON under `--json-progress`, else `gogo:`
/// lines through `print`.
fn emit(ev: &ProgressEvent, json_progress: bool, quiet: bool, print: &dyn Fn(&str)) {
    if ev.is_live_only() {
        return;
    }
    if json_progress {
        if let Ok(line) = serde_json::to_string(ev) {
            println!("{line}");
        }
        return;
    }
    if quiet {
        return;
    }
    let size = gogo::fmt::human_size;
    let line = match ev {
        ProgressEvent::GameFilesStarted {
            bytes, dir, files, ..
        } => Some(format!(
            "game files: laying {} changed or new file(s) ({}) onto {}",
            files.unwrap_or(0),
            size(*bytes),
            dir.display()
        )),
        ProgressEvent::GameFilesProgress { copied, total } => Some(format!(
            "game files: copied {} / {}",
            size(*copied),
            size(*total)
        )),
        ProgressEvent::DlcRecovered { action } => Some(
            match action.as_str() {
                "forward" => "an earlier DLC add had stopped while laying its files: finished it",
                _ => {
                    "an earlier DLC add had stopped and its files were gone: undid it, the game \
                     is as it was"
                }
            }
            .into(),
        ),
        ProgressEvent::SnapshotCreated { id, label, .. } => {
            Some(format!("snapshot {id} taken ({label})"))
        }
        ProgressEvent::SnapshotPruned { id, label, created } => {
            Some(gogo::linuxapp::snapshots::pruned_line(*id, label, created))
        }
        ProgressEvent::Warn { message } => Some(format!("note: {message}")),
        _ => None,
    };
    if let Some(l) = line {
        print(&format!("gogo: {l}"));
    }
}

/// The network side with a spinner per phase (#422): nothing off a terminal or in a
/// machine mode.
struct Phased<'a> {
    gog: Gog<'a>,
    machine: bool,
}

impl Source for Phased<'_> {
    async fn builds(&self, product: u64) -> Result<Listing, DepotError> {
        crate::phase(
            self.machine,
            "fetching the builds list",
            self.gog.builds(product),
        )
        .await
    }

    async fn target_manifest(&self, build: &Build) -> Result<Manifest, DepotError> {
        crate::phase(
            self.machine,
            "reading the build's manifest",
            self.gog.target_manifest(build),
        )
        .await
    }

    async fn installed_manifest(&self, build: &Build) -> Result<Manifest, DepotError> {
        crate::phase(
            self.machine,
            "reading the installed build's manifest",
            self.gog.installed_manifest(build),
        )
        .await
    }

    async fn depots(
        &self,
        old: (&Manifest, &[String]),
        new: (&Manifest, &[String]),
        languages: &[String],
    ) -> (
        Result<Vec<DepotList>, DepotError>,
        Result<Vec<DepotList>, DepotError>,
    ) {
        crate::phase(
            self.machine,
            "reading the depot manifests",
            self.gog.depots(old, new, languages),
        )
        .await
    }
}

/// Dispatch `gogo linux-app update <gogid>`.
pub async fn run(gogid: String, a: Args) -> Result<i32, AppError> {
    gogo::macapp::compat::validate_gogid(&gogid)?;
    let machine = a.json || a.json_progress;
    let (quiet, _) = crate::PROGRESS_FLAGS.get().copied().unwrap_or_default();
    let quiet = quiet || a.json;
    let jp = a.json_progress;
    let limit = match &a.limit {
        Some(spec) => Some(gogo::config::parse_rate(spec)?),
        None => None,
    };
    let cache_base = depot::default_cache_dir();
    if !a.dry_run {
        crate::dlc_cmd::settle_rebuild(&gogid, a.json_progress, a.json)?;
    }
    let mut game = add::load_game(&gogid, cache_base.as_deref())?;
    if game.content.lane == content::Lane::Installer {
        eprintln!("gogo: {}", update::installer_refusal(&gogid));
        return Ok(cli::exit::DEPOT);
    }
    // A half-laid add or update is settled first, whatever was asked (§11g).
    if !a.dry_run
        && let Err(e) = add::recover(&mut game, gogo::gog::materialize::Reflink::Try, &mut |ev| {
            emit(ev, jp, quiet, &|l| eprintln!("{l}"))
        })
    {
        return Ok(report(e));
    }

    // One spinner per phase (#422): nothing off a terminal or in a machine mode.
    let (ctx, token) = crate::dlc_cmd::connect_phase(machine).await?;
    let session = core(&ctx)?;
    let id: u64 = gogid.parse().unwrap_or(0);
    let title = title_of(&game);
    let source = Phased {
        gog: Gog(session),
        machine,
    };
    let wanted = Wanted {
        title: &title,
        build: a.build.as_deref(),
        discard_stale: !a.dry_run,
    };
    let prepared = update_fetch::prepare(&source, &game, &wanted, &mut |note| {
        if !quiet {
            eprintln!("gogo: note: {note}");
        }
    })
    .await;
    let mut plan = match prepared {
        Ok(Prepared::Update(p)) => p,
        Ok(Prepared::UpToDate(to)) => {
            if a.json {
                println!(
                    "{}",
                    serde_json::json!({ "gogid": gogid, "upToDate": true, "build": to })
                );
            } else if !quiet {
                eprintln!(
                    "gogo: {title} is up to date (build {}, {})",
                    to.build_id,
                    to.label()
                );
            }
            return Ok(cli::exit::OK);
        }
        Err(PrepareError::Refused(r)) => {
            eprintln!("gogo: {r}");
            return Ok(if r.usage {
                cli::exit::USAGE
            } else {
                cli::exit::DEPOT
            });
        }
        Err(PrepareError::Net(e)) => return Err(e.into()),
    };
    let snapshots = crate::auto_snapshots(a.no_snapshots)?;
    plan.autosnapshot = !plan.resume
        && matches!(
            gogo::linuxapp::snapshots::auto_skipped(&gogid, &game.dirs, &snapshots),
            Ok(None)
        );
    if !machine && !quiet {
        for l in update::plan_lines(&plan) {
            eprintln!("gogo: {l}");
        }
        if !plan.resume {
            match gogo::linuxapp::snapshots::auto_skipped(&gogid, &game.dirs, &snapshots) {
                Ok(None) => eprintln!("gogo: snapshot first: {}", plan.snapshot_label()),
                Ok(Some(why)) => eprintln!("gogo: no snapshot first: {why}"),
                Err(_) => {}
            }
        }
    }
    if a.dry_run {
        if a.json {
            println!("{}", serde_json::json!({ "dryRun": true, "plan": plan }));
        }
        return Ok(cli::exit::OK);
    }
    if !a.yes {
        if !interactive(machine) {
            eprintln!("gogo: updating a game needs consent: pass --yes");
            return Ok(cli::exit::USAGE);
        }
        // Taking DLC out asks with the saves warning again, and defaults to no
        // (design 19 §3.7's question).
        let (prompt, default) = match plan.saves_warning() {
            Some(w) => (
                format!(
                    "{w}. Update it now and remove {}?",
                    plan.removing
                        .iter()
                        .map(|d| d.title.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                false,
            ),
            None => ("update it now?".to_string(), true),
        };
        let go = crate::depot_progress::prompting(|| {
            dialoguer::Confirm::new()
                .with_prompt(prompt.clone())
                .default(default)
                .interact()
        })
        .unwrap_or(false);
        if !go {
            eprintln!("gogo: aborted");
            return Ok(cli::exit::USAGE);
        }
    }

    // `depot::run`'s DLC check needs the owned set and the catalog's titles.
    let installed_dlcs: Vec<u64> = plan.keeping().iter().map(|d| d.id).collect();
    let dlc_context = if installed_dlcs.is_empty() {
        DlcContext::default()
    } else {
        crate::phase(machine, "checking the game's DLC", async {
            Ok::<_, AppError>(DlcContext {
                owned: library::owned_ids(&ctx.http, &token).await?,
                catalog_dlcs: gogo::gog::catalog::detail(&ctx.http, &token, id)
                    .await?
                    .expanded_dlcs,
            })
        })
        .await?
    };
    let opts = update_fetch::depot_options(&plan, dlc_context, limit, a.disk_check);
    let to = &plan.to;
    let cancel = ctx.cancel.clone();
    {
        let c = cancel.clone();
        tokio::spawn(async move {
            let _ = tokio::signal::ctrl_c().await;
            c.cancel();
        });
    }
    let mode = depot_mode(a.json_progress, a.json);
    if matches!(mode, depot_progress::Mode::Human { .. }) {
        eprintln!(
            "gogo: switching {title}'s depot cache to build {}",
            to.build_id
        );
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<DepotEvent>();
    let free_space = ctx.free_space.clone();
    let fetch = async || {
        depot::run(
            session,
            id,
            &title,
            &opts,
            &tx,
            &cancel,
            free_space.as_ref(),
        )
        .await
        .map(|_| ())
    };
    let stop_token = cancel.clone();
    let stop = move || stop_token.is_cancelled();
    let act = depot_progress::Activity::new(mode);
    let live = depot_progress::Live::new(&mut rx, &act);
    let mut on_event = |ev: &ProgressEvent| {
        if !live.work(ev) {
            emit(ev, jp, quiet, &|l| live.note(l))
        }
    };
    let uopts = update::UpdateOptions {
        snapshots,
        ..Default::default()
    };
    let runner = update::update(&mut game, &plan, fetch, &uopts, &mut on_event, &stop);
    match live.drive(runner).await {
        Ok(out) => {
            if a.json {
                println!("{}", serde_json::to_string(&out).unwrap());
            } else if !quiet {
                for w in &out.warnings {
                    eprintln!("gogo: warning: {w}");
                }
                eprintln!(
                    "gogo: updated {title} from {} to {} (build {}): {} file(s) laid, {} \
                     removed; DLC kept: {}{}",
                    out.from.label(),
                    out.to.label(),
                    out.to.build_id,
                    out.laid,
                    out.removed,
                    if out.dlcs.is_empty() {
                        "none".to_string()
                    } else {
                        out.dlcs
                            .iter()
                            .map(|d| d.title.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    },
                    if out.dlcs_removed.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "; DLC removed: {}",
                            out.dlcs_removed
                                .iter()
                                .map(|d| d.title.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    }
                );
            }
            Ok(cli::exit::OK)
        }
        Err(e) => Ok(report(e)),
    }
}
