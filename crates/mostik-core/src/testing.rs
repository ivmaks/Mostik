//! Small builders for the tests of this crate. (`mock::demo` is behind the `mock` feature and too
//! big for a unit test.)

use crate::model::*;

/// A chat with no name, members or messages.
pub fn chat(id: &str, kind: ChatKind) -> Chat {
    Chat::new(ChatId(id.to_owned()), kind)
}
