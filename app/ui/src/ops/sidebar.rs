//! The sidebar and the chat menu: sections (Telemost folders), hidden chats, notification
//! levels and starred chats.

use leptos::prelude::*;
use leptos::task::spawn_local;
use mostik_core::*;
use mostik_ipc::cmd;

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

type FolderEdit = std::sync::Arc<dyn Fn(&mut crate::folders::Folders) -> bool + Send + Sync>;

#[derive(Default)]
pub(crate) struct FolderEdits {
    pending: std::collections::VecDeque<(String, FolderEdit, bool)>,
    running: bool,
}

impl FolderEdits {
    pub(crate) fn apply(&self, org: &str, list: &mut crate::folders::Folders) {
        for (_, edit, _) in self.pending.iter().filter(|(key, _, _)| key == org) {
            edit(list);
        }
    }
}

/// Shows a section edit immediately and queues it against the confirmed server list.
pub fn change_folders(c: Ctx, change: impl Fn(&mut crate::folders::Folders) -> bool + Send + Sync + 'static) {
    queue_folder_edit(c, std::sync::Arc::new(change), false);
}

pub fn migrate_folders(c: Ctx, local: crate::folders::Folders) {
    let ids = (0..local.len()).map(|_| super::random_u64()).collect::<Vec<_>>();
    queue_folder_edit(
        c,
        std::sync::Arc::new(move |list| {
            crate::folders::merge_local(list, &local, &ids);
            true
        }),
        true,
    );
}

fn queue_folder_edit(c: Ctx, edit: FolderEdit, migration: bool) {
    use crate::folders;
    let org = c.snap.with_untracked(|s| crate::app::org_key(s, c.org.get_untracked()));
    let before = c.folders.get_untracked();
    let mut list = before.clone();
    if !edit(&mut list) {
        super::report(c, tr().folders_changed.to_owned());
        return;
    }
    if list == before && !migration {
        resume_folders(c);
        return;
    }
    if !c.live {
        c.snap
            .update(|s| replace_folders(s, &org, list.iter().map(|f| folders::to_telemost(f, &org)).collect()));
        return;
    }
    c.folder_edits
        .update(|queue| queue.pending.push_back((org, edit, migration)));
    resume_folders(c);
}

pub(super) fn resume_folders(c: Ctx) {
    let starts = c.folder_edits.try_update(|queue| {
        if queue.running || queue.pending.is_empty() {
            return false;
        }
        queue.running = true;
        true
    });
    if starts == Some(true) {
        spawn_local(save_folders(c, bridge::save_chat_folders));
    }
}

async fn save_folders(
    c: Ctx,
    save: impl AsyncFn(&str, &[ChatFolder], &[ChatFolder]) -> Result<cmd::FolderSave, String>,
) {
    use crate::folders;
    while let Some((org, edit, migration)) = c.folder_edits.with_untracked(|q| q.pending.front().cloned()) {
        for retry in [false, true] {
            let base = c.snap.with_untracked(|s| folders_of(s, &org));
            let mut list = base.iter().map(folders::from_telemost).collect();
            if !edit(&mut list) {
                c.folder_edits.update(|q| {
                    q.pending.pop_front();
                });
                super::report(c, tr().folders_changed.to_owned());
                break;
            }
            let mine: Vec<_> = list.iter().map(|f| folders::to_telemost(f, &org)).collect();
            let saved = save(&org, &base, &mine).await;
            if !c.folder_edits.with_untracked(|q| {
                q.pending
                    .front()
                    .is_some_and(|(_, next, _)| std::sync::Arc::ptr_eq(next, &edit))
            }) {
                return;
            }
            match saved {
                Ok(saved) => {
                    batch(|| {
                        c.snap.update(|s| {
                            if folders_of(s, &org) == base {
                                replace_folders(s, &org, saved.folders);
                            }
                        });
                        if !saved.stale {
                            c.folder_edits.update(|q| {
                                q.pending.pop_front();
                            });
                        }
                    });
                    if !saved.stale {
                        if migration {
                            folders::clear_local();
                        }
                        // The edit that was waiting has saved: its notice is out of date.
                        if c.error.with_untracked(|e| e.as_deref() == Some(tr().folders_waiting)) {
                            c.error.set(None);
                        }
                        break;
                    }
                    if !retry {
                        continue;
                    }
                }
                Err(e) if matches!(e.as_str(), cmd::FOLDERS_STALE | cmd::FOLDERS_RETRY | cmd::RECONNECTING) => {}
                Err(e) => {
                    leptos::logging::warn!("save_chat_folders: {e}");
                    c.folder_edits.update(|q| {
                        q.pending.pop_front();
                    });
                    super::report(c, tr().folders_rejected.to_owned());
                    break;
                }
            }
            // Keep network failures and conflicts queued for the next reconnect or edit.
            super::report(c, tr().folders_waiting.to_owned());
            c.folder_edits.update(|q| q.running = false);
            return;
        }
    }
    c.folder_edits.update(|q| q.running = false);
}

fn folders_of(s: &Snapshot, org: &str) -> Vec<ChatFolder> {
    s.folders.iter().filter(|f| f.org == org).cloned().collect()
}

fn replace_folders(s: &mut Snapshot, org: &str, folders: Vec<ChatFolder>) {
    s.folders.retain(|f| f.org != org);
    s.folders.extend(folders);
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
    fn pending_moves_show_at_once_and_replay_on_a_new_base() {
        use crate::folders::{Folder, move_chat};
        let work = |chats: &[&str]| Folder {
            id: "folder:work".into(),
            name: "Work".into(),
            emoji: None,
            chats: chats.iter().map(|id| ChatId((*id).into())).collect(),
        };
        let mut queue = FolderEdits::default();
        for chat in ["a", "b"] {
            let chat = ChatId(chat.into());
            queue.pending.push_back((
                "org".into(),
                std::sync::Arc::new(move |list| move_chat(list, &chat, Some("folder:work"), None)),
                false,
            ));
        }
        let mut shown = vec![work(&[])];
        queue.apply("org", &mut shown);
        assert_eq!(shown, [work(&["a", "b"])]);
        let mut fresh = vec![work(&["other-device"])];
        queue.apply("org", &mut fresh);
        assert_eq!(fresh, [work(&["other-device", "a", "b"])]);
        queue.pending.pop_front();
        let mut first_saved = vec![work(&["other-device", "a"])];
        queue.apply("org", &mut first_saved);
        assert_eq!(first_saved, fresh);
    }

    #[test]
    fn an_unusable_or_refused_folder_edit_does_not_block_the_next_save() {
        for stale in [false, true] {
            let c = super::super::test_ctx();
            let folder = |id: &str| ChatFolder {
                id: id.into(),
                org: "org".into(),
                name: id.into(),
                chats: vec![],
            };
            let (work, personal) = (folder("Work"), folder("Personal"));
            c.snap.update(|s| s.folders = vec![work.clone(), personal.clone()]);
            let rename = |id: &'static str| -> FolderEdit {
                std::sync::Arc::new(move |list| {
                    let Some(folder) = list.iter_mut().find(|f| f.id == id) else {
                        return false;
                    };
                    folder.name.push('!');
                    true
                })
            };
            c.folder_edits.update(|queue| {
                queue.pending.push_back(("org".into(), rename("folder:Work"), false));
                queue
                    .pending
                    .push_back(("org".into(), rename("folder:Personal"), false));
                queue.running = true;
            });
            let calls = std::cell::Cell::new(0);
            let mut save = std::pin::pin!(save_folders(
                c,
                async |_: &str, _: &[ChatFolder], mine: &[ChatFolder]| {
                    calls.set(calls.get() + 1);
                    match (calls.get(), stale) {
                        (1, true) => Ok(cmd::FolderSave {
                            folders: vec![personal.clone()],
                            stale: true,
                        }),
                        (1, false) => Err("Telemost: access denied".into()),
                        _ => {
                            assert_eq!(mine.last().unwrap().name, "Personal!");
                            assert!(mine.iter().all(|f| f.name != "Work!"));
                            Ok(cmd::FolderSave {
                                folders: mine.to_vec(),
                                stale: false,
                            })
                        }
                    }
                }
            ));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(std::future::Future::poll(save.as_mut(), &mut cx).is_ready());
            assert_eq!(calls.get(), 2);
            c.folder_edits
                .with_untracked(|q| assert!(q.pending.is_empty() && !q.running));
            assert_eq!(
                c.snap.with_untracked(|s| s.folders.last().unwrap().name.clone()),
                "Personal!"
            );
            assert!(c.error.with_untracked(Option::is_some));
        }
    }

    #[test]
    fn a_folder_save_waits_in_the_queue_after_network_failure_or_contention() {
        for reply in [
            Err(cmd::RECONNECTING.into()),
            Err(cmd::FOLDERS_RETRY.into()),
            Err(cmd::FOLDERS_STALE.into()),
            Ok(cmd::FolderSave {
                folders: vec![],
                stale: true,
            }),
        ] {
            let c = super::super::test_ctx();
            c.folder_edits.update(|queue| {
                queue
                    .pending
                    .push_back(("org".into(), std::sync::Arc::new(|_| true), false));
                queue.running = true;
            });
            let mut save = std::pin::pin!(save_folders(c, async |_: &str, _: &[ChatFolder], _: &[ChatFolder]| {
                reply.clone()
            }));
            let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(std::future::Future::poll(save.as_mut(), &mut cx).is_ready());
            c.folder_edits
                .with_untracked(|q| assert_eq!((q.pending.len(), q.running), (1, false)));
            assert_eq!(c.error.get_untracked().as_deref(), Some(tr().folders_waiting));
        }
    }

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
