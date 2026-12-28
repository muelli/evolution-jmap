// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The two round trips of the vacation page, over the [`crate::link`]
//! connection. The calls block, so use them on worker threads only.

use std::ffi::CStr;

use jmap_backend_core::i18n::{N_, translate, translate_with};
use jmap_client::expect_updated;
use jmap_proto::mail::VacationResponse;
use jmap_proto::methods::SetRequest;
use jmap_proto::{Id, State};
use serde_json::Value;

use crate::filters::form::is_vacation_script;
use crate::link::{self, AccountLink};
use crate::vacation::form::VacationForm;
use crate::vacation::settings::{RememberedScript, VacationSettings};

/// Outcome of saving the vacation responder settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Saved successfully with no script reactivation.
    Saved,
    /// Vacation was disabled and the previous active Sieve script was reactivated.
    RestoredScript { id: String, name: String },
    /// Vacation was disabled, but the previously active script was deleted on the server.
    ScriptGoneNotice(String),
    /// Vacation was disabled, but the previously active script stays off.
    ScriptOffNotice(String),
}

/// The autoresponder as the server holds it, with the `state` of the
/// answer.
pub struct Loaded {
    pub response: VacationResponse,
    /// The `state` of the `VacationResponse/get` answer. A save sends it as
    /// `ifInState`, so that it does not overwrite a change of another
    /// program.
    pub state: State,
}

/// Gets the current autoresponder of the account (`VacationResponse/get`).
pub fn load(link: &AccountLink) -> Result<Loaded, String> {
    link.call(|client| client.vacation_response_get_with_state(&link.features.account_id))
        .map(|(response, state)| Loaded { response, state })
        .map_err(|error| link::describe(&error))
}

/// The answer to a save after another program changed the autoresponder.
pub const SETTINGS_CHANGED: &CStr = N_(
    c"Another program changed the autoresponder after this page loaded it. Close the account editor, open it again and make the change again.",
);

/// The notice when a remembered active Sieve script is no longer on the server.
pub const SCRIPT_GONE: &CStr =
    N_(c"The previously active filter script “%1$s” was deleted on the server.");

/// The notice when the server did not activate the remembered script again.
pub const SCRIPT_OFF: &CStr = N_(
    c"The autoresponder is off, but the filter script “%1$s” could not be activated again: %2$s",
);

/// One change of the page.
pub struct Edit {
    /// The `VacationResponse/set` update patch.
    pub patch: Value,
    /// The form before the change.
    pub baseline: VacationForm,
    /// The `state` of `baseline`, sent as `ifInState` (RFC 8620 Section 5.3).
    pub if_in_state: Option<State>,
}

/// The result of a save.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub outcome: SaveOutcome,
    /// The new state, if the server gave one.
    pub state: Option<State>,
}

/// Writes the page state to the server, remembering or restoring the active
/// Sieve script in `settings` when vacation is enabled or disabled.
pub fn save_with_settings(
    link: &AccountLink,
    edit: &Edit,
    settings: &(impl VacationSettings + ?Sized),
) -> Result<Saved, String> {
    let account = link.features.account_id.clone();

    // The page sends `isEnabled` with each change, also when it stays the same.
    let enabled = edit.patch.get("isEnabled").and_then(Value::as_bool);
    let turns_on = enabled == Some(true) && !edit.baseline.enabled;
    let is_disabling = enabled == Some(false);

    // Keep the script in a local value until the set is done. A late reload
    // of the source can reset a value stored earlier.
    let mut to_remember = None;
    if link.features.sieve && turns_on {
        let (scripts, _) = link
            .call(|client| client.sieve_scripts_with_state(&account))
            .map_err(|error| refused(&error))?;
        to_remember = scripts
            .into_iter()
            .find(|s| s.is_active && !is_vacation_script(&s.name) && s.id.is_some())
            .map(|script| RememberedScript {
                id: script.id.unwrap().to_string(),
                name: script.name,
            });
    }

    let written = write(link, edit);
    if let (Ok(_) | Err(WriteFailed { unknown: true, .. }), Some(script)) = (&written, &to_remember)
    {
        settings.store_remembered_script(Some(script));
    }
    let state = written.map_err(|failed| refused(&failed.error))?;
    let done = |outcome| Ok(Saved { outcome, state });

    let remembered = if link.features.sieve && is_disabling {
        settings.load_remembered_script()
    } else {
        None
    };
    let Some(remembered) = remembered else {
        return done(SaveOutcome::Saved);
    };
    settings.store_remembered_script(None);
    // If the autoresponder was off already, another client turned it off and
    // selected the active script.
    if !edit.baseline.enabled {
        return done(SaveOutcome::Saved);
    }
    // The autoresponder is saved. A failure from here on is only a notice.
    done(restore_script(link, &remembered).unwrap_or_else(|error| {
        let reason = link::describe(&error);
        SaveOutcome::ScriptOffNotice(translate_with(SCRIPT_OFF, &[&remembered.name, &reason]))
    }))
}

/// A `VacationResponse/set` that failed.
struct WriteFailed {
    error: Box<jmap_client::Error>,
    /// The server did not tell if the change took effect.
    unknown: bool,
}

/// Sends the change of `edit` and returns the new state.
///
/// After an error, this reads the autoresponder. The server can have done a
/// change whose answer was lost. A state that moved with no change of the
/// autoresponder gets one more try: Stalwart moves it with each filter script.
fn write(link: &AccountLink, edit: &Edit) -> Result<Option<State>, WriteFailed> {
    let error = match set(link, &edit.patch, edit.if_in_state.clone()) {
        Ok(state) => return Ok(state),
        Err(error) => error,
    };
    let account = &link.features.account_id;
    let Ok((now, state)) = link.call(|client| client.vacation_response_get_with_state(account))
    else {
        let unknown = !error.is_state_mismatch();
        let error = Box::new(error);
        return Err(WriteFailed { error, unknown });
    };
    if holds(&now, &edit.patch) {
        return Ok(Some(state));
    }
    let failed = |error| WriteFailed {
        error: Box::new(error),
        unknown: false,
    };
    if error.is_state_mismatch() && VacationForm::from_response(&now) == edit.baseline {
        return set(link, &edit.patch, Some(state)).map_err(failed);
    }
    Err(failed(error))
}

/// Sends one `VacationResponse/set`, guarded by `if_in_state`.
fn set(
    link: &AccountLink,
    patch: &Value,
    if_in_state: Option<State>,
) -> Result<Option<State>, jmap_client::Error> {
    let id: Id = "singleton".into();
    let mut request = SetRequest::<VacationResponse>::new(link.features.account_id.clone())
        .update(id.clone(), patch.clone());
    if let Some(state) = if_in_state {
        request = request.if_in_state(state);
    }
    let response = link.call(|client| client.vacation_response_set(&request))?;
    expect_updated(&response, &id)?;
    Ok(response.new_state)
}

/// Whether `response` has each value of `patch`.
fn holds(response: &VacationResponse, patch: &Value) -> bool {
    let (Ok(now), Some(patch)) = (serde_json::to_value(response), patch.as_object()) else {
        return false;
    };
    patch
        .iter()
        .all(|(name, wanted)| now.get(name).unwrap_or(&Value::Null) == wanted)
}

/// Activates `remembered` again, if the server has it and no script is active.
fn restore_script(
    link: &AccountLink,
    remembered: &RememberedScript,
) -> Result<SaveOutcome, jmap_client::Error> {
    let account = &link.features.account_id;
    let (scripts, state) = link.call(|client| client.sieve_scripts_with_state(account))?;
    if scripts.iter().any(|script| script.is_active) {
        return Ok(SaveOutcome::Saved);
    }
    let id = Id::from(remembered.id.as_str());
    if !scripts.iter().any(|script| script.id.as_ref() == Some(&id)) {
        let notice = translate_with(SCRIPT_GONE, &[&remembered.name]);
        return Ok(SaveOutcome::ScriptGoneNotice(notice));
    }
    link.call(|client| {
        client.sieve_script_activate_if_in_state(account, &id, Some(state.clone()))
    })?;
    Ok(SaveOutcome::RestoredScript {
        id: remembered.id.clone(),
        name: remembered.name.clone(),
    })
}

/// The message for a refused `VacationResponse/set`.
fn refused(error: &jmap_client::Error) -> String {
    if error.is_state_mismatch() {
        translate(SETTINGS_CHANGED)
    } else {
        link::describe(error)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use jmap_client::transport::{
        HttpRequest, HttpResponse, Transport, TransportError, UreqTransport,
    };
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;
    use jmap_proto::Id;
    use jmap_proto::mail::VacationResponse;
    use jmap_proto::sieve::SieveScript;
    use serde_json::json;

    use super::{Edit, SETTINGS_CHANGED, SaveOutcome, load, save_with_settings, translate};
    use crate::link::AccountLink;
    use crate::session_cache::AccountFeatures;
    use crate::vacation::form::VacationForm;
    use crate::vacation::settings::{self, VacationSettings};

    fn link_to(server: &MockServer) -> AccountLink {
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        AccountLink::without_refresh(client, features)
    }

    /// Opens the page, makes the change `patch` and saves it.
    fn save_page(
        link: &AccountLink,
        patch: serde_json::Value,
        settings: &settings::InMemorySettings,
    ) -> Result<SaveOutcome, String> {
        let loaded = load(link).unwrap();
        let edit = Edit {
            patch,
            baseline: VacationForm::from_response(&loaded.response),
            if_in_state: Some(loaded.state),
        };
        save_with_settings(link, &edit, settings).map(|saved| saved.outcome)
    }

    fn save(link: &AccountLink, patch: serde_json::Value) -> Result<(), String> {
        save_page(link, patch, &settings::InMemorySettings::default()).map(|_| ())
    }

    /// The singleton of the account on `server`.
    fn singleton(server: &MockServer) -> VacationResponse {
        let state = server.state();
        let state = state.lock().unwrap();
        let account = state.account(&server.account_id()).unwrap();
        account
            .vacation_response
            .get(&Id::new("singleton"))
            .unwrap()
            .clone()
    }

    #[test]
    fn load_returns_the_autoresponder_of_the_server() {
        let server = MockServer::builder().start();
        {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            let vacation = account
                .vacation_response
                .get_mut(&Id::new("singleton"))
                .unwrap();
            vacation.is_enabled = true;
            vacation.subject = Some("Away".into());
        }

        let loaded = load(&link_to(&server)).unwrap();

        assert!(loaded.response.is_enabled);
        assert_eq!(loaded.response.subject.as_deref(), Some("Away"));
    }

    #[test]
    fn save_writes_the_patch_to_the_server() {
        let server = MockServer::builder().start();

        let patch = json!({"isEnabled": true, "subject": "Away"});
        assert_eq!(save(&link_to(&server), patch), Ok(()));

        let stored = singleton(&server);
        assert!(stored.is_enabled);
        assert_eq!(stored.subject.as_deref(), Some("Away"));
    }

    #[test]
    fn save_reports_a_patch_that_the_server_refuses() {
        let server = MockServer::builder().start();

        assert!(save(&link_to(&server), json!({"isEnabled": "yes"})).is_err());
        assert!(!singleton(&server).is_enabled);
    }

    /// Writes a patch without a state check, as a second program (another
    /// mail client, the server's web interface) does.
    fn edit_elsewhere(link: &AccountLink, patch: serde_json::Value) {
        save(link, patch).unwrap();
    }

    #[test]
    fn save_does_not_overwrite_a_change_made_elsewhere_after_the_load() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let mut edit = switch(&link, true);
        edit.patch = json!({"isEnabled": true, "subject": "Away"});

        edit_elsewhere(&link, json!({"subject": "Away until Monday"}));
        let settings = settings::InMemorySettings::default();
        let error = save_with_settings(&link, &edit, &settings).unwrap_err();

        assert_eq!(error, translate(SETTINGS_CHANGED));
        let stored = singleton(&server);
        assert_eq!(stored.subject.as_deref(), Some("Away until Monday"));
        assert!(!stored.is_enabled, "the refused save wrote nothing");
    }

    #[test]
    fn a_save_with_no_known_state_still_writes() {
        let server = MockServer::builder().start();
        let link = link_to(&server);

        let mut edit = switch(&link, true);
        edit.if_in_state = None;
        let settings = settings::InMemorySettings::default();
        save_with_settings(&link, &edit, &settings).unwrap();

        assert!(singleton(&server).is_enabled);
    }

    #[test]
    fn turning_vacation_on_and_off_restores_the_active_user_sieve_script() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);

        let user_blob = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.add_blob("application/sieve", b"keep;\n".to_vec())
        };
        let script = link
            .call(|client| {
                let s = SieveScript::new("my-rules", user_blob.clone());
                client.sieve_script_create(&link.features.account_id, &s)
            })
            .unwrap();
        let script_id = script.id.expect("id");
        link.call(|client| client.sieve_script_activate(&link.features.account_id, &script_id))
            .unwrap();

        let (scripts, _) = link
            .call(|client| client.sieve_scripts_with_state(&link.features.account_id))
            .unwrap();
        let active = scripts.iter().find(|s| s.is_active).expect("active script");
        assert_eq!(active.id.as_ref(), Some(&script_id));

        let settings = settings::InMemorySettings::default();

        let patch_on = json!({"isEnabled": true, "subject": "Away"});
        save_page(&link, patch_on, &settings).unwrap();

        let (scripts_mid, _) = link
            .call(|client| client.sieve_scripts_with_state(&link.features.account_id))
            .unwrap();
        let active_mid = scripts_mid
            .iter()
            .find(|s| s.is_active)
            .expect("active vacation");
        assert_eq!(active_mid.name, "vacation");

        let patch_off = json!({"isEnabled": false});
        save_page(&link, patch_off, &settings).unwrap();

        let (scripts_after, _) = link
            .call(|client| client.sieve_scripts_with_state(&link.features.account_id))
            .unwrap();
        let active_after = scripts_after
            .iter()
            .find(|s| s.is_active)
            .expect("active user script restored");
        assert_eq!(active_after.id.as_ref(), Some(&script_id));
        assert_eq!(active_after.name, "my-rules");

        assert_eq!(settings.load_remembered_script(), None);
    }

    /// Creates a user Sieve script `name` on the account and returns its id.
    fn create_script(server: &MockServer, link: &AccountLink, name: &str) -> Id {
        let blob = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.add_blob("application/sieve", b"keep;\n".to_vec())
        };
        link.call(|client| {
            let script = SieveScript::new(name, blob.clone());
            client.sieve_script_create(&link.features.account_id, &script)
        })
        .unwrap()
        .id
        .expect("id")
    }

    #[test]
    fn turning_vacation_on_remembers_the_active_script_and_not_an_inactive_one() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);
        create_script(&server, &link, "draft");
        let active = create_script(&server, &link, "my-rules");
        link.call(|client| client.sieve_script_activate(&link.features.account_id, &active))
            .unwrap();
        let settings = settings::InMemorySettings::default();

        save_page(&link, json!({"isEnabled": true}), &settings).unwrap();

        let remembered = settings.load_remembered_script().expect("remembered");
        assert_eq!(remembered.id, active.to_string());
        assert_eq!(remembered.name, "my-rules");
    }

    #[test]
    fn a_refused_save_that_turns_vacation_on_remembers_no_script() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);
        let active = create_script(&server, &link, "my-rules");
        link.call(|client| client.sieve_script_activate(&link.features.account_id, &active))
            .unwrap();
        let settings = settings::InMemorySettings::default();

        let patch = json!({"isEnabled": true, "subject": 7});
        assert!(save_page(&link, patch, &settings).is_err());

        assert_eq!(settings.load_remembered_script(), None);
    }

    #[test]
    fn a_save_that_does_not_turn_vacation_on_remembers_no_script() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);
        let active = create_script(&server, &link, "my-rules");
        link.call(|client| client.sieve_script_activate(&link.features.account_id, &active))
            .unwrap();
        let settings = settings::InMemorySettings::default();

        save_page(&link, json!({"subject": "Away"}), &settings).unwrap();

        assert_eq!(settings.load_remembered_script(), None);
    }

    #[test]
    fn turning_vacation_off_shows_notice_if_remembered_script_is_deleted() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);

        let user_blob = {
            let state = server.state();
            let mut state = state.lock().unwrap();
            let account = state.account_mut(&server.account_id()).unwrap();
            account.add_blob("application/sieve", b"keep;\n".to_vec())
        };
        let script = link
            .call(|client| {
                let s = SieveScript::new("deleted-rules", user_blob.clone());
                client.sieve_script_create(&link.features.account_id, &s)
            })
            .unwrap();
        let script_id = script.id.expect("id");
        link.call(|client| client.sieve_script_activate(&link.features.account_id, &script_id))
            .unwrap();

        let settings = settings::InMemorySettings::default();

        let patch_on = json!({"isEnabled": true, "subject": "Away"});
        save_page(&link, patch_on, &settings).unwrap();

        link.call(|client| client.sieve_script_destroy(&link.features.account_id, &script_id))
            .unwrap();

        let patch_off = json!({"isEnabled": false});
        let outcome = save_page(&link, patch_off, &settings).unwrap();

        match outcome {
            SaveOutcome::ScriptGoneNotice(notice) => {
                assert!(
                    notice.contains("deleted-rules"),
                    "notice must mention the script name: {notice}"
                );
            }
            other => panic!("expected ScriptGoneNotice, got {other:?}"),
        }

        assert_eq!(settings.load_remembered_script(), None);
    }

    /// An account whose remembered script is `my-rules`, after another client
    /// turned the autoresponder off.
    fn turned_off_elsewhere(server: &MockServer, link: &AccountLink) -> settings::InMemorySettings {
        let script = create_script(server, link, "my-rules");
        let account = &link.features.account_id;
        link.call(|client| client.sieve_script_activate(account, &script))
            .unwrap();
        let settings = settings::InMemorySettings::default();
        save_page(link, json!({"isEnabled": true}), &settings).unwrap();
        link.call(|client| client.vacation_response_update(account, json!({"isEnabled": false})))
            .unwrap();
        settings
    }

    #[test]
    fn a_text_change_with_the_responder_off_activates_no_script() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);
        let settings = turned_off_elsewhere(&server, &link);

        // The user left no script active elsewhere. This save is only a new
        // subject, but the page always sends `isEnabled`.
        let patch = json!({"isEnabled": false, "subject": "Away"});
        let outcome = save_page(&link, patch, &settings);

        assert_eq!(outcome, Ok(SaveOutcome::Saved));
        let (scripts, _) = link
            .call(|client| client.sieve_scripts_with_state(&link.features.account_id))
            .unwrap();
        assert!(scripts.iter().all(|script| !script.is_active));
        assert_eq!(settings.load_remembered_script(), None);
    }

    #[test]
    fn a_script_that_does_not_come_back_is_a_notice_and_not_a_failed_save() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);
        let script = create_script(&server, &link, "my-rules");
        link.call(|client| client.sieve_script_activate(&link.features.account_id, &script))
            .unwrap();
        let settings = settings::InMemorySettings::default();
        save_page(&link, json!({"isEnabled": true}), &settings).unwrap();

        server.fail_next_method_with_status("SieveScript/set", 503);
        let outcome = save_page(&link, json!({"isEnabled": false}), &settings);

        // The autoresponder is off, so an error would be wrong.
        assert!(!singleton(&server).is_enabled);
        match outcome {
            Ok(SaveOutcome::ScriptOffNotice(notice)) => {
                assert!(notice.contains("my-rules"), "{notice}");
            }
            other => panic!("expected ScriptOffNotice, got {other:?}"),
        }
    }

    /// An account with the active script `my-rules`.
    fn with_active_rules(vacation_script: &str) -> (MockServer, AccountLink) {
        let server = MockServer::builder().sieve_vacation_script().start();
        server.state().lock().unwrap().sieve_vacation_script_name = vacation_script.to_owned();
        let link = link_to(&server);
        let script = create_script(&server, &link, "my-rules");
        link.call(|client| client.sieve_script_activate(&link.features.account_id, &script))
            .unwrap();
        (server, link)
    }

    /// The name of the active script of the account.
    fn active_script(link: &AccountLink) -> Option<String> {
        let (scripts, _) = link
            .call(|client| client.sieve_scripts_with_state(&link.features.account_id))
            .unwrap();
        let active = scripts.into_iter().find(|script| script.is_active);
        active.map(|script| script.name)
    }

    /// The page as it opens now, with the change `isEnabled` to `enabled`.
    fn switch(link: &AccountLink, enabled: bool) -> Edit {
        let loaded = load(link).unwrap();
        Edit {
            patch: json!({"isEnabled": enabled}),
            baseline: VacationForm::from_response(&loaded.response),
            if_in_state: Some(loaded.state),
        }
    }

    /// A network that loses the answer to `VacationResponse/set`. Without
    /// `readable`, it then also loses the answers to `VacationResponse/get`.
    struct LosesAnswer {
        inner: UreqTransport,
        readable: bool,
        lost: AtomicBool,
    }

    impl Transport for LosesAnswer {
        fn execute(&self, request: HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
            let body = String::from_utf8_lossy(request.body.unwrap_or_default()).into_owned();
            let response = self.inner.execute(request)?;
            let is_set = body.contains("\"VacationResponse/set\"");
            let is_get = body.contains("\"VacationResponse/get\"");
            if is_set {
                self.lost.store(true, Ordering::SeqCst);
            }
            if is_set || (is_get && !self.readable && self.lost.load(Ordering::SeqCst)) {
                return Err(TransportError::Failed("the connection broke".into()));
            }
            Ok(response)
        }
    }

    /// Saves `edit`. The server does the change, and its answer is lost.
    fn save_and_lose_the_answer(
        server: &MockServer,
        link: &AccountLink,
        edit: &Edit,
        settings: &settings::InMemorySettings,
        readable: bool,
    ) -> Result<SaveOutcome, String> {
        let client = Client::builder()
            .transport(LosesAnswer {
                inner: UreqTransport::default(),
                readable,
                lost: AtomicBool::new(false),
            })
            .connect(server.origin(), Credentials::none())
            .unwrap();
        let lossy = AccountLink::without_refresh(client, link.features.clone());
        save_with_settings(&lossy, edit, settings).map(|saved| saved.outcome)
    }

    #[test]
    fn vacation_off_with_a_lost_answer_activates_the_script_again() {
        for readable in [true, false] {
            let (server, link) = with_active_rules("vacation");
            let settings = settings::InMemorySettings::default();
            save_with_settings(&link, &switch(&link, true), &settings).unwrap();
            assert_eq!(active_script(&link).as_deref(), Some("vacation"));

            let off = switch(&link, false);
            let first = save_and_lose_the_answer(&server, &link, &off, &settings, readable);
            assert!(!singleton(&server).is_enabled, "the change did not land");
            assert_eq!(first.is_ok(), readable, "{first:?}");
            if !readable {
                // The user clicks OK again.
                save_with_settings(&link, &off, &settings).unwrap();
            }

            assert_eq!(active_script(&link).as_deref(), Some("my-rules"));
            assert_eq!(settings.load_remembered_script(), None);
        }
    }

    #[test]
    fn vacation_on_with_a_lost_answer_remembers_the_script() {
        let cyrus = "urn:ietf:params:jmap:vacationresponse";
        for (readable, name) in [(true, "vacation"), (false, "vacation"), (false, cyrus)] {
            let (server, link) = with_active_rules(name);
            let settings = settings::InMemorySettings::default();

            let on = switch(&link, true);
            let first = save_and_lose_the_answer(&server, &link, &on, &settings, readable);
            assert_eq!(first.is_ok(), readable, "{first:?}");
            if !readable {
                save_with_settings(&link, &on, &settings).unwrap();
            }

            let remembered = settings.load_remembered_script().expect("remembered");
            assert_eq!(remembered.name, "my-rules");
        }
    }

    /// Stalwart moves the state of the autoresponder with each filter script.
    #[test]
    fn a_state_that_moved_with_no_change_of_the_autoresponder_does_not_stop_a_save() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let on = switch(&link, true);
        edit_elsewhere(&link, json!({"subject": "Away"}));
        edit_elsewhere(&link, json!({"subject": null}));

        save_with_settings(&link, &on, &settings::InMemorySettings::default()).unwrap();

        assert!(singleton(&server).is_enabled);
    }
}
