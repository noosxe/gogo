use super::*;

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 86_400;

fn dead(_: u32, _: &str) -> bool {
    false
}

fn alive(_: u32, _: &str) -> bool {
    true
}

struct Fixture {
    dir: tempfile::TempDir,
    sessions: Sessions,
    logs: PathBuf,
}

/// Games 7 and 8 set up, with install id `a`.
fn fixture() -> Fixture {
    let dir = crate::test_util::private_tmp();
    let logs = dir.path().join("logs");
    let games = dir.path().join("games");
    let sessions = Sessions::at(dir.path().join("state").join(STORE), &logs, &games);
    for id in [7, 8] {
        let root = games.join(id.to_string());
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("launch.conf"), "").unwrap();
        std::fs::write(root.join(INSTALL_ID), "a\n").unwrap();
    }
    // An empty store, in its private dir.
    sessions.change(|_| Ok(((), true))).unwrap();
    Fixture {
        dir,
        sessions,
        logs,
    }
}

impl Fixture {
    /// Game `gogid`'s file, last changed just now.
    fn write(&self, gogid: u64, text: &str) {
        let dir = self.logs.join(gogid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(SESSIONS);
        std::fs::write(&path, text).unwrap();
        // As the launcher makes it, whatever the umask.
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        self.touch(gogid, NOW);
    }

    /// Game `gogid`'s file replaced by another one (as by a rename over it).
    fn replace(&self, gogid: u64, text: &str) {
        let dir = self.logs.join(gogid.to_string());
        let next = dir.join("next");
        std::fs::write(&next, text).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::rename(&next, dir.join(SESSIONS)).unwrap();
        self.touch(gogid, NOW);
    }

    fn touch(&self, gogid: u64, at: i64) {
        let path = self.logs.join(gogid.to_string()).join(SESSIONS);
        let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(at as u64);
        std::fs::File::options()
            .append(true)
            .open(path)
            .unwrap()
            .set_modified(t)
            .unwrap();
    }

    fn ingest_as(&self, signed: Signed, alive: fn(u32, &str) -> bool) -> Ingested {
        self.sessions
            .ingest_with(signed, false, NOW, &alive)
            .unwrap()
    }

    /// With reporting on, signed in as 42.
    fn ingest_on(&self) -> Ingested {
        self.sessions
            .ingest_with(Signed::In(42), true, NOW, &dead)
            .unwrap()
    }

    fn ingest_off(&self) -> Ingested {
        self.sessions
            .ingest_with(Signed::In(42), false, NOW, &dead)
            .unwrap()
    }

    /// Game `gogid`'s file, with `text` added (as the launcher appends).
    fn append(&self, gogid: u64, text: &str) {
        use std::io::Write;
        let path = self.logs.join(gogid.to_string()).join(SESSIONS);
        std::fs::File::options()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
        self.touch(gogid, NOW);
    }

    fn stored(&self) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(self.store()).unwrap()).unwrap()
    }

    fn ingest(&self, signed_in: Option<u64>, alive: fn(u32, &str) -> bool) -> Ingested {
        self.ingest_as(signed_in.map_or(Signed::Out, Signed::In), alive)
    }

    /// Game 7's sessions, by run.
    fn seven(&self) -> BTreeMap<String, Session> {
        self.sessions
            .all()
            .into_iter()
            .filter_map(|(k, v)| Some((k.strip_prefix("7/")?.to_string(), v)))
            .collect()
    }

    fn store(&self) -> &Path {
        &self.sessions.store
    }
}

/// A start record of a launcher 21 with reporting on.
fn start(run: &str, wall: i64, account: &str, clock: &str) -> String {
    stamped(run, wall, account, clock, " on")
}

/// A start record with `stamp` after its clock (`""`: a launcher 20).
fn stamped(run: &str, wall: i64, account: &str, clock: &str, stamp: &str) -> String {
    format!("S {run} {wall} 4242 99 {account} {clock}{stamp}\n")
}

/// A session: run `a-<n>-1` from `wall`, `secs` long, by account 42.
fn played(n: u32, wall: i64, secs: u64) -> String {
    played_by(n, wall, secs, "42")
}

fn played_by(n: u32, wall: i64, secs: u64, account: &str) -> String {
    let run = format!("a-{n}-1");
    start(&run, wall, account, "mono:1000") + &format!("E {run} mono:{}\n", 1000 + secs)
}

fn skip(s: &Session) -> Skip {
    match s.state {
        State::Skipped(s) => s,
        other => panic!("not skipped: {other:?}"),
    }
}

#[test]
fn an_ended_session_is_ingested_as_reporting_off() {
    let f = fixture();
    let wall = NOW - 3600;
    f.write(7, &played(1, wall, 3600));
    assert_eq!(f.ingest(None, dead).new, 1);
    assert_eq!(
        f.sessions.all().get("7/a-1-1"),
        Some(&Session {
            gogid: 7,
            started: wall,
            secs: 3600,
            account: Some(42),
            account_inferred: false,
            state: State::Skipped(Skip::ReportingOff),
            clock: Some(ClockKind::Mono),
            send: None,
        })
    );
}

#[test]
fn a_session_is_ingested_once() {
    let f = fixture();
    f.write(7, &played(1, NOW - 100, 60));
    assert_eq!(f.ingest(None, dead).new, 1);
    assert_eq!(f.ingest(None, dead), Ingested::default());
    assert_eq!(f.sessions.all().len(), 1);
}

#[test]
fn the_same_run_of_two_games_is_two_sessions() {
    let f = fixture();
    f.write(7, &played(1, NOW - 100, 60));
    f.write(8, &played(1, NOW - 100, 60));
    assert_eq!(f.ingest(None, dead).new, 2);
    let all = f.sessions.all();
    assert_eq!((all["7/a-1-1"].gogid, all["8/a-1-1"].gogid), (7, 8));
}

#[test]
fn a_kept_session_is_not_changed_by_a_later_read() {
    let f = fixture();
    f.write(7, &played(1, NOW - 1000, 60));
    f.ingest(Some(1), dead);
    // Another file: read again from its start, and only the new run is taken.
    f.replace(7, &(played(1, NOW - 1000, 600) + &played(2, NOW - 300, 60)));
    assert_eq!(f.ingest(Some(1), dead).new, 1);
    let all = f.seven();
    assert_eq!((all["a-1-1"].secs, all["a-2-1"].secs), (60, 60));
}

#[test]
fn a_replaced_file_is_read_from_its_start() {
    let f = fixture();
    f.write(7, &played(1, NOW - 1000, 60));
    f.ingest(None, dead);
    // Longer than the offset, with a new run before it.
    f.replace(7, &(played(2, NOW - 900, 60) + &played(3, NOW - 800, 60)));
    assert_eq!(f.ingest(None, dead).new, 2);
}

#[test]
fn a_file_now_shorter_than_the_offset_is_read_from_its_start() {
    let f = fixture();
    f.write(7, &(played(1, NOW - 1000, 60) + &played(2, NOW - 900, 60)));
    f.ingest(None, dead);
    f.write(7, &played(3, NOW - 800, 60));
    assert_eq!(f.ingest(None, dead).new, 1);
    assert!(f.seven().contains_key("a-3-1"));
}

#[test]
fn a_start_without_an_account_takes_the_signed_in_one_and_says_so() {
    let f = fixture();
    f.write(
        7,
        &(start("a-1-1", NOW - 100, "-", "boot:10") + "E a-1-1 boot:70\n"),
    );
    f.ingest(Some(43), dead);
    let s = &f.seven()["a-1-1"];
    assert_eq!((s.account, s.account_inferred), (Some(43), true));
    // Signed out: none, and nothing inferred.
    let f = fixture();
    f.write(
        7,
        &(start("a-1-1", NOW - 100, "-", "boot:10") + "E a-1-1 boot:70\n"),
    );
    f.ingest(None, dead);
    let s = &f.seven()["a-1-1"];
    assert_eq!((s.account, s.account_inferred), (None, false));
}

#[test]
fn a_start_without_an_account_waits_while_the_sign_in_is_not_known() {
    let f = fixture();
    let text = start("a-1-1", NOW - 100, "-", "boot:10") + "E a-1-1 boot:70\n";
    f.write(7, &(text.clone() + &played(2, NOW - 300, 100)));
    let found = f.ingest_as(Signed::Unknown, dead);
    assert_eq!((found.new, found.open), (1, 1));
    assert!(!f.seven().contains_key("a-1-1"));
    f.ingest_as(Signed::In(43), dead);
    let s = &f.seven()["a-1-1"];
    assert_eq!((s.account, s.account_inferred), (Some(43), true));
}

#[test]
fn the_start_records_account_wins_over_the_signed_in_one() {
    let f = fixture();
    f.write(7, &played(1, NOW - 100, 60));
    f.ingest(Some(43), dead);
    let s = &f.seven()["a-1-1"];
    assert_eq!((s.account, s.account_inferred), (Some(42), false));
}

#[test]
fn a_game_still_running_is_live_and_not_kept() {
    let f = fixture();
    f.write(7, &start("a-1-1", NOW - 100, "42", "mono:0"));
    f.touch(7, NOW - 3600);
    let found = f.ingest(None, alive);
    assert_eq!((found.new, found.live, found.open), (0, 1, 1));
    assert!(f.sessions.all().is_empty());
    f.write(
        7,
        &(start("a-1-1", NOW - 100, "42", "mono:0") + "E a-1-1 mono:90\n"),
    );
    assert_eq!(f.ingest(None, alive).new, 1);
}

#[test]
fn a_start_whose_launcher_is_gone_waits_then_is_kept_as_an_orphan() {
    let f = fixture();
    f.write(7, &start("a-1-1", NOW - 100, "42", "mono:0"));
    // Just written: its end may still come.
    let found = f.ingest(None, dead);
    assert_eq!((found.new, found.open), (0, 1));
    assert!(f.sessions.all().is_empty());
    // Still for a while: settled, counting nothing.
    f.touch(7, NOW - ORPHAN_AFTER - 1);
    assert_eq!(f.ingest(None, dead).new, 1);
    let s = &f.seven()["a-1-1"];
    assert_eq!((skip(s), s.secs), (Skip::Orphan, 0));
}

#[test]
fn a_game_that_never_ran_is_dropped() {
    let f = fixture();
    f.write(
        7,
        &(start("a-1-1", NOW - 100, "42", "mono:0") + "X a-1-1\n"),
    );
    let found = f.ingest(None, dead);
    assert_eq!((found.new, found.passed), (0, 1));
    assert!(f.sessions.all().is_empty());
}

#[test]
fn an_unended_last_line_is_left_for_the_next_read() {
    let f = fixture();
    let whole = played(1, NOW - 100, 60);
    f.write(7, &whole[..whole.len() - 1]);
    let found = f.ingest(None, dead);
    assert_eq!((found.new, found.open), (0, 1));
    f.write(7, &whole);
    assert_eq!(f.ingest(None, dead).new, 1);
    assert_eq!(f.seven()["a-1-1"].secs, 60);
}

#[test]
fn lines_that_are_not_records_are_skipped() {
    let f = fixture();
    let long = format!("a-{}", "1".repeat(MAX_RUN));
    let text = format!(
        "garbage\nS too few\nS a-1-2 x 1 1 - mono:0\nS a-1-3 1 1 1 - tsc:5\n{}E {long} mono:9\n",
        start(&long, NOW - 100, "42", "mono:0")
    ) + &played(1, NOW - 100, 60);
    f.write(7, &text);
    assert_eq!(f.ingest(None, dead).new, 1);
    assert_eq!(f.sessions.all().len(), 1);
}

#[test]
fn a_record_after_a_torn_one_is_read_whole() {
    let f = fixture();
    // As the launcher writes them: each on a new line.
    let torn = "\nS a-1-1 1799999";
    let next = played(2, NOW - 100, 60).replace("\nE", "\n\nE");
    f.write(7, &format!("{torn}\n{next}"));
    let found = f.ingest(None, dead);
    assert_eq!(found.new, 1);
    assert!(f.seven().contains_key("a-2-1"));
}

#[test]
fn the_first_end_of_a_run_counts() {
    let f = fixture();
    f.write(7, &(played(1, NOW - 100, 60) + "E a-1-1 mono:1090\n"));
    f.ingest(None, dead);
    assert_eq!(f.seven()["a-1-1"].secs, 60);
}

#[test]
fn sessions_past_a_bound_are_not_counted() {
    let f = fixture();
    let text = [
        played(1, NOW - 30 * DAY, MAX_SECS + 1),
        played(2, NOW - 20 * DAY, MAX_SECS),
        start("a-7-1", NOW - 40 * DAY, "42", "mono:0") + "E a-7-1 boot:60\n",
        start("a-8-1", NOW - 41 * DAY, "42", "mono:100") + "E a-8-1 mono:60\n",
        start("a-9-1", NOW - 42 * DAY, "42", "mono:100") + "E a-9-1 bad\n",
    ]
    .concat();
    f.write(7, &text);
    assert_eq!(f.ingest(None, dead).new, 5);
    let all = f.seven();
    for (run, s) in [
        ("a-1-1", Skip::TooLong),
        ("a-2-1", Skip::ReportingOff),
        ("a-7-1", Skip::BadClock),
        ("a-8-1", Skip::BadClock),
        ("a-9-1", Skip::BadClock),
    ] {
        assert_eq!(skip(&all[run]), s, "{run}");
    }
    assert_eq!(all["a-8-1"].secs, 0);
}

#[test]
fn sessions_ending_ahead_are_passed_over() {
    let f = fixture();
    let text = [
        // Long ago: taken.
        played(2, NOW - 400 * DAY, 60),
        // Ends past now and the slack; just at it.
        played(3, NOW - 100, 401),
        start("a-4-1", NOW + 240, "42", "mono:1000") + "E a-4-1 mono:1060\n",
    ]
    .concat();
    f.write(7, &text);
    let found = f.ingest(None, dead);
    assert_eq!((found.new, found.passed), (2, 1));
    let all = f.seven();
    assert_eq!(all.keys().collect::<Vec<_>>(), ["a-2-1", "a-4-1"]);
}

#[test]
fn short_sessions_are_passed_over_not_stored() {
    for secs in [0, 2, MIN_SECS - 1] {
        let f = fixture();
        let text: String = (0..2000)
            .map(|n| played(n, NOW - 10 * DAY + i64::from(n) * 100, secs))
            .collect();
        f.write(7, &text);
        f.write(8, &played(1, NOW - 100, MIN_SECS));
        let found = f.ingest(None, dead);
        assert_eq!((found.new, found.passed), (1, 2000), "{secs}");
        assert_eq!(f.sessions.all().keys().collect::<Vec<_>>(), ["8/a-1-1"]);
    }
}

#[test]
fn a_line_of_spaces_is_no_record() {
    let f = fixture();
    let spaces = " ".repeat(MAX_READ - 1000);
    f.write(7, &(spaces + "\n" + &played(1, NOW - 100, 60)));
    assert_eq!(f.ingest(None, dead).new, 1);
}

#[test]
fn a_game_played_for_23_hours_is_live_and_its_end_is_read_later() {
    let f = fixture();
    let open = start("a-1-1", NOW - 23 * 3600, "42", "mono:0");
    f.write(7, &open);
    let found = f.ingest(None, alive);
    assert_eq!((found.live, found.open, found.passed), (1, 1, 0));
    // The end comes with the next read.
    f.write(7, &(open + "E a-1-1 mono:82800\n"));
    assert_eq!(f.ingest(None, alive).new, 1);
    assert_eq!(f.seven()["a-1-1"].secs, 82_800);
}

#[test]
fn runs_are_only_what_a_launcher_writes() {
    for run in ["a-1-1", "0f-1700000000-42", "--1-1"] {
        assert!(run_ok(run), "{run}");
    }
    for run in [
        "",
        "a",
        "a-1",
        "A-1-1",
        "g-1-1",
        "a-1-x",
        "a-1-1-1",
        "a\u{1}-1-1",
        "a b-1-1",
        "---1",
    ] {
        assert!(!run_ok(run), "{run:?}");
    }
}

#[test]
fn an_overlong_line_is_passed_and_the_file_read_on() {
    let f = fixture();
    let long = "x".repeat(MAX_READ + 10);
    f.write(7, &(long.clone() + "\n" + &played(1, NOW - 100, 60)));
    assert!(f.ingest(None, dead).capped);
    let found = f.ingest(None, dead);
    assert_eq!((found.new, found.capped), (1, false));
}

#[test]
fn a_game_not_set_up_by_gogo_is_not_read() {
    let f = fixture();
    // A game dir without the launcher's config.
    let root = f.dir.path().join("games/9");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(INSTALL_ID), "a\n").unwrap();
    f.write(9, &played(1, NOW - 100, 60));
    assert_eq!(f.ingest(None, dead), Ingested::default());
    assert!(f.sessions.all().is_empty());
}

#[test]
fn a_session_overlapping_one_kept_is_not_counted() {
    let f = fixture();
    f.write(7, &played(1, NOW - 1000, 600));
    f.ingest(None, dead);
    // Starts inside the first; shares 2 s with its end; starts as the last ends.
    f.write(
        7,
        &(played(1, NOW - 1000, 600)
            + &played(2, NOW - 700, 60)
            + &played(3, NOW - 402, 60)
            + &played(4, NOW - 342, 60)),
    );
    f.ingest(None, dead);
    let all = f.seven();
    assert_eq!(skip(&all["a-2-1"]), Skip::Overlaps);
    assert_eq!(skip(&all["a-3-1"]), Skip::ReportingOff);
    assert_eq!(skip(&all["a-4-1"]), Skip::ReportingOff);
    // Another game's time doesn't overlap.
    f.write(8, &played(5, NOW - 900, 60));
    f.ingest(None, dead);
    assert_eq!(skip(&f.sessions.all()["8/a-5-1"]), Skip::ReportingOff);
}

#[test]
fn a_long_session_that_is_not_the_nearest_still_overlaps() {
    // Counted sessions a newer gogo kept may overlap each other: a 10 h one, and a short
    // one starting later, the nearest by start to what comes next.
    let f = fixture();
    let t = NOW - 20 * 3600;
    let newer = |started: i64, secs: u64| {
        serde_json::json!({
            "gogid": 7, "started": started, "secs": secs, "account": 42,
            "state": { "state": "queued", "at": 1 }
        })
    };
    let raw = serde_json::json!({
        "sessions": { "7/a-8-1": newer(t, 10 * 3600), "7/a-9-1": newer(t + 3600, 60) },
        "games": { "7": { "offset": 0 }, "8": { "offset": 0 } }
    });
    std::fs::write(f.store(), serde_json::to_vec(&raw).unwrap()).unwrap();
    // After both starts, inside the long one alone.
    f.write(7, &played(1, t + 5 * 3600, 600));
    assert_eq!(f.ingest(None, dead).new, 1);
    assert_eq!(skip(&f.seven()["a-1-1"]), Skip::Overlaps);
}

#[test]
fn a_session_kept_earlier_in_the_same_read_is_overlapped() {
    let f = fixture();
    f.write(
        7,
        &(played(1, NOW - 3000, 1200) + &played(2, NOW - 2400, 600)),
    );
    assert_eq!(f.ingest(None, dead).new, 2);
    let all = f.seven();
    assert_eq!(skip(&all["a-1-1"]), Skip::ReportingOff);
    assert_eq!(skip(&all["a-2-1"]), Skip::Overlaps);
}

#[test]
fn a_long_evening_and_the_next_day_both_count() {
    let f = fixture();
    let morning = NOW - 2 * DAY;
    f.write(
        7,
        &(played(1, morning, 14 * 3600) + &played(2, morning + DAY, 12 * 3600)),
    );
    f.ingest(None, dead);
    let all = f.seven();
    assert_eq!(skip(&all["a-1-1"]), Skip::ReportingOff);
    assert_eq!(skip(&all["a-2-1"]), Skip::ReportingOff);
}

#[test]
fn only_a_game_dirs_own_install_is_read() {
    let f = fixture();
    f.write(
        8,
        &(start("b-1-1", NOW - 100, "42", "mono:0") + "E b-1-1 mono:60\n"),
    );
    f.write(7, &played(1, NOW - 100, 60));
    let stray = f.logs.join("notes");
    std::fs::create_dir_all(&stray).unwrap();
    std::fs::write(stray.join(SESSIONS), played(2, NOW - 100, 60)).unwrap();
    let found = f.ingest(None, dead);
    assert_eq!((found.new, found.passed), (1, 1));
    assert_eq!(f.sessions.all().keys().collect::<Vec<_>>(), ["7/a-1-1"]);
}

#[test]
fn a_game_dir_without_an_install_id_takes_runs_without_one() {
    let f = fixture();
    std::fs::remove_file(f.dir.path().join("games/7").join(INSTALL_ID)).unwrap();
    let text =
        start("--5-1", NOW - 100, "42", "mono:0") + "E --5-1 mono:60\n" + &played(1, NOW - 50, 10);
    f.write(7, &text);
    let found = f.ingest(None, dead);
    assert_eq!((found.new, found.passed), (1, 1));
    assert!(f.seven().contains_key("--5-1"));
}

#[test]
fn a_bloated_file_does_not_hold_another_game_back_and_is_read_on() {
    let f = fixture();
    let junk = "x".repeat(1000) + "\n";
    let lines = MAX_READ / junk.len() + 10;
    f.write(7, &(junk.repeat(lines) + &played(1, NOW - 100, 60)));
    f.write(8, &played(2, NOW - 100, 60));
    let first = f.ingest(None, dead);
    assert!(first.capped);
    assert_eq!(f.sessions.all().keys().collect::<Vec<_>>(), ["8/a-2-1"]);
    let next = f.ingest(None, dead);
    assert_eq!((next.new, next.capped), (1, false));
    assert!(f.seven().contains_key("a-1-1"));
}

#[test]
fn a_session_file_through_a_link_is_not_read() {
    let f = fixture();
    let elsewhere = f.dir.path().join("elsewhere");
    std::fs::write(&elsewhere, played(1, NOW - 100, 60)).unwrap();
    let dir = f.logs.join("7");
    std::fs::create_dir_all(&dir).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join(SESSIONS)).unwrap();
    assert_eq!(f.ingest(None, dead).new, 0);
}

#[test]
fn a_session_file_others_can_write_is_not_read() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    f.write(7, &played(1, NOW - 100, 60));
    let path = f.logs.join("7").join(SESSIONS);
    for mode in [0o664, 0o646] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        assert_eq!(f.ingest(None, dead).new, 0, "{mode:o}");
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(f.ingest(None, dead).new, 1);
}

/// A FIFO would hang a plain open: it is opened without waiting, and not read.
#[cfg(target_os = "linux")]
#[test]
fn a_session_file_that_is_a_fifo_is_not_read() {
    let f = fixture();
    let dir = f.logs.join("7");
    std::fs::create_dir_all(&dir).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        dir.join(SESSIONS),
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .unwrap();
    assert_eq!(f.ingest(None, dead).new, 0);
}

#[test]
fn group_writable_logs_dirs_are_read() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    f.write(7, &played(1, NOW - 100, 60));
    for d in [f.logs.clone(), f.logs.join("7")] {
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o775)).unwrap();
    }
    assert_eq!(f.ingest(None, dead).new, 1);
}

#[test]
fn an_unreadable_store_is_moved_aside_and_stops_every_ingest_until_removed() {
    for (bad, what) in [
        (b"{\"sessions\": {".to_vec(), "torn"),
        (vec![b' '; MAX_STORE + 1], "too large"),
    ] {
        let f = fixture();
        f.write(7, &played(1, NOW - 100, 60));
        std::fs::write(f.store(), &bad).unwrap();
        let e = f
            .sessions
            .ingest_with(Signed::Out, false, NOW, &dead)
            .unwrap_err();
        // It says how to start again.
        assert!(format!("{e:#}").contains("remove it"), "{what}: {e:#}");
        assert!(!f.store().exists(), "{what}");
        let aside = f.sessions.quarantined();
        assert_eq!(std::fs::read(&aside).unwrap(), bad, "{what}");
        // Nothing is rebuilt while it is there.
        assert!(
            f.sessions
                .ingest_with(Signed::Out, false, NOW, &dead)
                .is_err(),
            "{what}"
        );
        assert!(!f.store().exists(), "{what}");
        // Removed: a new store, the launchers' files read again.
        std::fs::remove_file(&aside).unwrap();
        assert_eq!(f.ingest(None, dead).new, 1, "{what}");
    }
}

#[test]
fn a_store_that_fails_to_be_read_is_not_moved_aside() {
    let f = fixture();
    f.write(7, &played(1, NOW - 100, 60));
    // Reading a dir fails as reading the file would on an I/O error.
    std::fs::remove_file(f.store()).unwrap();
    std::fs::create_dir(f.store()).unwrap();
    assert!(
        f.sessions
            .ingest_with(Signed::Out, false, NOW, &dead)
            .is_err()
    );
    assert!(f.store().is_dir());
    assert!(!f.sessions.quarantined().exists());
}

#[test]
fn reading_the_sessions_never_moves_the_store() {
    let f = fixture();
    std::fs::write(f.store(), b"{\"sessions\": {").unwrap();
    assert!(f.sessions.all().is_empty());
    assert!(f.store().exists());
    assert!(!f.sessions.quarantined().exists());
}

#[test]
fn what_this_gogo_cant_read_is_kept_as_it_was_and_counts() {
    let f = fixture();
    let newer = serde_json::json!({
        "gogid": 7, "started": NOW - 1000, "secs": 600, "account": 42,
        "state": { "state": "sent", "at": 1 }
    });
    let raw = serde_json::json!({
        "sessions": { "7/a-9-1": newer },
        "games": {
            "7": { "offset": 0, "watermark": 5 },
            "8": { "offset": 0 }
        },
        "reporting": { "on": true }
    });
    std::fs::write(f.store(), serde_json::to_vec(&raw).unwrap()).unwrap();
    // It overlaps the session this gogo can't read.
    f.write(7, &(played(1, NOW - 100, 60) + &played(2, NOW - 700, 60)));
    assert_eq!(f.ingest(None, dead).new, 2);
    let all = f.seven();
    assert_eq!(skip(&all["a-1-1"]), Skip::ReportingOff);
    assert_eq!(skip(&all["a-2-1"]), Skip::Overlaps);
    let back: serde_json::Value =
        serde_json::from_slice(&std::fs::read(f.store()).unwrap()).unwrap();
    assert_eq!(back["sessions"]["7/a-9-1"], newer);
    assert_eq!(back["games"]["7"]["watermark"], 5);
    assert_eq!(back["reporting"], raw["reporting"]);
}

#[test]
fn two_ingests_at_once_add_each_session_once() {
    let f = fixture();
    let text: String = (0..90)
        .map(|n| played(n, NOW - 2 * DAY + i64::from(n) * (DAY / 45), 60))
        .collect();
    f.write(7, &text);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let run = |s: Sessions, b: std::sync::Arc<std::sync::Barrier>| {
        std::thread::spawn(move || {
            b.wait();
            s.ingest_with(Signed::Out, false, NOW, &dead).unwrap().new
        })
    };
    let ta = run(f.sessions.clone(), barrier.clone());
    let tb = run(f.sessions.clone(), barrier);
    assert_eq!(ta.join().unwrap() + tb.join().unwrap(), 90);
    assert_eq!(f.sessions.all().len(), 90);
}

#[test]
fn no_logs_ingests_nothing_and_makes_nothing() {
    let dir = crate::test_util::private_tmp();
    let state = dir.path().join("state");
    let sessions = Sessions::at(state.join(STORE), dir.path().join("logs"), dir.path());
    assert_eq!(
        sessions
            .ingest_with(Signed::Out, false, NOW, &dead)
            .unwrap(),
        Ingested::default()
    );
    assert!(!state.exists());
}

#[test]
fn the_store_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    f.write(7, &played(1, NOW - 100, 60));
    f.ingest(None, dead);
    let mode = std::fs::metadata(f.store()).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "{mode:o}");
}

#[test]
fn the_account_note_is_the_user_id_alone_and_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = crate::test_util::private_tmp();
    let state = dir.path().join("state");
    forget_account_in(&state).unwrap();
    note_account_in(&state, 42).unwrap();
    let path = state.join(ACCOUNT_FILE);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "42\n");
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "{mode:o}");
    note_account_in(&state, 43).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "43\n");
    forget_account_in(&state).unwrap();
    assert!(!path.exists());
}

#[test]
fn an_install_id_is_written_once() {
    let dir = crate::test_util::private_tmp();
    ensure_install_id(dir.path()).unwrap();
    let id = std::fs::read_to_string(dir.path().join(INSTALL_ID)).unwrap();
    assert!(valid_install_id(id.trim()), "{id}");
    assert_eq!(id.trim().len(), 32);
    ensure_install_id(dir.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join(INSTALL_ID)).unwrap(),
        id
    );
}

#[test]
fn a_broken_install_id_is_replaced_and_a_planted_tmp_link_is_not_followed() {
    let dir = crate::test_util::private_tmp();
    std::fs::write(dir.path().join(INSTALL_ID), "not-an-id\n").unwrap();
    let target = dir.path().join("target");
    std::fs::write(&target, "keep").unwrap();
    std::os::unix::fs::symlink(&target, dir.path().join(format!("{INSTALL_ID}.tmp"))).unwrap();
    ensure_install_id(dir.path()).unwrap();
    let id = std::fs::read_to_string(dir.path().join(INSTALL_ID)).unwrap();
    assert!(valid_install_id(id.trim()), "{id}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
}

#[test]
fn the_monotonic_clock_moves_forward() {
    let a = monotonic_secs();
    assert!(a > 0);
    assert!(monotonic_secs() >= a);
}

// — reporting on and off (§8.4) —

#[test]
fn turning_reporting_on_marks_where_each_file_ends() {
    let f = fixture();
    f.write(7, &played(1, NOW - 3 * 3600, 600));
    f.ingest_on();
    assert_eq!(skip(&f.seven()["a-1-1"]), Skip::ReportingOff);
    f.append(7, &played(2, NOW - 3600, 600));
    f.ingest_on();
    let seven = f.seven();
    assert_eq!(seven["a-2-1"].state, State::Pending);
    assert_eq!(skip(&seven["a-1-1"]), Skip::ReportingOff);
}

#[test]
fn a_new_store_never_sends_what_the_files_held_before() {
    let f = fixture();
    f.write(7, &played(1, NOW - 3 * 3600, 600));
    f.ingest_on();
    f.append(7, &played(2, NOW - 3600, 600));
    f.ingest_on();
    assert_eq!(f.seven()["a-2-1"].state, State::Pending);
    // The store removed (after it was moved aside): a new one reads every file again.
    std::fs::remove_file(f.store()).unwrap();
    f.ingest_on();
    let seven = f.seven();
    assert_eq!(seven.len(), 2);
    for s in seven.values() {
        assert_eq!(skip(s), Skip::ReportingOff, "{s:?}");
    }
}

#[test]
fn turning_reporting_off_lets_nothing_wait_and_on_again_marks_anew() {
    let f = fixture();
    f.write(7, "");
    f.ingest_on();
    f.append(7, &played(1, NOW - 3 * 3600, 600));
    f.ingest_on();
    assert_eq!(f.seven()["a-1-1"].state, State::Pending);
    f.append(7, &played(2, NOW - 2 * 3600, 600));
    f.ingest_off();
    assert!(f.stored().get("marks").is_none());
    let seven = f.seven();
    assert_eq!(skip(&seven["a-1-1"]), Skip::ReportingOff);
    assert_eq!(skip(&seven["a-2-1"]), Skip::ReportingOff);
    f.append(7, &played(3, NOW - 3600, 600));
    f.ingest_on();
    f.append(7, &played(4, NOW - 1800, 600));
    f.ingest_on();
    let seven = f.seven();
    assert_eq!(skip(&seven["a-3-1"]), Skip::ReportingOff);
    assert_eq!(seven["a-4-1"].state, State::Pending);
}

#[test]
fn a_replaced_file_is_marked_where_it_ends() {
    let f = fixture();
    f.write(7, &played(1, NOW - 4 * 3600, 600));
    f.ingest_on();
    f.replace(
        7,
        &(played(1, NOW - 4 * 3600, 600) + &played(2, NOW - 3 * 3600, 600)),
    );
    f.ingest_on();
    assert_eq!(skip(&f.seven()["a-2-1"]), Skip::ReportingOff);
    f.append(7, &played(3, NOW - 3600, 600));
    f.ingest_on();
    assert_eq!(f.seven()["a-3-1"].state, State::Pending);
}

#[test]
fn a_game_with_no_file_when_reporting_began_sends_all_of_its_first() {
    let f = fixture();
    // Game 8's logs dir is there, without a file; game 7 has none at all.
    std::fs::create_dir_all(f.logs.join("8")).unwrap();
    f.ingest_on();
    f.write(7, &played(1, NOW - 3600, 600));
    f.write(8, &played(1, NOW - 3600, 600));
    f.ingest_on();
    assert_eq!(f.seven()["a-1-1"].state, State::Pending);
    assert_eq!(f.sessions.all()["8/a-1-1"].state, State::Pending);
}

#[test]
fn only_a_session_of_a_known_account_timed_without_suspend_is_sent() {
    let f = fixture();
    f.write(7, "");
    f.ingest_on();
    let boot = "a-3-1";
    f.append(
        7,
        &(played(1, NOW - 4 * 3600, 600)
            + &played_by(2, NOW - 3 * 3600, 600, "-")
            + &start(boot, NOW - 2 * 3600, "42", "boot:1000")
            + &format!("E {boot} boot:1600\n")),
    );
    f.ingest_on();
    let seven = f.seven();
    assert_eq!(seven["a-1-1"].state, State::Pending);
    assert_eq!(seven["a-1-1"].clock, Some(ClockKind::Mono));
    // Signed in at ingest, but not named by the start record.
    assert_eq!(skip(&seven["a-2-1"]), Skip::NoAccount);
    assert!(seven["a-2-1"].account_inferred);
    assert_eq!(skip(&seven[boot]), Skip::BootClock);
    for s in seven.values() {
        assert!(s.state.counts(), "{s:?}");
    }
}

#[test]
fn an_ingest_leaves_room_for_a_sends_state() {
    let f = fixture();
    f.write(7, "");
    f.ingest_on();
    // A store just under the ingest's limit.
    let mut raw = f.stored();
    let pad = MAX_STORE - SEND_ROOM - serde_json::to_vec(&raw).unwrap().len() - 64;
    raw["pad"] = serde_json::Value::String("x".repeat(pad));
    std::fs::write(f.store(), serde_json::to_vec(&raw).unwrap()).unwrap();
    f.append(7, &played(1, NOW - 3600, 600));
    let full = f.sessions.ingest_with(Signed::In(42), true, NOW, &dead);
    assert!(full.is_err());
    assert!(f.seven().is_empty());
    // A send's change still fits.
    f.sessions
        .change(|s| {
            s.carry.insert("42/7".into(), 59);
            Ok(((), true))
        })
        .unwrap();
    assert_eq!(f.stored()["carry"]["42/7"], 59);
}

#[test]
fn only_a_start_stamped_with_reporting_on_is_sent() {
    let f = fixture();
    f.write(7, "");
    f.ingest_on();
    let ended = |n: u32| format!("E a-{n}-1 mono:1600\n");
    f.append(
        7,
        &[(1, " on"), (2, " off"), (3, " -"), (4, ""), (5, " maybe")]
            .iter()
            .map(|&(n, stamp)| {
                stamped(
                    &format!("a-{n}-1"),
                    NOW - 7200 + i64::from(n) * 700,
                    "42",
                    "mono:1000",
                    stamp,
                ) + &ended(n)
            })
            .collect::<String>(),
    );
    f.ingest_on();
    let seven = f.seven();
    assert_eq!(seven["a-1-1"].state, State::Pending);
    for run in ["a-2-1", "a-3-1", "a-4-1", "a-5-1"] {
        assert_eq!(skip(&seven[run]), Skip::ReportingOff, "{run}");
    }
}

#[test]
fn a_time_reporting_was_off_with_no_read_in_between_is_never_sent() {
    let f = fixture();
    f.write(7, "");
    f.ingest_on();
    // Turned off and on again with no read: the marks stay, the stamps tell.
    let off = |n: u32, wall: i64| {
        stamped(&format!("a-{n}-1"), wall, "42", "mono:1000", " off")
            + &format!("E a-{n}-1 mono:1600\n")
    };
    f.append(7, &(off(1, NOW - 7200) + &off(2, NOW - 3600)));
    f.ingest_on();
    for s in f.seven().values() {
        assert_eq!(skip(s), Skip::ReportingOff, "{s:?}");
    }
}

#[test]
fn logs_that_cant_be_listed_leave_the_marks_for_the_next_read() {
    use std::os::unix::fs::PermissionsExt;
    let f = fixture();
    f.write(7, &played(1, NOW - 3 * 3600, 600));
    let mode = std::fs::metadata(&f.logs).unwrap().permissions().mode();
    std::fs::set_permissions(&f.logs, std::fs::Permissions::from_mode(0o000)).unwrap();
    let listed = f.sessions.ingest_with(Signed::In(42), true, NOW, &dead);
    std::fs::set_permissions(&f.logs, std::fs::Permissions::from_mode(mode)).unwrap();
    listed.unwrap();
    assert!(f.stored().get("marks").is_none(), "{}", f.stored());
    // Listed again: marked where the file ends, so its old session isn't sent.
    f.ingest_on();
    assert_eq!(skip(&f.seven()["a-1-1"]), Skip::ReportingOff);
    assert!(f.stored()["marks"]["7"].is_object());
}

#[test]
fn a_base_is_kept_per_account_and_product_and_dropped() {
    let f = fixture();
    let base = Base {
        minutes: 120,
        asked_ms: NOW * 1000,
    };
    f.sessions.set_base(42, 7, Some(base)).unwrap();
    f.sessions
        .set_base(
            43,
            7,
            Some(Base {
                minutes: 1,
                asked_ms: 1,
            }),
        )
        .unwrap();
    let snap = f.sessions.snapshot();
    assert_eq!(snap.bases.get("42/7"), Some(&base));
    assert_eq!(snap.bases.len(), 2);
    f.sessions.set_base(42, 7, None).unwrap();
    let snap = f.sessions.snapshot();
    assert!(!snap.bases.contains_key("42/7"));
    assert!(snap.bases.contains_key("43/7"));
    // A read with reporting off leaves the bases: what was sent may still be unconfirmed.
    f.sessions
        .ingest_with(Signed::In(42), false, NOW, &dead)
        .unwrap();
    assert!(f.sessions.snapshot().bases.contains_key("43/7"));
}

#[path = "send_tests.rs"]
mod send;

/// This process's start time, as its system's launcher records it: on macOS `ps`'s,
/// with `_` for each space.
fn my_start() -> String {
    let me = std::process::id();
    if cfg!(target_os = "macos") {
        let ps = std::process::Command::new("ps")
            .args(["-o", "lstart=", "-p", &me.to_string()])
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .output()
            .unwrap();
        let start = String::from_utf8(ps.stdout).unwrap();
        start.trim_end_matches('\n').replace(' ', "_")
    } else {
        crate::linuxapp::game::proc_start(me).unwrap()
    }
}

/// A start record's launcher is found by what its system says of it.
#[test]
fn a_running_launcher_is_told_from_a_reused_pid() {
    let (me, start) = (std::process::id(), my_start());
    assert!(launcher_alive(me, &start), "{start}");
    assert!(!launcher_alive(me, "Thu_Jan__1_00:00:00_1970"));
    assert!(!launcher_alive(me, "1"));
    assert!(!launcher_alive(me, "-"));
}

/// A Mac launcher's record: the start time has 24 characters, and nothing in it is
/// ever sent.
#[test]
fn a_mac_launchers_records_are_read() {
    let f = fixture();
    let from = NOW - 7200;
    let text = format!(
        "\nS a-{from}-9 {from} 9 Sat_Dec__6_17:59:23_2026 42 mono:100 -\n\nE a-{from}-9 mono:3700\n"
    );
    f.write(7, &text);
    let seen = std::cell::RefCell::new(String::new());
    let still = format!("\nS a-{NOW}-8 {NOW} 8 Sat_Dec__6_17:59:23_2026 42 mono:100 -\n");
    f.write(8, &still);
    let found = f
        .sessions
        .ingest_with(Signed::Out, true, NOW, &|_, start| {
            seen.replace(start.to_string());
            true
        })
        .unwrap();
    assert_eq!((found.new, found.live), (1, 1));
    assert_eq!(*seen.borrow(), "Sat_Dec__6_17:59:23_2026");
    let kept = f.sessions.all().into_values().next().unwrap();
    assert_eq!((kept.secs, kept.account), (3600, Some(42)));
    assert_eq!(kept.state, State::Skipped(Skip::ReportingOff));
}
