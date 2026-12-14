//! The `apps`, `updates`, `runtimes` and `renderers` sources: what is set up on this
//! machine, whoever is signed in and with no network.

use gogo::gog::catalog::Os;
use gogo::macapp::catalog;
use gogo_contract::Value;

use super::engine::{Engine, Read, record, summary, unread_installed};
use super::local::{Built, Installed, Machine, Shelved};
use super::values::{line, list, map, num, opt, os_word, str};
use gogo_gui_model::ErrorView;

/// What a runtime given by its folder is called: the folder is not shown.
const CUSTOM_RUNTIME: &str = "custom path";

/// The newest release of a catalog entry: only asking its publisher would tell.
const NOT_CHECKED: &str = "not checked";

pub(super) struct Game<'a> {
    pub id: u64,
    pub title: String,
    built: &'a Built,
}

impl Engine {
    pub(super) async fn apps(&self) -> Result<Value, ErrorView> {
        let (installed, machine) = self.here().await?;
        Ok(list(self.by_title(&installed).into_iter().map(|g| {
            let b = g.built;
            let runtime = match &b.runtime {
                Some(r) => r.as_str(),
                None if b.custom_runtime => CUSTOM_RUNTIME,
                None => "",
            };
            map([
                ("game", record(summary(g.id, &g.title, &machine))),
                (
                    "entry_kind",
                    str(if b.linux { "menu" } else { "app_bundle" }),
                ),
                ("runtime", line(runtime)),
                ("renderer", line(b.renderer.as_deref().unwrap_or_default())),
                ("dlc", num(b.dlc_count as u64)),
                ("size", num(b.bytes)),
                ("last_launch", opt(b.last_played.map(Value::Num))),
            ])
        })))
    }

    /// The games whose cached builds list has a newer build, then those nothing was
    /// ever read about, so that an empty list means every game was checked. What an
    /// update downloads and removes is known only after a check of this session.
    pub(super) async fn updates(&self) -> Result<Value, ErrorView> {
        let (installed, machine) = self.here().await?;
        let games = self.by_title(&installed);
        let row = |g: &Game<'_>, from: &str, to: Option<&str>| {
            let found = g.built.found.as_ref();
            map([
                ("game", record(summary(g.id, &g.title, &machine))),
                ("from", line(from)),
                ("to", line(to.unwrap_or_default())),
                (
                    "state",
                    str(if to.is_some() {
                        "available"
                    } else {
                        "not_checked"
                    }),
                ),
                ("size", opt(found.map(|f| num(f.size)))),
                (
                    "removes_dlc",
                    Value::Bool(found.is_some_and(|f| f.removes_dlc)),
                ),
            ])
        };
        let newer = games.iter().filter_map(|g| {
            let (from, to) = g.built.update.as_ref()?;
            Some(row(g, from, Some(to)))
        });
        let unchecked = games.iter().filter_map(|g| {
            let from = g.built.unchecked.as_ref()?;
            Some(row(g, from, None))
        });
        Ok(list(newer.chain(unchecked)))
    }

    /// The installed games give `used_by` its titles, nothing more: the shelves show
    /// even when they cannot be read, and the failure is said.
    pub(super) async fn catalog(&self, renderers: bool) -> Read {
        let mut failures = Vec::new();
        let installed = self.installed().await.unwrap_or_else(|e| {
            failures.push(unread_installed(&e));
            Default::default()
        });
        let machine = Machine {
            built: (*installed).clone(),
            ..Machine::default()
        };
        let os = match catalog::Os::current() {
            catalog::Os::Macos => Os::Mac,
            catalog::Os::Linux => Os::Linux,
        };
        let shelves = list(self.shelf(renderers).await.into_iter().map(|entry| {
            let used_by = entry.used_by.iter().map(|&id| {
                let title = installed.get(&id).and_then(|b| b.title.clone());
                let title = title.or_else(|| self.known_title(id));
                let title = title.unwrap_or_else(|| id.to_string());
                record(summary(id, &title, &machine))
            });
            let latest = entry
                .pinned
                .as_deref()
                .map_or_else(|| str(NOT_CHECKED), line);
            let latest_cached = latest_cached(&entry);
            map([
                ("id", line(&entry.id)),
                ("latest", latest),
                ("latest_cached", opt(latest_cached.map(Value::Bool))),
                ("cached", list(entry.cached.iter().map(|v| line(v)))),
                ("used_by", list(used_by)),
                ("os", os_word(os)),
            ])
        }));
        (shelves, failures)
    }

    /// The installed games, and the machine as it concerns them.
    pub(super) async fn here(&self) -> Result<(std::sync::Arc<Installed>, Machine), ErrorView> {
        let installed = self.installed().await.map_err(|e| unread_installed(&e))?;
        let mut machine = self.records(installed.keys().copied().collect()).await?;
        self.add_listed(&mut machine);
        machine.built = (*installed).clone();
        Ok((installed, machine))
    }

    /// By title, as the records or else the library have it.
    pub(super) fn by_title<'a>(&self, installed: &'a Installed) -> Vec<Game<'a>> {
        let mut games: Vec<Game<'a>> = installed
            .iter()
            .map(|(&id, built)| Game {
                id,
                title: built
                    .title
                    .clone()
                    .or_else(|| self.known_title(id))
                    .unwrap_or_else(|| id.to_string()),
                built,
            })
            .collect();
        games.sort_by_cached_key(|g| (g.title.to_lowercase(), g.id));
        games
    }
}

/// Whether installing the latest would fetch nothing; `None` when that isn't known.
fn latest_cached(entry: &Shelved) -> Option<bool> {
    if entry.cached.is_empty() {
        return Some(false);
    }
    let pinned = entry.pinned.as_ref()?;
    Some(entry.cached.contains(pinned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whether_the_latest_is_here_is_said_only_when_known() {
        let ask = |cached: &[&str], pinned: Option<&str>| {
            latest_cached(&Shelved {
                id: "a-runtime".to_string(),
                cached: cached.iter().map(|v| v.to_string()).collect(),
                pinned: pinned.map(str::to_string),
                used_by: Vec::new(),
            })
        };
        assert_eq!(ask(&[], Some("2")), Some(false));
        assert_eq!(ask(&[], None), Some(false));
        assert_eq!(ask(&["1"], Some("2")), Some(false));
        assert_eq!(ask(&["1", "2"], Some("2")), Some(true));
        assert_eq!(ask(&["1"], None), None);
    }
}
