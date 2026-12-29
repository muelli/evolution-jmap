// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! `transfer_messages_to_sync`: the vfunc that moves or copies a message into
//! a different folder (for example, when the user drags it).
//!
//! [`crate::synchronize`] writes changes *about* a message. This module writes
//! the location of the message. Both send one `Email/set` update.
//! `jmap-mail-sync`'s [`Filing`] makes the patch: a copy adds a `mailboxIds`
//! member, a move adds one and removes one, in one change. This module decides
//! the two mailboxes, the result for the rows of the source folder, and which of
//! Camel's answers the caller gets.
//!
//! ## Many messages in one request
//!
//! One `Email/set` files up to 100 messages (`file_together`), and the server
//! answers for each of them. Camel needs that: a row that landed must leave the
//! folder, and a row that did not land must stay. A row that waits for an upload
//! or for an earlier filing needs steps in order, so it goes alone
//! (`file_message`). If the server refuses the full request, each message goes
//! alone, because one bad object can cause that refusal.
//!
//! When the walk has tried every message, the vfunc reports the first failure.
//! A stop at the first failure would leave the remaining selection unchanged,
//! for a reason that possibly does not apply to it.
//!
//! ## The effect of a move on the source folder
//!
//! The rows go immediately, not at the next listing. A refresh gives the same
//! result: JMAP moves mail through `mailboxIds`, so the next `Email/query` does
//! not name a message that left the mailbox. But the next refresh comes from a
//! timer, and until then the message list still shows the moved message.
//!
//! A removed row also removes the only record of an unsaved change of the user.
//! Camel keeps that change on the row, with the mark `CAMEL_MESSAGE_FOLDER_FLAGGED`,
//! until `synchronize_sync` writes it. Thus a move settles the row before it
//! removes it, with the same function as the synchronisation walk. For an
//! unchanged row this costs nothing: the diff is empty and there is no request.
//! Without this step, a move would lose a flag change silently.
//!
//! ## Offline
//!
//! `JmapStore::file_message` fails with `StoreError::Disconnected` with no
//! connection. `file_message` treats that failure as "write it later", the
//! same rule [`crate::expunge`] applies to a deleted mark: it records the
//! filing on the row ([`crate::message_info::pending_filing`]) and marks the
//! row the way an unsaved flag change already is, instead of failing the
//! whole call. The row stays in *this* folder's listing, for a move as much
//! as a copy, until `replay_filing` actually lands the filing from
//! `synchronize_sync`'s reconnect walk; only then is it removed and
//! `camel_folder_changed` fired. Camel and the user still see a move or copy
//! that succeeded right away, the same as a flag change does.
//!
//! The settle above is held over in the same way, because the row stays. The
//! reconnect walk writes the keyword before it sends the filing. See
//! `file_message` for the limit of this.
//!
//! After a change of server, the rows and the folder tree on disk can be from
//! two servers. A transfer with no connection is then refused (`of_one_origin`).
//!
//! ## Hiding the source row of a queued move
//!
//! A queued move stays in the source folder's summary (the section above),
//! but the user already dragged it away, so it must not still show there.
//! `queue_filing` marks it `CAMEL_MESSAGE_DELETED`, the same local mark a
//! queued delete uses to hide its own row by default. [`crate::expunge`]'s
//! own walk skips a row with a pending filing, so "Expunge" or "Empty
//! Trash" never destroys a message that is only mid-move. A refusal that no
//! retry can fix (`replay_filing`) clears the mark again, the same change
//! that clears the filing itself. A copy sets no mark: the message never
//! left the source mailbox.
//!
//! ## The rows of the destination folder
//!
//! A filing that reached the server adds no row there. The message appears
//! when the next listing of that folder occurs. Only the listing knows the
//! contents of a row, and this module has only a uid. A Junk folder is the
//! exception: its new row records the mailbox that the message came from, so
//! that Not Junk (`crate::junk`) can move the message back.
//!
//! A *queued* filing is different, because no listing can show it: the server
//! does not have the change yet. `arrive` therefore clones the source
//! row into the destination summary at queue time, under the same uid.
//! A clone has the subject, the sender and the date, so the user sees the move
//! or the copy at once.
//!
//! The clone carries the same filing as the row it came from. Thus the walk
//! of the destination folder alone lands the whole move, even when the
//! source folder is not walked. This matters after a restart:
//! `camel_store_synchronize_sync` walks only the folders that are open
//! (`store_synchronize_sync` in `camel-store.c` of evolution-data-server
//! 3.52.3), and a restart leaves that list empty. The source row keeps the
//! same filing, so a walk there lands the move as well. The two requests are
//! equal, thus the order of the two walks does not change the result. A walk
//! removes its row only in the folder the message leaves (`left_here`).
//!
//! When a walk lands a filing, it also settles the row in the other folder
//! (`settle_other_rows`). That folder can stay closed for days, and its row
//! would then move the message back into a mailbox that it has left since.
//!
//! A walk never takes the folder lock of a second folder. Two walks in
//! opposite order would then wait for each other. Thus `settle_other_rows` and
//! `rechain` use only the locks of the rows and of the summary.
//!
//! ## A message the user moves twice before the first move is sent
//!
//! The first move already shows the message in its new folder, so the user
//! can move it again from there. The two moves become one filing: from the
//! mailbox the message started in, straight into the mailbox the user chose
//! last (`rechain`). No request then names the mailbox the message only
//! passes through, and the row in that folder goes away.
//!
//! One request per hop would not do. Nothing orders the walk of one folder
//! against the walk of another, so the request of the first move can reach
//! the server after the request of the second one. The message would then
//! stay in the folder it only passed through. For the same reason the row
//! that holds the first move must change with it, which is why `rechain`
//! opens the folder that row is in, and writes the row to the summary
//! database before it lets that folder go.
//!
//! If the message comes back to its first folder from a third one, the first move
//! becomes a copy (`keep_returned`).
//!
//! The folder in the middle can have the message already. Its row then does not
//! carry the first move, and the second move starts there as a move of its own.
//! The first move still gets the new destination (`join_other_filings`).
//! That row remembers that a filing for its folder can wait elsewhere
//! (`has_late_filing`). With a connection, that filing goes out first, before the
//! message leaves the folder in the middle (`land_late_filings`).
//!
//! The same steps apply if only the server has the message there
//! (`note_unlisted`, `JmapStore::is_unlisted`): an earlier filing landed and no
//! listing showed it yet, or the request of the first move got no answer. The move that starts in
//! the folder in the middle names it, so it is right in both cases.
//!
//! A move that starts in the folder in the middle takes the place of the filing that
//! waited there. If the message then comes back to that folder, its row waits for a copy
//! into it (`can_miss`), because no other request brings the message there. The same is
//! true for the first folder of a move that got no answer: the server can have taken the
//! message out of it. The rows remember this on disk (`note_no_answer`,
//! `note_no_answer_for`).
//!
//! A *copy* out of such a row joins nothing. It only adds a mailbox, and the
//! queued move must still land, so the two requests are independent in any
//! order. The row keeps the move it waits for, and the new destination row
//! carries the copy alone.
//!
//! ## A filing that the server refuses for good
//!
//! The destination row is a promise that this provider made alone, before
//! the server saw the filing. A refusal that no retry changes
//! ([`StoreError::refuses_retry`]) breaks that promise, so `replay_filing`
//! takes the row away again and reports the reason of the server. The source
//! row of a move keeps its place, because the message never left that
//! mailbox; only its filing goes, so the next walk sends no request that the
//! server refuses again.
//!
//! ## A filing the server says has no message
//!
//! A `notFound` refusal of the `Email/set` means the message is not in this
//! mailbox either, so an online transfer removes the row at once, the same as
//! for a message another client destroyed. A replay leaves the row to the next
//! refresh. But a hostile or merely buggy server can answer
//! `notFound` for an id it still lists everywhere else, and this code cannot
//! tell that apart from a genuine deletion. Removing the row is still
//! right for the genuine case, so it first forgets the folder's recorded
//! state, in memory and on disk (`forget_saved_state`): the next refresh lists
//! the mailbox in full rather than asking `Email/changes` since a state the
//! refusal never moved, and a server that still lists the message brings the
//! row back then.
//!
//! ## A transfer into a different account
//!
//! The folders of a shared account are in the same store, so Camel sends a
//! transfer between an own folder and a shared folder to this vfunc. But an
//! `Email/set` call has one `accountId` (RFC 8620 §5.3), and a message has an
//! id in one account only (RFC 8621 §4.1). Such a filing names the account
//! of its destination ([`Filing::other_account`]) and goes through
//! [`JmapStore::transfer_between_accounts`](crate::store::JmapStore::transfer_between_accounts):
//! the server copies the message (`Email/copy`, or `Blob/copy` and
//! `Email/import`), and a move then removes the original.
//!
//! Without a connection, only the source row carries the filing
//! (`hold_filing`). The destination folder gets no row, because the message
//! has no id in that account yet, and no filing joins such a filing. A
//! second filing of a row that holds one is refused until the first one is
//! sent (`send_waiting_first`). The same is true for a filing queued before
//! the upload of its message, which also has no destination row.
//!
//! The steps of the transfer are not one transaction. If the connection
//! drops after the copy and before the removal of the original, the next
//! replay copies the message again, unless the server refuses a duplicate.
//!
//! ## Stopping a transfer
//!
//! The vfunc [`observe`]s the `cancellable` for the full call. A stop between two
//! requests keeps the messages already filed in their new mailbox: there is no
//! transaction over the selection. For a move, this
//! folder also removes the rows of those messages, so the display agrees with
//! the server.
//!
//! ## The one folder-changing vfunc that Camel does not lock
//!
//! `camel_folder_refresh_info_sync`, `_synchronize_sync` and `_expunge_sync`
//! each hold `camel_folder_lock` on the folder for the full vfunc call. This is
//! verified in `camel-folder.c` of evolution-data-server 3.52.3, not taken from
//! the header. Thus, on one folder, a refresh, a synchronisation and an expunge
//! cannot run at the same time.
//! `camel_folder_transfer_messages_to_sync`'s wrapper is different. It locks
//! only the *destination*, and only on the cross-store path, which never comes
//! to this vfunc (it uses `append_message_sync`). It locks nothing on the source
//! before it calls this vfunc.
//!
//! Without its own lock, the removal of the source row below can
//! occur during an unrelated refresh of the *source* folder's summary. That
//! refresh can have a listing from before this `Email/set`, which correctly names
//! the message. If the refresh applies that listing after the removal, the row
//! comes back. `FolderLock` closes that window, as the wrappers of the other
//! three vfuncs do.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::os::raw::c_int;
use std::ptr;

use eds_sys::{
    CAMEL_MESSAGE_DELETED, CAMEL_MESSAGE_JUNK, CAMEL_MESSAGE_JUNK_LEARN, CAMEL_STORE_FOLDER_NONE,
    CamelFolder, CamelFolderClass, CamelFolderSummary, CamelMessageInfo, camel_folder_changed,
    camel_folder_get_folder_summary, camel_folder_get_full_name, camel_folder_get_parent_store,
    camel_folder_lock, camel_folder_summary_add, camel_folder_summary_check_uid,
    camel_folder_summary_get, camel_folder_summary_lock, camel_folder_summary_save,
    camel_folder_summary_touch, camel_folder_summary_unlock, camel_folder_unlock,
    camel_message_info_clone, camel_message_info_get_flags, camel_message_info_property_lock,
    camel_message_info_property_unlock, camel_message_info_set_dirty, camel_message_info_set_flags,
    camel_message_info_set_folder_flagged, camel_store_get_folder_sync,
};
use gio_sys::GCancellable;
#[cfg(camel_folder_get_uids)]
use glib_sys::g_ptr_array_new;
use glib_sys::{
    GError, GFALSE, GPtrArray, GTRUE, g_clear_error, g_ptr_array_set_size, g_strdup, gboolean,
    gchar,
};
#[cfg(not(camel_folder_get_uids))]
use glib_sys::{g_free, g_ptr_array_new_with_free_func};
use jmap_backend_core::cancel::observe;
use jmap_backend_core::error::fail_bool;
use jmap_backend_core::marshal::{checked_borrow, read_string};
use jmap_backend_core::owned::Owned;
use jmap_backend_core::trampoline::guard_bool;
use jmap_mail_sync::{Filing, FolderRole, KeywordChange, Keywords, OtherAccount};
use jmap_proto::Id;

use crate::append::{Replayed, replay_append};
use crate::changes::Changes;
use crate::clicks::{give_to_arrival, share_clicks, start_clone};
use crate::connect::StoreError;
use crate::expunge::follow_own_filing;
use crate::folder::{
    JmapFolder, folder_type, follow_junk_setting, has_role, parent_store, settle_place,
};
use crate::folders::from_cache;
use crate::junk::{JunkWalk, drop_not_junk_mark, has_junk_mark};
use crate::message_info::{
    can_miss, compared_keywords, copy_junk_mark, copy_keywords, copy_server_keywords,
    got_no_answer, has_late_filing, junk_click, note_unsure_keywords, pending_append,
    pending_filing, removal_requested, set_can_miss, set_junk_click, set_junk_origin,
    set_late_filing, set_no_answer, set_pending_filing, set_server_keywords, set_start_keywords,
    settle_junk_click, swap_pending_filing, take_deletion_off, undo_junk_mark, was_undeleted,
};
use crate::moved_folders::{open_folders, take_open};
use crate::refresh::{Origin, forget_saved_state, settle_origin};
use crate::summary::{
    note_unlisted, remove_settled_row, settled_elsewhere, summary_origin, unlisted,
};
use crate::synchronize::{
    Marks, Pushed, Unwritten, one_change_can_cause, permitted_by_rights, push_row, push_rows,
    unsent,
};

/// Installs the filing vfunc of the folder on a class whose first member is a
/// `CamelFolderClass`.
///
/// # Safety
///
/// `class` must point at an initialised class struct that starts with a
/// `CamelFolderClass` (every descendant of `CamelFolder` does).
pub unsafe fn install_vfuncs(class: *mut CamelFolderClass) {
    // SAFETY: the contract above.
    let vfuncs = unsafe { &mut *class };
    vfuncs.transfer_messages_to_sync = Some(transfer_messages_to_sync);
}

/// Files every named message into `destination`, and removes it from `source`
/// if the originals are to go.
///
/// Returns `TRUE` if nothing failed, otherwise `FALSE` with the error set. This
/// is Camel's convention, and `camel_folder_transfer_messages_to` reports it to
/// the user.
///
/// Camel calls this vfunc only for a transfer between two folders of one store.
/// `camel_folder_transfer_messages_to_sync` itself answers a transfer into the
/// same folder and a transfer of no messages. It sends a transfer between stores
/// through `get_message` and `append_message`. That path ends at
/// [`crate::append`], which uploads the message and files it with `Email/import`
/// (RFC 8621 §4.8). That is a different request, because this account has never
/// seen a message from a different account.
unsafe extern "C" fn transfer_messages_to_sync(
    source: *mut CamelFolder,
    message_uids: *mut GPtrArray,
    destination: *mut CamelFolder,
    delete_originals: gboolean,
    transferred_uids: *mut *mut GPtrArray,
    cancellable: *mut GCancellable,
    error: *mut *mut GError,
) -> gboolean {
    // SAFETY: Camel's contract for the vfunc: two valid folders, an array of
    // uids of the first, and out-parameters that are NULL or writable.
    unsafe {
        guard_bool("transfer_messages_to_sync", error, || {
            // SAFETY: `source` is a live `CamelFolder` by the contract of this
            // function. The lock stays for the rest of the call (see the module
            // docs for the reason).
            let _lock = FolderLock::acquire(source);

            // SAFETY: Camel keeps its cancellable alive for the full call, so
            // it outlives this observation. Thus every request below stops when
            // the user presses Stop.
            let _cancel = observe(cancellable);

            let uids = uid_list(message_uids);
            let reported = Reported::new(transferred_uids, uids.len());

            // Check the type of `destination`, but not of `source`: GObject
            // dispatched on the class of the source, and the destination is any
            // folder of the caller. Camel uses the class of the *destination*
            // when it is a vtrash folder, so the wrapper permits a destination
            // of a different provider here.
            if checked_borrow::<_, JmapFolder>(destination, folder_type()).is_some()
                && let Err(failure) = settle_place(source).and_then(|()| settle_place(destination))
            {
                return fail_bool(error, &failure, StoreError::to_gerror);
            }
            let Some(into) = mailbox_of(destination) else {
                return fail_bool(
                    error,
                    &StoreError::NoFolder(name_of(destination)),
                    StoreError::to_gerror,
                );
            };
            let Some(out_of) = JmapFolder::borrow(source).and_then(JmapFolder::mailbox) else {
                return fail_bool(
                    error,
                    &StoreError::NoFolder(name_of(source)),
                    StoreError::to_gerror,
                );
            };
            let summary = camel_folder_get_folder_summary(source);
            if summary.is_null() {
                return fail_bool(
                    error,
                    &StoreError::NoFolder(name_of(source)),
                    StoreError::to_gerror,
                );
            }

            if parent_store(source).is_none_or(|store| store.origin().is_none())
                && !of_one_origin(source, destination)
            {
                return fail_bool(error, &StoreError::Disconnected, StoreError::to_gerror);
            }

            let owner = JmapFolder::borrow(source).and_then(JmapFolder::owner);
            let into_owner = checked_borrow::<_, JmapFolder>(destination, folder_type())
                .and_then(JmapFolder::owner);
            let crosses = owner != into_owner;
            let moving = delete_originals != GFALSE;
            let left = out_of.clone();
            let filing = match moving {
                true => Filing::moved_from_account(out_of, owner, into),
                false => Filing::copied_from_account(out_of, owner, into),
            };
            // The two folders are in one store, but can be in two accounts.
            let filing = match crosses {
                true => filing.into_other_account(OtherAccount::of_owner(into_owner)),
                false => filing,
            };
            // A move into the current mailbox has no patch, so it must not
            // remove the rows. Camel's wrapper catches the same `CamelFolder`
            // twice, but not two folders of one mailbox.
            if filing.is_empty() {
                return GTRUE;
            }

            // The uids of the caller are from before the change of server.
            if !matches!(settle_origin(source, summary), Origin::Same) {
                let uid = uids.iter().flatten().next();
                let uid = uid.map(|uid| uid.to_string_lossy().into_owned());
                return fail_bool(
                    error,
                    &StoreError::NoMessage(uid.unwrap_or_default()),
                    StoreError::to_gerror,
                );
            }

            let mut changes = Changes::new();
            let mut arrivals = Changes::new();
            let mut failure = None;
            let mut stays = false;
            let mut undeleted = false;
            let mut unlisted_there = false;
            // Read before the first request: the user can also delete or move one of them
            // there while a request runs, and that change stays.
            let deleted_there: HashSet<&CStr> = uids
                .iter()
                .flatten()
                .map(CString::as_c_str)
                .filter(|uid| deleted_in(destination, uid).is_some())
                .collect();
            let moved_out: HashMap<&CStr, Filing> = uids
                .iter()
                .flatten()
                .filter_map(|uid| Some((uid.as_c_str(), move_out_of(destination, uid)?)))
                .collect();
            let limit = parent_store(source).map_or(1, |store| store.changes_per_request());
            let mut together = Vec::new().into_iter();
            let mut walk = JunkWalk::default();
            let from_junk = follow_junk_setting(source);
            let into_junk = follow_junk_setting(destination);
            let origin = (into_junk && !crosses).then_some(left);
            let drag = if !moving {
                Drag::Copy
            } else if into_junk {
                Drag::IntoJunk
            } else if from_junk && !has_role(destination, FolderRole::Trash) {
                Drag::OutOfJunk
            } else {
                Drag::Move
            };
            share_clicks(
                &mut walk,
                source,
                summary,
                uids.iter().flatten().map(CString::as_c_str),
            );
            for (index, uid) in uids.iter().enumerate() {
                if index % limit == 0 {
                    let batch = &uids[index..uids.len().min(index + limit)];
                    together = file_together(source, summary, batch, &filing, drag).into_iter();
                }
                let filed_together = together.next().flatten();
                // A NULL slot in Camel's own array never happens in practice
                // (see `uid_list`'s doc). There is no uid to file, so this
                // slot stays unreported, the same as a message this loop
                // never reached.
                let Some(uid) = uid else {
                    continue;
                };
                // A row that waits for its own upload names no message on the
                // server yet. Send the upload first, and file the new message.
                let uploaded = match replay_append(source, summary, uid) {
                    Ok(Replayed::Landed(new_uid)) => {
                        let removed = remove_settled_row(summary, uid);
                        if let Ok(old) = uid.to_str()
                            && removed
                        {
                            changes.remove(old);
                        }
                        if let Ok(new) = new_uid.to_str() {
                            changes.add(new);
                        }
                        Some(new_uid)
                    }
                    Ok(Replayed::Nothing) => None,
                    // Queued, the filing would hide the message for good.
                    Ok(Replayed::TooLarge { refusal, news }) => {
                        if news {
                            changes.change(&uid.to_string_lossy());
                        }
                        failure.get_or_insert(refusal);
                        continue;
                    }
                    Err(problem) => {
                        failure.get_or_insert(problem);
                        continue;
                    }
                };
                let uid = uploaded.as_deref().unwrap_or(uid);
                let filed = match filed_together {
                    Some(filed) => filed,
                    None => file_message(&mut walk, source, summary, uid, &filing, drag),
                };
                // A message that is not on the server is also not in this
                // folder, for a copy and for a move. A queued filing stays in
                // this folder until `synchronize_sync`'s walk confirms it:
                // removing it now would say "moved" before the server has
                // agreed, the offline instance of the module doc's "effect of
                // a move on the source folder" rule. A row this folder only
                // passed through goes at once: it stands for a request that
                // the second move has taken over.
                let leaves = match &filed {
                    Ok(Filed::Landed | Filed::Transferred(_)) => moving,
                    Ok(Filed::Rechained(_)) => true,
                    Ok(Filed::Queued(_) | Filed::Held | Filed::NoOp) => false,
                    Err(StoreError::NoMessage(_)) => true,
                    Err(_) => false,
                };
                // The destination row is a clone of this folder's row, so it
                // is taken before the removal above can take that row away.
                let added = match &filed {
                    Ok(Filed::Queued(queued) | Filed::Rechained(queued)) => {
                        arrive(summary, destination, uid, queued, true, origin.clone())
                    }
                    Ok(Filed::Landed) if origin.is_some() => {
                        arrive(summary, destination, uid, &filing, false, origin.clone())
                    }
                    _ => false,
                };
                if added && let Ok(text) = uid.to_str() {
                    arrivals.add(text);
                }
                // The same copy can still wait on this row, and `arrive` took it off the other
                // one. Sent again, it would put the message back after a later move.
                if !moving && origin.is_some() && matches!(filed, Ok(Filed::Landed)) {
                    settle_rows_of(source, summary, &[(uid.to_owned(), filing.clone())]);
                }
                // Until the next listing, only the server knows that it is there.
                if matches!(filed, Ok(Filed::Landed))
                    && let Ok(text) = uid.to_str()
                    && !settled_row(camel_folder_get_folder_summary(destination), uid)
                {
                    note_unlisted(camel_folder_get_folder_summary(destination), text);
                    unlisted_there = true;
                }
                // The user deleted the message there before, or moved it to
                // another folder, and now puts it back.
                if matches!(
                    filed,
                    Ok(Filed::Landed | Filed::Queued(_) | Filed::Rechained(_))
                ) {
                    if let Some(own) = moved_out.get(uid) {
                        keep_returned(destination, uid, own, origin.clone());
                    }
                    if deleted_there.contains(uid)
                        && let Some(row) = deleted_in(destination, uid)
                    {
                        take_deletion_off(row.as_ptr());
                        undeleted = true;
                    }
                }
                if leaves {
                    // No listing confirms a notFound refusal. With no state,
                    // the next refresh lists in full, and a server that still
                    // lists the message brings the row back. The state leaves
                    // the disk before the row, for a crash between the two.
                    // The same applies to a chain: a refresh can have skipped the
                    // row while the first move waited, and no request names this
                    // folder now.
                    let unconfirmed = matches!(
                        filed,
                        Err(StoreError::NoMessage(_)) | Ok(Filed::Rechained(_))
                    );
                    if unconfirmed {
                        forget_saved_state(summary);
                    }
                    if remove_settled_row(summary, uid)
                        && let Ok(text) = uid.to_str()
                    {
                        changes.remove(text);
                    }
                }
                stays |= !leaves;
                match filed {
                    Ok(Filed::Landed) | Ok(Filed::Queued(_)) | Ok(Filed::Rechained(_)) => {
                        reported.set(index, uid)
                    }
                    // The other account gave the message a new id.
                    Ok(Filed::Transferred(arrived)) => {
                        if let Ok(arrived) = CString::new(arrived.as_str()) {
                            reported.set(index, &arrived);
                        }
                    }
                    // The id in the other account is not known before the
                    // transfer runs, so this slot stays unreported.
                    Ok(Filed::Held) | Ok(Filed::NoOp) => {}
                    Err(problem) => {
                        failure.get_or_insert(problem);
                    }
                }
            }

            // Only the rows know of a queued filing, and a copy can be on one of
            // the two rows only. A crash before the next save would lose it. The
            // same is true for a keyword change that went out before the filing.
            if stays {
                save_summary(summary);
            }
            if undeleted || unlisted_there || !arrivals.is_empty() {
                save_summary(camel_folder_get_folder_summary(destination));
            }

            // This tells a message list on screen about the removed rows. The
            // summary rows only supply the next list that is drawn.
            if !changes.is_empty() {
                camel_folder_changed(source, changes.as_ptr());
            }
            // The same report for the destination folder, which a queued
            // filing gives a row of its own.
            if !arrivals.is_empty() {
                camel_folder_changed(destination, arrivals.as_ptr());
            }

            match failure {
                Some(problem) => fail_bool(error, &problem, StoreError::to_gerror),
                None => GTRUE,
            }
        })
    }
}

/// Whether the ids and the rows of the two folders and the folder tree of the
/// store are all of one server and account. An unknown origin counts as the same.
///
/// A queued filing has a message id of the rows and mailbox ids of the folders.
/// With ids of two servers it moves a wrong message, or into a wrong mailbox.
/// [`rechain`] finds a folder by its mailbox id in the tree. In a tree of
/// another server that is a different folder, with a different message.
/// No connection means that [`settle_place`] and `settle_origin` cannot help.
///
/// # Safety
///
/// `source` must point at a live `JmapFolder` and `destination` at a live
/// `CamelFolder`.
unsafe fn of_one_origin(source: *mut CamelFolder, destination: *mut CamelFolder) -> bool {
    // SAFETY: the contract above. Each folder keeps its summary for the call.
    let known = unsafe {
        let tree = parent_store(source).and_then(|store| store.folders(0).ok());
        [
            tree.and_then(|tree| tree.origin().map(str::to_owned)),
            JmapFolder::borrow(source).and_then(JmapFolder::origin),
            summary_origin(camel_folder_get_folder_summary(source)),
            checked_borrow::<_, JmapFolder>(destination, folder_type())
                .and_then(JmapFolder::origin),
            summary_origin(camel_folder_get_folder_summary(destination)),
        ]
    };
    let mut known = known.iter().flatten();
    match known.next() {
        Some(first) => known.all(|other| crate::origin::same(first, other)),
        None => true,
    }
}

/// `camel_folder_lock`, released on drop. The module docs tell why
/// `transfer_messages_to_sync` must take it itself, unlike the other
/// folder-changing vfuncs.
///
/// An RAII guard, not a manual lock and unlock: the guarded function has
/// several early returns (a bad destination or source, no summary, a move into
/// the current mailbox). A later bug can leave a manual lock held on one of them.
pub(crate) struct FolderLock(*mut CamelFolder);

impl FolderLock {
    /// # Safety
    ///
    /// `folder` must be NULL or point at a live `CamelFolder`, kept alive for
    /// as long as the returned value is.
    pub(crate) unsafe fn acquire(folder: *mut CamelFolder) -> Self {
        // SAFETY: the contract above.
        unsafe { camel_folder_lock(folder) };
        Self(folder)
    }
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        // SAFETY: by the contract of this type, the folder locked in `acquire`
        // is still live: nothing below the call frame of this vfunc released it.
        unsafe { camel_folder_unlock(self.0) };
    }
}

/// What happened when this provider tried to file one message.
pub(crate) enum Filed {
    /// The filing reached the server.
    Landed,
    /// There is no connection. The row now carries the filing, and
    /// `synchronize_sync`'s reconnect walk ([`replay_filing`]) sends it once
    /// the store is back online, the offline-journal shape [`crate::expunge`]
    /// already uses for a deleted mark. The filing is also what the
    /// destination row gets.
    Queued(Filing),
    /// There is no connection, and this row was itself waiting for an
    /// earlier queued filing: the folder is one the message only passes
    /// through. [`rechain`] has joined the two filings into one, which the
    /// destination row gets. The caller removes this row.
    Rechained(Filing),
    /// The message reached a mailbox of a different account, where it has
    /// this id.
    Transferred(Id),
    /// There is no connection, and the filing goes into a different
    /// account. Only this row carries the filing: the destination folder
    /// gets no row, because the message has no id in that account yet.
    Held,
    /// The uid is not valid text, the row is already gone (a concurrent
    /// refresh removed it), or a different message of the same request reports
    /// the failure of that request: neither landed nor failed.
    NoOp,
}

/// Files the rows of `uids` that need no other step first, with one request.
///
/// The result has one entry for each of `uids`. `None` means that the message
/// must go alone, through [`file_message`]:
///
/// - The row waits for its upload or for an earlier filing.
/// - A move, and the row has a junk mark, which goes in the request of the move.
///   A drag out of a Junk folder takes the junk flag of the row away.
/// - A move, and a filing into this folder can wait on a different row.
/// - A move, and the server did not take the unsaved flags of the row.
/// - There is no connection, so the filing must be queued.
/// - The server refused the full request, and one message can be the reason.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn file_together(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uids: &[Option<CString>],
    filing: &Filing,
    drag: Drag,
) -> Vec<Option<Result<Filed, StoreError>>> {
    let mut answers: Vec<_> = uids.iter().map(|_| None).collect();
    // SAFETY: the contract above.
    let Some(store) = (unsafe { parent_store(folder) }) else {
        return answers;
    };
    if uids.len() < 2 || filing.other_account().is_some() {
        return answers;
    }
    let moving = drag != Drag::Copy;
    if moving {
        let rows: Vec<CString> = uids.iter().flatten().cloned().collect();
        // SAFETY: the contract above.
        for Unwritten { problem, .. } in unsafe { push_rows(folder, summary, &rows) } {
            tracing::debug!(%problem, "a move waits for the flags of its message");
        }
    }
    let ready = |uid: &CStr| {
        // SAFETY: the contract above. `Owned` releases the reference of the row.
        let info = unsafe { Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) };
        // SAFETY: `info` is a live row for as long as this closure holds it.
        let waits = info.is_some_and(|info| unsafe {
            pending_append(info.as_ptr()).is_some()
                || pending_filing(info.as_ptr()).is_some()
                || (moving && (has_junk_mark(info.as_ptr()) || has_late_filing(info.as_ptr())))
                || (drag == Drag::OutOfJunk
                    && camel_message_info_get_flags(info.as_ptr()) & CAMEL_MESSAGE_JUNK != 0)
        });
        // SAFETY: the contract above.
        !waits && (!moving || unsafe { unsent(folder, summary, uid, Marks::Keep) }.is_none())
    };
    let (slots, ids): (Vec<usize>, Vec<Id>) = uids
        .iter()
        .enumerate()
        .filter_map(|(slot, uid)| {
            let uid = uid.as_deref()?;
            let text = uid.to_str().ok()?;
            ready(uid).then(|| (slot, Id::new(text)))
        })
        .unzip();
    if ids.len() < 2 {
        return answers;
    }
    // SAFETY: the contract above.
    let owner = unsafe { JmapFolder::borrow(folder) }.and_then(JmapFolder::owner);
    match store.file_messages(&ids, owner.as_ref(), filing) {
        Ok(outcomes) => {
            for (slot, outcome) in std::iter::zip(slots, outcomes) {
                answers[slot] = Some(outcome.map(|()| Filed::Landed));
            }
        }
        Err(StoreError::Disconnected) => {}
        Err(problem) if one_change_can_cause(&problem) => {
            tracing::debug!(%problem, "the server refused the request, filing each message alone");
        }
        Err(problem) => {
            if moving && problem.can_have_landed() {
                let sent = slots.iter().filter_map(|slot| uids[*slot].as_deref());
                // SAFETY: the contract above.
                unsafe { note_no_answer_for(summary, sent) };
            }
            for slot in &slots {
                answers[*slot] = Some(Ok(Filed::NoOp));
            }
            answers[slots[0]] = Some(Err(problem));
        }
    }
    answers
}

/// What the user asked [`file_message`] to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drag {
    Copy,
    Move,
    /// A move into a Junk folder. It replaces an unsent Not Junk mark.
    IntoJunk,
    /// A move out of a Junk folder, not into the trash. In each other folder a
    /// junk message is not in the counts, so `$junk` goes, as for IMAPX.
    OutOfJunk,
}

/// Files one message, and returns what happened.
///
/// A drag out of a Junk folder changes a keyword too. A failure shows the
/// junk mark of the row again.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn file_message(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    filing: &Filing,
    drag: Drag,
) -> Result<Filed, StoreError> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let row = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()));
        let mut unmarked = false;
        if let Some(row) = &row {
            match drag {
                Drag::Copy | Drag::Move => {}
                Drag::IntoJunk => drop_not_junk_mark(row.as_ptr()),
                Drag::OutOfJunk => {
                    let flags = camel_message_info_set_flags(row.as_ptr(), CAMEL_MESSAGE_JUNK, 0);
                    unmarked = flags != GFALSE;
                }
            }
        }
        let filed = file_settled(walk, folder, summary, uid, filing, drag);
        if drag != Drag::Copy
            && filing.other_account().is_none()
            && matches!(&filed, Err(problem) if problem.can_have_landed())
        {
            note_no_answer_for(summary, [uid]);
        }
        if let (Some(row), Err(_), true) = (&row, &filed, unmarked) {
            camel_message_info_set_flags(row.as_ptr(), CAMEL_MESSAGE_JUNK, CAMEL_MESSAGE_JUNK);
        }
        filed
    }
}

/// Sends or queues the filing of [`file_message`].
///
/// A junk change of the row goes in the request of a move, so that the server
/// learns once.
///
/// A move settles the row first (see the module header): the move removes the
/// row, which is the only record of an unsaved change. An unchanged row sends
/// no request there. A settle failure is reported as is: an unsaved flag
/// change that could not be written must not be folded silently into a filing
/// that then "succeeds" differently (queued instead of sent).
///
/// A settle that fails with no connection is the one exception, and only when
/// the filing below is queued as well. The reason the failure matters is the
/// removal of the row, and a queued filing removes no row: the row stays in
/// this folder with the keyword and the mark `CAMEL_MESSAGE_FOLDER_FLAGGED`
/// still on it, and `synchronize_sync`'s reconnect walk calls `push_row` on
/// it again, before `replay_filing` sends the filing. The change is thus held
/// over, not lost. Evolution's mark-seen timer dirties the row the cursor
/// rests on, so without this exception an offline move of the selected
/// message almost always fails.
///
/// A filing that lands still takes the row away, so that case reports the
/// held-over failure to the caller too. A rechain would also take the row
/// away, but it reaches a *different* row first: [`rechain`] rewrites the
/// filing of the row the first queued filing started on, a durable write
/// (see [`rewrite_origin_row`]) that a later refusal cannot take back. So a
/// held-over settle refuses the rechain itself, before `queue_filing` can
/// touch that other row: this row then keeps the filing it already had,
/// the other row's filing is untouched, and nothing is rewritten on the
/// strength of a filing this call is about to report as failed.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn file_settled(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    filing: &Filing,
    drag: Drag,
) -> Result<Filed, StoreError> {
    let Ok(text) = uid.to_str() else {
        return Ok(Filed::NoOp);
    };
    let moving = drag != Drag::Copy;
    let carry = matches!(drag, Drag::IntoJunk | Drag::OutOfJunk);
    // SAFETY: the contract above. `push_row` has the same contract for this pair.
    unsafe {
        let crosses = filing.other_account().is_some();
        if crosses {
            send_waiting_first(walk, folder, summary, uid, filing)?;
        } else if moving {
            match land_late_filings(walk, folder, summary, uid) {
                // The move waits too, and [`join_other_filings`] adapts the filing.
                Ok(()) | Err(StoreError::Disconnected) => {}
                Err(problem) => return Err(problem),
            }
        }
        if moving
            && !crosses
            && let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            && pending_append(info.as_ptr()).is_none()
            && pending_filing(info.as_ptr()).is_none()
            && let click = junk_click(info.as_ptr())
            && let Some((change, after)) = junk_change(folder, info.as_ptr())
        {
            let store = parent_store(folder).ok_or(StoreError::Disconnected)?;
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
            return match store.refile(&Id::new(text), owner.as_ref(), filing, &change) {
                Ok(()) => {
                    set_server_keywords(info.as_ptr(), after);
                    settle_junk_click(info.as_ptr(), click);
                    Ok(Filed::Landed)
                }
                Err(StoreError::Disconnected) => {
                    queue_marked(walk, folder, summary, uid, filing, carry)
                }
                Err(other) => {
                    if other.can_have_landed() {
                        note_unsure_keywords(info.as_ptr(), &change);
                    }
                    Err(other)
                }
            };
        }
        // A transfer into a different account copies the keywords that the
        // server has, so a copy settles the row too.
        let settled = match moving || crosses {
            true => push_row(folder, summary, uid),
            false => Ok(Pushed::Settled),
        };
        // A junk mark goes with the filing that the row waits for.
        let held_over = match settled {
            Ok(Pushed::Settled) => false,
            Ok(Pushed::WithFiling) => {
                let replay = replay_filing(walk, folder, summary, uid, Mark::Send);
                if let Some(failure) = replay.failure {
                    return Err(failure);
                }
                if replay.remove {
                    return Err(StoreError::NoMessage(uid.to_string_lossy().into_owned()));
                }
                let waits = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
                    .is_some_and(|info| pending_filing(info.as_ptr()).is_some());
                if waits {
                    return match crosses {
                        true => hold_filing(folder, summary, uid, filing),
                        false if moving => queue_marked(walk, folder, summary, uid, filing, carry),
                        false => queue_filing(folder, summary, uid, filing, false, true),
                    };
                }
                false
            }
            Err(StoreError::Disconnected) => true,
            Err(other) => return Err(other),
        };
        let goes_back = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            .and_then(|info| pending_filing(info.as_ptr()))
            .is_some_and(|waiting| waiting.out_of_mailbox() == Some(filing.into_mailbox()));
        if moving || (goes_back && !crosses) {
            land_arrival_first(walk, folder, summary, uid)?;
        }
        let store = parent_store(folder).ok_or(StoreError::Disconnected)?;
        let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
        // The server does not have such a message yet, so no request can name
        // it. The filing is queued or refused, as with no connection.
        let unsent = waits_for_upload(summary, uid);
        let filed = match crosses {
            true => {
                // Offline, a queued copy holds the move, also if a different
                // thread connects now. [`replay_filing`] then sends both.
                let copies = match moving && !unsent {
                    true => store
                        .permits_removal(filing, owner.as_ref())
                        .and_then(|()| land_other_arrivals(walk, folder, uid)),
                    false => Ok(()),
                };
                let sent = match unsent {
                    true => Err(StoreError::Disconnected),
                    false => copies.and_then(|()| {
                        store.transfer_between_accounts(&Id::new(text), owner.as_ref(), filing)
                    }),
                };
                match sent {
                    Ok(arrived) => Filed::Transferred(arrived),
                    Err(StoreError::Disconnected) => hold_filing(folder, summary, uid, filing)?,
                    Err(other) => return Err(other),
                }
            }
            false => {
                send_waiting_first(walk, folder, summary, uid, filing)?;
                let sent = match unsent {
                    true => Err(StoreError::Disconnected),
                    false => store.file_message(&Id::new(text), owner.as_ref(), filing),
                };
                match sent {
                    Ok(()) => Filed::Landed,
                    Err(StoreError::Disconnected) => {
                        queue_filing(folder, summary, uid, filing, held_over && !carry, carry)?
                    }
                    Err(other) => return Err(other),
                }
            }
        };
        // The row of a filing that did not land carries the unsaved keyword
        // to the reconnect walk. A row that goes away carries nothing, but a
        // drag from or to Junk gave its keywords to the origin row.
        let kept = match &filed {
            Filed::Queued(_) | Filed::Held | Filed::NoOp => true,
            Filed::Rechained(_) => carry,
            Filed::Landed | Filed::Transferred(_) => false,
        };
        if held_over && !kept {
            return Err(StoreError::Disconnected);
        }
        if moving && matches!(filed, Filed::Queued(_) | Filed::Rechained(_)) {
            let marked = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()));
            let marked = marked.as_ref().filter(|_| carry).map(Owned::as_ptr);
            join_other_filings(walk, folder, uid, filing.into_mailbox(), marked);
        }
        Ok(filed)
    }
}

/// Queues a move whose request also has the junk mark of the row, and adapts the filings
/// that can put the message back ([`join_other_filings`]).
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn queue_marked(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    filing: &Filing,
    carry: bool,
) -> Result<Filed, StoreError> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let filed = queue_filing(folder, summary, uid, filing, false, true)?;
        if matches!(filed, Filed::Queued(_) | Filed::Rechained(_)) {
            let row = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()));
            let marked = row.as_ref().filter(|_| carry).map(Owned::as_ptr);
            join_other_filings(walk, folder, uid, filing.into_mailbox(), marked);
        }
        Ok(filed)
    }
}

/// Whether the row waits for its own upload, so its uid is a local one.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary`.
pub(crate) unsafe fn waits_for_upload(summary: *mut CamelFolderSummary, uid: &CStr) -> bool {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            .is_some_and(|info| pending_append(info.as_ptr()).is_some())
    }
}

/// Sends the filing that the row still holds, before a different filing of the
/// same row, if no other row carries it ([`carried_only_here`]).
///
/// A new filing writes over the waiting one, and a move takes the row away, so
/// the waiting one goes first. While the store has no connection, or while the
/// message waits for its upload, the new filing is refused.
///
/// A waiting move that lands takes the message out of this mailbox. The new
/// filing then has no message, and the caller removes the row.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
pub(crate) unsafe fn send_waiting_first(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    filing: &Filing,
) -> Result<(), StoreError> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    let holds = || unsafe {
        Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            .and_then(|info| pending_filing(info.as_ptr()))
            .is_some_and(|waiting| waiting != *filing && carried_only_here(folder, uid, &waiting))
    };
    if !holds() {
        return Ok(());
    }
    // SAFETY: the contract above.
    if unsafe { send_waiting(walk, folder, summary, uid) }? {
        return Err(StoreError::NoMessage(uid.to_string_lossy().into_owned()));
    }
    match holds() {
        true => Err(StoreError::Disconnected),
        false => Ok(()),
    }
}

/// Sends the keyword change and the filing of the row, and saves the result. Returns
/// whether the message left this folder. The caller then removes the row.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn send_waiting(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
) -> Result<bool, StoreError> {
    // The waiting filing can go to a different account, which gets only the
    // keywords that the server has. A refused change does not hold it.
    // SAFETY: the contract above, which is also that of `push_row`.
    let replay = unsafe {
        match push_row(folder, summary, uid) {
            Err(problem) if !problem.refuses_retry() => return Err(problem),
            _ => replay_filing(walk, folder, summary, uid, Mark::Send),
        }
    };
    // After a crash, a landed filing on disk would go out again.
    // SAFETY: the contract above.
    unsafe { save_summary(summary) };
    if let Some(sent) = replay.landed {
        // SAFETY: the contract above.
        unsafe { settle_other_rows(folder, vec![(uid.to_owned(), sent)]) };
    }
    match replay.failure {
        Some(failure) => Err(failure),
        None => Ok(replay.remove),
    }
}

/// Sends each filing into `folder` that waits on a row of a different folder, before
/// the message leaves `folder`. Such a filing would put the message back later.
///
/// Only a row with [`has_late_filing`] costs the open folders. With no connection, this
/// does nothing: a queued move uses [`join_other_filings`].
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
pub(crate) unsafe fn land_late_filings(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
) -> Result<(), StoreError> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    let row = unsafe { Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) };
    // SAFETY: a live row and a live folder.
    let Some(row) = row.filter(|row| unsafe {
        has_late_filing(row.as_ptr())
            && parent_store(folder).is_some_and(|store| store.is_connected())
    }) else {
        return Ok(());
    };
    let others = match walk.cached.take() {
        Some(others) => others,
        // SAFETY: the contract above.
        None => unsafe { cached_siblings(folder) }?,
    };
    // SAFETY: the contract above. `Owned` keeps each folder, thus also its summary,
    // alive for the calls.
    let landed = others.iter().try_for_each(|other| unsafe {
        let other = other.as_ptr();
        let summary = camel_folder_get_folder_summary(other);
        let waits = || {
            !summary.is_null()
                && Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
                    .filter(|info| pending_append(info.as_ptr()).is_none())
                    .and_then(|info| pending_filing(info.as_ptr()))
                    .is_some_and(|waiting| arrived_here(folder, &waiting))
        };
        if !waits() {
            return Ok(());
        }
        if send_waiting(walk, other, summary, uid)?
            && remove_settled_row(summary, uid)
            && let Ok(text) = uid.to_str()
        {
            let mut changes = Changes::new();
            changes.remove(text);
            camel_folder_changed(other, changes.as_ptr());
        }
        match waits() {
            true => Err(StoreError::Disconnected),
            false => Ok(()),
        }
    });
    walk.cached = Some(others);
    landed?;
    // SAFETY: a live row.
    unsafe { set_late_filing(row.as_ptr(), false) };
    Ok(())
}

/// Whether no row in the destination of `waiting` carries it too.
///
/// This is so for a filing into a different account ([`Filed::Held`]), and for
/// one queued before the upload of the message: [`place_in_destination`] gave
/// it no row. A destination that does not open counts as one with no row.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
unsafe fn carried_only_here(folder: *mut CamelFolder, uid: &CStr, waiting: &Filing) -> bool {
    if waiting.other_account().is_some() {
        return true;
    }
    // SAFETY: the contract above. The opened folder keeps its summary alive.
    unsafe {
        if arrived_here(folder, waiting) {
            return false;
        }
        let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
        let Some(opened) = open_folder(folder, waiting.into_mailbox(), owner.as_ref()) else {
            return true;
        };
        let target = camel_folder_get_folder_summary(opened.as_ptr());
        target.is_null() || camel_folder_summary_check_uid(target, uid.as_ptr()) == GFALSE
    }
}

/// Changes each queued filing of the message into `folder`, because a move from there
/// into the mailbox `into` is queued now.
///
/// The walks have no order, so such a filing could reach the server after the move
/// and put the message back. A queued copy goes away: the request of the move names
/// both mailboxes. A queued move goes into `into` instead, because its own mailbox must
/// still lose the message.
///
/// Before the move, a filing must wait also if `folder` shows the message: that row can
/// be old, and a removal of the original would then destroy the message.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`, and `marked` at a live row whose
/// junk mark goes with the message.
pub(crate) unsafe fn join_other_filings(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    uid: &CStr,
    into: &Id,
    marked: Option<*mut CamelMessageInfo>,
) {
    if walk.cached.is_none() {
        // SAFETY: the contract above.
        walk.cached = unsafe { cached_siblings(folder) }.ok();
    }
    for other in walk.cached.iter().flatten() {
        // SAFETY: the contract above. `walk` keeps the folder, thus also its summary,
        // alive. `Owned` releases the reference of the row.
        unsafe {
            let summary = camel_folder_get_folder_summary(other.as_ptr());
            if summary.is_null() {
                continue;
            }
            let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            else {
                continue;
            };
            let waiting = pending_filing(info.as_ptr());
            let Some(waiting) = waiting.filter(|waiting| arrived_here(folder, waiting)) else {
                continue;
            };
            if let Some(origin) = waiting.out_of_mailbox() {
                let owner = waiting.origin_owner().cloned();
                let joined = Filing::moved_from_account(origin.clone(), owner, into.clone());
                if let Some(marked) = marked {
                    // The other marks of that row can be newer than the ones here.
                    copy_junk_mark(marked, info.as_ptr());
                }
                rewrite_origin_row(folder, uid, origin, joined, None);
            } else if swap_pending_filing(info.as_ptr(), Some(&waiting), None).is_ok() {
                drop_carried_mark(other.as_ptr(), info.as_ptr());
                clear_mark_unless_clicked(summary, info.as_ptr());
                save_row(summary, info.as_ptr());
            }
        }
    }
}

/// Records a filing into a different account on the row, for
/// [`replay_filing`] to send after the reconnect.
///
/// Unlike [`queue_filing`], the destination folder gets no row and no
/// filing joins another. Thus two rows are refused: a row that waits for
/// its own upload, and a row that is itself the arrival record of an earlier
/// queued filing. The message of each is not on the server in this mailbox.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn hold_filing(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    filing: &Filing,
) -> Result<Filed, StoreError> {
    // SAFETY: the contract above. `Owned` releases the row's reference when it
    // drops at the end of this function.
    let Some(info) = (unsafe { Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) })
    else {
        return Ok(Filed::NoOp);
    };
    // SAFETY: `info` is a live row for as long as this function holds it, and
    // `folder` is a live folder of this provider.
    unsafe {
        if pending_append(info.as_ptr()).is_some() {
            return Err(StoreError::Disconnected);
        }
        if let Some(waiting) = pending_filing(info.as_ptr())
            && arrived_here(folder, &waiting)
        {
            return Err(StoreError::Disconnected);
        }
        set_pending_filing(info.as_ptr(), Some(filing.clone()));
        camel_message_info_set_folder_flagged(info.as_ptr(), GTRUE);
        // A move leaves this mailbox: hide the row, as `queue_filing` does.
        if filing.out_of_mailbox().is_some() {
            camel_message_info_set_flags(
                info.as_ptr(),
                CAMEL_MESSAGE_DELETED,
                CAMEL_MESSAGE_DELETED,
            );
        }
    }
    tracing::trace!(
        uid = uid.to_string_lossy().as_ref(),
        "held a filing into a different account"
    );
    Ok(Filed::Held)
}

/// Records `filing` on the row so [`replay_filing`] can send it once the
/// store reconnects, and marks the row for that walk to find.
///
/// If the row vanished since the caller listed it (a concurrent refresh),
/// there is nothing to mark, and the caller treats the uid as [`Filed::NoOp`].
///
/// A row that already waits for an earlier queued filing takes the other path
/// ([`rechain`]), which joins the two filings instead of queueing a second
/// request beside the first. A copy beside a waiting filing does not join:
/// the row keeps the filing it waits for, and only the new destination row
/// carries the copy. A move out of a row that waits for a move, or out of a
/// row that waits for a copy with a known source, does join: the row the
/// first filing started on (named by [`Filing::out_of_mailbox`] for a move,
/// [`Filing::copy_source`] for a copy) gets the combined filing instead.
///
/// `held_over` is [`file_message`]'s own settle failure, carried here so a
/// rechain can refuse it before it rewrites the other row: see
/// [`file_message`]'s doc comment for why.
///
/// `carry` tells that this row has a junk mark that goes with the filing. A
/// rechain then also gives the keywords of this row to the origin row.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
pub(crate) unsafe fn queue_filing(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    filing: &Filing,
    held_over: bool,
    carry: bool,
) -> Result<Filed, StoreError> {
    // SAFETY: the contract above. `Owned` releases the row's reference when it
    // drops at the end of this function.
    let Some(info) = (unsafe { Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) })
    else {
        return Ok(Filed::NoOp);
    };
    // SAFETY: `info` is a live row for as long as this function holds it.
    let waiting = unsafe { pending_filing(info.as_ptr()) };
    // The server can have the message here already, although the row waits.
    // SAFETY: `folder` is a live folder by the contract above.
    let unsure = waiting.as_ref().is_some_and(|waiting| unsafe {
        let (store, uid) = (parent_store(folder), Id::new(uid.to_string_lossy()));
        got_no_answer(info.as_ptr())
            || unlisted(summary).contains(uid.as_str())
            || store.is_some_and(|store| store.is_unlisted(&uid, waiting.into_mailbox()))
    });
    // SAFETY: as above.
    let arrives = unsafe { arrives_here(folder, summary, uid) };
    if let Some(waiting) = waiting
        && arrives
        // The message can be here on the server, so a move starts here, and
        // [`join_other_filings`] adapts the first one.
        && !(unsure && filing.out_of_mailbox().is_some())
    {
        // The message is not in this mailbox on the server yet. A copy out
        // of it still only adds the new mailbox, so the two requests are
        // independent and their order does not change the result. This row
        // keeps the filing that brings the message here, unchanged: *this*
        // row's own mailbox is not a safe `copy_source` for the new row,
        // because this row does not hold the new copy and will not be
        // rewritten to match it. Drop any source the caller gave the new
        // filing, so a later move out of the new row falls through and
        // overwrites it instead of rechaining onto this one.
        if filing.out_of_mailbox().is_none() {
            if waiting.out_of_mailbox() == Some(filing.into_mailbox())
                // SAFETY: the contract above.
                && let Some(kept) = unsafe { keep_in_origin(folder, uid, &waiting) }
            {
                // SAFETY: `info` is a live row for as long as this function holds it.
                unsafe {
                    set_pending_filing(info.as_ptr(), Some(kept.clone()));
                    camel_message_info_set_folder_flagged(info.as_ptr(), GTRUE);
                    camel_message_info_set_dirty(info.as_ptr(), GTRUE);
                }
                return Ok(Filed::Queued(kept));
            }
            tracing::trace!(
                uid = uid.to_string_lossy().as_ref(),
                "queued a copy beside a waiting filing"
            );
            return Ok(Filed::Queued(Filing::copied_into(
                filing.into_mailbox().clone(),
            )));
        }
        // A held-over settle and a rechain do not mix: refuse here, before
        // either row changes, rather than rewrite the other row's filing on
        // the strength of a filing this call is about to report as failed.
        if held_over {
            return Err(StoreError::Disconnected);
        }
        let marked = carry.then_some(info.as_ptr());
        if let Some(origin) = waiting.out_of_mailbox() {
            let joined = Filing::moved_from_account(
                origin.clone(),
                waiting.origin_owner().cloned(),
                filing.into_mailbox().clone(),
            );
            // SAFETY: the contract above.
            if let Some(filed) = unsafe { rechain(folder, uid, origin, joined, marked) } {
                return Ok(filed);
            }
        }
        // The waiting filing is a copy with a known source: a move out of
        // it now must take the message out of its *source*, not out of
        // this row's own mailbox, which the message never stayed in.
        if let Some(source) = waiting.copy_source() {
            let joined = Filing::copied_from_account(
                source.clone(),
                waiting.origin_owner().cloned(),
                filing.into_mailbox().clone(),
            );
            // SAFETY: the contract above.
            if let Some(filed) = unsafe { rechain(folder, uid, source, joined, marked) } {
                return Ok(filed);
            }
        }
    }
    // SAFETY: `info` is a live row for as long as this function holds it.
    unsafe {
        set_pending_filing(info.as_ptr(), Some(filing.clone()));
        if unsure {
            // The row in the folder of the first filing carries it too.
            set_late_filing(info.as_ptr(), true);
        }
        camel_message_info_set_folder_flagged(info.as_ptr(), GTRUE);
        // A move leaves this mailbox. Hide the row now, the module doc's
        // "Hiding the source row of a queued move" section.
        if filing.out_of_mailbox().is_some() {
            set_can_miss(info.as_ptr(), arrives || can_miss(info.as_ptr()));
            camel_message_info_set_flags(
                info.as_ptr(),
                CAMEL_MESSAGE_DELETED,
                CAMEL_MESSAGE_DELETED,
            );
        }
    }
    tracing::trace!(uid = uid.to_string_lossy().as_ref(), "queued filing");
    Ok(Filed::Queued(filing.clone()))
}

/// Joins a second queued filing to the first one, and gives back the one
/// filing that both folders then carry.
///
/// `origin` names the row the first filing started on: the mailbox a queued
/// move takes the message out of, or the mailbox a queued copy came from.
/// `joined` is the combined filing, built by the caller: a move chain joins
/// into another move, straight from `origin`; a copy that a later move
/// takes out of its destination before it lands joins into a copy, straight
/// from `origin`. Either way no request names the mailbox of `folder`,
/// which the message only passes through. The caller removes the row of
/// `folder` and clones the row into the new destination.
///
/// The row that holds the first filing (the row in the folder of `origin`)
/// must change with it. A request that still files the message into the
/// mailbox the user has left would put it back there: nothing orders the
/// walk of one folder against the walk of another, so that request can reach
/// the server last. Thus this function opens the folder of `origin` and
/// writes the joined filing on its row.
///
/// `camel_store_get_folder_sync` takes no folder lock, so the lock this
/// vfunc holds on `folder` cannot meet one. It waits only while another
/// thread builds that same folder. Writing the row of the other folder needs
/// no folder lock either: the row has its own, as the clone that
/// [`arrive`] adds to another summary already relies on.
///
/// A move back into `origin` is empty. There is then nothing left to ask the
/// server for, so the first move goes away: the row of `origin` loses its
/// filing and shows again.
///
/// If the folder of `origin` has no row for the message, that folder sent the
/// first filing already, and the answer is `None`: the message is in the
/// mailbox of `folder` now, so the second filing starts here.
///
/// If the folder of `origin` cannot be opened (the account has no listing,
/// or the folder is gone), the joined filing is still correct for the two
/// folders this call has. The row of `origin` then keeps the first filing.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`, and `marked` at a live row whose
/// keywords the origin row gets.
unsafe fn rechain(
    folder: *mut CamelFolder,
    uid: &CStr,
    origin: &Id,
    joined: Filing,
    marked: Option<*mut CamelMessageInfo>,
) -> Option<Filed> {
    // SAFETY: the contract above.
    let joined = unsafe { rewrite_origin_row(folder, uid, origin, joined, marked) }?;
    tracing::trace!(
        uid = uid.to_string_lossy().as_ref(),
        "rechained queued filing"
    );
    Some(Filed::Rechained(joined))
}

/// Opens the folder that shows `mailbox` of the account `owner`, in the store
/// of `folder`. `None` if the store does not list it, if it does not open, or if
/// its rows are of a different server or account than the rows of `folder`.
///
/// After a rename by another client, this is the folder that is still open under its
/// old path, unless the new path is open too. A second folder would have no rows.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
pub(crate) unsafe fn open_folder(
    folder: *mut CamelFolder,
    mailbox: &Id,
    owner: Option<&Id>,
) -> Option<Owned<CamelFolder>> {
    // SAFETY: the contract above. The store outlives this vfunc call.
    let path = unsafe { parent_store(folder) }?.folder_path(mailbox, owner)?;
    // SAFETY: as above.
    let mut open = unsafe { open_folders(camel_folder_get_parent_store(folder)) };
    let mut open = take_open(&mut open, mailbox, owner);
    if !open.is_empty() {
        let at_path = open.iter().position(|(open, _)| *open == path);
        let (_, opened) = open.swap_remove(at_path.unwrap_or(0));
        // SAFETY: the contract above, and `Owned` holds the other folder.
        return unsafe { has_same_origin(folder, opened.as_ptr()) }.then_some(opened);
    }
    // SAFETY: the contract above.
    unsafe { open_path(folder, &path) }
}

/// The part of [`open_folder`] for a mailbox that is not open.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
unsafe fn open_path(folder: *mut CamelFolder, path: &str) -> Option<Owned<CamelFolder>> {
    let path = CString::new(path).ok()?;
    let mut error: *mut GError = ptr::null_mut();
    // SAFETY: the contract above gives a live folder, thus a live store. The
    // path is NUL-terminated and alive across the call, and the error
    // out-parameter is writable and NULL. `Owned` releases the reference that
    // the call returns.
    unsafe {
        let opened = camel_store_get_folder_sync(
            camel_folder_get_parent_store(folder),
            path.as_ptr(),
            CAMEL_STORE_FOLDER_NONE,
            ptr::null_mut(),
            &mut error,
        );
        g_clear_error(&mut error);
        let opened = Owned::from_raw(opened)?;
        has_same_origin(folder, opened.as_ptr()).then_some(opened)
    }
}

/// Whether the rows of two folders can be from one server and account. The rows of a
/// folder that was closed can be from another server. The same uid is a different
/// message there.
///
/// # Safety
///
/// Both must point at live `CamelFolder`s.
unsafe fn has_same_origin(folder: *mut CamelFolder, other: *mut CamelFolder) -> bool {
    // SAFETY: the contract above.
    let [ours, theirs] = [folder, other]
        .map(|folder| unsafe { summary_origin(camel_folder_get_folder_summary(folder)) });
    match (ours, theirs) {
        (Some(ours), Some(theirs)) => crate::origin::same(&ours, &theirs),
        _ => true,
    }
}

/// Writes `joined` on the row that holds the first filing, in the folder
/// that shows `origin`. An empty `joined` clears that row's filing instead.
/// Gives back the filing for the other row, or `None` if that folder is open
/// and has no such row.
///
/// The row can have a newer filing of its own. A move into `folder` goes on with
/// the message. A move into a third folder and a filing into a different account
/// stay, as a copy if the message comes back. A copy into the folder of the row stays
/// too, unless the message leaves that folder.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`, and `marked` at a live row whose
/// keywords the origin row gets.
unsafe fn rewrite_origin_row(
    folder: *mut CamelFolder,
    uid: &CStr,
    origin: &Id,
    mut joined: Filing,
    marked: Option<*mut CamelMessageInfo>,
) -> Option<Filing> {
    // SAFETY: the contract above.
    let Some(opened) = (unsafe { open_folder(folder, origin, joined.origin_owner()) }) else {
        return Some(joined);
    };
    // SAFETY: a live folder, thus a live summary or NULL.
    let summary = unsafe { camel_folder_get_folder_summary(opened.as_ptr()) };
    if summary.is_null() {
        return Some(joined);
    }
    // SAFETY: a live summary, and a uid that outlives the call. `Owned`
    // releases the row's reference when it drops at the end of this function.
    let info = unsafe { Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) }?;
    let mut held = None;
    let mut third = None;
    // SAFETY: as above.
    if let Some(own) = unsafe { pending_filing(info.as_ptr()) } {
        if let Some(account) = own.other_account() {
            if !joined.is_empty() {
                return Some(joined);
            }
            let copy = Filing::copied_into(own.into_mailbox().clone());
            held = Some(copy.into_other_account(account.clone()));
        } else if own.into_mailbox() == origin
            && (joined.is_empty() || joined.out_of_mailbox().is_none())
        {
            // That row brings the message there, so it stays as it is.
            return Some(joined);
        } else if own.out_of_mailbox().is_some() && joined.out_of_mailbox().is_none() {
            // SAFETY: the contract above.
            if unsafe { arrived_here(folder, &own) } {
                joined = Filing::moved_from_account(
                    origin.clone(),
                    joined.origin_owner().cloned(),
                    joined.into_mailbox().clone(),
                );
            } else if !joined.is_empty() {
                return Some(joined);
            } else {
                held = Some(as_copy(&own));
                third = Some(own);
            }
        }
    }
    if joined.is_empty()
        && held
            .as_ref()
            .is_none_or(|held| held.other_account().is_none())
        // SAFETY: `info` is a live row for as long as this function holds it.
        && unsafe { can_miss(info.as_ptr()) }
    {
        held = Some(Filing::copied_into(origin.clone()));
    }
    // SAFETY: `info` is a live row for as long as this function holds it.
    unsafe {
        if let Some(marked) = marked {
            // The mark of the other row is newer than a click on this one.
            copy_keywords(marked, info.as_ptr());
            set_junk_click(info.as_ptr(), None);
        }
        let back = joined.is_empty();
        let next = if back { held } else { Some(joined.clone()) };
        let waits = next.is_some();
        if back {
            // A refresh of that folder can run now, and store its state later.
            settled_elsewhere(summary, uid);
        }
        set_pending_filing(info.as_ptr(), next);
        if back {
            set_can_miss(info.as_ptr(), false);
        }
        if let Some(own) = &third {
            // The click asked for the move that does not take place now.
            set_junk_click(info.as_ptr(), None);
            keep_in_destination(opened.as_ptr(), uid, own);
        }
        if back {
            // A refresh can have skipped this row while the first move waited.
            forget_saved_state(summary);
            // Undo the hide first: `camel_message_info_set_flags` sets
            // `CAMEL_MESSAGE_FOLDER_FLAGGED` again on any change it makes,
            // so the clear below must come after it.
            take_deletion_off(info.as_ptr());
        }
        if waits {
            camel_message_info_set_folder_flagged(info.as_ptr(), GTRUE);
        } else {
            drop_carried_mark(opened.as_ptr(), info.as_ptr());
            clear_mark_unless_clicked(summary, info.as_ptr());
        }
    }
    // Write the row to the database now. The filing itself is a column that
    // no Camel accessor touches, and the one bit above is already set for a
    // row that waits, so nothing else marks this row for a save. The folder
    // is also open for this call alone, and Camel keeps only a weak
    // reference to it, so it can go as soon as the reference below does.
    // SAFETY: a live row, and the live summary that row belongs to.
    unsafe { save_row(summary, info.as_ptr()) };
    Some(joined)
}

/// Writes the dirty rows to the summary database now. A failure leaves them
/// for the next save.
///
/// # Safety
///
/// `summary` must be a live summary.
unsafe fn save_summary(summary: *mut CamelFolderSummary) {
    let mut save_error: *mut GError = ptr::null_mut();
    // SAFETY: the contract above, and an out-parameter that is writable and NULL.
    unsafe {
        camel_folder_summary_save(summary, &mut save_error);
        g_clear_error(&mut save_error);
    }
}

/// Writes a changed row to the summary database now.
///
/// # Safety
///
/// `summary` must be a live summary and `info` a live row of it.
pub(crate) unsafe fn save_row(summary: *mut CamelFolderSummary, info: *mut CamelMessageInfo) {
    // SAFETY: the contract above.
    unsafe {
        camel_message_info_set_dirty(info, GTRUE);
        camel_folder_summary_touch(summary);
        save_summary(summary);
    }
}

/// Changes the queued move `waiting` into a copy, for a copy back into the
/// folder that the move leaves. The row there shows again. Gives back the copy
/// for the other row, or `None` if no row there carries `waiting`.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
unsafe fn keep_in_origin(folder: *mut CamelFolder, uid: &CStr, waiting: &Filing) -> Option<Filing> {
    let origin = waiting.out_of_mailbox()?;
    // SAFETY: the contract above. `opened` keeps the summary alive, and `Owned`
    // releases the reference of the row.
    unsafe {
        let opened = open_folder(folder, origin, waiting.origin_owner())?;
        let summary = camel_folder_get_folder_summary(opened.as_ptr());
        if summary.is_null() {
            return None;
        }
        let info = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))?;
        if !show_as_copy(summary, info.as_ptr(), waiting) {
            return None;
        }
        if !can_miss(info.as_ptr()) {
            return Some(as_copy(waiting));
        }
        // That row brings the message there again, so the copy is only on the other row.
        wait_for_return(summary, info.as_ptr(), Filing::copied_into(origin.clone()));
        Some(Filing::copied_into(waiting.into_mailbox().clone()))
    }
}

/// Lets the row wait for `filing`, which brings its message into its own folder again.
///
/// # Safety
///
/// `summary` must be a live summary and `info` a live row of it.
pub(crate) unsafe fn wait_for_return(
    summary: *mut CamelFolderSummary,
    info: *mut CamelMessageInfo,
    filing: Filing,
) {
    // SAFETY: the contract above.
    unsafe {
        set_pending_filing(info, Some(filing));
        set_can_miss(info, false);
        camel_message_info_set_folder_flagged(info, GTRUE);
        save_row(summary, info);
    }
}

/// Lets each row of `uids` that the user undeleted after a removal with no answer wait for
/// a filing into `folder` ([`was_undeleted`]). A refresh keeps a row that waits.
///
/// The server can have moved the message into the trash, so the filing takes it out of there.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
pub(crate) unsafe fn queue_undeleted(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uids: &[CString],
) {
    for uid in uids {
        // SAFETY: the contract above. `Owned` releases the reference of the row.
        unsafe {
            let row = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()));
            let Some(row) = row.filter(|row| {
                was_undeleted(row.as_ptr())
                    && pending_filing(row.as_ptr()).is_none()
                    && camel_message_info_get_flags(row.as_ptr()) & CAMEL_MESSAGE_DELETED == 0
            }) else {
                continue;
            };
            let (Some(here), Some(store)) = (mailbox_of(folder), parent_store(folder)) else {
                return;
            };
            let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
            let tree = store.folders(CAMEL_STORE_FOLDER_NONE).ok();
            let trash = tree.as_ref().and_then(|tree| match &owner {
                Some(owner) => tree.shared_role(owner, FolderRole::Trash),
                None => tree.role(FolderRole::Trash),
            });
            let filing = match trash.map(|trash| &trash.id).filter(|id| **id != here) {
                Some(trash) => Filing::moved_from_account(trash.clone(), owner, here),
                None => Filing::copied_into(here),
            };
            wait_for_return(summary, row.as_ptr(), filing);
        }
    }
}

/// Marks the rows of a queued `filing` that was sent and got no answer. The server can
/// have the message in the destination ([`got_no_answer`]), and it can miss the message
/// in the folder that a move leaves ([`can_miss`]).
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
unsafe fn note_no_answer(folder: *mut CamelFolder, uid: &CStr, filing: &Filing) {
    // SAFETY: the contract above. `opened` keeps the summary alive, and `Owned` releases
    // the reference of the row.
    unsafe {
        let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
        for mailbox in [Some(filing.into_mailbox()), filing.out_of_mailbox()] {
            let Some(mailbox) = mailbox else { continue };
            let Some(opened) = open_folder(folder, mailbox, owner.as_ref()) else {
                continue;
            };
            let summary = camel_folder_get_folder_summary(opened.as_ptr());
            if summary.is_null() {
                continue;
            }
            let row = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()));
            let Some(row) = row.filter(|row| pending_filing(row.as_ptr()).is_some()) else {
                continue;
            };
            match mailbox == filing.into_mailbox() {
                true => set_no_answer(row.as_ptr(), true),
                false => set_can_miss(row.as_ptr(), true),
            }
            save_row(summary, row.as_ptr());
        }
    }
}

/// Marks the rows of an online move or removal that got no answer. The rows stay, but the
/// server can miss the messages in this folder ([`can_miss`]).
///
/// # Safety
///
/// `summary` must point at the live summary of the folder that the messages leave.
pub(crate) unsafe fn note_no_answer_for<'a>(
    summary: *mut CamelFolderSummary,
    uids: impl IntoIterator<Item = &'a CStr>,
) {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        for uid in uids {
            if let Some(row) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) {
                set_can_miss(row.as_ptr(), true);
                camel_message_info_set_dirty(row.as_ptr(), GTRUE);
            }
        }
        camel_folder_summary_touch(summary);
        save_summary(summary);
    }
}

/// Files the message into `folder` again, if the row there shows it and the server can miss
/// it there ([`can_miss`]).
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn restore_missing(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
) -> Result<(), StoreError> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let row = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()));
        let Some(row) = row.filter(|row| {
            can_miss(row.as_ptr())
                && camel_message_info_get_flags(row.as_ptr()) & CAMEL_MESSAGE_DELETED == 0
        }) else {
            return Ok(());
        };
        let (Some(here), Ok(text)) = (mailbox_of(folder), uid.to_str()) else {
            return Ok(());
        };
        let store = parent_store(folder).ok_or(StoreError::Disconnected)?;
        let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
        match store.file_message(&Id::new(text), owner.as_ref(), &Filing::copied_into(here)) {
            Ok(()) => {}
            // The server has no such message, so nothing can destroy it.
            Err(StoreError::NoMessage(_)) => return Ok(()),
            Err(problem) => return Err(problem),
        }
        set_can_miss(row.as_ptr(), false);
        save_row(summary, row.as_ptr());
    }
    Ok(())
}

/// The row of the message in `folder`, if the user deleted it there.
///
/// The mark of a row that waits for a move out of `folder` is not a deletion: it hides
/// the row. A row that waits for a copy, or for its arrival, is deleted by the mark.
///
/// # Safety
///
/// `folder` must point at a live `CamelFolder`.
pub(crate) unsafe fn deleted_in(
    folder: *mut CamelFolder,
    uid: &CStr,
) -> Option<Owned<CamelMessageInfo>> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        if summary.is_null() {
            return None;
        }
        let info = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))?;
        let marked = camel_message_info_get_flags(info.as_ptr()) & CAMEL_MESSAGE_DELETED != 0;
        let hidden = pending_filing(info.as_ptr()).is_some_and(|own| left_here(folder, &own));
        (marked && !hidden).then_some(info)
    }
}

/// The queued move of the message out of `folder`, if its row there waits for one.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
pub(crate) unsafe fn move_out_of(folder: *mut CamelFolder, uid: &CStr) -> Option<Filing> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        if summary.is_null() {
            return None;
        }
        let info = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))?;
        pending_filing(info.as_ptr()).filter(|own| left_here(folder, own))
    }
}

/// Changes the queued move `own` of the message out of `folder` into a copy, because
/// the message came back to `folder` from a third folder.
///
/// The walks have no order, so the move can reach the server after the filing that
/// brought the message back. It would then take the message out again.
///
/// `origin` is for a Junk folder: the mailbox that the message came back from.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
pub(crate) unsafe fn keep_returned(
    folder: *mut CamelFolder,
    uid: &CStr,
    own: &Filing,
    origin: Option<Id>,
) {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let summary = camel_folder_get_folder_summary(folder);
        if summary.is_null() {
            return;
        }
        let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) else {
            return;
        };
        if origin.is_some() {
            set_junk_origin(info.as_ptr(), origin);
            save_row(summary, info.as_ptr());
        }
        if show_as_copy(summary, info.as_ptr(), own) {
            keep_in_destination(folder, uid, own);
            // The copy is on the other row, and this row brings the message here again.
            if own.other_account().is_none()
                && can_miss(info.as_ptr())
                && let Some(here) = mailbox_of(folder)
            {
                wait_for_return(summary, info.as_ptr(), Filing::copied_into(here));
            }
        }
    }
}

/// The filing that adds the message where `moved` puts it, and removes it nowhere.
fn as_copy(moved: &Filing) -> Filing {
    let into = moved.into_mailbox().clone();
    let copy = match moved.out_of_mailbox() {
        Some(origin) => {
            Filing::copied_from_account(origin.clone(), moved.origin_owner().cloned(), into)
        }
        None => Filing::copied_into(into),
    };
    match moved.other_account() {
        Some(account) => copy.into_other_account(account.clone()),
        None => copy,
    }
}

/// Changes the queued move `moved` of the row that it hides into a copy, and shows
/// the row again. Returns `false` if the row has a different filing.
///
/// # Safety
///
/// `summary` must be a live summary and `info` a live row of it.
unsafe fn show_as_copy(
    summary: *mut CamelFolderSummary,
    info: *mut CamelMessageInfo,
    moved: &Filing,
) -> bool {
    // SAFETY: the contract above.
    unsafe {
        if swap_pending_filing(info, Some(moved), Some(as_copy(moved))).is_err() {
            return false;
        }
        // The click asked for the move that does not take place now.
        set_junk_click(info, None);
        take_deletion_off(info);
        camel_message_info_set_folder_flagged(info, GTRUE);
        save_row(summary, info);
    }
    true
}

/// Changes the queued move `moved` out of `folder` into a copy on the row that its
/// destination has. A move into a different account has no such row.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
unsafe fn keep_in_destination(folder: *mut CamelFolder, uid: &CStr, moved: &Filing) {
    if moved.other_account().is_some() {
        return;
    }
    // SAFETY: the contract above. `opened` keeps the summary alive, and `Owned`
    // releases the reference of the row.
    unsafe {
        let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
        let Some(opened) = open_folder(folder, moved.into_mailbox(), owner.as_ref()) else {
            return;
        };
        let summary = camel_folder_get_folder_summary(opened.as_ptr());
        if summary.is_null() {
            return;
        }
        if let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            && swap_pending_filing(info.as_ptr(), Some(moved), Some(as_copy(moved))).is_ok()
        {
            camel_message_info_set_folder_flagged(info.as_ptr(), GTRUE);
            save_row(summary, info.as_ptr());
        }
    }
}

/// Gives the destination folder a row for a message whose filing is still
/// queued, and reports whether it added one.
///
/// The row is a clone of the source row, under the same uid. JMAP gives a
/// message one id per account (RFC 8621 §4.1), and filing it into another
/// mailbox makes no second object, so the uid of the destination row is the
/// uid the message already has.
///
/// The clone carries the same filing as the row it came from. Thus the walk
/// of the destination folder alone completes the whole move: it files the
/// message in and takes it out of the mailbox it came from, in one patch.
/// The walk removes a row only in the folder the message leaves
/// ([`left_here`]), so this row stays where the user put it.
///
/// The clone also loses the hide mark that the source row of a move carries
/// ([`queue_filing`]). `camel_message_info_clone` copies the flags word, and
/// a destination row that keeps that mark hides the message in the folder
/// the user chose, as well as in the folder it came from.
///
/// Four rows get no row in the destination:
///
/// - A row that waits for its own upload ([`crate::append`]'s queue). Its uid
///   names nothing on the server, so a second row would ask for a second
///   upload of the same message.
/// - A row the destination already has. The destination is then a mailbox the
///   message is already in, or a second queued filing of the same message.
///   The test for it and the add are one step, under the lock of the
///   destination summary: see the comment there.
/// - A row that vanished since the caller listed it.
/// - A row whose filing is empty: a second queued move that comes back to the
///   mailbox the first one started from asks the server for nothing.
///
/// With `waits` false, the server has the filing already. The new row then
/// carries no filing, and a row that the destination has is settled
/// ([`settle_arrival`]). `origin` is for a Junk folder: the mailbox that the
/// message came from.
///
/// # Safety
///
/// `summary` must point at a live `CamelFolderSummary` and `destination` at a
/// live `CamelFolder`.
pub(crate) unsafe fn arrive(
    summary: *mut CamelFolderSummary,
    destination: *mut CamelFolder,
    uid: &CStr,
    filing: &Filing,
    waits: bool,
    origin: Option<Id>,
) -> bool {
    if filing.is_empty() {
        return false;
    }
    // SAFETY: the contract above.
    let target = unsafe { camel_folder_get_folder_summary(destination) };
    if target.is_null() || target == summary {
        return false;
    }
    // SAFETY: the contract above. `Owned` releases the row's reference when it
    // drops at the end of this function.
    let Some(info) = (unsafe { Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) })
    else {
        return false;
    };
    // SAFETY: `info` is a live row for as long as this function holds it.
    if unsafe { pending_append(info.as_ptr()) }.is_some() {
        return false;
    }
    // SAFETY: `info` is a live row and `target` a live summary of this
    // provider, so the clone comes back as a row of this provider's own type
    // with `target` as its summary.
    let copy = unsafe { Owned::from_raw(camel_message_info_clone(info.as_ptr(), target)) };
    let Some(copy) = copy else {
        return false;
    };
    // SAFETY: `copy` is a row this function owns until `camel_folder_summary_
    // add` below gives the summary its own reference. `add` also marks the row
    // for the work list that `crate::synchronize` walks.
    unsafe {
        set_pending_filing(copy.as_ptr(), waits.then(|| filing.clone()));
        set_junk_origin(copy.as_ptr(), origin.clone());
        let marks = CAMEL_MESSAGE_DELETED | CAMEL_MESSAGE_JUNK_LEARN;
        camel_message_info_set_flags(copy.as_ptr(), marks, 0);
        if waits {
            // [`join_other_filings`] can give this destination to that filing too.
            set_late_filing(copy.as_ptr(), has_late_filing(info.as_ptr()));
            start_clone(summary, info.as_ptr(), copy.as_ptr());
        } else {
            set_start_keywords(copy.as_ptr(), None);
            // A click during the request goes with the message.
            set_junk_click(copy.as_ptr(), junk_click(info.as_ptr()));
            settled_elsewhere(target, uid);
        }
    }
    // The question and the add are one step. `force_keep_uid` keeps the uid of
    // the clone, which also tells Camel to skip its own test for a uid the
    // summary has already (`camel_folder_summary_add` in
    // `camel-folder-summary.c` of evolution-data-server 3.52.3). A refresh of
    // this same folder adds its rows under this same lock
    // ([`crate::summary::apply_delta`]), so a uid that arrives between the two
    // would get a second add, and with it a second count of one message.
    //
    // The lock holds across these two calls alone. Both take this summary and
    // no other lock, so no other thread can wait the other way round. The work
    // above needs the summary of the *source* and the row of the clone, and
    // stays outside.
    // SAFETY: a live summary, a uid that outlives the call, and a row this
    // function owns. Camel's summary lock is recursive: both calls take it
    // again themselves.
    let added = unsafe {
        camel_folder_summary_lock(target);
        let arrived = camel_folder_summary_check_uid(target, uid.as_ptr()) != GFALSE;
        if !arrived {
            camel_folder_summary_add(target, copy.as_ptr(), GTRUE);
        }
        camel_folder_summary_unlock(target);
        !arrived
    };
    if waits && !added {
        // SAFETY: the contract above.
        unsafe { give_to_arrival(info.as_ptr(), target, uid) };
    }
    if !waits {
        // SAFETY: the contract above. A row of the summary is live.
        unsafe {
            match added {
                true => clear_mark_unless_clicked(target, copy.as_ptr()),
                false => settle_arrival(destination, target, uid, filing, info.as_ptr(), origin),
            }
        }
    }
    if !added {
        if waits && filing.out_of_mailbox().is_some() {
            // The user copied the message there first. With two different filings, each
            // row sends its own, and the second one can undo a later step.
            // SAFETY: the contract above.
            unsafe { join_arrival(info.as_ptr(), target, uid, filing) };
        }
        if waits {
            // SAFETY: the contract above.
            unsafe { expect_late_filing(target, uid, filing) };
        }
        return false;
    }
    tracing::trace!(uid = uid.to_string_lossy().as_ref(), "arrival");
    true
}

/// Marks the row that the destination has already, if it does not carry `filing`
/// itself ([`has_late_filing`]).
///
/// # Safety
///
/// `target` must point at the live summary of the destination.
unsafe fn expect_late_filing(target: *mut CamelFolderSummary, uid: &CStr, filing: &Filing) {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        if let Some(row) = Owned::from_raw(camel_folder_summary_get(target, uid.as_ptr()))
            && pending_filing(row.as_ptr()).as_ref() != Some(filing)
        {
            set_late_filing(row.as_ptr(), true);
            save_row(target, row.as_ptr());
        }
    }
}

/// Whether `summary` has a row for `uid` that waits for no filing.
///
/// # Safety
///
/// `summary` must be NULL or point at a live summary of this provider.
pub(crate) unsafe fn settled_row(summary: *mut CamelFolderSummary, uid: &CStr) -> bool {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        !summary.is_null()
            && camel_folder_summary_check_uid(summary, uid.as_ptr()) != GFALSE
            && Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
                .is_some_and(|row| pending_filing(row.as_ptr()).is_none())
    }
}

/// Gives the queued move `moved` of the row `from` to the row of its destination, if that
/// row waits for a copy from the same folder.
///
/// # Safety
///
/// `from` must be a live row, and `target` must point at the live summary of the destination.
unsafe fn join_arrival(
    from: *mut CamelMessageInfo,
    target: *mut CamelFolderSummary,
    uid: &CStr,
    moved: &Filing,
) {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        if let Some(row) = Owned::from_raw(camel_folder_summary_get(target, uid.as_ptr()))
            && swap_pending_filing(row.as_ptr(), Some(&as_copy(moved)), Some(moved.clone())).is_ok()
        {
            // A move out of Junk takes the junk mark away. A mark that stays here moves
            // the message back to Junk.
            if junk_click(row.as_ptr()).is_none() {
                copy_junk_mark(from, row.as_ptr());
            }
            save_row(target, row.as_ptr());
        }
    }
}

/// Brings the row that the destination already has in line with a filing that
/// the server just accepted for `sent`, the row in the other folder.
///
/// # Safety
///
/// `destination` must point at a live `CamelFolder`, `target` at its summary,
/// and `sent` at a live row.
unsafe fn settle_arrival(
    destination: *mut CamelFolder,
    target: *mut CamelFolderSummary,
    uid: &CStr,
    filing: &Filing,
    sent: *mut CamelMessageInfo,
    origin: Option<Id>,
) {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        let Some(row) = Owned::from_raw(camel_folder_summary_get(target, uid.as_ptr())) else {
            return;
        };
        let row = row.as_ptr();
        match pending_filing(row) {
            // The clone of the sent row. It has the origin already.
            Some(waiting) if waiting == *filing => {
                set_pending_filing(row, None);
                copy_server_keywords(sent, row);
                clear_mark_unless_clicked(target, row);
            }
            // An old move out of here, which the message has undone.
            Some(waiting) if left_here(destination, &waiting) => {
                set_pending_filing(row, None);
                keep_in_destination(destination, uid, &waiting);
                copy_keywords(sent, row);
                set_junk_click(row, None);
                copy_server_keywords(sent, row);
                take_deletion_off(row);
                clear_mark_unless_clicked(target, row);
            }
            Some(_) => return,
            None if origin.is_some() => set_junk_origin(row, origin),
            None => return,
        }
        // The columns of this provider do not mark the row for a save.
        camel_message_info_set_dirty(row, GTRUE);
        camel_folder_summary_touch(target);
    }
}

/// Whether [`replay_filing`] also sends the junk mark of the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    Send,
    /// As `Send`, for a filing that this walk made. No refresh skipped its row.
    SendNew,
    /// A second filing takes the mark.
    Hold,
}

/// What one [`replay_filing`] call leaves for its caller to do.
pub(crate) struct Replay {
    /// Whether the caller removes this row from the summary and tells Camel.
    pub(crate) remove: bool,
    /// The failure to report, if the call had one.
    pub(crate) failure: Option<StoreError>,
    /// The filing that landed, for [`settle_other_rows`].
    pub(crate) landed: Option<Filing>,
}

impl Replay {
    /// The row stays as it is and there is nothing to report.
    fn nothing() -> Self {
        Self {
            remove: false,
            failure: None,
            landed: None,
        }
    }

    /// The filing still waits, because of `problem`.
    pub(crate) fn failed(problem: StoreError) -> Self {
        Self {
            failure: Some(problem),
            ..Self::nothing()
        }
    }
}

/// Completes a filing that [`file_message`] could not send while offline, for
/// one row of the work list [`crate::synchronize::synchronize_sync`] walks.
///
/// A landed move asks the caller to remove the row, the same as an immediate
/// move in [`transfer_messages_to_sync`] above. A copy never removes a row.
///
/// Still offline is not a failure, the same "write it later" rule
/// [`crate::expunge`] uses for a deleted mark: the row and its filing stay,
/// untouched, for the next walk. After a transport failure they stay too, and
/// the failure goes back to the caller.
///
/// A refusal that no retry changes ends the filing instead (the module
/// header, "A filing that the server refuses for good"). Both the removal of
/// the destination row and the reason go back to the caller, which has the
/// one `camel_folder_changed` of the walk and its error report.
///
/// Each of those outcomes writes the row after the request, and the row is
/// not locked across it. A filing that another thread queued on the row in
/// that window is not this call's to clear, and the row stays where it is,
/// because the row carries that filing: see [`settle_sent_filing`].
///
/// A junk mark goes in the request of the filing. The clone in the other
/// folder must not send that request again, because a server learns from each
/// one, so `walk` settles the clone too.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
pub(crate) unsafe fn replay_filing(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
    mark: Mark,
) -> Replay {
    // SAFETY: the contract above. `Owned` releases the row's reference when it
    // drops at the end of this function.
    let Some(info) = (unsafe { Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr())) })
    else {
        return Replay::nothing();
    };
    // SAFETY: `info` is a live row for as long as this function holds it.
    let Some(filing) = (unsafe { pending_filing(info.as_ptr()) }) else {
        return Replay::nothing();
    };
    // The upload did not land, so the server has no message to file.
    // SAFETY: as above.
    if unsafe { pending_append(info.as_ptr()) }.is_some() {
        return Replay::nothing();
    }
    let Ok(text) = uid.to_str() else {
        return Replay::nothing();
    };
    let moving = filing.out_of_mailbox().is_some();
    // SAFETY: the contract above: a live folder of this provider.
    let leaves_here = unsafe { left_here(folder, &filing) };
    // SAFETY: the contract above.
    let owner = unsafe { JmapFolder::borrow(folder) }.and_then(JmapFolder::owner);
    let crosses = filing.other_account().is_some();
    // SAFETY: `folder` is live by the contract above.
    let store = unsafe { parent_store(folder) };
    // SAFETY: `info` is still the live row. Read before its flags, so that a
    // click after this point stays.
    let click = unsafe { junk_click(info.as_ptr()) };
    let marked = match mark != Mark::Hold && !crosses {
        // SAFETY: `info` is still the live row, and `folder` a live folder.
        true => unsafe { junk_change(folder, info.as_ptr()) },
        false => None,
    };
    // The server can have the keyword already, for example from an upload. Then
    // the click has no keyword change to send, but it still moves the message.
    let by_mark = marked.is_some() || (mark != Mark::Hold && !crosses && click.is_some());
    // SAFETY: the contract above.
    let arrived = unsafe { arrived_here(folder, &filing) };
    // The other folder that has a row with this filing.
    let twin = match filing.out_of_mailbox() {
        Some(out_of) if arrived && (marked.is_some() || mark == Mark::Hold) => Some(out_of),
        _ => None,
    };
    if crosses && moving {
        // SAFETY: the contract above.
        if let Err(failure) = unsafe { land_other_arrivals(walk, folder, uid) } {
            // The original must stay, because the server can have no other copy.
            // SAFETY: `info` is still the live row.
            unsafe { camel_message_info_set_folder_flagged(info.as_ptr(), GTRUE) };
            let failure =
                Some(failure).filter(|failure| !matches!(failure, StoreError::Disconnected));
            return Replay {
                failure,
                ..Replay::nothing()
            };
        }
    }
    let result = match (store, crosses) {
        (Some(store), false) => match &marked {
            Some((change, _)) => store.refile(&Id::new(text), owner.as_ref(), &filing, change),
            None => store.file_message(&Id::new(text), owner.as_ref(), &filing),
        },
        (Some(store), true) => store
            .replay_transfer_between_accounts(&Id::new(text), owner.as_ref(), &filing)
            .map(drop),
        (None, _) => Err(StoreError::Disconnected),
    };
    // With no answer, the server can have the message there too.
    let refused = (result.as_ref()).is_err_and(|problem| !problem.can_have_landed());
    if let Some(store) = store.filter(|_| !crosses && !refused) {
        store.set_unlisted(&Id::new(text), filing.into_mailbox());
        if result.is_err() {
            // SAFETY: the contract above.
            unsafe {
                note_no_answer(folder, uid, &filing);
                if let Some((change, _)) = &marked {
                    note_unsure_keywords(info.as_ptr(), change);
                }
            }
        }
    }
    match result {
        Ok(()) => {
            // SAFETY: `info` is still the live row.
            unsafe {
                if let Some((_, sent)) = marked {
                    set_server_keywords(info.as_ptr(), sent);
                }
                if by_mark {
                    settle_junk_click(info.as_ptr(), click);
                }
                if let Some(store) = store.filter(|_| !leaves_here) {
                    follow_own_filing(store, summary, owner.as_ref(), info.as_ptr());
                }
            }
            // SAFETY: the contract above.
            unsafe {
                if let Some(out_of) = twin {
                    walk.drop_twin(folder, uid, &filing, out_of);
                } else if by_mark && leaves_here {
                    walk.arrive(folder, summary, uid, &filing, false);
                }
            }
            if arrived {
                // A refresh of this folder can have started during the request.
                // SAFETY: the contract above.
                unsafe { settled_elsewhere(summary, uid) };
            }
            // A filing into a different account starts no chain: the message
            // has a new id there, so no later filing amends this one.
            let settled = match crosses {
                // SAFETY: `info` is still the live row.
                true => unsafe { swap_pending_filing(info.as_ptr(), Some(&filing), None) }.is_ok(),
                // SAFETY: as above.
                false => unsafe {
                    settle_sent_filing(info.as_ptr(), &filing, owner.as_ref(), arrived)
                },
            };
            if !settled {
                // The row still has a filing to send. Keep it on the work
                // list: an empty join cleared the mark with the filing it
                // took away.
                // SAFETY: `info` is still the live row.
                unsafe { camel_message_info_set_folder_flagged(info.as_ptr(), GTRUE) };
                tracing::trace!(uid = text, "amended a filing queued during the replay");
                return Replay::nothing();
            }
            // SAFETY: a live summary and its live row.
            unsafe { clear_mark_unless_clicked(summary, info.as_ptr()) };
            tracing::trace!(uid = text, "replayed filing");
            Replay {
                remove: leaves_here,
                failure: None,
                landed: (!crosses).then_some(filing),
            }
        }
        Err(StoreError::Disconnected) => {
            // Still offline. Keep the mark, or the row falls off the work
            // list with its filing still unsent.
            // SAFETY: `info` is still the live row.
            unsafe { camel_message_info_set_folder_flagged(info.as_ptr(), GTRUE) };
            Replay::nothing()
        }
        Err(StoreError::NoMessage(_)) => {
            // Another client destroyed the message before this filing could
            // land. There is nothing left to file. The row itself is not
            // removed here, the same restraint `push_row` already applies to
            // a vanished message: the next refresh finds it gone and removes it.
            if arrived {
                // The answer of a refresh can leave out this row.
                // SAFETY: the contract above.
                unsafe { settled_elsewhere(summary, uid) };
            }
            // SAFETY: `info` is still the live row.
            if unsafe { swap_pending_filing(info.as_ptr(), Some(&filing), None) }.is_err() {
                // A filing queued during the request, for a message the
                // server no longer has. It is not this call's to clear: the
                // next walk sends it, and ends it the same way.
                tracing::trace!(uid = text, "kept a filing queued during the replay");
                return Replay::nothing();
            }
            // SAFETY: `info` is still the live row, in a live summary.
            unsafe {
                camel_message_info_set_folder_flagged(info.as_ptr(), GFALSE);
                // A refresh can have skipped this row when it waited, and no
                // later delta names the message. A full listing removes it.
                forget_saved_state(summary);
            }
            tracing::trace!(uid = text, "dropped filing");
            Replay::nothing()
        }
        // A refusal that no retry changes. Undo the filing, and the
        // destination row that showed it, instead of asking again for ever.
        Err(refusal) if refusal.refuses_retry() => {
            // SAFETY: the contract above.
            unsafe {
                if let Some(out_of) = twin {
                    walk.restore_twin(folder, uid, &filing, out_of);
                } else if by_mark && leaves_here {
                    walk.drop_refused_twin(folder, uid, &filing);
                }
                if arrived {
                    // The answer of a refresh can leave out this row.
                    settled_elsewhere(summary, uid);
                }
            }
            // SAFETY: `info` is still the live row.
            if unsafe { swap_pending_filing(info.as_ptr(), Some(&filing), None) }.is_err() {
                // A filing queued during the request. The refused one never
                // reached the server, so that filing is still true for a
                // message that never moved: keep it, and the hide and the
                // mark its own writer set with it. The refusal still goes
                // to the caller.
                tracing::trace!(uid = text, "kept a filing queued during the replay");
                return Replay {
                    remove: false,
                    failure: Some(refusal),
                    landed: None,
                };
            }
            // SAFETY: `info` is still the live row, in a live summary.
            unsafe {
                // A refresh can have skipped this row when it waited, as above.
                if mark != Mark::SendNew {
                    forget_saved_state(summary);
                }
                // Undoes queue_filing's hide, before the folder-flagged
                // clear below: Camel's own `camel_message_info_set_flags`
                // sets `CAMEL_MESSAGE_FOLDER_FLAGGED` again on any change
                // it makes, so clearing it first would not last. A no-op
                // for the destination row of a copy or a move, which this
                // mark never reached. A removal that waited for the filing must
                // not destroy a message that has no copy.
                if moving || removal_requested(info.as_ptr()) {
                    take_deletion_off(info.as_ptr());
                }
                clear_mark_unless_clicked(summary, info.as_ptr());
            }
            tracing::trace!(uid = text, "rolled back filing");
            Replay {
                // SAFETY: the contract above: a live folder of this provider.
                remove: unsafe { arrived_here(folder, &filing) },
                failure: Some(refusal),
                landed: None,
            }
        }
        Err(other) => {
            // Still pending: a transport failure (a DNS failure, a refused
            // connection, a TLS failure) is as unsent as `Disconnected`
            // above. Keep the mark the same way.
            // SAFETY: `info` is still the live row.
            unsafe { camel_message_info_set_folder_flagged(info.as_ptr(), GTRUE) };
            tracing::trace!(uid = text, "kept filing pending after a transport failure");
            Replay {
                remove: false,
                failure: Some(other),
                landed: None,
            }
        }
    }
}

/// Settles the rows that carry the filings of `landed` in the other folder.
///
/// The source row and the destination row of a queued filing carry the same
/// request, and each walk reads one folder. The other folder can stay closed
/// for days. Its row would then send the request again, and put the message
/// back into a mailbox that it has left since.
///
/// The row of a mailbox that the message left goes away. A different row only
/// loses the filing. A row with a different filing, or with a keyword change
/// that the server did not take, stays as it is.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`: the one whose walk sent `landed`.
pub(crate) unsafe fn settle_other_rows(folder: *mut CamelFolder, landed: Vec<(CString, Filing)>) {
    // SAFETY: the contract above.
    let here = unsafe { JmapFolder::borrow(folder) }.and_then(JmapFolder::owner);
    let mut places = BTreeMap::<_, Vec<_>>::new();
    for (uid, sent) in landed {
        // SAFETY: the contract above.
        let place = match unsafe { arrived_here(folder, &sent) } {
            // A copy beside a waiting filing has no other row.
            true => match sent.out_of_mailbox().or(sent.copy_source()) {
                Some(origin) => (origin.clone(), sent.origin_owner().cloned()),
                None => continue,
            },
            false => (sent.into_mailbox().clone(), here.clone()),
        };
        places.entry(place).or_default().push((uid, sent));
    }
    for ((mailbox, owner), rows) in places {
        // SAFETY: the contract above. `Owned` keeps the folder, thus also its
        // summary, alive for the calls.
        unsafe {
            let Some(other) = open_folder(folder, &mailbox, owner.as_ref()) else {
                continue;
            };
            let summary = camel_folder_get_folder_summary(other.as_ptr());
            if !summary.is_null() {
                settle_rows_of(other.as_ptr(), summary, &rows);
            }
        }
    }
}

/// The part of [`settle_other_rows`] for one folder.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn settle_rows_of(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    rows: &[(CString, Filing)],
) {
    let mut changes = Changes::new();
    let mut cleared = false;
    for (uid, sent) in rows {
        // SAFETY: the contract above. `Owned` releases the reference of the row.
        unsafe {
            let Some(info) = Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            else {
                continue;
            };
            if pending_filing(info.as_ptr()).as_ref() != Some(sent) {
                continue;
            }
            if let Some(store) = parent_store(folder).filter(|_| !left_here(folder, sent)) {
                let owner = JmapFolder::borrow(folder).and_then(JmapFolder::owner);
                follow_own_filing(store, summary, owner.as_ref(), info.as_ptr());
            }
            settled_elsewhere(summary, uid);
            if left_here(folder, sent) {
                // The row is the only record of its keyword change. It keeps the
                // filing until it goes: a hidden row with no filing is a removal.
                // A junk mark goes with it: the row that sent the filing has the
                // newer mark.
                if push_row(folder, summary, uid).is_ok()
                    && remove_settled_row(summary, uid)
                    && let Ok(text) = uid.to_str()
                {
                    changes.remove(text);
                }
            } else if swap_pending_filing(info.as_ptr(), Some(sent), None).is_ok() {
                // A mark with no click came with the filing, and was sent with it.
                if junk_click(info.as_ptr()).is_none() && has_junk_mark(info.as_ptr()) {
                    undo_junk_mark(info.as_ptr());
                }
                clear_mark_unless_clicked(summary, info.as_ptr());
                camel_message_info_set_dirty(info.as_ptr(), GTRUE);
                cleared = true;
            }
        }
    }
    // SAFETY: the contract above.
    unsafe {
        if cleared {
            camel_folder_summary_touch(summary);
            save_summary(summary);
        }
        if !changes.is_empty() {
            camel_folder_changed(folder, changes.as_ptr());
        }
    }
}

/// Sends the queued filing that brings the message of this row here, before a
/// move takes the message out again, or a copy puts it back where it was.
///
/// The server does not have the message in this mailbox before that. A move out
/// of it would leave the message in the first mailbox too, and the filing would
/// undo the copy. With no connection, the filing stays, and [`queue_filing`]
/// joins the two.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn land_arrival_first(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
) -> Result<(), StoreError> {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        if !arrives_here(folder, summary, uid) {
            return Ok(());
        }
        let replay = replay_filing(walk, folder, summary, uid, Mark::Send);
        if let Some(sent) = replay.landed {
            // After a crash, a landed filing on disk would undo the next step.
            save_summary(summary);
            settle_other_rows(folder, vec![(uid.to_owned(), sent)]);
        }
        replay.failure.map_or(Ok(()), Err)
    }
}

/// Sends the queued copies of the message into other folders of this account,
/// before a removal that can destroy the original: "Empty Trash", or a move
/// into a different account.
///
/// Each copy waits only on the row of its own folder. The server does not know
/// it, and destroys an original that is in no other mailbox. A copy that does
/// not land stops the removal. The same applies to a folder that still shows the
/// message after a move with no answer ([`restore_missing`]).
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
pub(crate) unsafe fn land_other_arrivals(
    walk: &mut JunkWalk,
    folder: *mut CamelFolder,
    uid: &CStr,
) -> Result<(), StoreError> {
    let others = match walk.cached.take() {
        Some(others) => others,
        // SAFETY: the contract above.
        None => unsafe { cached_siblings(folder) }?,
    };
    // SAFETY: the contract above. `Owned` keeps each folder, thus also its
    // summary, alive for the calls.
    let landed = others.iter().try_for_each(|other| unsafe {
        let summary = camel_folder_get_folder_summary(other.as_ptr());
        if summary.is_null() || waits_for_upload(summary, uid) {
            return Ok(());
        }
        land_arrival_first(walk, other.as_ptr(), summary, uid)?;
        restore_missing(other.as_ptr(), summary, uid)?;
        match arrives_here(other.as_ptr(), summary, uid) {
            true => Err(StoreError::Disconnected),
            false => Ok(()),
        }
    });
    walk.cached = Some(others);
    landed
}

/// The other folders of the account of `folder` that were listed on this
/// computer. A folder that was never listed has no queued copy, and a listing
/// of it only for this question can be long.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder`.
pub(crate) unsafe fn cached_siblings(
    folder: *mut CamelFolder,
) -> Result<Vec<Owned<CamelFolder>>, StoreError> {
    // SAFETY: the contract above.
    let here = unsafe { JmapFolder::borrow(folder) };
    let owner = here.and_then(JmapFolder::owner);
    let mailbox = here.and_then(JmapFolder::mailbox);
    // SAFETY: the contract above.
    let store = unsafe { parent_store(folder) }.ok_or(StoreError::Disconnected)?;
    let tree = store.folders(0)?;
    // SAFETY: the contract above.
    let mut open = unsafe { open_folders(camel_folder_get_parent_store(folder)) };
    let mut siblings = Vec::new();
    for other in tree
        .iter()
        .filter(|other| other.account_id == owner && Some(&other.id) != mailbox.as_ref())
    {
        // After a rename by another client, a mailbox can be open under two paths.
        let already = take_open(&mut open, &other.id, owner.as_ref());
        // SAFETY: the contract above, and `Owned` holds the other folder.
        unsafe {
            match already.is_empty() {
                true => siblings.extend(from_cache(|| open_path(folder, &other.path))),
                false => siblings.extend(
                    (already.into_iter().map(|(_, open)| open))
                        .filter(|open| has_same_origin(folder, open.as_ptr())),
                ),
            }
        }
    }
    Ok(siblings)
}

/// Whether the row waits for the filing that brings its message here.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `summary` at its summary.
unsafe fn arrives_here(
    folder: *mut CamelFolder,
    summary: *mut CamelFolderSummary,
    uid: &CStr,
) -> bool {
    // SAFETY: the contract above. `Owned` releases the reference of the row.
    unsafe {
        Owned::from_raw(camel_folder_summary_get(summary, uid.as_ptr()))
            .and_then(|info| pending_filing(info.as_ptr()))
            .is_some_and(|waiting| arrived_here(folder, &waiting))
    }
}

/// The keyword change of the row and the keywords after it, if the change
/// marks the message as junk or as not junk and the mailbox allows it.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `info` at a live row of it.
pub(crate) unsafe fn junk_change(
    folder: *mut CamelFolder,
    info: *mut CamelMessageInfo,
) -> Option<(KeywordChange, Keywords)> {
    // SAFETY: the contract above.
    unsafe {
        camel_message_info_property_lock(info);
        let (before, after) = compared_keywords(info);
        camel_message_info_property_unlock(info);
        let change = permitted_by_rights(folder, KeywordChange::between(&before, &after));
        let marks = change.marks_junk() || change.marks_not_junk();
        marks.then_some((change, after))
    }
}

/// Takes a junk mark with no click off a row that waits for no filing any more. The mark
/// came with the filing, and without it the mark moves the row to Junk.
///
/// # Safety
///
/// `folder` must point at a live `JmapFolder` and `info` at a live row of it.
unsafe fn drop_carried_mark(folder: *mut CamelFolder, info: *mut CamelMessageInfo) {
    // SAFETY: the contract above.
    unsafe {
        if junk_click(info).is_none()
            && !follow_junk_setting(folder)
            && junk_change(folder, info).is_some_and(|(change, _)| change.marks_junk())
        {
            undo_junk_mark(info);
        }
    }
}

/// Takes the row off the work list, unless a click during the request left
/// a keyword change on it.
///
/// # Safety
///
/// `summary` must be a live summary and `info` a live row of it.
unsafe fn clear_mark_unless_clicked(summary: *mut CamelFolderSummary, info: *mut CamelMessageInfo) {
    // SAFETY: the contract above. Both locks are recursive, and `push_row`
    // takes them in the same order.
    unsafe {
        camel_folder_summary_lock(summary);
        camel_message_info_property_lock(info);
        let (written, shown) = compared_keywords(info);
        let change = KeywordChange::between(&written, &shown);
        if change.is_empty() && junk_click(info).is_none() {
            camel_message_info_set_folder_flagged(info, GFALSE);
        }
        camel_message_info_property_unlock(info);
        camel_folder_summary_unlock(summary);
    }
}

/// Takes the filing that [`replay_filing`] sent off the row, now that the
/// server has it, and gives back whether the row has nothing left to send.
///
/// The row is not locked across the request. Another thread can queue a
/// filing on it in that window: [`rewrite_origin_row`] writes the joined
/// filing of a [`rechain`] here, or clears it for a join that is empty. Such
/// a filing was built for a message that is still where it was, because the
/// first filing of the chain had not been sent yet. This call sent it, so
/// the message is in `sent.into_mailbox()` now, a mailbox the joined filing
/// names nowhere: the message only passes through it. The filing thus gets
/// the one amendment that makes it true again, a move out of that mailbox
/// into the destination the user chose. The row keeps it for the next walk.
///
/// A filing from any other writer stands as it is. It was built for the
/// message where the user saw it, and it adds or removes its own mailboxes,
/// with no assumption about the one this call just filed into.
///
/// Each write goes through [`swap_pending_filing`], so this call only ever
/// replaces a filing it has read. A write that loses to yet another thread
/// reads that thread's filing and answers for it instead.
///
/// `owner` names the account of the mailbox this row lives in, the one
/// [`Filing::into_mailbox`] of `sent` names, so an amendment this call builds
/// can open the right folder on a later rechain.
///
/// `arrival` tells that the row is in the destination of `sent`. A rechain
/// never clears the filing of such a row, it removes the row.
///
/// # Safety
///
/// `info` must point at a live `CamelMessageInfo`.
unsafe fn settle_sent_filing(
    info: *mut CamelMessageInfo,
    sent: &Filing,
    owner: Option<&Id>,
    arrival: bool,
) -> bool {
    let mut held = Some(sent.clone());
    loop {
        let next = match &held {
            // The filing this call sent, and the server has it now.
            Some(filing) if filing == sent => None,
            Some(filing) if rechained_from(sent, filing) => Some(Filing::moved_from_account(
                sent.into_mailbox().clone(),
                owner.cloned(),
                filing.into_mailbox().clone(),
            )),
            Some(filing) => Some(filing.clone()),
            // The walk of the source folder has settled this row.
            None if arrival => None,
            // An empty join: the chain goes back to the mailbox it started
            // in, which a move out of this call's destination reaches now.
            None => sent.out_of_mailbox().map(|origin| {
                Filing::moved_from_account(
                    sent.into_mailbox().clone(),
                    owner.cloned(),
                    origin.clone(),
                )
            }),
        };
        let next = next.filter(|filing| !filing.is_empty());
        let settled = next.is_none();
        // SAFETY: the contract above.
        match unsafe { swap_pending_filing(info, held.as_ref(), next) } {
            Ok(()) => return settled,
            Err(other) => held = other,
        }
    }
}

/// Whether `queued` is `sent` after a [`rechain`]: the same chain, out of
/// the same row, with the destination the user chose last.
///
/// A rechain keeps the mailbox the chain starts in ([`Filing::out_of_mailbox`]
/// for a move, [`Filing::copy_source`] for a copy) and changes only the
/// destination. A filing with no such mailbox starts no chain, and a filing
/// that names another one belongs to another chain. Both are the work of a
/// writer that only overwrote this row.
fn rechained_from(sent: &Filing, queued: &Filing) -> bool {
    let starts_a_chain = sent.out_of_mailbox().is_some() || sent.copy_source().is_some();
    starts_a_chain
        && sent.out_of_mailbox() == queued.out_of_mailbox()
        && sent.copy_source() == queued.copy_source()
}

/// Whether the message leaves the mailbox of this folder when the filing
/// lands, so that the row goes with it.
///
/// Only the folder the move takes the message out of loses its row. The
/// destination row carries the same move filing ([`arrive`]),
/// and a walk there must keep its own row: the message arrives in that
/// mailbox. A copy removes no row anywhere.
///
/// # Safety
///
/// `folder` must be NULL or point at a live `CamelFolder`.
pub(crate) unsafe fn left_here(folder: *mut CamelFolder, filing: &Filing) -> bool {
    let Some(out_of) = filing.out_of_mailbox() else {
        return false;
    };
    // SAFETY: the contract above.
    (unsafe { mailbox_of(folder) }).as_ref() == Some(out_of)
}

/// Whether this row is the arrival record that the folder keeps for itself:
/// the clone of [`arrive`], not the row the transfer came from.
///
/// The mailbox of the folder gives the answer. Only the clone sits in the
/// mailbox that its own filing names. A source row names a different mailbox,
/// for a move and for a copy: a filing into the mailbox that the message is
/// already in is empty, and `transfer_messages_to_sync` stops before it
/// queues one.
///
/// # Safety
///
/// `folder` must be NULL or point at a live `CamelFolder`.
pub(crate) unsafe fn arrived_here(folder: *mut CamelFolder, filing: &Filing) -> bool {
    // A filing into a different account has no clone, and its destination
    // can have the id of this mailbox.
    // SAFETY: the contract above.
    filing.other_account().is_none()
        && (unsafe { mailbox_of(folder) }).as_ref() == Some(filing.into_mailbox())
}

/// The mailbox that `folder` shows, if `folder` is a folder of this provider.
///
/// # Safety
///
/// `folder` must be NULL or point at a live `CamelFolder`.
pub(crate) unsafe fn mailbox_of(folder: *mut CamelFolder) -> Option<Id> {
    // SAFETY: the contract above. The type check makes the borrow below sound,
    // as it does for the store of a folder.
    unsafe { checked_borrow::<_, JmapFolder>(folder, folder_type())?.mailbox() }
}

/// A copy of the uids in Camel's array, one slot per input element, in order.
///
/// A copy, not a borrow: the walk removes rows from the summary and makes one
/// request per uid. The array belongs to the caller, and Camel's vee-folder path
/// rebuilds it between calls.
///
/// A slot is `None` only for a NULL element of `array`. Camel never puts one
/// there in practice, but [`Reported::new`] sizes its own output array from
/// this list's length, which must match the *input* array's length and keep
/// its positions: dropping a hole instead of keeping its slot would shift
/// every later uid's reported result one position out of place.
///
/// # Safety
///
/// `array` must be NULL or a live `GPtrArray` of NUL-terminated strings.
unsafe fn uid_list(array: *mut GPtrArray) -> Vec<Option<CString>> {
    if array.is_null() {
        return Vec::new();
    }
    // SAFETY: the contract above. Each string lives as long as the array, the
    // array outlives this call, and this code copies each string.
    unsafe {
        (0..(*array).len)
            .map(|index| {
                let uid: *const gchar = (*array).pdata.add(index as usize).read().cast();
                (!uid.is_null()).then(|| CStr::from_ptr(uid).to_owned())
            })
            .collect()
    }
}

/// The destination uids of the transferred messages, for a caller that asks.
///
/// In JMAP, the destination uid is the source uid. RFC 8621 §4.1 gives an
/// `Email` one immutable id per account. Filing into a different mailbox makes
/// no second object. Thus this code copies the uid; it does not search for one.
///
/// The array has the shape of Camel's generic transfer, because its callers free
/// that shape. The array has one slot per uid from the start. A message that did
/// not land has `NULL`.
///
/// The way a caller releases a filled slot's string depends on the installed
/// EDS, the same split [`crate::message::new_uncached_uids_array`] already
/// names. Before EDS 3.58, Camel's own `folder_transfer_messages_to_sync`
/// builds this array with a plain `g_ptr_array_new()`, and every Camel-side
/// consumer frees it as elements then container
/// (`g_ptr_array_foreach(g_free)`, then `g_ptr_array_free`). From 3.58, the
/// same function gives the array its own `g_free` and a caller frees it with
/// one call. Giving the wrong one here either leaks (no free function, freed
/// with one call) or double frees (free function present, a caller also
/// frees each element the old way).
struct Reported(*mut GPtrArray);

impl Reported {
    /// Gives the caller an empty array of the correct size, or nothing if the
    /// caller did not ask.
    ///
    /// # Safety
    ///
    /// `out` must be NULL or writable.
    unsafe fn new(out: *mut *mut GPtrArray, len: usize) -> Self {
        if out.is_null() {
            return Self(ptr::null_mut());
        }
        // SAFETY: a new array, sized so that every slot exists before a write.
        // `set_size` sets the new slots to NULL, the value for a message that
        // did not land. The ownership contract of a filled slot's string is
        // the struct doc's EDS-version split.
        unsafe {
            #[cfg(camel_folder_get_uids)]
            let array = g_ptr_array_new();
            #[cfg(not(camel_folder_get_uids))]
            let array = g_ptr_array_new_with_free_func(Some(g_free));
            g_ptr_array_set_size(array, len as c_int);
            *out = array;
            Self(array)
        }
    }

    /// Records the destination uid of the message at `index` of the caller's list.
    ///
    /// # Safety
    ///
    /// `index` must be below the length this was built with, and `uid`
    /// NUL-terminated.
    unsafe fn set(&self, index: usize, uid: &CStr) {
        if self.0.is_null() {
            return;
        }
        // SAFETY: the contract above. The caller frees the copy.
        unsafe { *(*self.0).pdata.add(index) = g_strdup(uid.as_ptr()).cast() };
    }
}

/// The path that Camel uses as the key of the folder, for an error message.
///
/// # Safety
///
/// `folder` must be NULL or point at a live `CamelFolder`.
unsafe fn name_of(folder: *mut CamelFolder) -> String {
    if folder.is_null() {
        return String::new();
    }
    // SAFETY: the accessor returns a string that the folder owns and that
    // outlives the call. `read_string` copies it.
    unsafe { read_string(camel_folder_get_full_name(folder)).unwrap_or_default() }
}

#[cfg(test)]
mod tests {
    use std::ffi::CString;
    use std::ptr;

    use glib_sys::{g_free, g_ptr_array_add, g_ptr_array_free, g_ptr_array_new_with_free_func};
    use jmap_mail_sync::Filing;
    use jmap_proto::Id;

    use super::{rechained_from, uid_list};

    /// A NULL element of Camel's uid array never happens in practice, but
    /// `uid_list` must keep its position rather than compact it away:
    /// `Reported::new` sizes its own output array from this list's length,
    /// which Camel's contract keys to the *input* array's length and
    /// positions.
    #[test]
    fn a_null_hole_in_camels_array_keeps_its_own_position() {
        // SAFETY: a `GPtrArray` built and freed entirely within this test,
        // never shared with another thread or call.
        unsafe {
            let array = g_ptr_array_new_with_free_func(Some(g_free));
            let first = CString::new("E1").unwrap();
            let third = CString::new("E3").unwrap();
            g_ptr_array_add(array, glib_sys::g_strdup(first.as_ptr()).cast());
            g_ptr_array_add(array, ptr::null_mut());
            g_ptr_array_add(array, glib_sys::g_strdup(third.as_ptr()).cast());

            let uids = uid_list(array);

            g_ptr_array_free(array, glib_sys::GTRUE);

            assert_eq!(
                uids.len(),
                3,
                "a hole must not shorten the list Reported::new sizes from"
            );
            assert_eq!(uids[0].as_deref(), Some(first.as_c_str()));
            assert_eq!(uids[1], None, "the hole stays a hole, at its own index");
            assert_eq!(uids[2].as_deref(), Some(third.as_c_str()));
        }
    }

    /// `settle_sent_filing` amends a rechained filing, and only that one. A
    /// rechain keeps the mailbox the chain starts in and changes only the
    /// destination, so the two filings agree on that mailbox.
    #[test]
    fn only_a_filing_of_the_same_chain_is_a_rechain_of_the_sent_one() {
        let (inbox, archive, projects) = (Id::new("M1"), Id::new("M2"), Id::new("M3"));
        let moved = Filing::moved(inbox.clone(), archive.clone());
        assert!(
            rechained_from(&moved, &Filing::moved(inbox.clone(), projects.clone())),
            "a move chain out of the same mailbox is a rechain"
        );
        assert!(
            rechained_from(
                &Filing::copied_from(inbox.clone(), archive.clone()),
                &Filing::copied_from(inbox.clone(), projects.clone())
            ),
            "a copy chain out of the same mailbox is a rechain"
        );
        assert!(
            !rechained_from(&moved, &Filing::copied_into(projects.clone())),
            "a copy out of the row is its own request, not a rechain"
        );
        assert!(
            !rechained_from(
                &Filing::copied_from(inbox.clone(), archive.clone()),
                &Filing::moved(inbox.clone(), projects.clone())
            ),
            "a move out of the row is its own request, not a rechain of a copy"
        );
        assert!(
            !rechained_from(
                &Filing::copied_into(archive),
                &Filing::copied_into(projects)
            ),
            "a copy with no source starts no chain to rechain"
        );
    }
}
