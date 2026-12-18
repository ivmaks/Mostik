//! What a live event or a page changes in the state: pure functions over the snapshot, the
//! messages and the thread list. What the session keeps apart (roles held for chats not there
//! yet, deletions seen, threads left) stays with the caller and comes in as arguments.

mod delete;
mod merge;
mod sections;
mod threads;
mod unread;

pub use delete::*;
pub use merge::*;
pub use sections::*;
pub use threads::*;
pub use unread::*;
