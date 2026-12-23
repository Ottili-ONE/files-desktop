//! The sync engine of Ottili Files.
//!
//! It knows three trees: what the server has, what the disk has, and what both agreed on last. Every decision
//! follows from comparing them. There is no list of pending jobs that could be wrong after a crash: whoever
//! starts again with the same three trees comes to the same decisions.
//!
//! The engine does nothing itself. [`Engine::next`] says what should be done, [`Engine::handle`] takes what came
//! of it. Clock, disk, network and storage belong to the caller, so a simulator can replay every order of events.

mod decide;
mod engine;
pub mod name;
mod trees;

pub use decide::{Action, Fix, Node, Problem, Step, Why};
pub use engine::{
    Answer, Asked, Change, Command, Config, Creating, Event, Failure, Found, Goal, Job, Looked, Open, OpenState, Outcome, PathState, Record, State, Status, Time, What, Work,
};
pub use trees::{Agreed, AgreedTree, Content, Digest, Kind, Local, LocalId, LocalNode, Print, Remote, RemoteId, RemoteNode, Spot, Whereabouts};

pub use engine::Engine;
