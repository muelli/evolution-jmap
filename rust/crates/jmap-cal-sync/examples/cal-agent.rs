// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Drives one calendar account through `CalSync`, the path the Evolution
//! calendar backend takes, for `ci/two-server-lab.sh invite-matrix`.
//!
//! `cal-agent <origin> <user> [account [calendar]]` reads the password from
//! the first stdin line, then one JSON command per line, and writes one JSON answer per line:
//! `{"op":"list"}`, `{"op":"save","ics":..,"id":..,"itip":..}`,
//! `{"op":"remove","id":..,"itip":..}`. `itip` is `send` (the default),
//! `suppress`, `received` or `received-noreply`. Without `account`, it uses
//! the primary calendar account; a shared account works as a shared
//! calendar in Evolution.

use std::io::{BufRead, Write};

use jmap_cal_sync::{CalSync, ComponentInfo, Itip};
use jmap_client::{Client, Credentials};
use jmap_proto::Id;
use jmap_proto::session::CAPABILITY_CALENDARS;
use serde_json::{Value, json};

fn itip(command: &Value) -> Itip {
    match command["itip"].as_str() {
        Some("suppress") => Itip::Suppress,
        Some("received") => Itip::Received { reply: true },
        Some("received-noreply") => Itip::Received { reply: false },
        _ => Itip::Send,
    }
}

fn info(c: &ComponentInfo) -> Value {
    json!({"id": c.uid, "revision": c.revision, "ics": c.icalendar})
}

fn run(sync: &CalSync, command: &Value) -> Result<Value, String> {
    let text = |key: &str| command[key].as_str();
    match text("op") {
        Some("list") => {
            let (_, events) = sync.list_existing().map_err(|e| format!("{e:?}"))?;
            Ok(json!({"events": events.iter().map(info).collect::<Vec<_>>()}))
        }
        Some("save") => {
            let ics = text("ics").ok_or("save needs ics")?;
            let saved = sync
                .save_component_with(ics, text("id"), itip(command))
                .map_err(|e| format!("{e:?}"))?;
            Ok(info(&saved))
        }
        Some("remove") => {
            let id = text("id").ok_or("remove needs id")?;
            sync.remove_component_with(id, itip(command))
                .map_err(|e| format!("{e:?}"))?;
            Ok(json!({}))
        }
        other => Err(format!("unknown op {other:?}")),
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(origin), Some(user)) = (args.next(), args.next()) else {
        eprintln!(
            "usage: cal-agent <origin> <user> [account [calendar]] (password on the first stdin line)"
        );
        std::process::exit(2);
    };
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let password = lines.next().and_then(Result::ok).unwrap_or_default();
    let client = Client::builder()
        .rebase_urls_to_origin(true)
        .connect(&origin, Credentials::Basic { user, password })
        .unwrap_or_else(|e| panic!("cannot connect to {origin}: {e}"));
    let session = client.session();
    let account = args.next().map(Id::new).unwrap_or_else(|| {
        session
            .primary_accounts
            .get(CAPABILITY_CALENDARS)
            .expect("the session names a calendar account")
            .clone()
    });
    let calendar = args.next().map(Id::new).unwrap_or_else(|| {
        let calendars = client.calendars(&account).expect("Calendar/get");
        calendars
            .iter()
            .find(|c| c.is_default == Some(true))
            .or(calendars.first())
            .and_then(|c| c.id.clone())
            .expect("the account has a calendar")
    });
    let sync = CalSync::new(client, account, calendar).with_server_scheduling(true);
    let mut out = std::io::stdout().lock();
    for line in lines.map_while(Result::ok) {
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(command) => match run(&sync, &command) {
                Ok(mut v) => {
                    v["ok"] = json!(true);
                    v
                }
                Err(e) => json!({"ok": false, "error": e}),
            },
            Err(e) => json!({"ok": false, "error": format!("bad command: {e}")}),
        };
        writeln!(out, "{answer}")
            .and_then(|()| out.flush())
            .expect("stdout");
    }
}
