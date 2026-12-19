//! `account.sign_out` (design 26 §4.2): the card says what is removed, and the run
//! clears the token store and, with `purge_state`, what gogo recorded and cached
//! (design 02 §3).

use crate::core::SendChecked;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gogo::auth::sign_out::Purged;
use gogo::config::TokenStoreKind;
use gogo_contract::PlanFacts;
use gogo_gui_model::{
    Call, ErrorView, Plan, PlanHandle, PlanReply, PlanStep, Planned, Run, StepKind,
};

use super::install::digest;
use super::{CoreBackend, errors, text};

/// What the card was made for.
struct Agreed {
    purge: bool,
}

/// Why nothing else starts meanwhile.
pub(super) fn going() -> ErrorView {
    ErrorView::usage("Signing out", "Try again once it has finished.")
}

fn what(purged: Purged) -> &'static str {
    match purged {
        Purged::DownloadRecords => "download records",
        Purged::ProductCache => "product cache",
        Purged::VerifyCache => "verify cache",
        Purged::CometUsername => "user name kept for Comet",
        Purged::Covers => "cover pictures",
    }
}

fn card(store: TokenStoreKind, purge: bool, running: bool, home: Option<&str>) -> Plan {
    let step = |kind, text: String| PlanStep {
        kind,
        text,
        bytes: None,
    };
    let from = match store {
        TokenStoreKind::Keyring => "the system keyring",
        TokenStoreKind::File => "the token file",
    };
    let mut steps = vec![step(
        StepKind::Delete,
        format!("The stored sign-in in {from}"),
    )];
    if purge {
        steps.extend(Purged::ALL.into_iter().map(|p| {
            let path = text::shown(&p.path().display().to_string(), home);
            step(StepKind::Delete, format!("The {} ({path})", what(p)))
        }));
    }
    steps.push(step(
        StepKind::Info,
        "Games, downloads, saves, prefixes and settings stay.".to_string(),
    ));
    let warnings = running
        .then(|| "A running game keeps its own Galaxy sign-in until it exits.".to_string())
        .into_iter()
        .collect();
    Plan {
        verb: "Sign out".to_string(),
        title: if purge {
            "Sign out and delete local data?"
        } else {
            "Sign out?"
        }
        .to_string(),
        subject: String::new(),
        steps,
        download: None,
        disk_delta: None,
        free: None,
        warnings,
        reversible: !purge,
    }
}

impl CoreBackend {
    /// No job may outlive a sign-out, or write records a purge has deleted.
    fn refuse_sign_out(&self) -> Result<(), ErrorView> {
        if self.shared.signing_in.load(Ordering::Acquire) {
            return Err(ErrorView::usage(
                "A sign-in is under way",
                "Try again once it has finished.",
            ));
        }
        if self.downloads.holds_jobs() || self.installs.holds_jobs() || self.actions.holds_jobs() {
            return Err(ErrorView::usage(
                "Finish or cancel the queue first",
                "Signing out waits until no job is queued, running or paused.",
            ));
        }
        Ok(())
    }

    pub(super) fn plan_sign_out(&self, call: &Call, reply: PlanReply) {
        if let Err(e) = self.refuse_sign_out() {
            return reply.send_checked(Err(e));
        }
        let purge = call.bool("purge_state") == Some(true);
        let engine = Arc::clone(&self.shared.engine);
        self.shared.runtime.spawn(async move {
            // The CLI and a game's launcher start games behind the app's back.
            engine.forget_installed();
            let running = engine.any_starting()
                || engine
                    .installed()
                    .await
                    // Unknown: the warning does no harm.
                    .map_or(true, |games| games.values().any(|game| game.running));
            if reply.is_abandoned() {
                return;
            }
            let store = engine.config().auth.token_store;
            let plan = card(store, purge, running, errors::home().as_deref());
            reply.send_checked(Ok(Planned {
                inputs: digest(&(purge, running)),
                plan,
                facts: PlanFacts::changes(),
                handle: PlanHandle::new(Agreed { purge }),
            }));
        });
    }

    /// Returns at once: a keychain can wait for the user.
    pub(super) fn run_sign_out(&mut self, run: Run) -> Result<(), ErrorView> {
        let Some(Agreed { purge }) = run.into_plan().and_then(PlanHandle::take::<Agreed>) else {
            return Err(ErrorView::failed("This action can't run", "it has no plan"));
        };
        self.refuse_sign_out()?;
        if !self.shared.engine.start_sign_out() {
            return Err(going());
        }
        let shared = Arc::clone(&self.shared);
        let downloads = Arc::clone(&self.downloads);
        self.shared.runtime.spawn(async move {
            let done = shared.engine.sign_out(purge).await;
            let mut unread = None;
            if done.is_ok() && purge {
                unread = downloads.forget_records().err();
                if let Some(art) = &shared.art {
                    art.forget();
                }
            }
            shared.engine.end_sign_out();
            match done {
                Ok(left) => {
                    shared.refresh();
                    for (purged, e) in &left {
                        tracing::warn!(
                            "the {} not deleted: {}",
                            what(*purged),
                            errors::log_line(&e.to_string())
                        );
                    }
                    if !left.is_empty() {
                        shared.report(ErrorView::failed(
                            "Signed out, but not everything was deleted",
                            "gogo's log says what is left.",
                        ));
                    } else if let Some(e) = unread {
                        // The records held were cleared: they are the account's that was purged.
                        shared.report(e);
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "{}",
                        errors::log_line(&errors::view("Sign-out failed", &e).message)
                    );
                    shared.report(ErrorView::new(
                        "Auth",
                        "Sign-out failed",
                        "The stored sign-in could not be removed. You are still signed in.",
                        "Try again.",
                        "3",
                    ));
                }
            }
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use gogo::auth::TokenProvider;
    use gogo::gog::error::AuthError;
    use gogo_contract::{Value, actions};
    use tokio::sync::Semaphore;

    use gogo_gui_model::{
        Backend, DWELL, HOLD, InputEvent, Invocation, Modal, Model, Outcome, Press, SourceKey,
    };

    use super::super::account::Account;
    use super::super::tests::{SignedIn, field, gog, rig, value};
    use super::*;

    /// An account that can be signed out of, or can't.
    struct Switch {
        signed_in: AtomicBool,
        stuck: bool,
        /// Its store answers once this has a permit.
        answers: Semaphore,
    }

    impl Switch {
        fn new(stuck: bool) -> Arc<Self> {
            Arc::new(Switch {
                signed_in: AtomicBool::new(true),
                stuck,
                answers: Semaphore::new(Semaphore::MAX_PERMITS),
            })
        }

        /// One whose store doesn't answer yet.
        fn waiting() -> Arc<Self> {
            Arc::new(Switch {
                signed_in: AtomicBool::new(true),
                stuck: false,
                answers: Semaphore::new(0),
            })
        }
    }

    #[async_trait]
    impl Account for Switch {
        async fn session(&self) -> Result<Option<Arc<dyn TokenProvider>>, AuthError> {
            SignedIn(self.signed_in.load(Ordering::Acquire))
                .session()
                .await
        }

        async fn username(&self, session: &dyn TokenProvider) -> Result<Option<String>, AuthError> {
            SignedIn(true).username(session).await
        }

        async fn login(&self, _: zeroize::Zeroizing<String>) -> Result<(), AuthError> {
            unreachable!("no sign-in")
        }

        async fn sign_out(&self) -> Result<(), AuthError> {
            let _answer = self.answers.acquire().await;
            if self.stuck {
                return Err(AuthError::Store("a made-up refusal".into()));
            }
            self.signed_in.store(false, Ordering::Release);
            Ok(())
        }
    }

    async fn until(
        model: &mut Model<CoreBackend>,
        what: &str,
        done: impl Fn(&Model<CoreBackend>) -> bool,
    ) {
        let started = Instant::now();
        loop {
            model.pump();
            if done(model) {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "never {what}: {:?}",
                model.modal()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// A fresh press on the screen that is up, after it was shown long enough.
    fn press(model: &mut Model<CoreBackend>, input: &mut u64) -> Press {
        let ticket = model.modal().expect("a screen").ticket();
        let at = Duration::from_secs(*input);
        model.presented(ticket, InputEvent(*input), at);
        *input += 1;
        Press {
            event: InputEvent(*input),
            at: at + DWELL,
            repeat: false,
        }
    }

    /// Ask to sign out, and agree to what is asked.
    async fn sign_out(model: &mut Model<CoreBackend>, purge: bool) {
        let invocation = Invocation::new(actions::action("account.sign_out").expect("an action"))
            .arg("purge_state", Value::Bool(purge));
        model.invoke(&invocation, InputEvent(1));
        until(model, "a card", |m| {
            matches!(m.modal(), Some(Modal::PlanCard { .. }))
        })
        .await;
        let mut input = 2;
        let ticket = model.modal().expect("the card").ticket();
        let agreed = press(model, &mut input);
        assert_eq!(model.confirm(ticket, agreed), Outcome::Accepted);
        if purge {
            until(model, "the hold", |m| {
                matches!(m.modal(), Some(Modal::Strong { .. }))
            })
            .await;
            let ticket = model.modal().expect("the screen").ticket();
            let down = press(model, &mut input);
            model.hold_start(ticket, down);
            model.tick(down.at + HOLD);
        }
    }

    fn signed_in(model: &Model<CoreBackend>) -> Option<bool> {
        let key = SourceKey::new("account", &[]).expect("a source");
        model
            .value(&key)
            .map(|v| field(v, "signed_in") == &Value::Bool(true))
    }

    #[test]
    fn the_card_says_what_is_removed_and_what_stays() {
        let lines = |plan: &Plan| {
            plan.steps
                .iter()
                .map(|s| s.text.clone())
                .collect::<Vec<_>>()
        };
        let kept = "Games, downloads, saves, prefixes and settings stay.";
        let plain = card(TokenStoreKind::Keyring, false, false, None);
        crate::dialog::assert_kind_said_once(&plain);
        assert_eq!(
            lines(&plain),
            ["The stored sign-in in the system keyring", kept]
        );
        assert!(plain.reversible && plain.warnings.is_empty());
        assert_eq!(plain.title, "Sign out?");

        let purge = card(TokenStoreKind::File, true, true, Some("/nowhere"));
        crate::dialog::assert_kind_said_once(&purge);
        let said = lines(&purge);
        assert_eq!(said[0], "The stored sign-in in the token file");
        assert_eq!(said.last().map(String::as_str), Some(kept));
        for (line, what) in said[1..].iter().zip([
            "The download records (",
            "The product cache (",
            "The verify cache (",
            "The user name kept for Comet (",
            "The cover pictures (",
        ]) {
            assert!(line.starts_with(what), "{line}");
        }
        assert_eq!(said.len(), 2 + Purged::ALL.len());
        assert!(!purge.reversible);
        assert_eq!(
            purge.warnings,
            ["A running game keeps its own Galaxy sign-in until it exits."]
        );
    }

    #[test]
    fn a_folder_of_the_purge_is_shown_from_home_or_not_at_all() {
        let state = Purged::DownloadRecords.path();
        let home = state.parent().expect("a folder").display().to_string();
        let shown = card(TokenStoreKind::File, true, false, Some(&home));
        assert!(
            shown.steps[1].text.ends_with("(~/state.json)"),
            "{}",
            shown.steps[1].text
        );
        let hidden = card(TokenStoreKind::File, true, false, Some("/nowhere/else"));
        assert!(
            hidden.steps[1].text.ends_with("(custom path)"),
            "{}",
            hidden.steps[1].text
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn signing_out_empties_the_sources_and_purges_only_when_asked() {
        let home = super::super::tests::scratch();
        let home = gogo::state::set_test_home(home.path().to_path_buf());
        for purge in [false, true] {
            // Nothing of this machine's is at stake below.
            assert!(Purged::ALL.iter().all(|p| p.path().starts_with(&home)));
            let purged = [
                "state.json",
                "cache/products/10.json",
                "cache/verify-cache/10-base-a.xml",
                "comet/username",
                "gui-cache/10-cover-00ff.jpg",
            ];
            let kept = ["config.toml", "gui/active-skin", "games/10/save"];
            for name in purged.iter().chain(&kept) {
                let file = home.join(name);
                std::fs::create_dir_all(file.parent().expect("a folder")).expect("made");
                std::fs::write(file, "{}").expect("written");
            }
            let server = gog().await;
            let mut rig = rig(&server, Switch::new(false));
            let account = value(&mut rig.model, "account", &[]).await;
            assert_eq!(field(&account, "signed_in"), &Value::Bool(true));
            let library = value(&mut rig.model, "library", &[]).await;
            assert!(matches!(&library, Value::List(games) if !games.is_empty()));

            sign_out(&mut rig.model, purge).await;

            until(&mut rig.model, "signed out", |m| {
                let key = SourceKey::new("library", &[]).expect("a source");
                signed_in(m) == Some(false) && m.value(&key) == Some(&Value::List(Vec::new()))
            })
            .await;
            assert!(!rig.engine.signed_in());
            assert!(rig.model.modal().is_none(), "{:?}", rig.model.modal());
            for name in purged {
                assert_eq!(home.join(name).exists(), !purge, "{name}");
            }
            for name in kept {
                assert!(home.join(name).is_file(), "{name}");
            }
        }
    }

    /// The error screen once it is up.
    async fn error_of(model: &mut Model<CoreBackend>) -> ErrorView {
        until(model, "an error", |m| {
            matches!(m.modal(), Some(Modal::Error { .. }))
        })
        .await;
        let Some(Modal::Error { error, .. }) = model.modal() else {
            unreachable!("just seen");
        };
        error.clone()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_sign_out_starts_while_a_sign_in_is_under_way() {
        let home = super::super::tests::scratch();
        let home = gogo::state::set_test_home(home.path().to_path_buf());
        assert!(Purged::ALL.iter().all(|p| p.path().starts_with(&home)));
        let server = gog().await;
        let mut rig = rig(&server, Switch::new(false));
        value(&mut rig.model, "account", &[]).await;
        rig.model
            .backend()
            .shared
            .signing_in
            .store(true, Ordering::Release);

        let invocation = Invocation::new(actions::action("account.sign_out").expect("an action"))
            .arg("purge_state", Value::Bool(false));
        rig.model.invoke(&invocation, InputEvent(1));
        let error = error_of(&mut rig.model).await;
        assert_eq!(error.title, "A sign-in is under way");
        assert!(rig.engine.signed_in() && !rig.engine.signing_out());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_sign_in_starts_while_a_sign_out_is_going() {
        let home = super::super::tests::scratch();
        let home = gogo::state::set_test_home(home.path().to_path_buf());
        assert!(Purged::ALL.iter().all(|p| p.path().starts_with(&home)));
        let server = gog().await;
        let mut rig = rig(&server, Switch::waiting());
        value(&mut rig.model, "account", &[]).await;
        let backend = rig.model.backend();
        // Not going: the usual answer (here, that this account is signed in).
        assert_eq!(
            backend.refuse_sign_in().map(|e| e.title),
            Some("Already signed in".to_owned())
        );
        // Clearing, or purging: the answer is that it is going.
        assert!(rig.engine.start_sign_out());
        let refused = backend.refuse_sign_in().expect("refused");
        assert_eq!(refused, going());
        assert!(!backend.shared.signing_in.load(Ordering::Acquire));
        rig.engine.end_sign_out();
        assert_ne!(backend.refuse_sign_in(), Some(going()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_sign_out_that_fails_says_so_and_deletes_nothing() {
        let home = super::super::tests::scratch();
        let home = gogo::state::set_test_home(home.path().to_path_buf());
        assert!(Purged::ALL.iter().all(|p| p.path().starts_with(&home)));
        let records = Purged::DownloadRecords.path();
        std::fs::create_dir_all(&home).expect("made");
        std::fs::write(&records, "{}").expect("written");
        let server = gog().await;
        let mut rig = rig(&server, Switch::new(true));
        value(&mut rig.model, "account", &[]).await;

        sign_out(&mut rig.model, true).await;

        until(&mut rig.model, "an error", |m| {
            matches!(m.modal(), Some(Modal::Error { .. }))
        })
        .await;
        let Some(Modal::Error { error, .. }) = rig.model.modal() else {
            unreachable!("just seen");
        };
        assert_eq!(error.title, "Sign-out failed");
        assert!(!error.message.contains("made-up"), "{}", error.message);
        assert!(rig.engine.signed_in() && !rig.engine.signing_out());
        assert_eq!(signed_in(&rig.model), Some(true));
        assert!(records.is_file());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn closing_the_app_waits_for_a_sign_out() {
        let home = super::super::tests::scratch();
        let home = gogo::state::set_test_home(home.path().to_path_buf());
        assert!(Purged::ALL.iter().all(|p| p.path().starts_with(&home)));
        let records = Purged::DownloadRecords.path();
        std::fs::create_dir_all(&home).expect("made");
        std::fs::write(&records, "{}").expect("written");
        let server = gog().await;
        let account = Switch::waiting();
        let mut rig = rig(&server, Arc::clone(&account) as Arc<dyn Account>);
        value(&mut rig.model, "account", &[]).await;
        let backend = rig.model.backend();
        let (actions, downloads, installs) =
            (backend.actions(), backend.downloads(), backend.installs());

        sign_out(&mut rig.model, true).await;
        let engine = Arc::clone(&rig.engine);
        until(&mut rig.model, "under way", |_| engine.signing_out()).await;
        // A store nobody answers is given up on.
        engine.finish_sign_out(Duration::from_millis(20)).await;
        assert!(engine.signing_out() && records.is_file());
        // `job.resume` and `job.retry` don't go through a run.
        assert!(rig.model.backend().restart_refused().is_some());

        let closing = tokio::spawn(async move {
            super::super::shutdown(&actions, &downloads, &installs).await;
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!closing.is_finished(), "it waits");
        account.answers.add_permits(1);
        tokio::time::timeout(Duration::from_secs(20), closing)
            .await
            .expect("closed")
            .expect("no panic");
        assert!(!records.exists(), "the purge was done");
        assert!(!engine.signing_out());
        assert!(rig.model.backend().restart_refused().is_none());
    }
}
