//! The sidebar and the chat menu: sections (Telemost folders), hidden chats, notification
//! levels and starred chats.

use leptos::prelude::*;
use leptos::task::spawn_local;
use mostik_core::*;

use crate::app::Ctx;
use crate::bridge;
use crate::hidden::Kept;
use crate::i18n::tr;

use super::failed;
use super::snapshot::{add_channel, sort_sections};

/// Records a successful join. The join response has no last message time, so save the channel
/// even if it is visible now. The next chat list may give it an older last message time.
pub fn add_joined_channel(snap: RwSignal<Snapshot>, kept: RwSignal<Kept>, chat: Chat) -> ChatId {
    let id = chat.id.clone();
    snap.update(|s| add_channel(s, chat));
    keep_in_sidebar(kept, id.clone());
    id
}

/// Changes the sidebar sections of the current organization and writes them to Telemost, where
/// they are chat folders. Shown at once; put back if Telemost refuses.
pub fn change_folders(c: Ctx, change: impl FnOnce(&mut crate::folders::Folders)) {
    use crate::folders;
    let before = c.folders.get_untracked();
    let mut list = before.clone();
    change(&mut list);
    if list == before {
        return;
    }
    let org = c.snap.with_untracked(|s| crate::app::org_key(s, c.org.get_untracked()));
    let put = move |list: &folders::Folders| {
        let mine: Vec<_> = list.iter().map(|f| folders::to_telemost(f, &org)).collect();
        c.snap.update(|s| {
            s.folders.retain(|f| f.org != org);
            s.folders.extend(mine.iter().cloned());
        });
        mine
    };
    let mine = put(&list);
    if !c.live {
        return;
    }
    let org = c.snap.with_untracked(|s| crate::app::org_key(s, c.org.get_untracked()));
    spawn_local(async move {
        if let Err(e) = bridge::save_chat_folders(&org, &mine).await {
            put(&before);
            failed(c, tr().err_settings, e);
        }
    });
}

/// Hides the chat from the sidebar until something new comes in it.
pub fn hide_chat(c: Ctx, id: ChatId) {
    let Some(last) = c.snap.with_untracked(|s| s.chat(&id).map(|ch| ch.last_ts)) else {
        return;
    };
    unkeep_in_sidebar(c.kept, &id);
    c.hidden.update(|h| {
        h.insert(id, last);
    });
}

/// A kept chat passes the Active and Hide muted filters until it is muted or hidden with "×".
pub fn keep_in_sidebar(kept: RwSignal<Kept>, id: ChatId) {
    if !kept.with_untracked(|k| k.contains(&id)) {
        kept.update(|k| {
            k.insert(id);
        });
    }
}

fn unkeep_in_sidebar(kept: RwSignal<Kept>, id: &ChatId) {
    if kept.with_untracked(|k| k.contains(id)) {
        kept.update(|k| {
            k.remove(id);
        });
    }
}

/// What a chat notifies about: everything, mentions only or nothing.
pub fn set_notify_level(c: Ctx, id: ChatId, level: NotifyLevel) {
    spawn_local(async move {
        if c.live
            && let Err(e) = bridge::set_notify_level(&id.0, level).await
        {
            return failed(c, tr().err_settings, e);
        }
        apply_notify_level(c.snap, c.kept, &id, level);
        c.notice.set(Some(tr().notify_level_notice(level)));
    });
}

fn apply_notify_level(snap: RwSignal<Snapshot>, kept: RwSignal<Kept>, id: &ChatId, level: NotifyLevel) {
    snap.update(|s| {
        if let Some(ch) = s.chats.iter_mut().find(|ch| &ch.id == id) {
            ch.set_notify_level(level);
        }
    });
    let (muted, _) = level.flags();
    if muted {
        unkeep_in_sidebar(kept, id);
    }
}

pub fn is_starred(c: Ctx, id: &ChatId) -> bool {
    c.snap.with_untracked(|s| {
        s.sections
            .iter()
            .any(|sec| sec.id == "starred" && sec.chats.contains(id))
    })
}

/// "Star" / "Unstar": pinned chats in Telemost.
pub fn toggle_star(c: Ctx, id: ChatId) {
    let starred = !is_starred(c, &id);
    spawn_local(async move {
        let list: Vec<ChatId> = if c.live {
            match bridge::set_starred(&id.0, starred).await {
                Ok(list) => list,
                Err(e) => return failed(c, tr().err_settings, e),
            }
        } else {
            let mut list = c.snap.with_untracked(|s| {
                s.sections
                    .iter()
                    .find(|sec| sec.id == "starred")
                    .map(|sec| sec.chats.clone())
                    .unwrap_or_default()
            });
            list.retain(|x| x != &id);
            if starred {
                list.push(id.clone());
            }
            list
        };
        c.snap.update(|s| apply_starred(s, list));
    });
}

/// Sorts chats into sections: starred ones into "Starred", the rest by kind.
pub(super) fn apply_starred(s: &mut Snapshot, starred: Vec<ChatId>) {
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
        let title = tr().section("starred", "").to_owned();
        s.sections.insert(
            0,
            Section {
                id: "starred".into(),
                title,
                chats: starred,
            },
        );
    }
    sort_sections(s);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muting_a_joined_channel_removes_its_saved_sidebar_mark() {
        Owner::new().with(|| {
            let snap = RwSignal::new(mostik_core::mock::demo(1_794_300_000_000_000));
            let other = ChatId("other".into());
            let kept = RwSignal::new(Kept::from([other.clone()]));
            for level in [NotifyLevel::Mentions, NotifyLevel::Nothing] {
                let channel = Chat::new(ChatId("joined".into()), ChatKind::Group { public: true });
                let id = add_joined_channel(snap, kept, channel);
                apply_notify_level(snap, kept, &id, NotifyLevel::All);
                assert!(kept.with_untracked(|k| k.contains(&id)));

                apply_notify_level(snap, kept, &id, level);
                assert_eq!(snap.with_untracked(|s| s.chat(&id).unwrap().notify_level()), level);
                assert_eq!(kept.get_untracked(), Kept::from([other.clone()]));
            }
        });
    }
}
