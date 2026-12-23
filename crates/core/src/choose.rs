//! Which spaces and folders this computer has ("choose folders"). Plain data: the list the settings show, and what
//! a tick or an untick changes. Nothing here touches a file; the mirror takes unticked folders off this computer
//! only once the server has all of them.

use crate::api::RemoteFolder;
use std::collections::{BTreeSet, HashSet};

/// A space with the folders in it, as the server listed them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    pub id: String,
    pub name: String,
    pub folders: Vec<RemoteFolder>,
}

/// One line of the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub id: String,
    pub name: String,
    pub depth: usize,
    pub checked: bool,
    pub expandable: bool,
    pub expanded: bool,
}

fn children<'a>(tree: &'a Tree, parent: Option<&str>) -> Vec<&'a RemoteFolder> {
    let mut all: Vec<&RemoteFolder> = tree.folders.iter().filter(|f| f.parent_id.as_deref() == parent).collect();
    all.sort_by_key(|f| f.name.to_lowercase());
    all
}

/// The lines to show: every space, and what is in those that are open.
pub fn lines(trees: &[Tree], open: &BTreeSet<String>, excluded_spaces: &[String], excluded_folders: &[String]) -> Vec<Line> {
    #[allow(clippy::too_many_arguments)] // one walk down a tree, with what it needs on the way
    fn add(tree: &Tree, parent: Option<&str>, depth: usize, checked: bool, open: &BTreeSet<String>, excluded: &[String], seen: &mut HashSet<String>, out: &mut Vec<Line>) {
        for folder in children(tree, parent) {
            // A list that goes in circles must not.
            if !seen.insert(folder.id.clone()) { continue; }
            let checked = checked && !excluded.contains(&folder.id);
            let expandable = tree.folders.iter().any(|f| f.parent_id.as_deref() == Some(&folder.id));
            let expanded = expandable && open.contains(&folder.id);
            out.push(Line { id: folder.id.clone(), name: folder.name.clone(), depth, checked, expandable, expanded });
            if expanded { add(tree, Some(&folder.id), depth + 1, checked, open, excluded, seen, out); }
        }
    }
    let mut out = vec![];
    for tree in trees {
        let checked = !excluded_spaces.contains(&tree.id);
        let expandable = !tree.folders.is_empty();
        let expanded = expandable && open.contains(&tree.id);
        out.push(Line { id: tree.id.clone(), name: tree.name.clone(), depth: 0, checked, expandable, expanded });
        if expanded { add(tree, None, 1, checked, open, excluded_folders, &mut HashSet::new(), &mut out); }
    }
    out
}

/// The folders from the top of its space down to this one, this one last.
fn way<'a>(tree: &'a Tree, id: &str) -> Vec<&'a RemoteFolder> {
    let mut way = vec![];
    let mut at = Some(id);
    while let Some(folder) = at.and_then(|id| tree.folders.iter().find(|f| f.id == id)) {
        if way.len() > tree.folders.len() { break; }
        way.push(folder);
        at = folder.parent_id.as_deref();
    }
    way.reverse();
    way
}

fn below(tree: &Tree, id: &str) -> Vec<String> {
    tree.folders.iter().filter(|f| f.id != id && way(tree, &f.id).iter().any(|step| step.id == id)).map(|f| f.id.clone()).collect()
}

/// Tick or untick a space or folder. Ticking something inside an unticked folder ticks the way to it, and only the
/// way: what else is in there stays away.
pub fn set(trees: &[Tree], excluded_spaces: &mut Vec<String>, excluded_folders: &mut Vec<String>, id: &str, on: bool) {
    let drop = |list: &mut Vec<String>, gone: &[String]| list.retain(|x| !gone.contains(x));
    if let Some(tree) = trees.iter().find(|t| t.id == id) {
        excluded_spaces.retain(|x| x != id);
        let all: Vec<String> = tree.folders.iter().map(|f| f.id.clone()).collect();
        drop(excluded_folders, &all);
        if !on { excluded_spaces.push(id.to_string()); }
        return;
    }
    let Some(tree) = trees.iter().find(|t| t.folders.iter().any(|f| f.id == id)) else { return };
    let mut inside = below(tree, id);
    inside.push(id.to_string());
    drop(excluded_folders, &inside);
    if !on {
        excluded_folders.push(id.to_string());
        return;
    }
    let way = way(tree, id);
    // Where the way is shut, open it and shut everything beside it.
    let mut shut = excluded_spaces.contains(&tree.id);
    excluded_spaces.retain(|x| x != &tree.id);
    let mut parent: Option<&str> = None;
    for step in way {
        let here_shut = shut || excluded_folders.contains(&step.id);
        if shut {
            for sibling in children(tree, parent) {
                if sibling.id != step.id && !excluded_folders.contains(&sibling.id) { excluded_folders.push(sibling.id.clone()); }
            }
        }
        excluded_folders.retain(|x| x != &step.id);
        shut = here_shut;
        parent = Some(&step.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Vec<Tree> {
        let folder = |id: &str, parent: Option<&str>| RemoteFolder { id: id.into(), name: id.into(), parent_id: parent.map(Into::into) };
        vec![Tree { id: "spc_1".into(), name: "Private".into(), folders: vec![folder("a", None), folder("b", None), folder("a1", Some("a")), folder("a2", Some("a")), folder("a1x", Some("a1"))] }]
    }
    fn state(spaces: &[String], folders: &[String]) -> Vec<(String, bool)> {
        let open: BTreeSet<String> = ["spc_1", "a", "a1"].map(String::from).into();
        lines(&tree(), &open, spaces, folders).into_iter().map(|l| (l.id, l.checked)).collect()
    }
    fn ticked(spaces: &[String], folders: &[String]) -> Vec<String> { state(spaces, folders).into_iter().filter(|(_, on)| *on).map(|(id, _)| id).collect() }

    #[test]
    fn the_list_shows_what_is_open() {
        let all = lines(&tree(), &BTreeSet::new(), &[], &[]);
        assert_eq!(all.len(), 1);
        assert!(all[0].expandable && !all[0].expanded);
        assert_eq!(state(&[], &[]).iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ["spc_1", "a", "a1", "a1x", "a2", "b"]);
    }

    #[test]
    fn unticking_takes_everything_below_along_and_ticking_brings_it_back() {
        let (mut spaces, mut folders) = (vec![], vec!["a2".to_string()]);
        set(&tree(), &mut spaces, &mut folders, "a", false);
        assert_eq!(folders, ["a"]);
        assert_eq!(ticked(&spaces, &folders), ["spc_1", "b"]);
        set(&tree(), &mut spaces, &mut folders, "a", true);
        assert!(spaces.is_empty() && folders.is_empty());
    }

    #[test]
    fn ticking_something_inside_brings_the_way_to_it_and_nothing_else() {
        let (mut spaces, mut folders) = (vec![], vec![]);
        set(&tree(), &mut spaces, &mut folders, "a", false);
        set(&tree(), &mut spaces, &mut folders, "a1", true);
        assert_eq!(ticked(&spaces, &folders), ["spc_1", "a", "a1", "a1x", "b"]);
        set(&tree(), &mut spaces, &mut folders, "spc_1", false);
        assert!(folders.is_empty());
        assert!(ticked(&spaces, &folders).is_empty());
        set(&tree(), &mut spaces, &mut folders, "a1x", true);
        assert_eq!(ticked(&spaces, &folders), ["spc_1", "a", "a1", "a1x"]);
    }
}
