//! Mistakes the simulator found, each told again as a story.
use ottili_files_sync::Event;

use ottili_files_sim::story::Story;
use ottili_files_sync::Command;

/// A computer whose engine looks at names as Linux does, and one that folds them as Windows and macOS do.
fn two() -> Story { Story::new(2, |n, config| config.folds = n == 1) }

#[test]
fn a_change_name_that_is_ignored_would_strand_a_swap() {
    let mut story = two();
    let (a, b) = (story.write(0, "a"), story.write(0, "b"));
    story.rest();
    story.swap(0, "a", "b");
    story.rest();
    assert_eq!(story.server(), [format!("a = {}", b.digest[0]), format!("b = {}", a.digest[0])]);
}

#[test]
fn a_folder_deleted_here_comes_back_when_somebody_puts_something_into_it() {
    for notices in [true, false] {
        let mut story = Story::new(2, |_, config| config.notices = notices);
        story.folder(0, "plans");
        story.rest();
        story.online(0, false);
        story.delete(0, "plans");
        story.web_folder("plans/new");
        story.rest();
        assert_eq!(story.server(), ["plans", "plans/new"]);
    }
}

#[test]
fn a_file_moved_while_its_folder_is_read_is_not_thrown_away() {
    let mut story = Story::new(2, |_, _| {});
    story.folder(0, "from");
    story.folder(0, "to");
    let content = story.write(0, "from/letter");
    story.rest();
    story.take(0, "from/letter", "to/letter");
    // One folder has been read, the other has not.
    story.until(0, |command| matches!(command, Command::List { .. }));
    story.work(0, 400);
    story.rest();
    assert!(story.is_on_server(content));
    assert_eq!(story.server(), ["from".to_string(), "to".into(), format!("to/letter = {}", content.digest[0])]);
}

#[test]
fn what_was_thrown_away_there_and_still_turns_up_here_is_new() {
    let mut story = Story::new(1, |_, _| {});
    let content = story.write(0, "letter");
    story.folder(0, "box");
    story.rest();
    story.delete(0, "letter");
    story.until(0, |command| matches!(command, Command::Trash { .. }));
    // A backup is put back at this moment.
    let again = story.write(0, "box/letter");
    story.rest();
    assert!(!story.is_on_server(content) && story.is_on_server(again));
}

#[test]
fn two_folders_that_want_into_each_other_do_not_wait_for_ever() {
    let mut story = two();
    story.folder(0, "one");
    story.folder(0, "two");
    let (a, b) = (story.write(0, "one/a"), story.write(0, "two/b"));
    story.rest();
    story.online(0, false);
    story.take(0, "one", "two/one");
    story.web_take("two", "one/two");
    story.rest();
    assert!(story.is_on_server(a) && story.is_on_server(b));
}

#[test]
fn names_that_go_round_in_a_circle() {
    for at in [0, 1] {
        let mut story = two();
        let all: Vec<u8> = ["a", "b", "c"].map(|name| story.write(0, name).digest[0]).to_vec();
        story.rest();
        // a → b → c → a
        story.online(at, false);
        story.take(at, "a", "way");
        story.take(at, "c", "a");
        story.take(at, "b", "c");
        story.take(at, "way", "b");
        story.rest();
        assert_eq!(story.server(), [format!("a = {}", all[2]), format!("b = {}", all[0]), format!("c = {}", all[1])]);
    }
}

#[test]
fn an_answer_that_got_lost_does_not_make_a_second_file() {
    for crash in [true, false] {
        let mut story = Story::new(1, |_, _| {});
        let content = story.write(0, "letter");
        story.until(0, |command| matches!(command, Command::Upload { .. }));
        // It arrives, and nobody learns of it.
        while story.server().is_empty() { story.work(0, 1); }
        if crash { story.crash(0); } else { story.online(0, false); story.work(0, 200); story.online(0, true); }
        let next = story.write(0, "letter");
        story.rest();
        assert_eq!(story.server(), [format!("letter = {}", next.digest[0])]);
        assert_ne!(content, next);
    }
}

#[test]
fn a_new_folder_that_moves_while_the_server_makes_it() {
    let mut story = Story::new(1, |_, _| {});
    story.folder(0, "papers");
    story.until(0, |command| matches!(command, Command::CreateFolder { .. }));
    story.crash(0);
    let content = story.write(0, "papers/letter");
    story.take(0, "papers", "old papers");
    story.folder(0, "papers");
    story.rest();
    assert_eq!(story.server(), ["old papers".to_string(), format!("old papers/letter = {}", content.digest[0]), "papers".into()]);
}

#[test]
fn a_file_that_is_written_to_while_it_is_put_aside() {
    let mut story = Story::new(1, |_, _| {});
    let (a, b) = (story.write(0, "a"), story.write(0, "b"));
    story.rest();
    let _ = (a, b);
    story.web_take("a", "way");
    story.web_take("b", "a");
    story.web_take("way", "b");
    story.until(0, |command| matches!(command, Command::PutAside { .. }));
    // The way of a file does not change what is in it, but the disk says that something changed.
    let new = if story.disk(0).iter().any(|one| one.starts_with("a =")) { story.write(0, "a") } else { story.write(0, "b") };
    story.rest();
    assert!(story.is_on_server(new));
}

#[test]
fn a_change_in_the_same_moment_as_a_download_is_seen() {
    let mut story = Story::new(1, |_, _| {});
    story.web_write("letter");
    while story.disk(0).is_empty() { story.work(0, 1); }
    // The clock of a disk is coarse. This is the same moment for it.
    let new = story.write_at_once(0, "letter");
    story.web_write("letter");
    story.rest();
    assert!(story.is_on_server(new));
}

#[test]
fn a_rename_there_meets_a_new_file_of_that_name_here() {
    let mut story = two();
    let old = story.write(0, "e.txt");
    story.rest();
    story.online(1, false);
    story.web_take("e.txt", "D.txt");
    let new = story.write(1, "d.txt");
    story.rest();
    assert!(story.is_on_server(old) && story.is_on_server(new));
    assert_eq!(story.server().len(), 2);
}

#[test]
fn saving_anew_and_renaming_a_folder_of_the_same_name_needs_no_copy() {
    let mut story = Story::new(1, |_, _| {});
    story.folder(0, "e.txt");
    story.until(0, |command| matches!(command, Command::CreateFolder { .. }));
    story.work(0, 60);
    story.take(0, "e.txt", "caf\u{e9}");
    story.folder(0, "e.txt");
    story.crash(0);
    let content = story.write(0, "e.txt/letter");
    story.rest();
    assert_eq!(story.server(), ["caf\u{e9}".to_string(), "e.txt".into(), format!("e.txt/letter = {}", content.digest[0])]);
}

#[test]
fn a_folder_that_moved_before_it_was_read_is_read_later() {
    let mut story = Story::new(1, |_, _| {});
    story.folder(0, "in");
    story.folder(0, "out");
    story.rest();
    story.folder(0, "in/box");
    let content = story.write(0, "in/box/letter");
    // The box is known, what is in it is not.
    story.until(0, |command| matches!(command, Command::List { spot, .. } if spot.path.last().is_some_and(|name| &**name == "box")));
    story.take(0, "in/box", "out/box");
    story.rest();
    assert!(story.is_on_server(content));
}

#[test]
fn something_moved_into_a_folder_this_computer_should_not_have() {
    let mut story = two();
    story.folder(0, "archive");
    story.folder(0, "work");
    let (a, b) = (story.write(0, "work/a"), story.write(0, "b"));
    story.rest();
    story.skip(1, "archive", true);
    story.rest();
    assert_eq!(story.disk(1).len(), 3);
    story.take(0, "work", "archive/work");
    story.take(0, "b", "archive/b");
    story.rest();
    assert!(story.disk(1).is_empty() && story.is_on_server(a) && story.is_on_server(b));
    story.skip(1, "archive", false);
    story.rest();
    assert_eq!(story.disk(1), story.server());
}

/// Unticking a large folder is a choice, not an accident: nothing is asked, nothing on the server is touched, and
/// what was written there and not sent yet goes up first.
#[test]
fn a_large_folder_that_is_unticked_leaves_without_a_question_and_loses_nothing() {
    let mut story = Story::new(2, |n, config| { config.folds = n == 1; config.brake_files = 3; config.brake_share = 10; });
    story.folder(0, "big");
    story.folder(0, "other");
    let old: Vec<_> = (0..12).map(|n| story.write(0, &format!("big/f{n}"))).collect();
    story.rest();
    // Not sent yet when the folder is unticked.
    let fresh = story.write(1, "big/fresh");
    let changed = story.write(1, "big/f0");
    story.skip(1, "big", true);
    story.rest();
    assert_eq!(story.status(1).asked, None);
    assert_eq!(story.disk(1), ["other"]);
    assert!(story.is_on_server(fresh) && story.is_on_server(changed));
    assert!(old[1..].iter().all(|one| story.is_on_server(*one)));
    story.skip(1, "big", false);
    story.rest();
    assert_eq!(story.disk(1), story.server());
}

/// The marks of the file manager: a check only for what is the same on both sides.
#[test]
fn what_is_shown_next_to_a_file_follows_what_happens_to_it() {
    use ottili_files_sync::PathState::{Excluded, Pending, Problem, Synced};
    let mut story = two();
    story.folder(0, "work");
    story.write(0, "work/a");
    story.rest();
    assert_eq!((story.look(0, "work/a"), story.look(0, "work"), story.look(1, "work/a")), (Synced, Synced, Synced));
    assert_eq!(story.look(0, "work/nothing-of-this-name"), Pending, "what was not noticed yet has no check");
    assert_eq!(story.look(0, "work/draft.part"), Excluded);

    // Changed while offline: the file and its folder wait, others keep their check.
    story.write(0, "other");
    story.rest();
    story.online(0, false);
    story.write(0, "work/a");
    story.tell(0, Event::NoticesLost);
    story.work(0, 40);
    assert_eq!((story.look(0, "work/a"), story.look(0, "work"), story.look(0, "other")), (Pending, Pending, Synced));
    story.online(0, true);
    story.rest();
    assert_eq!(story.look(0, "work/a"), Synced);

    // It may no longer be written there: a sign instead of a check, also on the folder around it.
    story.lock("work/a", true);
    story.write(0, "work/a");
    story.tell(0, Event::NoticesLost);
    for _ in 0..2_000 { story.work(0, 1); if story.look(0, "work/a") == Problem { break; } }
    assert_eq!((story.look(0, "work/a"), story.look(0, "work")), (Problem, Problem));
}

/// Without its memory, a computer finds the folders it already has again. The folder of a space once stayed
/// "read only" for ever because it was already there, and nothing was synced any more.
#[test]
fn without_its_memory_a_computer_takes_up_the_folders_it_already_has() {
    let mut story = two();
    story.folder(0, "work");
    let a = story.write(0, "work/a");
    story.rest();
    story.forget(1);
    let fresh = story.write(1, "work/fresh");
    story.rest();
    assert_eq!(story.disk(1), story.server(), "nothing is doubled or left behind");
    assert!(story.is_on_server(a) && story.is_on_server(fresh));
    assert!(story.status(1).problems.is_empty());
}
