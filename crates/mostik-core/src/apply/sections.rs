//! The sidebar sections: their order, and a chat that joins them.

use crate::model::*;

/// Orders the chats of the sections by recency, as Telemost does; the chat with oneself comes
/// first and "Starred" keeps the user's order.
pub fn sort_sections(s: &mut Snapshot) {
    // Key: the chat with oneself always comes first, the rest by recency.
    let key: std::collections::HashMap<ChatId, (bool, Timestamp)> = s
        .chats
        .iter()
        .map(|c| (c.id.clone(), (c.kind == ChatKind::Notes, c.last_ts)))
        .collect();
    for sec in &mut s.sections {
        if sec.id != "starred" {
            sec.chats.sort_by(|a, b| key.get(b).cmp(&key.get(a)));
        }
    }
}

/// Puts a chat that came (a push, or one the user opened) into the chats and into section
/// `section`, unless it is there already.
pub fn insert_chat(s: &mut Snapshot, chat: Chat, section: &str) {
    if s.chat(&chat.id).is_some() {
        return;
    }
    if let Some(sec) = s.sections.iter_mut().find(|sec| sec.id == section)
        && !sec.chats.contains(&chat.id)
    {
        sec.chats.push(chat.id.clone());
    }
    s.chats.push(chat);
    sort_sections(s);
}

/// A channel the user has just joined or created goes on top of "Channels". The push about it
/// may have brought it a moment earlier, without messages and so at the bottom: this one takes
/// its place.
pub fn add_channel(s: &mut Snapshot, mut chat: Chat) {
    // The push may have brought the chat's role already, newer than the command's (none).
    if let Some(known) = s.chat(&chat.id).and_then(|ch| ch.role) {
        chat.keep_newer_role(known);
    }
    let id = chat.id.clone();
    s.chats.retain(|ch| ch.id != id);
    s.chats.push(chat);
    for sec in &mut s.sections {
        sec.chats.retain(|x| x != &id);
    }
    if let Some(sec) = s.sections.iter_mut().find(|sec| sec.id == "channels") {
        sec.chats.insert(0, id);
    }
}

/// Sorts chats into sections: `starred` ones into "Starred", titled `title`, the rest by kind.
pub fn apply_starred(s: &mut Snapshot, starred: Vec<ChatId>, title: &str) {
    let starred: Vec<ChatId> = starred.into_iter().filter(|id| s.chat(id).is_some()).collect();
    let old: Vec<ChatId> = s
        .sections
        .iter()
        .find(|sec| sec.id == "starred")
        .map(|sec| sec.chats.clone())
        .unwrap_or_default();
    s.sections.retain(|sec| sec.id != "starred");
    for sec in &mut s.sections {
        sec.chats.retain(|id| !starred.contains(id));
    }
    // Unstarred chats return to their own section.
    for id in old.iter().filter(|id| !starred.contains(id)) {
        let Some(ch) = s.chat(id) else { continue };
        let target = ch.home_section();
        if let Some(sec) = s.sections.iter_mut().find(|sec| sec.id == target)
            && !sec.chats.contains(id)
        {
            sec.chats.push(id.clone());
        }
    }
    if !starred.is_empty() {
        s.sections.insert(
            0,
            Section {
                id: "starred".into(),
                title: title.to_owned(),
                chats: starred,
            },
        );
    }
    sort_sections(s);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{chat, section, snapshot};

    fn group(id: &str, last_ts: Timestamp) -> Chat {
        Chat {
            last_ts,
            ..chat(id, ChatKind::Group { public: true })
        }
    }

    fn ids(sec: &Section) -> Vec<&str> {
        sec.chats.iter().map(|id| id.0.as_str()).collect()
    }

    #[test]
    fn sections_go_by_recency_with_notes_first_and_starred_as_the_user_put_them() {
        let notes = Chat {
            last_ts: 1,
            ..chat("notes", ChatKind::Notes)
        };
        let mut s = snapshot("me", vec![group("old", 100), group("new", 300), notes]);
        s.sections = vec![
            section("starred", &["old", "new"]),
            section("channels", &["old", "notes", "new"]),
        ];
        sort_sections(&mut s);
        assert_eq!(ids(&s.sections[0]), ["old", "new"]);
        assert_eq!(ids(&s.sections[1]), ["notes", "new", "old"]);
    }

    #[test]
    fn a_chat_that_came_joins_its_section_once() {
        let mut s = snapshot("me", vec![group("a", 100)]);
        s.sections = vec![section("channels", &["a"])];
        insert_chat(&mut s, group("b", 200), "channels");
        assert_eq!(ids(&s.sections[0]), ["b", "a"]);
        // Known already: the chat there stays as it is.
        insert_chat(&mut s, group("b", 900), "channels");
        assert_eq!(s.chats.len(), 2);
        assert_eq!(s.chat(&ChatId("b".into())).unwrap().last_ts, 200);
        // No such section: the chat is known, in no section.
        insert_chat(&mut s, group("c", 300), "nowhere");
        assert!(s.chat(&ChatId("c".into())).is_some());
        assert_eq!(ids(&s.sections[0]), ["b", "a"]);
    }

    #[test]
    fn a_joined_channel_goes_on_top_and_keeps_a_newer_role_from_the_push() {
        let role = |version, rights| MyRole {
            admin: false,
            rights,
            version,
        };
        let with = |r: Option<MyRole>| Chat {
            role: r,
            ..group("new", 0)
        };
        // The command's role (none, older, as new, newer) against the one the push brought.
        for (command, kept) in [
            (None, role(5, 1)),
            (Some(role(4, 2)), role(5, 1)),
            (Some(role(5, 2)), role(5, 2)),
            (Some(role(6, 2)), role(6, 2)),
        ] {
            let mut s = snapshot("me", vec![group("a", 100), with(Some(role(5, 1)))]);
            s.sections = vec![section("channels", &["a", "new"])];
            add_channel(&mut s, with(command));
            assert_eq!(ids(&s.sections[0]), ["new", "a"]);
            assert_eq!(s.chats.len(), 2);
            assert_eq!(s.chat(&ChatId("new".into())).unwrap().role, Some(kept), "{command:?}");
        }
    }

    #[test]
    fn starring_moves_chats_out_of_their_sections_and_unstarring_back() {
        let dm = Chat {
            last_ts: 50,
            ..chat(
                "dm",
                ChatKind::Direct {
                    peer: UserId("anna".into()),
                },
            )
        };
        let mut s = snapshot("me", vec![group("a", 100), group("b", 200), dm]);
        s.sections = vec![section("dms", &["dm"]), section("channels", &["b", "a"])];
        let starred = vec![ChatId("a".into()), ChatId("gone".into()), ChatId("dm".into())];
        apply_starred(&mut s, starred, "Starred");
        assert_eq!(s.sections[0].title, "Starred");
        assert_eq!(ids(&s.sections[0]), ["a", "dm"]);
        assert_eq!(ids(&s.sections[1]), [] as [&str; 0]);
        assert_eq!(ids(&s.sections[2]), ["b"]);
        apply_starred(&mut s, vec![ChatId("a".into())], "Starred");
        assert_eq!(ids(&s.sections[0]), ["a"]);
        assert_eq!(ids(&s.sections[1]), ["dm"]);
        apply_starred(&mut s, vec![], "Starred");
        assert_eq!(s.sections.len(), 2);
        assert_eq!(ids(&s.sections[1]), ["b", "a"]);
    }
}
