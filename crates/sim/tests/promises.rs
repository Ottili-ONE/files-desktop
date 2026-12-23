//! What the engine promises, one story each.

use ottili_files_sim::story::Story;
use ottili_files_sync::name::Naming;
use ottili_files_sync::{Answer, Event, Problem};

fn one() -> Story { Story::new(1, |_, _| {}) }
fn many(story: &mut Story, count: usize) { for n in 0..count { story.write(0, &format!("file {n}")); } story.rest(); }
fn careful() -> Story { Story::new(2, |_, config| { config.brake_files = 5; config.brake_share = 50; }) }

#[test]
fn the_brake_asks_before_many_deletions_reach_the_server() {
    let mut story = careful();
    many(&mut story, 10);
    let before = story.server();
    for n in 0..8 { story.delete(0, &format!("file {n}")); }
    story.work(0, 3000);
    assert_eq!(story.status(0).asked.map(|asked| asked.trash), Some(8));
    assert_eq!(story.server(), before, "nothing happens before somebody answers");
    // A person who puts it back gets everything back.
    story.tell(0, Event::Answered(Answer::PutBack));
    story.rest();
    assert_eq!((story.server(), story.disk(0)), (before.clone(), before));
}

#[test]
fn the_brake_lets_go_when_somebody_says_so() {
    let mut story = careful();
    many(&mut story, 10);
    for n in 0..8 { story.delete(0, &format!("file {n}")); }
    story.work(0, 3000);
    story.tell(0, Event::Answered(Answer::GoOn));
    story.rest();
    assert_eq!(story.server().len(), 2);
}

#[test]
fn the_brake_holds_when_everything_is_rewritten_by_malware() {
    let mut story = careful();
    many(&mut story, 10);
    let before = story.server();
    for n in 0..10 { story.write(0, &format!("file {n}")); }
    story.work(0, 3000);
    assert_eq!(story.status(0).asked.map(|asked| asked.overwrite), Some(10));
    assert_eq!(story.server(), before);
    story.tell(0, Event::Answered(Answer::PutBack));
    story.rest();
    // The files are what they were. What was written over them is not thrown away, it stands next to them.
    let after = story.server();
    assert!(before.iter().all(|one| after.contains(one)));
    assert_eq!(after.iter().filter(|one| one.contains("conflict copy")).count(), 10);
}

#[test]
fn the_brake_also_protects_the_disk() {
    let mut story = careful();
    many(&mut story, 10);
    let before = story.disk(1);
    for n in 0..8 { story.web_trash(&format!("file {n}")); }
    story.work(1, 3000);
    assert_eq!(story.status(1).asked.map(|asked| asked.remove), Some(8));
    assert_eq!(story.disk(1), before);
}

#[test]
fn the_brake_is_still_on_after_a_crash() {
    let mut story = careful();
    many(&mut story, 10);
    let before = story.server();
    for n in 0..8 { story.delete(0, &format!("file {n}")); }
    story.work(0, 3000);
    story.crash(0);
    story.work(0, 3000);
    assert!(story.status(0).asked.is_some());
    assert_eq!(story.server(), before);
}

#[test]
fn a_few_deletions_need_no_question() {
    let mut story = careful();
    many(&mut story, 10);
    for n in 0..3 { story.delete(0, &format!("file {n}")); }
    story.rest();
    assert_eq!(story.server().len(), 7);
}

#[test]
fn weeks_offline_on_both_sides() {
    let mut story = Story::new(2, |_, _| {});
    story.folder(0, "project");
    for name in ["plan", "notes", "budget"] { story.write(0, &format!("project/{name}")); }
    story.rest();
    story.online(0, false);
    let mine = story.write(0, "project/plan");
    story.take(0, "project/notes", "notes");
    story.delete(0, "project/budget");
    story.take(0, "project", "project 2026");
    story.work(0, 2000);
    let theirs = story.write(1, "project/plan");
    let budget = story.write(1, "project/budget");
    story.take(1, "project", "customer project");
    story.work(1, 4000);
    story.rest();
    // Both plans, the budget that somebody went on writing, and one folder with the name the server has.
    assert!([mine, theirs, budget].iter().all(|one| story.is_on_server(*one)));
    let server = story.server();
    assert!(server.contains(&format!("customer project/plan = {}", theirs.digest[0])) && server.contains(&format!("customer project/plan (conflict copy, PC0) = {}", mine.digest[0])), "{server:?}");
    assert_eq!(server.len(), 5, "{server:?}");
}

#[test]
fn a_folder_moved_into_another_while_somebody_deletes_that_one() {
    let mut story = Story::new(2, |_, _| {});
    story.folder(0, "photos");
    story.folder(0, "old");
    let photo = story.write(0, "photos/sea");
    story.rest();
    story.online(0, false);
    story.take(0, "photos", "old/photos");
    story.web_trash("old");
    story.rest();
    assert!(story.is_on_server(photo), "{:?}", story.server());
}

#[test]
fn deleted_here_and_restored_from_the_trash_there() {
    let mut story = Story::new(2, |_, _| {});
    story.folder(0, "box");
    let content = story.write(0, "box/letter");
    story.rest();
    story.delete(0, "box");
    story.rest();
    assert!(story.server().is_empty() && story.disk(1).is_empty());
    story.web_restore_all();
    story.rest();
    assert!(story.is_on_server(content));
}

#[test]
fn where_somebody_may_only_look_their_changes_stay_on_their_disk() {
    let mut story = Story::new(2, |_, _| {});
    story.folder(0, "rules");
    let rule = story.write(0, "rules/first");
    story.rest();
    story.lock("rules", true);
    story.write(1, "rules/first");
    let new = story.write(1, "rules/second");
    story.work(1, 6000);
    assert_eq!(story.server(), ["rules".to_string(), format!("rules/first = {}", rule.digest[0])]);
    assert!(story.status(1).problems.iter().any(|(_, problem)| *problem == Problem::ReadOnly));
    assert!(story.disk(1).contains(&format!("rules/second = {}", new.digest[0])), "it is not thrown away here either");
    // As soon as they may, it goes there.
    story.lock("rules", false);
    story.rest();
    assert!(story.is_on_server(new));
}

#[test]
fn a_file_the_server_does_not_give_out_is_said_and_not_deleted() {
    let mut story = one();
    story.web_write("letter");
    story.hold("letter", true);
    story.web_write("other");
    story.work(0, 4000);
    assert_eq!(story.disk(0).len(), 1);
    assert!(story.status(0).problems.iter().any(|(_, problem)| *problem == Problem::NotServed));
    story.hold("letter", false);
    story.rest();
    assert_eq!(story.disk(0).len(), 2);
}

#[test]
fn names_that_windows_forbids() {
    let mut story = Story::new(2, |n, config| if n == 1 { config.naming = Naming::Windows; config.folds = true; });
    story.write(0, "a: b?");
    story.write(0, "con.txt");
    story.write(0, "ends with a dot.");
    story.work(0, 3000);
    story.work(1, 6000);
    let there = story.disk(1);
    assert!(there.len() == 3 && there.iter().all(|one| { let name = one.split(" = ").next().unwrap(); !name.contains([':', '?']) && !name.ends_with('.') && !name.to_lowercase().starts_with("con.") }), "{there:?}");
    // What the person on Windows writes goes into the same file, under the name the others know.
    let name = there.iter().map(|one| one.split(" = ").next().unwrap()).find(|name| name.contains('b')).unwrap().to_string();
    let new = story.write(1, &name);
    story.work(1, 6000);
    assert!(story.server().contains(&format!("a: b? = {}", new.digest[0])), "{:?}", story.server());
}

#[test]
fn names_that_differ_only_by_case_or_unicode_form() {
    let mut story = Story::new(2, |n, config| config.folds = n == 1);
    let all = [story.write(0, "caf\u{e9}"), story.write(0, "cafe\u{301}"), story.write(0, "Letter"), story.write(0, "letter")];
    story.rest();
    assert!(all.iter().all(|one| story.is_on_server(*one)));
    assert_eq!(story.disk(1).len(), 4);
}

#[test]
fn only_the_letters_of_a_name_change() {
    for at in [0, 1] {
        let mut story = Story::new(2, |n, config| config.folds = n == 1);
        let content = story.write(0, "letter");
        story.rest();
        story.take(at, "letter", "LETTER");
        story.rest();
        assert_eq!(story.server(), [format!("LETTER = {}", content.digest[0])]);
    }
}
