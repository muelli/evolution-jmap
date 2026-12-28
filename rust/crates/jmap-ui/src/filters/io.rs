// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The round trips of the Server Filters page, over the [`crate::link`]
//! connection. The calls block, so use them on worker threads only.

use std::collections::BTreeMap;
use std::ffi::CStr;

use jmap_backend_core::i18n::{N_, translate, translate_with};
use jmap_client::sieve::{SieveCapability, SieveScript, SieveScriptSetRequest};
use jmap_client::{expect_created, expect_destroyed, expect_updated};
use jmap_collection_sync::resources::visible_text;
use jmap_proto::error::SetError;
use jmap_proto::mail::Mailbox;
use jmap_proto::methods::SetRequest;
use jmap_proto::{Id, State};
use serde_json::json;

use crate::filters::form::is_vacation_script;
use crate::filters::rules::Folder;
use crate::link::{self, AccountLink};

/// One script the server holds, with its Sieve source already downloaded.
pub struct LoadedScript {
    pub script: SieveScript,
    pub text: String,
}

/// Everything the page needs to show after a load.
pub struct Loaded {
    /// `None` when the server does not offer Sieve to this account. The page
    /// shows "Your server does not offer server-side filters." instead.
    pub capability: Option<SieveCapability>,
    pub scripts: Vec<LoadedScript>,
    /// Every mailbox of the account, for the folder combo of the rule
    /// dialog. Empty when the server offers no Sieve: the page shows
    /// nothing to put a folder in.
    pub folders: Vec<Folder>,
    /// The `state` of the `SieveScript/get` answer. A save sends it as
    /// `ifInState`, so that it does not overwrite a change of another client.
    pub state: State,
}

/// Loads the account's Sieve capability, every script it holds with its
/// text, and the mailboxes a rule can file into (`SieveScript/get`, one
/// blob download per script, and `Mailbox/get`).
pub fn load(link: &AccountLink) -> Result<Loaded, String> {
    let account = link.features.account_id.clone();
    let capability = link.client.sieve_capability(&account);
    let (scripts, state) = link
        .call(|client| client.sieve_scripts_with_state(&account))
        .map_err(|error| link::describe(&error))?;
    let mut loaded = Vec::with_capacity(scripts.len());
    for script in scripts {
        let text = link
            .call(|client| client.sieve_script_text(&account, &script))
            .map_err(|error| link::describe(&error))?;
        loaded.push(LoadedScript { script, text });
    }
    let folders = if capability.is_some() {
        folders(link)?
    } else {
        Vec::new()
    };
    Ok(Loaded {
        capability,
        scripts: loaded,
        folders,
        state,
    })
}

/// Asks the server whether `text` is a valid Sieve script (RFC 9661
/// Section 2.5), without writing anything. `Ok(None)` means it is valid;
/// `Ok(Some(..))` carries what the server objects to. This is the "Check"
/// button, the one action of the page that does not wait for OK.
pub fn check(link: &AccountLink, text: &str) -> Result<Option<String>, String> {
    let account = link.features.account_id.clone();
    let uploaded = link
        .call(|client| client.upload_blob(&account, "application/sieve", text.as_bytes()))
        .map_err(|error| link::describe(&error))?;
    let validated = link
        .call(|client| client.sieve_script_validate(&account, uploaded.blob_id.clone()))
        .map_err(|error| link::describe(&error))?;
    Ok(validated.error.map(|error| objection(&error)))
}

/// What the server objects to in a script, as one line for display.
fn objection(error: &SetError) -> String {
    let texts = [error.description.as_deref(), Some(&error.error_type)];
    texts
        .into_iter()
        .flatten()
        .find_map(visible_text)
        .unwrap_or_else(link::no_reason)
}

/// The separator between the names of a mailbox and its parent in the
/// `fileinto` argument of a generated rule.
///
/// Both servers tested deliver with "/" and with no other separator; see
/// decision D7 of the plan this page follows.
const FOLDER_SEPARATOR: &str = "/";

/// How far up a parent chain this module walks before it gives up. A
/// mailbox tree is a few levels deep, so a longer chain means the server
/// answered with a cycle. The page still has to finish.
const MAX_FOLDER_DEPTH: usize = 64;

/// Every mailbox of the account, as the rule dialog's folder combo offers
/// it: the JMAP id for `fileinto :mailboxid`, and the full path for plain
/// `fileinto`. The list is sorted by path.
pub fn folders(link: &AccountLink) -> Result<Vec<Folder>, String> {
    let account = link.features.account_id.clone();
    let answer = link
        .call(|client| client.mailbox_get(&account))
        .map_err(|error| link::describe(&error))?;
    let by_id: BTreeMap<&Id, &Mailbox> = answer
        .list
        .iter()
        .filter_map(|mailbox| mailbox.id.as_ref().map(|id| (id, mailbox)))
        .collect();
    let mut folders: Vec<Folder> = by_id
        .iter()
        .map(|(id, mailbox)| Folder {
            id: Some(id.to_string()),
            name: folder_path(mailbox, &by_id),
        })
        .collect();
    folders.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(folders)
}

/// The path of `mailbox`: its own name, with the name of each parent in
/// front of it.
///
/// A parent the answer does not hold ends the walk, so the mailbox keeps
/// the part of its path that is known. A cycle ends it the same way, after
/// [`MAX_FOLDER_DEPTH`] steps.
fn folder_path(mailbox: &Mailbox, by_id: &BTreeMap<&Id, &Mailbox>) -> String {
    let mut names = vec![mailbox.name.as_str()];
    let mut parent = mailbox.parent_id.as_ref();
    for _ in 0..MAX_FOLDER_DEPTH {
        let Some(found) = parent.and_then(|id| by_id.get(id)) else {
            break;
        };
        names.push(found.name.as_str());
        parent = found.parent_id.as_ref();
    }
    names.reverse();
    names.join(FOLDER_SEPARATOR)
}

/// The scripts a save depends on, as the page loaded them. After a
/// `stateMismatch`, the save compares this with the server again.
///
/// The vacation responder's script is not part of it. The Vacation
/// Responder page writes it in the same submit, before this page.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Baseline {
    /// Id, name and blob id of every other script, sorted by id.
    scripts: Vec<(Id, String, Id)>,
    /// The active script, the vacation responder's script included.
    active: Option<Id>,
}

impl Baseline {
    /// The baseline of `scripts`, as `SieveScript/get` returns them.
    pub fn of<'a>(scripts: impl IntoIterator<Item = &'a SieveScript>) -> Self {
        let mut baseline = Self::default();
        for script in scripts {
            let Some(id) = &script.id else {
                continue;
            };
            if script.is_active {
                baseline.active = Some(id.clone());
            }
            if !is_vacation_script(&script.name) {
                baseline
                    .scripts
                    .push((id.clone(), script.name.clone(), script.blob_id.clone()));
            }
        }
        baseline.scripts.sort();
        baseline
    }

    /// Takes the scripts and the active script of a save.
    pub fn take_saved(&mut self, saved: &Saved) {
        self.scripts.retain(|(id, ..)| {
            !saved.destroyed.contains(id) && saved.scripts.iter().all(|script| script.id != *id)
        });
        for script in &saved.scripts {
            self.scripts.push((
                script.id.clone(),
                script.name.clone(),
                script.blob_id.clone(),
            ));
        }
        self.scripts.sort();
        if let Some(active) = &saved.active {
            self.active = active.clone();
        }
    }
}

impl Loaded {
    /// The [`Baseline`] of this load.
    pub fn baseline(&self) -> Baseline {
        Baseline::of(self.scripts.iter().map(|loaded| &loaded.script))
    }
}

/// The answer to a failed save that also left the account with no active script.
const LEFT_INACTIVE: &CStr = N_(
    c"%1$s (the server may have no active filter script now; open this page again and activate one)",
);

/// The answer to a save after another client changed the scripts.
pub const SCRIPTS_CHANGED: &CStr = N_(
    c"The filters on the server changed after this page loaded them. Close the account editor, open it again and make the change again.",
);

/// A script a save creates or updates, before the server assigns it an id.
#[derive(Debug)]
pub enum ScriptWrite {
    /// A new script, keyed by a client-chosen creation key.
    Create {
        key: String,
        name: String,
        text: String,
    },
    /// A patch to an existing script's name and content.
    Update { id: Id, name: String, text: String },
}

/// Which `ScriptWrite` of a [`SavePlan`] a save activates, if any.
#[derive(Debug)]
pub enum ActivationTarget {
    /// The script a `ScriptWrite::Create` of the same plan introduces.
    Created(String),
    /// An already existing script.
    Existing(Id),
}

/// Whether and what a save activates, the third step of D4's submit order.
#[derive(Debug, Default)]
pub enum ActivationChange {
    /// Leave the account's active script as it is.
    #[default]
    Keep,
    /// Activate the named script once the writes below succeed.
    Activate(ActivationTarget),
    /// Deactivate the account's active script, leaving none active.
    Deactivate,
}

/// Everything one submit of the Server Filters page writes, in the order
/// `notes/SIEVE-FILTERS-PLAN-2026-10-30.md` decision D4 lays out: validate
/// every changed script first and write nothing on the first invalid one,
/// then one `SieveScript/set` with every create, update and destroy, with
/// the activation change in the same request.
#[derive(Debug, Default)]
pub struct SavePlan {
    pub writes: Vec<ScriptWrite>,
    pub destroys: Vec<Id>,
    pub activation: ActivationChange,
    /// True when the save must deactivate the account's active script in a
    /// request of its own, before the writes. RFC 9661 Section 2.4 applies
    /// `onSuccessDeactivateScript` after the creates, updates and destroys,
    /// so a destroy of the active script in the same request still fails
    /// with `sieveIsActive`.
    pub deactivate_first: bool,
    /// The script state that the page loaded. Every `SieveScript/set` of the
    /// save sends it as `ifInState` (RFC 8620 Section 5.3).
    pub if_in_state: Option<State>,
    /// The scripts at `if_in_state`, to retry a save once after a
    /// `stateMismatch` that changed nothing the save depends on.
    pub baseline: Baseline,
}

/// What the server holds after a [`save`], for
/// [`FiltersForm::take_saved`](crate::filters::form::FiltersForm::take_saved).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Saved {
    /// The new script state, if the server gave one.
    pub state: Option<State>,
    pub scripts: Vec<SavedScript>,
    pub destroyed: Vec<Id>,
    /// The active script, or `None` if the save did not change it.
    pub active: Option<Option<Id>>,
}

/// One script that a save created or updated.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedScript {
    /// The creation key of a new script.
    pub key: Option<String>,
    pub id: Id,
    pub blob_id: Id,
    pub name: String,
    pub text: String,
}

/// Writes `plan` to the server. On an invalid script, returns the server's
/// description prefixed with that script's name, and writes nothing (RFC
/// 9661 Section 2.2 separates an upload from the script it becomes part of;
/// an unused blob left on the server is not a script change).
pub fn save(link: &AccountLink, plan: &SavePlan) -> Result<Saved, String> {
    let account = link.features.account_id.clone();

    let mut blob_ids = Vec::with_capacity(plan.writes.len());
    for write in &plan.writes {
        let (name, text) = match write {
            ScriptWrite::Create { name, text, .. } => (name, text),
            ScriptWrite::Update { name, text, .. } => (name, text),
        };
        let uploaded = link
            .call(|client| client.upload_blob(&account, "application/sieve", text.as_bytes()))
            .map_err(|error| link::describe(&error))?;
        let validated = link
            .call(|client| client.sieve_script_validate(&account, uploaded.blob_id.clone()))
            .map_err(|error| link::describe(&error))?;
        if let Some(error) = validated.error {
            let name = visible_text(name).unwrap_or_else(|| name.clone());
            return Err(format!("{name}: {}", objection(&error)));
        }
        blob_ids.push(uploaded.blob_id);
    }

    match write(link, plan, &blob_ids, plan.if_in_state.clone()) {
        Err(failed) if failed.error.is_state_mismatch() => {
            let state = rebase(link, plan).map_err(|error| {
                refused(&WriteFailed {
                    error: Box::new(error),
                    ..failed
                })
            })?;
            let Some((state, same_active)) = state else {
                return Err(refused(&failed));
            };
            let mut saved =
                write(link, plan, &blob_ids, Some(state)).map_err(|failed| refused(&failed))?;
            if !same_active {
                // The page shows an old active script. With its old state, a
                // later change of the active script is refused.
                saved.state = None;
            }
            Ok(saved)
        }
        other => other.map_err(|failed| refused(&failed)),
    }
}

/// A `SieveScript/set` that failed.
struct WriteFailed {
    error: Box<jmap_client::Error>,
    /// The save turned the active script off and could not turn it on again.
    left_inactive: bool,
}

/// Sends the `SieveScript/set` requests of `plan`, guarded by `state`.
fn write(
    link: &AccountLink,
    plan: &SavePlan,
    blob_ids: &[Id],
    mut state: Option<State>,
) -> Result<Saved, WriteFailed> {
    let account = link.features.account_id.clone();
    if plan.deactivate_first {
        let request = SieveScriptSetRequest::new(guarded(SetRequest::new(account.clone()), &state))
            .deactivating();
        let response = link
            .call(|client| client.sieve_script_set(&request))
            .map_err(|error| WriteFailed {
                // Without an answer, the server can have done the deactivation.
                left_inactive: !error.is_state_mismatch() && !restore_active(link, plan),
                error: Box::new(error),
            })?;
        // This request changed the state. The next one checks the new state.
        if state.is_some() {
            state = response.new_state;
        }
    }

    let mut set = guarded(SetRequest::<SieveScript>::new(account.clone()), &state);
    for (write, blob_id) in plan.writes.iter().zip(blob_ids) {
        match write {
            ScriptWrite::Create { key, name, .. } => {
                set = set.create(key.clone(), SieveScript::new(name.clone(), blob_id.clone()));
            }
            ScriptWrite::Update { id, name, .. } => {
                set = set.update(id.clone(), json!({"name": name, "blobId": blob_id}));
            }
        }
    }
    for id in &plan.destroys {
        set = set.destroy(id.clone());
    }
    let mut request = SieveScriptSetRequest::new(set);
    request = match &plan.activation {
        ActivationChange::Keep => request,
        ActivationChange::Activate(ActivationTarget::Created(key)) => {
            request.activating(format!("#{key}"))
        }
        ActivationChange::Activate(ActivationTarget::Existing(id)) => {
            request.activating(id.clone())
        }
        ActivationChange::Deactivate => request.deactivating(),
    };

    write_results(link, &request, plan, blob_ids).map_err(|error| WriteFailed {
        left_inactive: plan.deactivate_first && !restore_active(link, plan),
        error: Box::new(error),
    })
}

/// What [`activate_now`] answers once its write succeeds.
pub enum ActivateOutcome {
    /// The write succeeded, and this reload shows it. The reload can also hold
    /// a later change of another client; [`Saved`] holds only this write.
    Reloaded(Loaded, Saved),
    /// The write succeeded, but the reload after it failed. The activation
    /// already took effect: the caller must not treat this as a refusal.
    WrittenReloadFailed { reason: String, saved: Saved },
}

/// Writes `plan` and reloads, for the Activate and Deactivate buttons'
/// instant apply (item 180(a)): the account editor's OK no longer is the
/// only place a change reaches the server. A refusal of the write itself is
/// still an `Err`, so the caller can undo the local activation change it
/// staged before calling this.
pub fn activate_now(link: &AccountLink, plan: &SavePlan) -> Result<ActivateOutcome, String> {
    let saved = save(link, plan)?;
    match load(link) {
        Ok(loaded) => Ok(ActivateOutcome::Reloaded(loaded, saved)),
        Err(reason) => Ok(ActivateOutcome::WrittenReloadFailed { reason, saved }),
    }
}

/// Sends `request` and checks that every write of `plan` took effect.
fn write_results(
    link: &AccountLink,
    request: &SieveScriptSetRequest,
    plan: &SavePlan,
    blob_ids: &[Id],
) -> Result<Saved, jmap_client::Error> {
    let response = link.call(|client| client.sieve_script_set(request))?;

    let mut scripts = Vec::with_capacity(plan.writes.len());
    for (write, uploaded) in plan.writes.iter().zip(blob_ids) {
        let (key, id, answer, name, text) = match write {
            ScriptWrite::Create { key, name, text } => {
                let created = expect_created(&response, key)?;
                (
                    Some(key.clone()),
                    created.id,
                    Some(created.blob_id),
                    name,
                    text,
                )
            }
            ScriptWrite::Update { id, name, text } => {
                expect_updated(&response, id)?;
                let updated = response.updated.as_ref().and_then(|all| all.get(id));
                let updated = updated.and_then(Option::as_ref);
                let blob_id = updated.map(|script| script.blob_id.clone());
                (None, Some(id.clone()), blob_id, name, text)
            }
        };
        let Some(id) = id else {
            return Err(jmap_client::Error::Protocol(
                "the created script has no id".to_owned(),
            ));
        };
        // The server can store the script as a different blob.
        let blob_id = answer
            .filter(|blob_id| !blob_id.as_str().is_empty())
            .unwrap_or_else(|| uploaded.clone());
        scripts.push(SavedScript {
            key,
            id,
            blob_id,
            name: name.clone(),
            text: text.clone(),
        });
    }
    for id in &plan.destroys {
        expect_destroyed(&response, id)?;
    }
    let active = match &plan.activation {
        ActivationChange::Keep if plan.deactivate_first => Some(None),
        ActivationChange::Keep => None,
        ActivationChange::Deactivate => Some(None),
        ActivationChange::Activate(ActivationTarget::Existing(id)) => Some(Some(id.clone())),
        ActivationChange::Activate(ActivationTarget::Created(key)) => {
            let created = scripts
                .iter()
                .find(|script| script.key.as_ref() == Some(key));
            Some(created.map(|script| script.id.clone()))
        }
    };

    Ok(Saved {
        state: response.new_state,
        scripts,
        destroyed: plan.destroys.clone(),
        active,
    })
}

/// Turns the script that `deactivate_first` turned off on again, after a
/// failed write. Returns false if the account can be left with no active script.
///
/// It reads the scripts first: a write whose answer was lost can have worked,
/// and another client can have activated a different script.
fn restore_active(link: &AccountLink, plan: &SavePlan) -> bool {
    let account = &link.features.account_id;
    let Some(active) = &plan.baseline.active else {
        return true;
    };
    let restored = link
        .call(|client| client.sieve_scripts_with_state(account))
        .and_then(|(scripts, state)| {
            let present = scripts
                .iter()
                .any(|script| script.id.as_ref() == Some(active));
            if !present || scripts.iter().any(|script| script.is_active) {
                return Ok(());
            }
            link.call(|client| {
                client.sieve_script_activate_if_in_state(account, active, Some(state.clone()))
            })
        });
    if let Err(error) = &restored {
        tracing::warn!(%error, "the filter script that a failed save turned off stays off");
    }
    restored.is_ok()
}

/// The current state, if the change that moved it leaves `plan` valid, and
/// whether the active script is still the one that the page loaded.
/// `None` means that the save must stop.
///
/// The plan stays valid when no script other than the vacation responder's
/// changed. If the active script changed, it also must not touch activation:
/// a deactivation would then turn off a script the user did not select.
fn rebase(
    link: &AccountLink,
    plan: &SavePlan,
) -> Result<Option<(State, bool)>, jmap_client::Error> {
    let account = &link.features.account_id;
    let (scripts, state) = link.call(|client| client.sieve_scripts_with_state(account))?;
    let now = Baseline::of(&scripts);
    let same_active = now.active == plan.baseline.active;
    let valid = now.scripts == plan.baseline.scripts && (same_active || !touches_activation(plan));
    Ok(valid.then_some((state, same_active)))
}

/// Whether `plan` changes which script is active.
fn touches_activation(plan: &SavePlan) -> bool {
    plan.deactivate_first || !matches!(plan.activation, ActivationChange::Keep)
}

/// Adds `ifInState` to `set` when the save knows the state.
fn guarded(set: SetRequest<SieveScript>, state: &Option<State>) -> SetRequest<SieveScript> {
    match state {
        Some(state) => set.if_in_state(state.clone()),
        None => set,
    }
}

/// The message for a refused `SieveScript/set`.
fn refused(failed: &WriteFailed) -> String {
    let reason = if failed.error.is_state_mismatch() {
        translate(SCRIPTS_CHANGED)
    } else {
        link::describe(&failed.error)
    };
    if failed.left_inactive {
        translate_with(LEFT_INACTIVE, &[&reason])
    } else {
        reason
    }
}

#[cfg(test)]
mod tests {
    use jmap_client::{Client, Credentials};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use jmap_client::transport::{
        HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
    };
    use jmap_mock::{HoldPoint, MockServer};

    use jmap_proto::Id;

    use super::{
        ActivateOutcome, ActivationChange, ActivationTarget, Baseline, SCRIPTS_CHANGED, SavePlan,
        ScriptWrite, SetError, activate_now, check, folders, load, objection, save, translate,
    };
    use crate::link::AccountLink;
    use crate::session_cache::AccountFeatures;

    #[test]
    fn folders_lists_every_mailbox_by_its_full_path() {
        let server = MockServer::builder().start();
        let (inbox, child, grandchild, top) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            let inbox = account.seed_mailbox("Inbox", Some("inbox"));
            let child = account.seed_child_mailbox("Invoices", None, &inbox);
            let grandchild = account.seed_child_mailbox("2026", None, &child);
            let top = account.seed_mailbox("Archive", None);
            (inbox, child, grandchild, top)
        };

        let folders = folders(&link_to(&server)).unwrap();

        let by_id = |id: &Id| {
            folders
                .iter()
                .find(|folder| folder.id.as_deref() == Some(id.as_str()))
                .map(|folder| folder.name.clone())
        };
        assert_eq!(by_id(&inbox).as_deref(), Some("Inbox"));
        assert_eq!(by_id(&child).as_deref(), Some("Inbox/Invoices"));
        assert_eq!(by_id(&grandchild).as_deref(), Some("Inbox/Invoices/2026"));
        assert_eq!(by_id(&top).as_deref(), Some("Archive"));
    }

    #[test]
    fn folders_are_sorted_by_path_so_the_combo_reads_in_order() {
        let server = MockServer::builder().start();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            let inbox = account.seed_mailbox("Inbox", Some("inbox"));
            account.seed_mailbox("Archive", None);
            account.seed_child_mailbox("Invoices", None, &inbox);
        }

        let folders = folders(&link_to(&server)).unwrap();

        let names: Vec<&str> = folders.iter().map(|folder| folder.name.as_str()).collect();
        assert_eq!(names, ["Archive", "Inbox", "Inbox/Invoices"]);
    }

    #[test]
    fn a_mailbox_whose_parent_is_not_in_the_answer_keeps_its_own_name() {
        let server = MockServer::builder().start();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.seed_child_mailbox("Orphan", None, &Id::new("no-such-mailbox"));
        }

        let folders = folders(&link_to(&server)).unwrap();

        let names: Vec<&str> = folders.iter().map(|folder| folder.name.as_str()).collect();
        assert_eq!(names, ["Orphan"]);
    }

    #[test]
    fn a_parent_cycle_does_not_hang_the_page() {
        let server = MockServer::builder().start();
        let (first, second) = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            let first = account.seed_mailbox("One", None);
            let second = account.seed_child_mailbox("Two", None, &first);
            // A server that answers with a cycle is broken, but the page
            // must still finish and show something.
            account
                .mailboxes
                .get_mut(&first)
                .unwrap()
                .parent_id
                .replace(second.clone());
            (first, second)
        };

        let folders = folders(&link_to(&server)).unwrap();

        assert_eq!(folders.len(), 2);
        for id in [first, second] {
            let folder = folders
                .iter()
                .find(|folder| folder.id.as_deref() == Some(id.as_str()))
                .expect("every mailbox is offered");
            assert!(!folder.name.is_empty());
        }
    }

    fn link_to(server: &MockServer) -> AccountLink {
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        AccountLink::without_refresh(client, features)
    }

    #[test]
    fn load_returns_the_capability_and_an_empty_script_list() {
        let server = MockServer::builder().start();

        let loaded = load(&link_to(&server)).unwrap();

        assert!(loaded.capability.is_some());
        assert!(loaded.scripts.is_empty());
    }

    #[test]
    fn load_reports_no_capability_for_an_account_without_sieve() {
        let server = MockServer::builder().no_sieve().start();

        let loaded = load(&link_to(&server)).unwrap();

        assert!(loaded.capability.is_none());
    }

    #[test]
    fn save_creates_and_activates_a_script_in_one_submit() {
        let server = MockServer::builder().start();
        let link = link_to(&server);

        let plan = SavePlan {
            writes: vec![ScriptWrite::Create {
                key: "new".to_owned(),
                name: "evolution-jmap".to_owned(),
                text: "keep;\n".to_owned(),
            }],
            destroys: Vec::new(),
            activation: ActivationChange::Activate(ActivationTarget::Created("new".to_owned())),
            deactivate_first: false,
            if_in_state: None,
            baseline: Baseline::default(),
        };
        save(&link, &plan).unwrap();

        let loaded = load(&link).unwrap();
        assert_eq!(loaded.scripts.len(), 1);
        assert_eq!(loaded.scripts[0].script.name, "evolution-jmap");
        assert!(loaded.scripts[0].script.is_active);
        assert_eq!(loaded.scripts[0].text, "keep;\n");
    }

    #[test]
    fn save_renames_and_rewrites_an_existing_script() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let plan = SavePlan {
            writes: vec![ScriptWrite::Create {
                key: "new".to_owned(),
                name: "first".to_owned(),
                text: "keep;\n".to_owned(),
            }],
            destroys: Vec::new(),
            activation: ActivationChange::Keep,
            deactivate_first: false,
            if_in_state: None,
            baseline: Baseline::default(),
        };
        save(&link, &plan).unwrap();
        let id = load(&link).unwrap().scripts[0].script.id.clone().unwrap();

        let update = SavePlan {
            writes: vec![ScriptWrite::Update {
                id: id.clone(),
                name: "renamed".to_owned(),
                text: "discard;\n".to_owned(),
            }],
            destroys: Vec::new(),
            activation: ActivationChange::Keep,
            deactivate_first: false,
            if_in_state: None,
            baseline: Baseline::default(),
        };
        save(&link, &update).unwrap();

        let loaded = load(&link).unwrap();
        assert_eq!(loaded.scripts.len(), 1);
        assert_eq!(loaded.scripts[0].script.id, Some(id));
        assert_eq!(loaded.scripts[0].script.name, "renamed");
        assert_eq!(loaded.scripts[0].text, "discard;\n");
    }

    #[test]
    fn save_destroys_a_script() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        save(
            &link,
            &SavePlan {
                writes: vec![ScriptWrite::Create {
                    key: "new".to_owned(),
                    name: "first".to_owned(),
                    text: "keep;\n".to_owned(),
                }],
                destroys: Vec::new(),
                activation: ActivationChange::Keep,
                deactivate_first: false,
                if_in_state: None,
                baseline: Baseline::default(),
            },
        )
        .unwrap();
        let id = load(&link).unwrap().scripts[0].script.id.clone().unwrap();

        assert_eq!(
            save(
                &link,
                &SavePlan {
                    writes: Vec::new(),
                    destroys: vec![id],
                    activation: ActivationChange::Keep,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: Baseline::default(),
                },
            )
            .map(|_| ()),
            Ok(())
        );

        assert!(load(&link).unwrap().scripts.is_empty());
    }

    #[test]
    fn save_deactivates_before_it_destroys_the_active_script() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        save(
            &link,
            &SavePlan {
                writes: vec![ScriptWrite::Create {
                    key: "new".to_owned(),
                    name: "first".to_owned(),
                    text: "keep;\n".to_owned(),
                }],
                destroys: Vec::new(),
                activation: ActivationChange::Activate(ActivationTarget::Created("new".to_owned())),
                deactivate_first: false,
                if_in_state: None,
                baseline: Baseline::default(),
            },
        )
        .unwrap();
        let id = load(&link).unwrap().scripts[0].script.id.clone().unwrap();

        // Without the separate deactivation the server refuses the destroy:
        // RFC 9661 Section 2.4 runs `onSuccessDeactivateScript` last.
        assert!(
            save(
                &link,
                &SavePlan {
                    writes: Vec::new(),
                    destroys: vec![id.clone()],
                    activation: ActivationChange::Deactivate,
                    deactivate_first: false,
                    if_in_state: None,
                    baseline: Baseline::default(),
                },
            )
            .is_err(),
            "the active script must not be destroyable in one request"
        );

        assert_eq!(
            save(
                &link,
                &SavePlan {
                    writes: Vec::new(),
                    destroys: vec![id],
                    activation: ActivationChange::Keep,
                    deactivate_first: true,
                    if_in_state: None,
                    baseline: Baseline::default(),
                },
            )
            .map(|_| ()),
            Ok(())
        );
        assert!(load(&link).unwrap().scripts.is_empty());
    }

    /// Creates one script, active or not, and returns its id.
    fn seed_script(link: &AccountLink, text: &str, active: bool) -> Id {
        let activation = if active {
            ActivationChange::Activate(ActivationTarget::Created("new".to_owned()))
        } else {
            ActivationChange::Keep
        };
        save(
            link,
            &SavePlan {
                writes: vec![ScriptWrite::Create {
                    key: "new".to_owned(),
                    name: "first".to_owned(),
                    text: text.to_owned(),
                }],
                activation,
                ..SavePlan::default()
            },
        )
        .unwrap();
        load(link).unwrap().scripts[0].script.id.clone().unwrap()
    }

    /// Writes `text` into script `id` without a state check, as a second
    /// client (another mail program, the server's web interface) does.
    fn edit_elsewhere(link: &AccountLink, id: &Id, text: &str) {
        let plan = SavePlan {
            writes: vec![ScriptWrite::Update {
                id: id.clone(),
                name: "first".to_owned(),
                text: text.to_owned(),
            }],
            ..SavePlan::default()
        };
        save(link, &plan).unwrap();
    }

    #[test]
    fn save_does_not_overwrite_a_change_made_elsewhere_after_the_load() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", false);
        let loaded = load(&link).unwrap();

        edit_elsewhere(&link, &id, "discard;\n");
        let error = save(
            &link,
            &SavePlan {
                writes: vec![ScriptWrite::Update {
                    id: id.clone(),
                    name: "first".to_owned(),
                    text: "stop;\n".to_owned(),
                }],
                baseline: loaded.baseline(),
                if_in_state: Some(loaded.state),
                ..SavePlan::default()
            },
        )
        .unwrap_err();

        assert_eq!(error, translate(SCRIPTS_CHANGED));
        assert_eq!(load(&link).unwrap().scripts[0].text, "discard;\n");
    }

    #[test]
    fn a_stale_save_does_not_deactivate_the_active_script_either() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", true);
        let loaded = load(&link).unwrap();

        edit_elsewhere(&link, &id, "discard;\n");
        let error = save(
            &link,
            &SavePlan {
                destroys: vec![id],
                deactivate_first: true,
                baseline: loaded.baseline(),
                if_in_state: Some(loaded.state),
                ..SavePlan::default()
            },
        )
        .unwrap_err();

        assert_eq!(error, translate(SCRIPTS_CHANGED));
        let after = load(&link).unwrap();
        assert_eq!(after.scripts.len(), 1);
        assert!(
            after.scripts[0].script.is_active,
            "the separate deactivation must check the state too"
        );
    }

    #[test]
    fn a_fresh_state_carries_through_the_separate_deactivation() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", true);
        let loaded = load(&link).unwrap();

        // The deactivation changes the state, so the request after it must
        // use the new state, not the state of the load.
        let saved = save(
            &link,
            &SavePlan {
                destroys: vec![id],
                deactivate_first: true,
                baseline: loaded.baseline(),
                if_in_state: Some(loaded.state),
                ..SavePlan::default()
            },
        );

        assert_eq!(saved.map(|_| ()), Ok(()));
        assert!(load(&link).unwrap().scripts.is_empty());
    }

    #[test]
    fn a_failed_destroy_after_the_separate_deactivation_turns_the_old_script_back_on() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", true);
        let loaded = load(&link).unwrap();

        // The destroy targets a script the server does not have. The
        // separate deactivation still runs first and still succeeds, so a
        // save that stops here must not leave the account with no active
        // script.
        let error = save(
            &link,
            &SavePlan {
                destroys: vec![Id::from("missing-script")],
                deactivate_first: true,
                baseline: loaded.baseline(),
                if_in_state: Some(loaded.state),
                ..SavePlan::default()
            },
        )
        .unwrap_err();

        assert_ne!(error, translate(SCRIPTS_CHANGED));
        let after = load(&link).unwrap();
        let script = after
            .scripts
            .iter()
            .find(|script| script.script.id.as_ref() == Some(&id))
            .unwrap();
        assert!(
            script.script.is_active,
            "a failed main write must not leave the account with no active script"
        );
    }

    /// The plan of a removed active script `old` whose replacement is `new`.
    fn replace_active(loaded: super::Loaded, old: &Id, new: ScriptWrite) -> SavePlan {
        SavePlan {
            writes: vec![new],
            destroys: vec![old.clone()],
            activation: ActivationChange::Activate(ActivationTarget::Created("next".to_owned())),
            deactivate_first: true,
            baseline: loaded.baseline(),
            if_in_state: Some(loaded.state),
        }
    }

    fn create_next(name: &str) -> ScriptWrite {
        ScriptWrite::Create {
            key: "next".to_owned(),
            name: name.to_owned(),
            text: "stop;\n".to_owned(),
        }
    }

    fn active_ids(link: &AccountLink) -> Vec<Id> {
        load(link)
            .unwrap()
            .scripts
            .iter()
            .filter(|script| script.script.is_active)
            .filter_map(|script| script.script.id.clone())
            .collect()
    }

    #[test]
    fn a_refused_replacement_of_the_active_script_turns_the_old_script_back_on() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", true);
        let loaded = load(&link).unwrap();

        // The server refuses the destroy of an unknown script. Then it does
        // not activate the new script either (RFC 9661 section 2.4).
        let mut plan = replace_active(loaded, &id, create_next("second"));
        plan.destroys = vec![Id::from("missing-script")];
        save(&link, &plan).unwrap_err();

        assert_eq!(active_ids(&link), [id]);
    }

    #[test]
    fn a_failed_request_after_the_deactivation_turns_the_old_script_back_on() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", true);
        let loaded = load(&link).unwrap();
        let hold = server.hold_next_method_at("SieveScript/set", HoldPoint::BeforeResponse);

        // The deactivation is done, then the server fails the main request.
        let plan = replace_active(loaded, &id, create_next("second"));
        std::thread::scope(|scope| {
            let saving = scope.spawn(|| save(&link, &plan));
            hold.wait_until_held(Duration::from_secs(60));
            server.fail_next_method_with_status("SieveScript/set", 503);
            hold.release();
            saving.join().unwrap().unwrap_err();
        });

        assert_eq!(active_ids(&link), [id]);
    }

    #[test]
    fn a_change_elsewhere_after_the_deactivation_turns_the_old_script_back_on() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", true);
        let loaded = load(&link).unwrap();
        let other = link_to(&server);
        let hold = server.hold_next_method_at("SieveScript/set", HoldPoint::BeforeResponse);

        let plan = replace_active(loaded, &id, create_next("second"));
        let error = std::thread::scope(|scope| {
            let saving = scope.spawn(|| save(&link, &plan));
            hold.wait_until_held(Duration::from_secs(60));
            edit_elsewhere(&other, &id, "discard;\n");
            hold.release();
            saving.join().unwrap().unwrap_err()
        });

        assert_eq!(error, translate(SCRIPTS_CHANGED));
        assert_eq!(active_ids(&link), [id]);
    }

    /// A network that loses the answer to `SieveScript/set` number `lost`.
    struct LosesAnswer {
        inner: UreqTransport,
        lost: usize,
        seen: AtomicUsize,
    }

    impl Transport for LosesAnswer {
        fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
            let is_set = request
                .body
                .is_some_and(|body| String::from_utf8_lossy(body).contains("\"SieveScript/set\""));
            let response = self.inner.execute(request)?;
            if is_set && self.seen.fetch_add(1, Ordering::SeqCst) + 1 == self.lost {
                return Err(TransportError::Failed("the connection broke".into()));
            }
            Ok(response)
        }
    }

    /// Removes the active script over a network that loses answer `lost`.
    fn remove_active_and_lose_answer(server: &MockServer, lost: usize) -> (Id, String) {
        let link = link_to(server);
        let id = seed_script(&link, "keep;\n", true);
        let loaded = load(&link).unwrap();
        let client = Client::builder()
            .transport(LosesAnswer {
                inner: UreqTransport::default(),
                lost,
                seen: AtomicUsize::new(0),
            })
            .connect(server.origin(), Credentials::none())
            .unwrap();
        let plan = SavePlan {
            destroys: vec![id.clone()],
            deactivate_first: true,
            baseline: loaded.baseline(),
            if_in_state: Some(loaded.state),
            ..SavePlan::default()
        };
        let lossy = AccountLink::without_refresh(client, link.features);
        (id, save(&lossy, &plan).unwrap_err())
    }

    #[test]
    fn a_lost_answer_to_the_deactivation_turns_the_old_script_back_on() {
        let server = MockServer::builder().start();

        let (id, _) = remove_active_and_lose_answer(&server, 1);

        assert_eq!(active_ids(&link_to(&server)), [id]);
    }

    #[test]
    fn a_removal_that_worked_with_a_lost_answer_gives_no_hint_to_activate() {
        let server = MockServer::builder().start();

        let (_, error) = remove_active_and_lose_answer(&server, 2);

        assert!(load(&link_to(&server)).unwrap().scripts.is_empty());
        assert!(!error.contains("no active filter script"), "{error}");
    }

    #[test]
    fn a_save_that_cannot_turn_the_old_script_back_on_tells_the_user() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", true);
        let loaded = load(&link).unwrap();
        let hold = server.hold_next_method_at("SieveScript/set", HoldPoint::BeforeResponse);

        // The main request fails, and then the request that restores.
        let plan = replace_active(loaded, &id, create_next("second"));
        let error = std::thread::scope(|scope| {
            let saving = scope.spawn(|| save(&link, &plan));
            hold.wait_until_held(Duration::from_secs(60));
            server.fail_next_method_with_status("SieveScript/set", 503);
            server.fail_next_method_with_status("SieveScript/set", 503);
            hold.release();
            saving.join().unwrap().unwrap_err()
        });

        assert!(active_ids(&link).is_empty());
        assert!(error.contains("no active filter script"), "{error}");
    }

    #[test]
    fn a_refused_write_is_sent_once_and_names_the_reason_of_the_server() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", true);
        let loaded = load(&link).unwrap();
        let sets = || {
            server
                .method_calls()
                .iter()
                .filter(|call| *call == "SieveScript/set")
                .count()
        };
        let sets_before = sets();

        // The update targets a script the server does not have. This is not
        // a state mismatch, so the save must not retry it, and the script that
        // is active stays as it is.
        let error = save(
            &link,
            &SavePlan {
                writes: vec![ScriptWrite::Update {
                    id: Id::from("missing-script"),
                    name: "first".to_owned(),
                    text: "stop;\n".to_owned(),
                }],
                baseline: loaded.baseline(),
                if_in_state: Some(loaded.state),
                ..SavePlan::default()
            },
        )
        .unwrap_err();

        assert_eq!(sets() - sets_before, 1, "one SieveScript/set, no retry");
        assert!(
            error.starts_with("the server rejected the change: "),
            "{error}"
        );
        let after = load(&link).unwrap();
        assert_eq!(after.scripts.len(), 1);
        assert_eq!(after.scripts[0].script.id, Some(id));
        assert!(after.scripts[0].script.is_active);
    }

    /// Turns the vacation responder on. On a server that keeps it as a Sieve
    /// script, this changes the script state and activates that script.
    fn enable_vacation(link: &AccountLink) {
        link.call(|client| {
            client.vacation_response_update(
                &link.features.account_id,
                serde_json::json!({"isEnabled": true}),
            )
        })
        .unwrap();
    }

    #[test]
    fn a_vacation_change_in_the_same_submit_does_not_refuse_a_text_edit() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", false);
        let loaded = load(&link).unwrap();

        // The Vacation Responder page submits before this page.
        enable_vacation(&link);
        let saved = save(
            &link,
            &SavePlan {
                writes: vec![ScriptWrite::Update {
                    id: id.clone(),
                    name: "first".to_owned(),
                    text: "stop;\n".to_owned(),
                }],
                if_in_state: Some(loaded.state.clone()),
                baseline: loaded.baseline(),
                ..SavePlan::default()
            },
        );

        assert_eq!(saved.map(|_| ()), Ok(()));
        let after = load(&link).unwrap();
        let script = after
            .scripts
            .iter()
            .find(|script| script.script.id.as_ref() == Some(&id))
            .unwrap();
        assert_eq!(script.text, "stop;\n");
    }

    #[test]
    fn a_vacation_change_still_refuses_a_save_that_depends_on_the_active_script() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);
        let id = seed_script(&link, "keep;\n", true);
        let loaded = load(&link).unwrap();

        // Vacation takes the active slot. A separate deactivation would now
        // turn off the vacation responder, not the script of the plan.
        enable_vacation(&link);
        let error = save(
            &link,
            &SavePlan {
                destroys: vec![id],
                deactivate_first: true,
                if_in_state: Some(loaded.state.clone()),
                baseline: loaded.baseline(),
                ..SavePlan::default()
            },
        )
        .unwrap_err();

        assert_eq!(error, translate(SCRIPTS_CHANGED));
        let after = load(&link).unwrap();
        let active: Vec<&str> = after
            .scripts
            .iter()
            .filter(|script| script.script.is_active)
            .map(|script| script.script.name.as_str())
            .collect();
        assert_eq!(active, ["vacation"]);
        assert_eq!(after.scripts.len(), 2, "nothing is destroyed");
    }

    #[test]
    fn an_activation_change_elsewhere_refuses_the_stale_save_through_if_in_state() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let id_a = seed_script(&link, "keep;\n", true);
        let id_b = {
            let plan = SavePlan {
                writes: vec![ScriptWrite::Create {
                    key: "second".to_owned(),
                    name: "second".to_owned(),
                    text: "keep;\n".to_owned(),
                }],
                ..SavePlan::default()
            };
            save(&link, &plan).unwrap();
            load(&link)
                .unwrap()
                .scripts
                .iter()
                .find(|script| script.script.name == "second")
                .unwrap()
                .script
                .id
                .clone()
                .unwrap()
        };
        let loaded = load(&link).unwrap();
        assert_eq!(loaded.baseline().active, Some(id_a.clone()));

        // A second client activates `id_b` instead. The state changes, so this
        // page's `ifInState` no longer matches.
        save(
            &link,
            &SavePlan {
                activation: ActivationChange::Activate(ActivationTarget::Existing(id_b.clone())),
                ..SavePlan::default()
            },
        )
        .unwrap();

        let error = save(
            &link,
            &SavePlan {
                activation: ActivationChange::Deactivate,
                if_in_state: Some(loaded.state.clone()),
                baseline: loaded.baseline(),
                ..SavePlan::default()
            },
        )
        .unwrap_err();

        assert_eq!(error, translate(SCRIPTS_CHANGED));
        let after = load(&link).unwrap();
        assert!(
            after
                .scripts
                .iter()
                .find(|script| script.script.id.as_ref() == Some(&id_b))
                .unwrap()
                .script
                .is_active,
            "must not silently deactivate the other client's active script"
        );
    }

    #[test]
    fn save_rejects_an_invalid_script_and_writes_nothing() {
        let server = MockServer::builder().start();
        let link = link_to(&server);

        let error = save(
            &link,
            &SavePlan {
                writes: vec![ScriptWrite::Create {
                    key: "new".to_owned(),
                    name: "broken".to_owned(),
                    text: "if true {\n".to_owned(),
                }],
                destroys: Vec::new(),
                activation: ActivationChange::Keep,
                deactivate_first: false,
                if_in_state: None,
                baseline: Baseline::default(),
            },
        )
        .unwrap_err();

        assert!(error.contains("broken"), "error names the script: {error}");
        assert!(load(&link).unwrap().scripts.is_empty());
    }

    #[test]
    fn activate_now_saves_and_reloads_in_one_call() {
        let server = MockServer::builder().start();
        let link = link_to(&server);

        let outcome = activate_now(
            &link,
            &SavePlan {
                writes: vec![ScriptWrite::Create {
                    key: "new".to_owned(),
                    name: "evolution-jmap".to_owned(),
                    text: "keep;\n".to_owned(),
                }],
                destroys: Vec::new(),
                activation: ActivationChange::Activate(ActivationTarget::Created("new".to_owned())),
                deactivate_first: false,
                if_in_state: None,
                baseline: Baseline::default(),
            },
        )
        .unwrap();

        match outcome {
            ActivateOutcome::Reloaded(loaded, _) => {
                assert_eq!(loaded.scripts.len(), 1);
                assert!(loaded.scripts[0].script.is_active);
            }
            ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                panic!("the reload must succeed against a live mock server: {reason}")
            }
        }
    }

    #[test]
    fn activate_now_fails_and_writes_nothing_for_an_invalid_script() {
        let server = MockServer::builder().start();
        let link = link_to(&server);

        let outcome = activate_now(
            &link,
            &SavePlan {
                writes: vec![ScriptWrite::Create {
                    key: "new".to_owned(),
                    name: "broken".to_owned(),
                    text: "if true {\n".to_owned(),
                }],
                destroys: Vec::new(),
                activation: ActivationChange::Activate(ActivationTarget::Created("new".to_owned())),
                deactivate_first: false,
                if_in_state: None,
                baseline: Baseline::default(),
            },
        );

        match outcome {
            Err(error) => assert!(error.contains("broken"), "error names the script: {error}"),
            Ok(ActivateOutcome::Reloaded(..)) => panic!("an invalid script must not save"),
            Ok(ActivateOutcome::WrittenReloadFailed { reason, .. }) => {
                panic!("an invalid script must not save: {reason}")
            }
        }
        assert!(load(&link).unwrap().scripts.is_empty());
    }

    #[test]
    fn activate_now_deactivates_and_reloads_in_one_call() {
        let server = MockServer::builder().start();
        let link = link_to(&server);

        activate_now(
            &link,
            &SavePlan {
                writes: vec![ScriptWrite::Create {
                    key: "new".to_owned(),
                    name: "evolution-jmap".to_owned(),
                    text: "keep;\n".to_owned(),
                }],
                destroys: Vec::new(),
                activation: ActivationChange::Activate(ActivationTarget::Created("new".to_owned())),
                deactivate_first: false,
                if_in_state: None,
                baseline: Baseline::default(),
            },
        )
        .unwrap();

        let outcome = activate_now(
            &link,
            &SavePlan {
                writes: Vec::new(),
                destroys: Vec::new(),
                activation: ActivationChange::Deactivate,
                deactivate_first: false,
                if_in_state: None,
                baseline: Baseline::default(),
            },
        )
        .unwrap();

        match outcome {
            ActivateOutcome::Reloaded(loaded, _) => {
                assert_eq!(loaded.scripts.len(), 1);
                assert!(
                    !loaded.scripts[0].script.is_active,
                    "the script is still active after a Deactivate plan"
                );
            }
            ActivateOutcome::WrittenReloadFailed { reason, .. } => {
                panic!("the reload must succeed against a live mock server: {reason}")
            }
        }
    }

    #[test]
    fn check_accepts_a_valid_script_and_writes_nothing() {
        let server = MockServer::builder().start();
        let link = link_to(&server);

        assert_eq!(check(&link, "keep;\n"), Ok(None));

        assert!(load(&link).unwrap().scripts.is_empty());
    }

    /// A direction control in the text of the server must not reorder the
    /// sentence of the page.
    #[test]
    fn an_objection_of_the_server_cannot_turn_the_text_around() {
        let error = |text: &str| SetError::new("invalidSieve").with_description(text);
        assert_eq!(objection(&error("line 3:\n\u{202e}dab")), "line 3: dab");
        assert_eq!(objection(&error("\u{202e}")), "invalidSieve");
        assert_eq!(objection(&SetError::new("")), "the server gave no reason.");
    }

    #[test]
    fn check_reports_what_the_server_objects_to() {
        let server = MockServer::builder().start();
        let link = link_to(&server);

        let answer = check(&link, "if true {\n").unwrap();

        assert!(answer.is_some(), "the server must refuse an open block");
    }

    #[test]
    fn save_leaves_the_vacation_script_alone_when_the_plan_does_not_mention_it() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);
        link.call(|client| {
            client.vacation_response_update(
                &link.features.account_id,
                serde_json::json!({"isEnabled": true}),
            )
        })
        .unwrap();
        // Enabling vacation above talks to `VacationResponse/set`, not this
        // module; read the script it created through `SieveScript/get` here.
        let before = load(&link).unwrap();
        assert_eq!(before.scripts.len(), 1);
        assert_eq!(before.scripts[0].script.name, "vacation");

        save(
            &link,
            &SavePlan {
                writes: vec![ScriptWrite::Create {
                    key: "new".to_owned(),
                    name: "evolution-jmap".to_owned(),
                    text: "keep;\n".to_owned(),
                }],
                destroys: Vec::new(),
                activation: ActivationChange::Keep,
                deactivate_first: false,
                if_in_state: None,
                baseline: Baseline::default(),
            },
        )
        .unwrap();

        let after = load(&link).unwrap();
        assert_eq!(after.scripts.len(), 2);
        let vacation = after
            .scripts
            .iter()
            .find(|loaded| loaded.script.name == "vacation")
            .unwrap();
        assert!(vacation.script.is_active, "vacation stays active");
    }
}
