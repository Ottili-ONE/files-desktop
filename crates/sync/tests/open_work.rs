//! What the engine says about work that is not done: it is what a person reads in the window.

use ottili_files_sync::name::Naming;
use ottili_files_sync::*;

fn config() -> Config {
    Config { key: "pc".into(), device: "Laptop".into(), conflict_word: "conflict copy".into(), naming: Naming::Unix, folds: false, notices: true, quiet: 10,
        uploads: 1, downloads: 1, brake_files: 50, brake_share: 30, first_retry: 100, last_retry: 1000 }
}

fn node(kind: Kind, parent: &str, name: &str, fixed: bool, content: Option<Content>) -> RemoteNode {
    RemoteNode { kind, parent: parent.into(), name: name.into(), change: 1, version: 1, content, listed: true, fixed, writable: true }
}

/// Answer what is asked until a command comes that `stop` wants to look at, or nothing is left.
fn until(engine: &mut Engine, now: u64, stop: impl Fn(&Command) -> bool) -> Option<Job> {
    let content = Content { digest: [7; 32], size: 3 };
    for _ in 0..200 {
        let job = engine.next(now)?;
        if stop(&job.command) { return Some(job); }
        let outcome = match job.command {
            Command::ListAside | Command::List { .. } => Outcome::Listed(vec![]),
            Command::ReadAll => Outcome::All { nodes: vec![
                ("spc_1".into(), node(Kind::Folder, "", "Private", true, None)),
                ("fil_1".into(), node(Kind::File, "spc_1", "report.pdf", false, Some(content))),
            ], position: 1, until: 1 },
            Command::MakeFolder { .. } => Outcome::Placed { id: LocalId(2, 2), print: Print::default() },
            Command::ReadLog { .. } | Command::Save(_) => continue,
            other => panic!("not expected: {other:?}"),
        };
        engine.handle(Event::Done(job.token, outcome), now);
    }
    None
}

#[test]
fn a_download_is_shown_while_it_runs_when_it_fails_and_no_longer_when_it_is_done() {
    let mut engine = Engine::new(config(), State::new(LocalId(1, 1)));
    let fetch = until(&mut engine, 1000, |c| matches!(c, Command::Fetch { .. })).expect("the file is fetched");
    assert_eq!(engine.open_work(10), vec![Open { path: "Private/report.pdf".into(), work: Work::Download, state: OpenState::Running(fetch.token) }]);
    assert!(engine.open_work(0).is_empty());

    engine.handle(Event::Done(fetch.token, Outcome::Failed(Failure::Full)), 1000);
    assert_eq!(engine.open_work(10), vec![Open { path: "Private/report.pdf".into(), work: Work::Download, state: OpenState::Failed(Failure::Full) }]);

    let again = until(&mut engine, 5000, |c| matches!(c, Command::Fetch { .. })).expect("it is tried again");
    engine.handle(Event::Done(again.token, Outcome::Staged(1)), 5000);
    let put = until(&mut engine, 5000, |c| matches!(c, Command::Put { .. })).expect("put in its place");
    engine.handle(Event::Done(put.token, Outcome::Placed { id: LocalId(3, 3), print: Print { size: 3, modified: 1, changed: 1 } }), 5000);
    assert_eq!(engine.open_work(10), vec![]);
}

#[test]
fn a_name_the_disk_has_but_the_server_cannot_take_stays_in_the_list() {
    let mut engine = Engine::new(config(), State::new(LocalId(1, 1)));
    let list = until(&mut engine, 1000, |c| matches!(c, Command::List { spot, .. } if spot.path.len() == 1)).expect("the new folder is read");
    let found = Found { name: "bad\u{1}name".into(), id: LocalId(9, 9), kind: Kind::File, print: Print { size: 1, modified: 1, changed: 1 } };
    engine.handle(Event::Done(list.token, Outcome::Listed(vec![found])), 1000);
    until(&mut engine, 1000, |c| matches!(c, Command::Fetch { .. }));
    for _ in 0..10 { if engine.next(5000).is_none() { break; } }
    let open = engine.open_work(10);
    assert!(open.iter().any(|one| one.path == "Private/bad\u{1}name" && one.state == OpenState::Stuck(Problem::Name)), "{open:?}");
}
