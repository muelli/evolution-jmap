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

use crate::link::{self, AccountLink};
use crate::vacation::settings::{self, RememberedScript, VacationSettings};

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

/// Writes the page state to the server (`VacationResponse/set` update),
/// guarded by `if_in_state` (RFC 8620 Section 5.3) when the page loaded one.
pub fn save(link: &AccountLink, patch: Value, if_in_state: Option<State>) -> Result<(), String> {
    save_with_settings(
        link,
        patch,
        if_in_state,
        &settings::InMemorySettings::default(),
    )
    .map(|_| ())
}

/// Writes the page state to the server, remembering or restoring the active
/// Sieve script in `settings` when vacation is enabled or disabled.
pub fn save_with_settings(
    link: &AccountLink,
    patch: Value,
    if_in_state: Option<State>,
    settings: &(impl VacationSettings + ?Sized),
) -> Result<SaveOutcome, String> {
    let account = link.features.account_id.clone();

    let is_enabling = patch.get("isEnabled").and_then(Value::as_bool) == Some(true);
    let is_disabling = patch.get("isEnabled").and_then(Value::as_bool) == Some(false);

    // Keep the script in a local value until the set is done. A late reload
    // of the source can reset a value stored earlier.
    let mut to_remember = None;
    if link.features.sieve && is_enabling {
        let (scripts, _) = link
            .call(|client| client.sieve_scripts_with_state(&account))
            .map_err(|error| refused(&error))?;
        to_remember = scripts
            .into_iter()
            .find(|s| s.is_active && s.name != "vacation" && s.name != "managed" && s.id.is_some())
            .map(|script| RememberedScript {
                id: script.id.unwrap().to_string(),
                name: script.name,
            });
    }

    let remembered = if link.features.sieve && is_disabling {
        settings.load_remembered_script()
    } else {
        None
    };
    // The page sends `isEnabled` with each change. If the autoresponder is off
    // already, another client turned it off and selected the active script.
    let turns_off = remembered.is_some()
        && link
            .call(|client| client.vacation_response_get_with_state(&account))
            .map_err(|error| refused(&error))?
            .0
            .is_enabled;

    let id: Id = "singleton".into();
    let mut request =
        SetRequest::<VacationResponse>::new(account.clone()).update(id.clone(), patch);
    if let Some(state) = if_in_state {
        request = request.if_in_state(state);
    }
    link.call(|client| client.vacation_response_set(&request))
        .map_err(|error| refused(&error))
        .and_then(|response| expect_updated(&response, &id).map_err(|error| refused(&error)))?;
    if let Some(script) = &to_remember {
        settings.store_remembered_script(Some(script));
    }

    let Some(remembered) = remembered else {
        return Ok(SaveOutcome::Saved);
    };
    settings.store_remembered_script(None);
    if !turns_off {
        return Ok(SaveOutcome::Saved);
    }
    // The autoresponder is saved. A failure from here on is only a notice.
    Ok(restore_script(link, &remembered).unwrap_or_else(|error| {
        let reason = link::describe(&error);
        SaveOutcome::ScriptOffNotice(translate_with(SCRIPT_OFF, &[&remembered.name, &reason]))
    }))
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
    use jmap_client::{Client, Credentials};
    use jmap_mock::MockServer;
    use jmap_proto::Id;
    use jmap_proto::mail::VacationResponse;
    use jmap_proto::sieve::SieveScript;
    use serde_json::json;

    use super::settings::VacationSettings;
    use super::{SETTINGS_CHANGED, load, save, translate};
    use crate::link::AccountLink;
    use crate::session_cache::AccountFeatures;

    fn link_to(server: &MockServer) -> AccountLink {
        let client = Client::connect(server.origin(), Credentials::none()).unwrap();
        let features = AccountFeatures::from_session(&client.session()).unwrap();
        AccountLink::without_refresh(client, features)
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
        assert_eq!(save(&link_to(&server), patch, None), Ok(()));

        let stored = singleton(&server);
        assert!(stored.is_enabled);
        assert_eq!(stored.subject.as_deref(), Some("Away"));
    }

    #[test]
    fn save_reports_a_patch_that_the_server_refuses() {
        let server = MockServer::builder().start();

        assert!(save(&link_to(&server), json!({"isEnabled": "yes"}), None).is_err());
        assert!(!singleton(&server).is_enabled);
    }

    /// Writes a patch without a state check, as a second program (another
    /// mail client, the server's web interface) does.
    fn edit_elsewhere(link: &AccountLink, patch: serde_json::Value) {
        save(link, patch, None).unwrap();
    }

    #[test]
    fn save_does_not_overwrite_a_change_made_elsewhere_after_the_load() {
        let server = MockServer::builder().start();
        let link = link_to(&server);
        let loaded = load(&link).unwrap();

        edit_elsewhere(&link, json!({"subject": "Away until Monday"}));
        let error = save(
            &link,
            json!({"isEnabled": true, "subject": "Away"}),
            Some(loaded.state),
        )
        .unwrap_err();

        assert_eq!(error, translate(SETTINGS_CHANGED));
        let stored = singleton(&server);
        assert_eq!(stored.subject.as_deref(), Some("Away until Monday"));
        assert!(!stored.is_enabled, "the refused save wrote nothing");
    }

    #[test]
    fn a_save_with_no_known_state_still_writes() {
        let server = MockServer::builder().start();
        let link = link_to(&server);

        assert_eq!(save(&link, json!({"isEnabled": true}), None), Ok(()));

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

        let settings = super::settings::InMemorySettings::default();

        let patch_on = json!({"isEnabled": true, "subject": "Away"});
        super::save_with_settings(&link, patch_on, None, &settings).unwrap();

        let (scripts_mid, _) = link
            .call(|client| client.sieve_scripts_with_state(&link.features.account_id))
            .unwrap();
        let active_mid = scripts_mid
            .iter()
            .find(|s| s.is_active)
            .expect("active vacation");
        assert_eq!(active_mid.name, "vacation");

        let patch_off = json!({"isEnabled": false});
        super::save_with_settings(&link, patch_off, None, &settings).unwrap();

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
        let settings = super::settings::InMemorySettings::default();

        super::save_with_settings(&link, json!({"isEnabled": true}), None, &settings).unwrap();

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
        let settings = super::settings::InMemorySettings::default();

        let patch = json!({"isEnabled": true, "subject": 7});
        assert!(super::save_with_settings(&link, patch, None, &settings).is_err());

        assert_eq!(settings.load_remembered_script(), None);
    }

    #[test]
    fn a_save_that_does_not_turn_vacation_on_remembers_no_script() {
        let server = MockServer::builder().sieve_vacation_script().start();
        let link = link_to(&server);
        let active = create_script(&server, &link, "my-rules");
        link.call(|client| client.sieve_script_activate(&link.features.account_id, &active))
            .unwrap();
        let settings = super::settings::InMemorySettings::default();

        super::save_with_settings(&link, json!({"subject": "Away"}), None, &settings).unwrap();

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

        let settings = super::settings::InMemorySettings::default();

        let patch_on = json!({"isEnabled": true, "subject": "Away"});
        super::save_with_settings(&link, patch_on, None, &settings).unwrap();

        link.call(|client| client.sieve_script_destroy(&link.features.account_id, &script_id))
            .unwrap();

        let patch_off = json!({"isEnabled": false});
        let outcome = super::save_with_settings(&link, patch_off, None, &settings).unwrap();

        match outcome {
            super::SaveOutcome::ScriptGoneNotice(notice) => {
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
    fn turned_off_elsewhere(
        server: &MockServer,
        link: &AccountLink,
    ) -> super::settings::InMemorySettings {
        let script = create_script(server, link, "my-rules");
        let account = &link.features.account_id;
        link.call(|client| client.sieve_script_activate(account, &script))
            .unwrap();
        let settings = super::settings::InMemorySettings::default();
        super::save_with_settings(link, json!({"isEnabled": true}), None, &settings).unwrap();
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
        let outcome = super::save_with_settings(&link, patch, None, &settings);

        assert_eq!(outcome, Ok(super::SaveOutcome::Saved));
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
        let settings = super::settings::InMemorySettings::default();
        super::save_with_settings(&link, json!({"isEnabled": true}), None, &settings).unwrap();

        server.fail_next_method_with_status("SieveScript/set", 503);
        let outcome =
            super::save_with_settings(&link, json!({"isEnabled": false}), None, &settings);

        // The autoresponder is off, so an error would be wrong.
        assert!(!singleton(&server).is_enabled);
        match outcome {
            Ok(super::SaveOutcome::ScriptOffNotice(notice)) => {
                assert!(notice.contains("my-rules"), "{notice}");
            }
            other => panic!("expected ScriptOffNotice, got {other:?}"),
        }
    }
}
