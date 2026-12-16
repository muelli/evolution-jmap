// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Tests for vCard 4.0 `KIND:group`/`MEMBER`, `IMPP` (`SERVICE-TYPE`,
//! `USERNAME`, and unslotted services), and numeric `PREF=1..100` rank
//! preservation (including on `URL`).

use jmap_vcard::{
    GROUP_KIND, VENDOR_BARE_MEMBERS, card_to_vcard, states_online_service, vcard_to_card,
};
use serde_json::json;

fn unfolded(vcard: &str) -> String {
    vcard.replace("\r\n ", "").replace("\r\n\t", "")
}

#[test]
fn vcard4_kind_group_and_member_import_and_roundtrip() {
    let source = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "UID:urn:uuid:10000000-0000-4000-8000-000000000001\r\n",
        "FN:Dev Team\r\n",
        "KIND:group\r\n",
        "MEMBER:urn:uuid:550e8400-e29b-41d4-a716-446655440000\r\n",
        "MEMBER:mailto:alice@example.com\r\n",
        "EMAIL;TYPE=work:dev-team@example.com\r\n",
        "NOTE:Core engineering team\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(source).expect("parse vCard 4.0 group");
    assert_eq!(card.kind.as_deref(), Some(GROUP_KIND));

    let members = card.members.as_ref().expect("group members");
    assert_eq!(members.len(), 2, "got {members:?}");
    assert_eq!(
        members.get("urn:uuid:550e8400-e29b-41d4-a716-446655440000"),
        Some(&true)
    );
    assert_eq!(members.get("mailto:alice@example.com"), Some(&true));

    // A pure vCard 4.0 `KIND:group` card's own `EMAIL` stays in `card.emails`,
    // not Evolution's `bareMembers`.
    let emails = card.emails.as_ref().expect("group own email");
    assert_eq!(emails.len(), 1);
    assert_eq!(emails["e1"].address, "dev-team@example.com");
    assert!(!card.extra.contains_key(VENDOR_BARE_MEMBERS));

    // Export normalizes to Evolution's contact list format and reaches a fixed point.
    let vcard2 = card_to_vcard(&card);
    let u2 = unfolded(&vcard2);
    assert!(u2.contains("X-EVOLUTION-LIST:TRUE\r\n"), "{u2}");
    assert!(u2.contains("X-EVOLUTION-FILE-AS:Dev Team\r\n"), "{u2}");
    assert!(
        u2.contains(
            "X-EVOLUTION-DEST-CONTACT-UID=\"urn:uuid:550e8400-e29b-41d4-a716-446655440000\""
        ),
        "{u2}"
    );
    assert!(
        u2.contains("X-EVOLUTION-DEST-CONTACT-UID=\"mailto:alice@example.com\""),
        "{u2}"
    );

    let card2 = vcard_to_card(&vcard2).expect("reparse vcard2");
    assert_eq!(card2.kind.as_deref(), Some(GROUP_KIND));
    assert_eq!(card2.members, card.members);

    let vcard3 = card_to_vcard(&card2);
    let card3 = vcard_to_card(&vcard3).expect("reparse vcard3");
    assert_eq!(vcard2, vcard3, "vCard fixed point");
    assert_eq!(card2, card3, "Card fixed point");
}

#[test]
fn vcard4_member_ignored_on_non_group_and_invalid_members_skipped() {
    // RFC 6350 §6.6.5 forbids MEMBER unless KIND is group.
    let individual = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Individual\r\n",
        "KIND:individual\r\n",
        "MEMBER:urn:uuid:550e8400-e29b-41d4-a716-446655440000\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(individual).expect("parse individual");
    assert_eq!(card.kind, None);
    assert_eq!(card.members, None);

    // Case-insensitive KIND:GROUP; skip empty and whitespace-edged members.
    let group = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Upper Group\r\n",
        "KIND:GROUP\r\n",
        "MEMBER:\r\n",
        "MEMBER:   \r\n",
        "MEMBER: urn:uuid:leading-space \r\n",
        "MEMBER:urn:uuid:valid-member\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(group).expect("parse uppercase group");
    assert_eq!(card.kind.as_deref(), Some(GROUP_KIND));
    let members = card.members.as_ref().expect("members");
    assert_eq!(members.len(), 1, "got {members:?}");
    assert_eq!(members.get("urn:uuid:valid-member"), Some(&true));
}

#[test]
fn vcard4_impp_unknown_services_service_type_and_username() {
    let source = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:IMPP Import\r\n",
        "IMPP;SERVICE-TYPE=Telegram;USERNAME=alice_tg;PREF=2;TYPE=home:https://t.me/alice_tg\r\n",
        "IMPP;SERVICE-TYPE=Signal;PREF=3:sgnl://signal.me/#p/+491511234567\r\n",
        "IMPP;X-SERVICE-TYPE=Mastodon:https://mastodon.social/@alice\r\n",
        "IMPP:tg:resolve?domain=alice\r\n",
        "IMPP:skype:echo123?call\r\n",
        "IMPP;TYPE=work;USERNAME=alice.example:xmpp:alice@example.test\r\n",
        "IMPP;SERVICE-TYPE=Google Talk:xmpp:alice@gmail.com\r\n",
        // Malformed values without a valid RFC 3986 URI must still be ignored.
        "IMPP:not-a-uri\r\n",
        "IMPP:xmpp:\r\n",
        "IMPP:xmpp:alice bob\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(source).expect("parse IMPP vCard");
    let services = card.online_services.as_ref().expect("online_services");
    assert_eq!(services.len(), 7, "got {services:?}");

    let telegram = &services["s1"];
    assert_eq!(telegram.service.as_deref(), Some("Telegram"));
    assert_eq!(telegram.user.as_deref(), Some("alice_tg"));
    assert_eq!(telegram.uri.as_deref(), Some("https://t.me/alice_tg"));
    assert_eq!(telegram.pref, Some(2));
    assert_eq!(telegram.contexts, Some(json!({"private": true})));
    assert!(!states_online_service(telegram));

    let signal = &services["s2"];
    assert_eq!(signal.service.as_deref(), Some("Signal"));
    assert_eq!(signal.user, None);
    assert_eq!(
        signal.uri.as_deref(),
        Some("sgnl://signal.me/#p/+491511234567")
    );
    assert_eq!(signal.pref, Some(3));
    assert!(!states_online_service(signal));

    let mastodon = &services["s3"];
    assert_eq!(mastodon.service.as_deref(), Some("Mastodon"));
    assert_eq!(mastodon.user, None);
    assert_eq!(
        mastodon.uri.as_deref(),
        Some("https://mastodon.social/@alice")
    );
    assert!(!states_online_service(mastodon));

    let tg_bare = &services["s4"];
    assert_eq!(tg_bare.service, None);
    assert_eq!(tg_bare.user, None);
    assert_eq!(tg_bare.uri.as_deref(), Some("tg:resolve?domain=alice"));
    assert!(!states_online_service(tg_bare));

    let skype_action = &services["s5"];
    assert_eq!(skype_action.service.as_deref(), Some("Skype"));
    assert_eq!(skype_action.user, None);
    assert_eq!(skype_action.uri.as_deref(), Some("skype:echo123?call"));
    assert!(!states_online_service(skype_action));

    let jabber = &services["s6"];
    assert_eq!(jabber.service.as_deref(), Some("Jabber"));
    assert_eq!(jabber.user.as_deref(), Some("alice.example"));
    assert_eq!(jabber.uri.as_deref(), Some("xmpp:alice@example.test"));
    assert_eq!(jabber.contexts, Some(json!({"work": true})));
    assert!(states_online_service(jabber));

    let gtalk = &services["s7"];
    assert_eq!(gtalk.service.as_deref(), Some("Google Talk"));
    assert_eq!(gtalk.user.as_deref(), Some("alice@gmail.com"));
    assert_eq!(gtalk.uri, None);
    assert!(states_online_service(gtalk));

    // Export emits only EDS-slotted services and reaches a fixed point.
    let vcard2 = card_to_vcard(&card);
    assert!(vcard2.contains("X-JABBER;X-JMAP-KEY=s6;TYPE=WORK:alice.example\r\n"));
    assert!(vcard2.contains("X-GOOGLE-TALK;X-JMAP-KEY=s7;TYPE=HOME:alice@gmail.com\r\n"));
    assert!(!vcard2.contains("Telegram"));
    assert!(!vcard2.contains("Signal"));
    assert!(!vcard2.contains("echo123?call"));

    let card2 = vcard_to_card(&vcard2).expect("reparse vcard2");
    let vcard3 = card_to_vcard(&card2);
    let card3 = vcard_to_card(&vcard3).expect("reparse vcard3");
    let vcard4 = card_to_vcard(&card3);
    assert_eq!(vcard3, vcard4, "vCard3 == vCard4 fixed point");
    assert_eq!(card2, card3, "Card2 == Card3 fixed point");
}

#[test]
fn vcard4_numeric_pref_rank_preserved_across_properties_and_url() {
    let source = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Pref Rank Probe\r\n",
        "NICKNAME;PREF=4:Ali\r\n",
        "EMAIL;PREF=2;TYPE=work:second@example.com\r\n",
        "EMAIL;PREF=1;TYPE=home:first@example.com\r\n",
        "EMAIL;TYPE=\"work,pref\";PREF=5:fifth@example.com\r\n",
        "EMAIL;TYPE=PREF:flag@example.com\r\n",
        "TEL;PREF=100;TYPE=work,voice:+1-555-0100\r\n",
        "ADR;PREF=5;TYPE=work:;;10 Main St;Berlin;;10115;Germany\r\n",
        "LABEL;PREF=4;TYPE=home:Home Envelope\r\n",
        "URL;PREF=3;TYPE=work:https://work.example/\r\n",
        "URL;PREF=1:https://primary.example/\r\n",
        "URL;TYPE=PREF:https://flag.example/\r\n",
        "X-EVOLUTION-BLOG-URL;PREF=2:https://blog.example/\r\n",
        "CALURI;PREF=2:https://cal.example/a.ics\r\n",
        "FBURL;PREF=6:https://cal.example/a.ifb\r\n",
        "CALADRURI;PREF=3:mailto:cal@example.com\r\n",
        "KEY;PREF=2;VALUE=uri:https://keys.example/alice.asc\r\n",
        "PHOTO;PREF=2;VALUE=uri:https://cdn.example/alice.jpg\r\n",
        "END:VCARD\r\n",
    );

    let card = vcard_to_card(source).expect("parse numeric pref vCard");

    assert_eq!(card.nicknames.as_ref().unwrap()["k1"].pref, Some(4));

    let emails = card.emails.as_ref().unwrap();
    assert_eq!(emails["e1"].pref, Some(2));
    assert_eq!(emails["e2"].pref, Some(1));
    assert_eq!(emails["e3"].pref, Some(5));
    assert_eq!(emails["e4"].pref, Some(1));

    let phones = card.phones.as_ref().unwrap();
    assert_eq!(phones["p1"].pref, Some(100));

    let addrs = card.addresses.as_ref().unwrap();
    assert_eq!(addrs["a1"].extra.get("pref"), Some(&json!(5)));
    assert_eq!(addrs["a2"].extra.get("pref"), Some(&json!(4)));

    let links = card.links.as_ref().unwrap();
    assert_eq!(links["l1"].pref, Some(3));
    assert_eq!(links["l2"].pref, Some(1));
    assert_eq!(links["l3"].pref, Some(1));
    assert_eq!(links["l4"].pref, Some(2));

    let calendars = card.calendars.as_ref().unwrap();
    assert_eq!(calendars["c1"].pref, Some(2));
    assert_eq!(calendars["c2"].pref, Some(6));

    let sched = card.scheduling_addresses.as_ref().unwrap();
    assert_eq!(sched["s1"].pref, Some(3));

    let keys = card.crypto_keys.as_ref().unwrap();
    assert_eq!(keys["k1"].pref, Some(2));

    let media = card.media.as_ref().unwrap();
    assert_eq!(media["m1"].pref, Some(2));

    // Export orders emails and links by numeric pref so rank 1 lands in slot 1.
    let vcard2 = card_to_vcard(&card);
    let pos_first_email = vcard2.find("first@example.com").expect("first email");
    let pos_second_email = vcard2.find("second@example.com").expect("second email");
    let pos_fifth_email = vcard2.find("fifth@example.com").expect("fifth email");
    assert!(pos_first_email < pos_second_email, "{vcard2}");
    assert!(pos_second_email < pos_fifth_email, "{vcard2}");

    let pos_primary_url = vcard2
        .find("https://primary.example/")
        .expect("primary url");
    let pos_work_url = vcard2.find("https://work.example/").expect("work url");
    assert!(pos_primary_url < pos_work_url, "{vcard2}");
}

#[test]
fn vcard4_invalid_pref_and_vcard21_bare_pref() {
    let invalid = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:4.0\r\n",
        "FN:Invalid Pref\r\n",
        "EMAIL;PREF=0:zero@example.com\r\n",
        "EMAIL;PREF=101:high@example.com\r\n",
        "EMAIL;PREF=-1:neg@example.com\r\n",
        "EMAIL;PREF=bogus:word@example.com\r\n",
        "URL;PREF=0:https://zero.example/\r\n",
        "URL;PREF=101:https://high.example/\r\n",
        "END:VCARD\r\n",
    );
    let card = vcard_to_card(invalid).expect("parse invalid pref vCard");
    for email in card.emails.as_ref().unwrap().values() {
        assert_eq!(email.pref, None, "invalid pref must be ignored: {email:?}");
    }
    for link in card.links.as_ref().unwrap().values() {
        assert_eq!(link.pref, None, "invalid pref must be ignored: {link:?}");
    }

    // vCard 2.1 bare PREF token still maps to rank 1.
    let v21 = concat!(
        "BEGIN:VCARD\r\n",
        "VERSION:2.1\r\n",
        "FN:Bare Pref\r\n",
        "EMAIL;WORK;PREF:bare@example.com\r\n",
        "URL;PREF:https://bare.example/\r\n",
        "END:VCARD\r\n",
    );
    let card21 = vcard_to_card(v21).expect("parse vCard 2.1 bare pref");
    assert_eq!(card21.emails.as_ref().unwrap()["e1"].pref, Some(1));
    assert_eq!(card21.links.as_ref().unwrap()["l1"].pref, Some(1));
}
