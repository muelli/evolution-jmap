// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Property tests for JSContact to vCard 3.0 mapping.
//! Verify panic safety and fixed-point stability.

use std::collections::BTreeMap;

use base64::Engine;
use jmap_proto::contacts::{
    Address, AddressComponent, Anniversary, Calendar, ContactCard, ContactEmail, ContactPhone,
    Link, Media, Name, NameComponent, Nickname, Note, OnlineService, OrgUnit, Organization,
    Relation, Title,
};
use jmap_vcard::{
    GROUP_KIND, VENDOR_BARE_MEMBERS, VENDOR_LIST_SHOW_ADDRESSES, VENDOR_MEMBER_DETAILS,
    card_to_vcard, vcard_to_card,
};
use proptest::prelude::*;
use serde_json::json;

prop_compose! {
    fn arb_name_component()(
        kind in prop_oneof![
            Just("given".to_string()),
            Just("surname".to_string()),
            Just("middle".to_string()),
            Just("prefix".to_string()),
            Just("suffix".to_string()),
            Just("x-custom".to_string()),
            "[a-z]{1,8}",
        ],
        value in "\\PC*",
    ) -> NameComponent {
        NameComponent::new(&kind, &value)
    }
}

prop_compose! {
    fn arb_name()(
        components in prop::option::of(prop::collection::vec(arb_name_component(), 0..6)),
        full in prop::option::of("\\PC*"),
        file_as in prop::option::of(prop_oneof![
            "\\PC{1,20}",
            Just("Doe, John".to_string()),
            Just("Smith; Alice".to_string()),
            Just("Müller, Jörg".to_string()),
            Just("".to_string()),
        ]),
        sort_as in prop::option::of(prop_oneof![
            "\\PC{1,20}",
            Just("DOE".to_string()),
            Just("SMITH".to_string()),
            Just("".to_string()),
        ]),
    ) -> Name {
        let mut extra = BTreeMap::new();
        if let Some(f) = file_as {
            extra.insert("fileAs".to_string(), json!(f));
        }
        if let Some(s) = sort_as {
            extra.insert("sortAs".to_string(), json!(s));
        }
        { let mut name_val = Name::default(); name_val.components = components; name_val.full = full; name_val.extra = extra; name_val }
    }
}

prop_compose! {
    fn arb_nickname()(
        name in prop_oneof![
            "\\PC*",
            "[A-Za-z0-9_-]{1,15}",
            "[A-Za-z]+, [A-Za-z]+",
            "[A-Za-z]+; [A-Za-z]+",
            "\"[A-Za-z ]+\"",
            Just("Bob, The Builder".to_string()),
            Just("Dr. Who, PhD".to_string()),
            Just("たなか (田中)".to_string()),
            Just("Саша".to_string()),
            Just("🌟 Star".to_string()),
        ],
    ) -> Nickname {
        { let mut v = Nickname::default(); v.name = name; v.extra = BTreeMap::new(); v }
    }
}

prop_compose! {
    fn arb_email()(
        address in "\\PC*",
        contexts in prop::option::of(prop_oneof![
            Just(json!("work")),
            Just(json!("home")),
            Just(json!({"work": true})),
            Just(json!({"home": true})),
            Just(json!({"other": true})),
            Just(json!(123)),
        ]),
        pref in prop::option::of(0..100u32),
        label in prop::option::of(prop_oneof![
            Just("Support".to_string()),
            Just("Sales".to_string()),
            Just("School".to_string()),
            "\\PC{1,15}",
        ]),
    ) -> ContactEmail {
        let mut extra = BTreeMap::new();
        if let Some(l) = label {
            extra.insert("label".to_string(), json!(l));
        }
        { let mut v = ContactEmail::default(); v.address = address; v.contexts = contexts; v.pref = pref; v.extra = extra; v }
    }
}

prop_compose! {
    fn arb_phone()(
        number in "\\PC*",
        features in prop::option::of(prop_oneof![
            Just(json!({"voice": true})),
            Just(json!({"fax": true})),
            Just(json!({"mobile": true})),
            Just(json!({"cell": true})),
            Just(json!({"pager": true})),
            Just(json!({"video": true})),
            Just(json!({"car": true})),
            Just(json!({"isdn": true})),
            Just(json!({"ttytdd": true})),
            Just(json!({"voice": true, "fax": true})),
            Just(json!({"voice": true, "mobile": true})),
            Just(json!({"cell": true, "video": true})),
            Just(json!("voice")),
            Just(json!(42)),
        ]),
        contexts in prop::option::of(prop_oneof![
            Just(json!("work")),
            Just(json!("home")),
            Just(json!({"work": true})),
            Just(json!({"home": true})),
            Just(json!({"other": true})),
        ]),
        pref in prop::option::of(0..100u32),
        label in prop::option::of(prop_oneof![
            Just("Direct Line".to_string()),
            Just("iPhone".to_string()),
            Just("Main Office".to_string()),
            "\\PC{1,15}",
        ]),
    ) -> ContactPhone {
        let mut extra = BTreeMap::new();
        if let Some(l) = label {
            extra.insert("label".to_string(), json!(l));
        }
        { let mut v = ContactPhone::default(); v.number = number; v.features = features; v.contexts = contexts; v.pref = pref; v.extra = extra; v }
    }
}

prop_compose! {
    fn arb_org_unit()(name in "\\PC*") -> OrgUnit {
        OrgUnit::new(&name)
    }
}

prop_compose! {
    fn arb_organization()(
        name in prop::option::of("\\PC*"),
        units in prop::option::of(prop::collection::vec(arb_org_unit(), 0..6)),
    ) -> Organization {
        let mut v = Organization::default();
        v.name = name;
        v.units = units;
        v
    }
}

prop_compose! {
    fn arb_title()(
        name in "\\PC*",
        kind in prop::option::of(prop_oneof![
            Just("title".to_string()),
            Just("role".to_string()),
            Just("x-honour".to_string()),
            "[a-z]{1,6}",
        ]),
    ) -> Title {
        {
            let mut title = Title::default();
            title.name = name;
            title.kind = kind;
            title.extra = BTreeMap::new();
            title
        }
    }
}

prop_compose! {
    fn arb_address_component()(
        kind in prop_oneof![
            Just("name".to_string()),
            Just("locality".to_string()),
            Just("region".to_string()),
            Just("postcode".to_string()),
            Just("country".to_string()),
            Just("postOfficeBox".to_string()),
            Just("extendedAddress".to_string()),
            Just("floor".to_string()),
            Just("room".to_string()),
            "[a-zA-Z]{1,10}",
        ],
        value in "\\PC*",
    ) -> AddressComponent {
        AddressComponent::new(&kind, &value)
    }
}

prop_compose! {
    fn arb_address()(
        components in prop::option::of(prop::collection::vec(arb_address_component(), 0..8)),
        full in prop::option::of("\\PC*"),
        contexts in prop::option::of(prop_oneof![
            Just(json!("work")),
            Just(json!("home")),
            Just(json!({"work": true})),
            Just(json!({"home": true})),
        ]),
        pref in prop::option::of(0..100u32),
        label in prop::option::of(prop_oneof![
            Just("Warehouse".to_string()),
            Just("Branch Office".to_string()),
            "\\PC{1,15}",
        ]),
    ) -> Address {
        let mut extra = BTreeMap::new();
        if let Some(p) = pref {
            extra.insert("pref".to_owned(), json!(p));
        }
        if let Some(l) = label {
            extra.insert("label".to_owned(), json!(l));
        }
        { let mut address_val = Address::default(); address_val.components = components; address_val.contexts = contexts; address_val.full = full; address_val.extra = extra; address_val }
    }
}

prop_compose! {
    fn arb_note()(note in "\\PC*") -> Note {
        { let mut v = Note::default(); v.note = note; v.extra = BTreeMap::new(); v }
    }
}

prop_compose! {
    fn arb_anniversary()(
        kind in prop_oneof![
            Just("birth".to_string()),
            Just("wedding".to_string()),
            Just("death".to_string()),
            "[a-z]{1,8}",
        ],
        date in prop::option::of(prop_oneof![
            Just(json!({"@type": "PartialDate", "year": 1990, "month": 5, "day": 12})),
            Just(json!({"@type": "PartialDate", "year": 2000})),
            Just(json!({"@type": "PartialDate", "month": 11, "day": 3})),
            Just(json!({"@type": "PartialDate", "year": 1984, "month": 6})),
            Just(json!({"@type": "PartialDate", "year": 1984, "calendarScale": "hebrew"})),
            Just(json!({"@type": "Timestamp", "utc": "2020-01-01T12:00:00Z"})),
            Just(json!("1990-05-12")),
            Just(json!("2026-08-19T00:00:00Z")),
            Just(json!(1990)),
            Just(json!(null)),
        ]),
    ) -> Anniversary {
        let mut v = Anniversary::default();
        v.kind = kind;
        v.date = date;
        v
    }
}

prop_compose! {
    fn arb_link()(
        uri in prop_oneof![
            "\\PC*",
            "https://[a-z]{3,10}\\.example\\.(com|org)/[a-z0-9_-]{0,10}",
            "https://api\\.example\\.com/search\\?q=[a-z]+,[a-z]+;[a-z]+",
            "http://\\[2001:db8::1\\]:8080/path\\?ref=123;456",
            "mailto:[a-z]+@[a-z]+\\.example\\.com",
            Just("https://example.com/tags?a=1,2&b=3;4#sec".to_string()),
            Just("".to_string()),
        ],
        kind in prop::option::of(prop_oneof![
            Just("contact".to_string()),
            Just("website".to_string()),
            Just("feed".to_string()),
            Just("blog".to_string()),
            Just("video".to_string()),
            "[a-z]{1,8}",
        ]),
        label in prop::option::of(prop_oneof![
            Just("Portfolio".to_string()),
            Just("Company Blog".to_string()),
            "\\PC{1,15}",
        ]),
    ) -> Link {
        let mut extra = BTreeMap::new();
        if let Some(l) = label {
            extra.insert("label".to_string(), json!(l));
        }
        { let mut v = Link::default(); v.uri = uri; v.kind = kind; v.extra = extra; v }
    }
}

prop_compose! {
    fn arb_calendar()(
        uri in "\\PC*",
        kind in prop::option::of(prop_oneof![
            Just("calendar".to_string()),
            Just("freeBusy".to_string()),
            "[a-z]{1,8}",
        ]),
    ) -> Calendar {
        {
            let mut calendar = Calendar::default();
            calendar.kind = kind;
            calendar.uri = uri;
            calendar.extra = BTreeMap::new();
            calendar
        }
    }
}

prop_compose! {
    fn arb_media()(
        uri in prop_oneof![
            Just("data:image/jpeg;base64,/9j/4AAQSkZJRg==".to_string()),
            Just("https://example.com/photo.jpg".to_string()),
            "https://[a-z]+\\.example\\.com/[a-z]+\\.png",
            "\\PC*",
        ],
        kind in prop::option::of(prop_oneof![
            Just("photo".to_string()),
            Just("logo".to_string()),
            Just("sound".to_string()),
            "[a-z]{1,6}",
        ]),
        media_type in prop::option::of(prop_oneof![
            Just("image/jpeg".to_string()),
            Just("image/png".to_string()),
            Just("image/gif".to_string()),
            "[a-z]+/[a-z]+",
        ]),
    ) -> Media {
        {
            let mut media = Media::default();
            media.kind = kind;
            media.uri = Some(uri);
            media.media_type = media_type;
            media.extra = BTreeMap::new();
            media
        }
    }
}

prop_compose! {
    fn arb_online_service()(
        service in prop::option::of(prop_oneof![
            Just("Jabber".to_string()),
            Just("Matrix".to_string()),
            Just("Skype".to_string()),
            Just("Twitter".to_string()),
            Just("SIP".to_string()),
            Just("AIM".to_string()),
            Just("ICQ".to_string()),
            Just("MSN".to_string()),
            Just("Yahoo".to_string()),
            Just("GroupWise".to_string()),
            Just("Google Talk".to_string()),
            Just("Gadu-Gadu".to_string()),
            "[a-zA-Z]{1,10}",
        ]),
        user in prop::option::of("\\PC*"),
        uri in prop::option::of(prop_oneof![
            "xmpp:[a-z]+@example\\.com",
            "jabber:[a-z]+@example\\.com",
            "gtalk:[a-z]+@example\\.com",
            "matrix:u/[a-z]+:example\\.com",
            "matrix:@[a-z]+:example\\.com",
            "sip:[a-z]+@example\\.com",
            "aim:[a-z]+",
            "aol:[a-z]+",
            "icq:[0-9]+",
            "gg:[0-9]+",
            "gadugadu:[0-9]+",
            "gadu:[0-9]+",
            "groupwise:[a-z]+",
            "novell:[a-z]+",
            "yahoo:[a-z]+",
            "ymsgr:[a-z]+",
            "msn:[a-z]+@example\\.com",
            "msnim:[a-z]+@example\\.com",
            "skype:[a-z]+",
            "https://twitter\\.com/[a-z]+",
            "\\PC*",
        ]),
    ) -> OnlineService {
        let mut v = OnlineService::default();
        v.service = service;
        v.user = user;
        v.uri = uri;
        v.extra = BTreeMap::new();
        v
    }
}

prop_compose! {
    fn arb_relation()(
        relation in prop::option::of(prop_oneof![
            Just([("spouse".to_string(), json!(true))].into()),
            Just([("partner".to_string(), json!(true))].into()),
            Just([("manager".to_string(), json!(true))].into()),
            Just([("assistant".to_string(), json!(true))].into()),
            Just([("agent".to_string(), json!(true))].into()),
            Just([("child".to_string(), json!(true))].into()),
            Just([("colleague".to_string(), json!(true))].into()),
            Just([("spouse".to_string(), json!(1))].into()),
            Just([("emergency".to_string(), json!(true))].into()),
            Just(BTreeMap::new()),
        ]),
        label in prop::option::of(prop_oneof![
            Just("Emergency Contact".to_string()),
            Just("Colleague".to_string()),
            "\\PC{1,15}",
        ]),
    ) -> Relation {
        let mut extra = BTreeMap::new();
        if let Some(l) = label {
            extra.insert("label".to_string(), json!(l));
        }
        let mut v = Relation::default();
        v.relation = relation;
        v.extra = extra;
        v
    }
}

fn arb_key() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-zA-Z0-9_-]{1,8}",
        Just("k1".to_string()),
        Just("e1\r\nFN:Injected".to_string()),
        Just("p1\"quoted".to_string()),
        "\\PC{1,8}",
    ]
}

prop_compose! {
    fn arb_card_ids()(
        id in prop::option::of("[a-zA-Z0-9_-]{1,16}"),
        uid in prop::option::of("[a-zA-Z0-9_-]{1,16}"),
        name in prop::option::of(arb_name()),
        nicknames in prop::option::of(prop::collection::btree_map(arb_key(), arb_nickname(), 0..3)),
    ) -> (
        Option<String>,
        Option<String>,
        Option<Name>,
        Option<BTreeMap<String, Nickname>>,
    ) {
        (id, uid, name, nicknames)
    }
}

prop_compose! {
    fn arb_card_comm()(
        emails in prop::option::of(prop::collection::btree_map(arb_key(), arb_email(), 0..3)),
        phones in prop::option::of(prop::collection::btree_map(arb_key(), arb_phone(), 0..3)),
        online_services in prop::option::of(prop::collection::btree_map(arb_key(), arb_online_service(), 0..3)),
    ) -> (
        Option<BTreeMap<String, ContactEmail>>,
        Option<BTreeMap<String, ContactPhone>>,
        Option<BTreeMap<String, OnlineService>>,
    ) {
        (emails, phones, online_services)
    }
}

prop_compose! {
    fn arb_card_org()(
        organizations in prop::option::of(prop::collection::btree_map(arb_key(), arb_organization(), 0..3)),
        titles in prop::option::of(prop::collection::btree_map(arb_key(), arb_title(), 0..3)),
        addresses in prop::option::of(prop::collection::btree_map(arb_key(), arb_address(), 0..3)),
        notes in prop::option::of(prop::collection::btree_map(arb_key(), arb_note(), 0..3)),
    ) -> (
        Option<BTreeMap<String, Organization>>,
        Option<BTreeMap<String, Title>>,
        Option<BTreeMap<String, Address>>,
        Option<BTreeMap<String, Note>>,
    ) {
        (organizations, titles, addresses, notes)
    }
}

fn arb_keyword_tag() -> impl Strategy<Value = String> {
    prop_oneof![
        "[a-zA-Z0-9_-]{1,10}",
        Just("Work, Urgent".to_string()),
        Just("Acme, Inc.".to_string()),
        Just("Project;Alpha".to_string()),
        Just("Dept\\Core".to_string()),
        Just("Line 1\nLine 2".to_string()),
        Just("Büro & Verwaltung".to_string()),
        Just("🚀 VIP".to_string()),
        Just(" leading".to_string()),
        Just("trailing ".to_string()),
        Just("with\rcr".to_string()),
        "\\PC{1,10}",
    ]
}

prop_compose! {
    fn arb_card_resources()(
        anniversaries in prop::option::of(prop::collection::btree_map(arb_key(), arb_anniversary(), 0..3)),
        links in prop::option::of(prop::collection::btree_map(arb_key(), arb_link(), 0..3)),
        calendars in prop::option::of(prop::collection::btree_map(arb_key(), arb_calendar(), 0..3)),
        media in prop::option::of(prop::collection::btree_map(arb_key(), arb_media(), 0..2)),
        keywords in prop::option::of(prop::collection::btree_map(
            arb_keyword_tag(),
            prop_oneof![Just(json!(true)), Just(json!(false)), Just(json!("tag")), Just(json!(1))],
            0..4,
        )),
        related_to in prop::option::of(prop::collection::btree_map(arb_key(), arb_relation(), 0..2)),
    ) -> (
        Option<BTreeMap<String, Anniversary>>,
        Option<BTreeMap<String, Link>>,
        Option<BTreeMap<String, Calendar>>,
        Option<BTreeMap<String, Media>>,
        Option<BTreeMap<String, serde_json::Value>>,
        Option<BTreeMap<String, Relation>>,
    ) {
        (
            anniversaries,
            links,
            calendars,
            media,
            keywords,
            related_to,
        )
    }
}

prop_compose! {
    fn arb_card_extra()(
        file_as in prop::option::of(prop_oneof![
            "\\PC{1,20}",
            Just("Company, Acme".to_string()),
            Just("Custom File As".to_string()),
            Just("".to_string()),
        ]),
        sort_as in prop::option::of(prop_oneof![
            "\\PC{1,20}",
            Just("ACME".to_string()),
            Just("".to_string()),
        ]),
        crypto_keys in prop::option::of(prop_oneof![
            Just(json!({"k1": {"kind": "pgp", "uri": "https://example.com/key.asc"}})),
            Just(json!({"k2": {"kind": "x509", "key": "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A..."}})),
        ]),
        unmodeled in prop::option::of(prop_oneof![
            Just(json!("custom_val")),
            Just(json!({"nested": 123})),
        ]),
    ) -> BTreeMap<String, serde_json::Value> {
        let mut extra = BTreeMap::new();
        if let Some(f) = file_as {
            extra.insert("fileAs".to_string(), json!(f));
        }
        if let Some(s) = sort_as {
            extra.insert("sortAs".to_string(), json!(s));
        }
        if let Some(c) = crypto_keys {
            extra.insert("cryptoKeys".to_string(), c);
        }
        if let Some(u) = unmodeled {
            extra.insert("unmodeledProp".to_string(), u);
        }
        extra
    }
}

fn arb_contact_card() -> impl Strategy<Value = ContactCard> {
    (
        arb_card_ids(),
        arb_card_comm(),
        arb_card_org(),
        arb_card_resources(),
        arb_card_extra(),
    )
        .prop_map(
            |(
                (id, uid, name, nicknames),
                (emails, phones, online_services),
                (organizations, titles, addresses, notes),
                (anniversaries, links, calendars, media, keywords, related_to),
                extra,
            )| {
                {
                    let mut card = ContactCard::default();
                    card.id = id.map(Into::into);
                    card.uid = uid;
                    card.card_type = Some("Card".to_string());
                    card.version = Some("1.0".to_string());
                    card.name = name;
                    card.nicknames = nicknames;
                    card.emails = emails;
                    card.phones = phones;
                    card.organizations = organizations;
                    card.titles = titles;
                    card.addresses = addresses;
                    card.notes = notes;
                    card.anniversaries = anniversaries;
                    card.links = links;
                    card.calendars = calendars;
                    card.media = media;
                    card.online_services = online_services;
                    card.keywords = keywords;
                    card.related_to = related_to;
                    card.extra = extra;
                    card
                }
            },
        )
}

prop_compose! {
    fn arb_vcard_property_line()(
        name in prop_oneof![
            Just("FN".to_string()),
            Just("N".to_string()),
            Just("NICKNAME".to_string()),
            Just("EMAIL".to_string()),
            Just("TEL".to_string()),
            Just("ADR".to_string()),
            Just("LABEL".to_string()),
            Just("ORG".to_string()),
            Just("TITLE".to_string()),
            Just("ROLE".to_string()),
            Just("NOTE".to_string()),
            Just("BDAY".to_string()),
            Just("URL".to_string()),
            Just("CALURI".to_string()),
            Just("FBURL".to_string()),
            Just("PHOTO".to_string()),
            Just("CATEGORIES".to_string()),
            Just("GEO".to_string()),
            Just("TZ".to_string()),
            Just("MAILER".to_string()),
            Just("PRODID".to_string()),
            Just("REV".to_string()),
            Just("SORT-STRING".to_string()),
            Just("CLASS".to_string()),
            Just("SOUND".to_string()),
            Just("LOGO".to_string()),
            Just("KEY".to_string()),
            Just("AGENT".to_string()),
            Just("X-AIM".to_string()),
            Just("X-GADUGADU".to_string()),
            Just("X-GOOGLE-TALK".to_string()),
            Just("X-GROUPWISE".to_string()),
            Just("X-ICQ".to_string()),
            Just("X-JABBER".to_string()),
            Just("X-MSN".to_string()),
            Just("X-MATRIX".to_string()),
            Just("X-SKYPE".to_string()),
            Just("X-YAHOO".to_string()),
            Just("X-TWITTER".to_string()),
            Just("X-SIP".to_string()),
            Just("X-EVOLUTION-ANNIVERSARY".to_string()),
            Just("X-EVOLUTION-SPOUSE".to_string()),
            Just("X-EVOLUTION-MANAGER".to_string()),
            Just("X-EVOLUTION-ASSISTANT".to_string()),
            Just("X-EVOLUTION-BLOG-URL".to_string()),
            Just("X-EVOLUTION-VIDEO-URL".to_string()),
            Just("X-EVOLUTION-FILE-AS".to_string()),
            Just("X-EVOLUTION-LIST".to_string()),
            Just("X-EVOLUTION-LIST-SHOW-ADDRESSES".to_string()),
            Just("FILE-AS".to_string()),
            Just("X-FILE-AS".to_string()),
            Just("X-ABLabel".to_string()),
            Just("X-ABRELATEDNAMES".to_string()),
            Just("X-AB-RELATED-NAMES".to_string()),
            Just("X-ABDATE".to_string()),
            Just("X-AB-DATE".to_string()),
            Just("X-ABShowAs".to_string()),
            Just("X-ADDRESSBOOKSERVER-KIND".to_string()),
            Just("X-ADDRESSBOOKSERVER-MEMBER".to_string()),
            Just("X-MOZILLA-HTML".to_string()),
            Just("X-PHONETIC-FIRST-NAME".to_string()),
            Just("X-MS-CARDPICTURE".to_string()),
            Just("X-DISCORD".to_string()),
            Just("X-SIGNAL".to_string()),
            Just("X-TELEGRAM".to_string()),
            Just("X-CUSTOM".to_string()),
            // Include vCard 4.0 property names. vCard 3.0 keeps them as unknown properties.
            Just("IMPP".to_string()),
            Just("RELATED".to_string()),
            Just("ANNIVERSARY".to_string()),
            Just("GENDER".to_string()),
            Just("CLIENTPIDMAP".to_string()),
            Just("MEMBER".to_string()),
            "[A-Z0-9-]{1,12}",
        ],
        group in prop_oneof![
            Just("".to_string()),
            Just("item1.".to_string()),
            Just("item2.".to_string()),
            Just("itemA.".to_string()),
        ],
        params in prop::collection::vec(
            prop_oneof![
                Just(";TYPE=WORK".to_string()),
                Just(";TYPE=HOME".to_string()),
                Just(";TYPE=CELL".to_string()),
                Just(";TYPE=MOBILE".to_string()),
                Just(";TYPE=PAGER".to_string()),
                Just(";TYPE=VOICE".to_string()),
                Just(";TYPE=FAX".to_string()),
                Just(";TYPE=VIDEO".to_string()),
                Just(";TYPE=WORK,CELL".to_string()),
                Just(";TYPE=HOME,MOBILE".to_string()),
                Just(";TYPE=WORK,FAX".to_string()),
                Just(";TYPE=HOME,FAX".to_string()),
                Just(";TYPE=VOICE,FAX".to_string()),
                Just(";TYPE=CAR".to_string()),
                Just(";TYPE=ISDN".to_string()),
                Just(";TYPE=TTYTDD".to_string()),
                Just(";TYPE=WORK,PREF".to_string()),
                Just(";TYPE=HOME,PREF".to_string()),
                Just(";TYPE=X509".to_string()),
                Just(";TYPE=PGP".to_string()),
                Just(";TYPE=X509;ENCODING=b".to_string()),
                Just(";TYPE=PGP;ENCODING=b".to_string()),
                Just(";LABEL=\"Suite 100\\nCity\"".to_string()),
                Just(";LABEL=Office".to_string()),
                Just(";X-JMAP-KEY=k1".to_string()),
                Just(";VALUE=uri".to_string()),
                Just(";VALUE=date".to_string()),
                Just(";VALUE=date-and-or-time".to_string()),
                Just(";VALUE=text".to_string()),
                Just(";VALUE=DATE".to_string()),
                Just(";VALUE=DATE-AND-OR-TIME".to_string()),
                Just(";ENCODING=b".to_string()),
                Just(";ENCODING=BASE64".to_string()),
                Just(";ENCODING=8BIT".to_string()),
                Just(";ENCODING=7BIT".to_string()),
                Just(";ENCODING=QUOTED-PRINTABLE".to_string()),
                Just(";CHARSET=UTF-8".to_string()),
                Just(";CHARSET=utf-8".to_string()),
                Just(";CHARSET=ISO-8859-1".to_string()),
                Just(";CHARSET=WINDOWS-1252".to_string()),
                Just(";ENCODING=QUOTED-PRINTABLE;CHARSET=UTF-8".to_string()),
                Just(";ENCODING=QUOTED-PRINTABLE;CHARSET=ISO-8859-1".to_string()),
                Just(";ALTID=1".to_string()),
                Just(";LANGUAGE=en-US".to_string()),
                Just(";LANGUAGE=de".to_string()),
                Just(";ALTID=group1;LANGUAGE=ja".to_string()),
                Just(";X-CUSTOM-PARAM=val1".to_string()),
                Just(";X-VENDOR-STATUS=ACTIVE".to_string()),
                // Include vCard 4.0 parameter forms. vCard 3.0 parsers accept these forms.
                Just(";MEDIATYPE=image/png".to_string()),
                Just(";MEDIATYPE=image/jpeg".to_string()),
                Just(";MEDIATYPE=image/webp".to_string()),
                Just(";MEDIATYPE=image/gif".to_string()),
                Just(";TYPE=\"work,voice\"".to_string()),
                Just(";TYPE=\"home,cell\"".to_string()),
                Just(";TYPE=\"WORK,FAX\"".to_string()),
                Just(";TYPE=\"work,pref\"".to_string()),
                Just(";TYPE=\"home,pref\"".to_string()),
                Just(";TYPE=\"cell,voice\"".to_string()),
                Just(";TYPE=spouse".to_string()),
                Just(";TYPE=partner".to_string()),
                Just(";TYPE=manager".to_string()),
                Just(";TYPE=assistant".to_string()),
                Just(";TYPE=colleague".to_string()),
                Just(";TYPE=\"spouse,pref\"".to_string()),
                Just(";PREF=1".to_string()),
                Just(";PREF=2".to_string()),
                Just(";PREF=10".to_string()),
                // Include bare vCard 2.1 parameter tokens from legacy clients.
                Just(";WORK".to_string()),
                Just(";HOME".to_string()),
                Just(";CELL".to_string()),
                Just(";MOBILE".to_string()),
                Just(";VOICE".to_string()),
                Just(";FAX".to_string()),
                Just(";PAGER".to_string()),
                Just(";PREF".to_string()),
                Just(";INTERNET".to_string()),
                Just(";BASE64".to_string()),
                Just(";JPEG".to_string()),
                Just(";GIF".to_string()),
                Just(";TYPE=BASIC".to_string()),
                Just(";TYPE=WAV".to_string()),
                Just(";TYPE=MP3".to_string()),
                Just(";TYPE=OGG".to_string()),
                Just(";MEDIATYPE=audio/ogg".to_string()),
                Just(";MEDIATYPE=audio/wav".to_string()),
                Just(";MEDIATYPE=audio/mp3".to_string()),
                Just(";WAVE".to_string()),
                Just(";TYPE=agent".to_string()),
                Just(";POSTAL".to_string()),
                Just(";PARCEL".to_string()),
                Just(";DOM".to_string()),
                ";[A-Z-]+=[A-Za-z0-9-]+",
            ],
            0..3,
        ),
        value in prop_oneof![
            "\\PC*",
            Just("_$!<Work>!$_".to_string()),
            Just("_$!<Home>!$_".to_string()),
            Just("_$!<Mobile>!$_".to_string()),
            Just("_$!<Spouse>!$_".to_string()),
            Just("_$!<Manager>!$_".to_string()),
            Just("_$!<Assistant>!$_".to_string()),
            Just("_$!<Anniversary>!$_".to_string()),
            Just("xmpp:alice@jabber.org".to_string()),
            Just("matrix:alice:matrix.org".to_string()),
            Just("skype:alice_skype".to_string()),
            Just("aim:alice_aim".to_string()),
            Just("icq:1234567".to_string()),
            Just("msn:alice@msn.com".to_string()),
            Just("yahoo:alice_yahoo".to_string()),
            Just("groupwise:alice_gw".to_string()),
            Just("gg:987654".to_string()),
            Just("gtalk:alice@gmail.com".to_string()),
            Just("sip:alice@sip.example.com".to_string()),
            Just("xmpp:alice@jabber.org?message".to_string()),
            Just("1985-04-12".to_string()),
            Just("19850412".to_string()),
            Just("2015-09-20T14:00:00Z".to_string()),
            Just("20150920T140000Z".to_string()),
            Just("1985-04-12T10:30:00+02:00".to_string()),
            Just("1985-04-12T10:30:00-05:00".to_string()),
            Just(";;100 Work St.;Tech City;CA;94000;USA".to_string()),
            Just("PO Box 100;Suite 200;456 Elm Ave;Metropolis;NY;10001;USA".to_string()),
            Just("Alice Spouse".to_string()),
            Just("Bob Manager".to_string()),
            Just("Carol Assistant".to_string()),
            Just("Dave Colleague".to_string()),
            Just("F".to_string()),
            Just("M".to_string()),
            Just("1;urn:uuid:53e374d9-337e-4727-8803-a1e9c14e0556".to_string()),
            Just("urn:uuid:4fbe8750-df3e-4725-b220-e0c62ba1e9f8".to_string()),
            Just("data:image/jpeg;base64,/9j/4AAQSkZJRg==".to_string()),
            Just("https://example.com/photo.jpg".to_string()),
            Just("https://example.com/agent.vcf".to_string()),
            Just("CID:agent@example.com".to_string()),
            Just("BEGIN:VCARD\\nVERSION:3.0\\nFN:Nested Agent\\nTEL:555-0100\\nEND:VCARD\\n".to_string()),
            Just("data:audio/ogg;base64,T2dnUwACAAAAAAAAAABAAAABAAAAAKs1N1E=".to_string()),
            Just("AQIDBAUGBwgJCgsMDQ4PEBESExQVFhcYGRobHB0eHw==".to_string()),
            Just("https://example.com/sound.wav".to_string()),
        ],
    ) -> String {
        let param_str = params.join("");
        format!("{group}{name}{param_str}:{value}")
    }
}

prop_compose! {
    fn arb_apple_property_group_block()(
        group_idx in 1..8usize,
        prop_kind in prop_oneof![
            Just("TEL"),
            Just("EMAIL"),
            Just("ADR"),
            Just("URL"),
            Just("IMPP"),
            Just("BDAY"),
            Just("X-ABRELATEDNAMES"),
            Just("X-AB-RELATED-NAMES"),
            Just("X-ABDATE"),
            Just("X-AB-DATE"),
        ],
        label in prop_oneof![
            Just("_$!<Work>!$_".to_string()),
            Just("_$!<Home>!$_".to_string()),
            Just("_$!<Mobile>!$_".to_string()),
            Just("_$!<WorkFAX>!$_".to_string()),
            Just("_$!<HomeFAX>!$_".to_string()),
            Just("_$!<Main>!$_".to_string()),
            Just("_$!<School>!$_".to_string()),
            Just("_$!<HomePage>!$_".to_string()),
            Just("_$!<Spouse>!$_".to_string()),
            Just("_$!<Manager>!$_".to_string()),
            Just("_$!<Assistant>!$_".to_string()),
            Just("_$!<Anniversary>!$_".to_string()),
            Just("Direct Line".to_string()),
            Just("Branch Office".to_string()),
            Just("First Met".to_string()),
            Just("Emergency Contact".to_string()),
            Just("Portfolio".to_string()),
            "[A-Za-z0-9 _-]{1,15}",
        ],
        pref in any::<bool>(),
        phone_num in "[0-9]{3,4}",
        user_name in "[a-z]{3,6}",
        street in "[0-9]{1,3} [A-Za-z]+ St",
        rel_name in "[A-Z][a-z]+ [A-Z][a-z]+",
        year in 1980..2025i32,
        month in 1..12i32,
        day in 1..28i32,
    ) -> String {
        let group = format!("item{group_idx}");
        let pref_param = if pref { ";type=pref" } else { "" };
        let prop_line = match prop_kind {
            "TEL" => format!("{group}.TEL{pref_param}:+1-555-{phone_num}"),
            "EMAIL" => format!("{group}.EMAIL{pref_param}:{user_name}@example.com"),
            "ADR" => format!("{group}.ADR{pref_param}:;;{street};Springfield;IL;62701;USA"),
            "URL" => format!("{group}.URL{pref_param}:https://example.com/{user_name}"),
            "IMPP" => format!("{group}.IMPP{pref_param}:xmpp:{user_name}@example.com"),
            "BDAY" => format!("{group}.BDAY{pref_param}:{year:04}-{month:02}-{day:02}"),
            "X-ABRELATEDNAMES" | "X-AB-RELATED-NAMES" => format!("{group}.{prop_kind}{pref_param}:{rel_name}"),
            "X-ABDATE" | "X-AB-DATE" => format!("{group}.{prop_kind}{pref_param}:{year:04}-{month:02}-{day:02}"),
            _ => format!("{group}.{prop_kind}{pref_param}:Value"),
        };
        let label_line = format!("{group}.X-ABLabel:{label}");
        format!("{prop_line}\r\n{label_line}")
    }
}

prop_compose! {
    fn arb_raw_vcard()(
        version in prop_oneof![Just("3.0"), Just("2.1"), Just("4.0")],
        lines in prop::collection::vec(arb_vcard_property_line(), 0..8),
        groups in prop::collection::vec(arb_apple_property_group_block(), 0..3),
        trailing in prop::option::of("\\PC*"),
    ) -> String {
        let mut out = format!("BEGIN:VCARD\r\nVERSION:{version}\r\n");
        for line in lines {
            out.push_str(&line);
            out.push_str("\r\n");
        }
        for group in groups {
            out.push_str(&group);
            out.push_str("\r\n");
        }
        out.push_str("END:VCARD\r\n");
        if let Some(t) = trailing {
            out.push_str(&t);
        }
        out
    }
}

fn identify_oscillating_vcard_property(export2: &str, export3: &str) -> String {
    let lines2: Vec<&str> = export2.lines().collect();
    let lines3: Vec<&str> = export3.lines().collect();

    for (i, (l2, l3)) in lines2.iter().zip(lines3.iter()).enumerate() {
        if l2 != l3 {
            let prop_name = l2
                .split([';', ':'])
                .next()
                .unwrap_or("UNKNOWN")
                .trim_start_matches(' ');
            return format!(
                "Property '{prop_name}' oscillated at line {}:\n  Export₂: {l2}\n  Export₃: {l3}",
                i + 1
            );
        }
    }

    if lines2.len() != lines3.len() {
        if lines2.len() > lines3.len() {
            let extra = &lines2[lines3.len()..];
            let prop_name = extra[0]
                .split([';', ':'])
                .next()
                .unwrap_or("UNKNOWN")
                .trim_start_matches(' ');
            return format!(
                "Property '{prop_name}' oscillated (lines missing in Export₃):\n  {}",
                extra.join("\n  ")
            );
        } else {
            let extra = &lines3[lines2.len()..];
            let prop_name = extra[0]
                .split([';', ':'])
                .next()
                .unwrap_or("UNKNOWN")
                .trim_start_matches(' ');
            return format!(
                "Property '{prop_name}' oscillated (spurious lines in Export₃):\n  {}",
                extra.join("\n  ")
            );
        }
    }

    "Byte/content mismatch without line divergence".to_string()
}

fn identify_oscillating_card_field(card2: &ContactCard, card3: &ContactCard) -> String {
    if card2.name != card3.name {
        return format!(
            "Field 'name' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.name, card3.name
        );
    }
    if card2.nicknames != card3.nicknames {
        return format!(
            "Field 'nicknames' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.nicknames, card3.nicknames
        );
    }
    if card2.emails != card3.emails {
        return format!(
            "Field 'emails' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.emails, card3.emails
        );
    }
    if card2.phones != card3.phones {
        return format!(
            "Field 'phones' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.phones, card3.phones
        );
    }
    if card2.organizations != card3.organizations {
        return format!(
            "Field 'organizations' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.organizations, card3.organizations
        );
    }
    if card2.titles != card3.titles {
        return format!(
            "Field 'titles' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.titles, card3.titles
        );
    }
    if card2.addresses != card3.addresses {
        return format!(
            "Field 'addresses' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.addresses, card3.addresses
        );
    }
    if card2.notes != card3.notes {
        return format!(
            "Field 'notes' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.notes, card3.notes
        );
    }
    if card2.anniversaries != card3.anniversaries {
        return format!(
            "Field 'anniversaries' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.anniversaries, card3.anniversaries
        );
    }
    if card2.links != card3.links {
        return format!(
            "Field 'links' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.links, card3.links
        );
    }
    if card2.calendars != card3.calendars {
        return format!(
            "Field 'calendars' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.calendars, card3.calendars
        );
    }
    if card2.media != card3.media {
        return format!(
            "Field 'media' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.media, card3.media
        );
    }
    if card2.online_services != card3.online_services {
        return format!(
            "Field 'online_services' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.online_services, card3.online_services
        );
    }
    if card2.keywords != card3.keywords {
        return format!(
            "Field 'keywords' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.keywords, card3.keywords
        );
    }
    if card2.related_to != card3.related_to {
        return format!(
            "Field 'related_to' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.related_to, card3.related_to
        );
    }
    if card2.kind != card3.kind {
        return format!(
            "Field 'kind' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.kind, card3.kind
        );
    }
    if card2.members != card3.members {
        return format!(
            "Field 'members' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.members, card3.members
        );
    }
    if card2.extra != card3.extra {
        return format!(
            "Field 'extra' oscillated:\n  Card₂: {:?}\n  Card₃: {:?}",
            card2.extra, card3.extra
        );
    }
    format!("Unknown card field oscillated:\n  Card₂: {card2:?}\n  Card₃: {card3:?}")
}

fn assert_vcard_fixpoint(export2: &str, export3: &str) -> Result<(), TestCaseError> {
    if export2 != export3 {
        let explanation = identify_oscillating_vcard_property(export2, export3);
        return Err(TestCaseError::fail(format!(
            "vCard roundtrip failed to reach fixed point (Export₂ != Export₃)!\n{explanation}"
        )));
    }
    Ok(())
}

fn assert_card_fixpoint(card2: &ContactCard, card3: &ContactCard) -> Result<(), TestCaseError> {
    if card2 != card3 {
        let explanation = identify_oscillating_card_field(card2, card3);
        return Err(TestCaseError::fail(format!(
            "JSContact roundtrip failed to reach fixed point (Card₂ != Card₃)!\n{explanation}"
        )));
    }
    Ok(())
}

// Keep fixed-point stability when `full` is empty and only `given` exists.
#[test]
fn a_name_with_an_empty_stated_full_and_only_a_given_component_reaches_fixed_point() {
    let card = {
        let mut card = ContactCard::default();
        card.name = Some({
            let mut name_val = Name::default();
            name_val.components = Some(vec![NameComponent::new("given", "A")]);
            name_val.full = Some(String::new());
            name_val.extra = BTreeMap::new();
            name_val
        });
        card
    };

    let vcard1 = card_to_vcard(&card);
    let parsed1 = vcard_to_card(&vcard1).expect("first roundtrip must parse cleanly");
    let vcard2 = card_to_vcard(&parsed1);
    let parsed2 = vcard_to_card(&vcard2).expect("second roundtrip must parse cleanly");

    assert_eq!(
        parsed1.name, parsed2.name,
        "name field oscillated between the first and second roundtrip"
    );
}

// Keep the leading slot semicolon when the name is empty and units exist.
#[test]
fn an_organization_with_an_empty_name_and_units_reaches_fixed_point_on_the_first_emit() {
    let mut organizations = BTreeMap::new();
    organizations.insert(
        "o1".to_owned(),
        Organization::new(String::new()).with_units(vec![OrgUnit::new("Engineering")]),
    );
    let card = {
        let mut card = ContactCard::default();
        card.organizations = Some(organizations);
        card
    };

    let vcard1 = card_to_vcard(&card);
    assert!(
        vcard1.contains("ORG;X-JMAP-KEY=o1:;Engineering"),
        "must emit leading semicolon for unit slot: {vcard1}"
    );

    let parsed1 = vcard_to_card(&vcard1).expect("first roundtrip must parse cleanly");
    assert_eq!(
        parsed1.organizations.as_ref().unwrap()["o1"].name,
        None,
        "empty organisation name must normalize to None (absent)"
    );

    let vcard2 = card_to_vcard(&parsed1);
    let parsed2 = vcard_to_card(&vcard2).expect("second roundtrip must parse cleanly");

    assert_eq!(vcard1, vcard2, "vCard pass 1 == pass 2");
    assert_eq!(parsed1, parsed2, "ContactCard pass 1 == pass 2");
}

#[test]
fn an_organization_with_an_empty_name_and_no_units_emits_no_org_line() {
    let mut organizations = BTreeMap::new();
    organizations.insert("o1".to_owned(), Organization::new(String::new()));
    let card = {
        let mut card = ContactCard::default();
        card.organizations = Some(organizations);
        card
    };

    let vcard1 = card_to_vcard(&card);
    assert!(
        !vcard1.contains("ORG"),
        "must emit no ORG line when organization has empty name and no units: {vcard1}"
    );

    let parsed1 = vcard_to_card(&vcard1).expect("first roundtrip must parse cleanly");
    assert_eq!(parsed1.organizations, None);
}

// Use this regression seed so `ADR` lines stay at 75 octets.
#[test]
fn an_adr_that_folds_to_exactly_the_limit_keeps_its_empty_slots_within_it() {
    let mut addresses = BTreeMap::new();
    addresses.insert("-AaaAa".to_owned(), {
        let mut address_val = Address::default();
        address_val.components = Some(vec![AddressComponent::new(
            "postOfficeBox",
            "ொ\u{a980}ꧏ a¡ₐA A𐕼Σ𞴁AAವ⺛𫝀\u{fffc}\u{1a60}aA0প",
        )]);
        address_val.contexts = None;
        address_val.full = None;
        address_val.extra = BTreeMap::new();
        address_val
    });
    let card = {
        let mut card = ContactCard::default();
        card.addresses = Some(addresses);
        card
    };

    for line in card_to_vcard(&card).split("\r\n") {
        assert!(
            line.len() <= 75,
            "physical line exceeds 75 octets (len = {}): {line:?}",
            line.len()
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(200))]

    #[test]
    fn prop_card_to_vcard_never_panics(card in arb_contact_card()) {
        let vcard = card_to_vcard(&card);
        prop_assert!(!vcard.is_empty());
        prop_assert!(vcard.starts_with("BEGIN:VCARD\r\n"));
        prop_assert!(vcard.ends_with("END:VCARD\r\n"));
    }

    #[test]
    fn prop_vcard_to_card_never_panics_on_raw_vcard(vcard_text in arb_raw_vcard()) {
        let _ = vcard_to_card(&vcard_text);
    }

    #[test]
    fn prop_vcard_to_card_never_panics_on_arbitrary_string(text in ".*") {
        let _ = vcard_to_card(&text);
    }

    #[test]
    fn prop_card_roundtrip_reaches_fixed_point_stability(card in arb_contact_card()) {
        let vcard1 = card_to_vcard(&card);
        if let Ok(parsed1) = vcard_to_card(&vcard1) {
            let vcard2 = card_to_vcard(&parsed1);
            let parsed2 = vcard_to_card(&vcard2).expect("second roundtrip must parse cleanly");
            let vcard3 = card_to_vcard(&parsed2);

            assert_vcard_fixpoint(&vcard2, &vcard3)?;
            assert_card_fixpoint(&parsed1, &parsed2)?;
        }
    }

    #[test]
    fn prop_vcard_roundtrip_reaches_fixed_point_stability(vcard_text in arb_raw_vcard()) {
        if let Ok(parsed1) = vcard_to_card(&vcard_text) {
            let vcard1 = card_to_vcard(&parsed1);
            let parsed2 = vcard_to_card(&vcard1).expect("re-parsing emitted vCard must succeed");
            let vcard2 = card_to_vcard(&parsed2);
            let parsed3 = vcard_to_card(&vcard2).expect("third roundtrip must parse cleanly");
            let vcard3 = card_to_vcard(&parsed3);

            assert_vcard_fixpoint(&vcard2, &vcard3)?;
            assert_card_fixpoint(&parsed2, &parsed3)?;
        }
    }

    #[test]
    fn prop_emitted_vcard_lines_target_75_octets_and_are_valid_utf8(card in arb_contact_card()) {
        let vcard = card_to_vcard(&card);
        for line in vcard.split("\r\n") {
            // RFC 2426 §2.6 limits each physical line to 75 octets.
            prop_assert!(
                line.len() <= 75,
                "Physical line exceeds maximum line length (len = {}): {:?}",
                line.len(),
                line
            );
            // Keep UTF-8 code point boundaries intact during line folding.
            prop_assert!(
                std::str::from_utf8(line.as_bytes()).is_ok(),
                "Invalid UTF-8 sequence in line slice: {:?}",
                line
            );
        }
    }

    #[test]
    fn prop_value_escaping_never_double_escapes_or_loses_characters(
        prefix in "[a-zA-Z0-9 ]{0,10}",
        escapes in prop::collection::vec(
            prop_oneof![
                Just("\n"),
                Just("\r\n"),
                Just(","),
                Just(";"),
                Just("\\"),
                Just("\\n"),
                Just("\\,"),
                Just("\\;"),
                Just("\\\\"),
            ],
            1..8,
        ),
        suffix in "[a-zA-Z0-9 ]{0,10}",
    ) {
        let text = format!("{prefix}{}{suffix}", escapes.join(""));
        let mut notes = BTreeMap::new();
        notes.insert(
            "n1".to_owned(),
            { let mut v = Note::default(); v.note = text.clone(); v.extra = BTreeMap::new(); v },
        );
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-PROP-ESC".into());
            card.notes = Some(notes);
            card
        };

        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("parse emitted escaped vcard");
        let parsed_note = &parsed1.notes.as_ref().unwrap()["n1"].note;
        prop_assert_eq!(parsed_note, &text);

        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("parse second roundtrip vcard");
        let vcard3 = card_to_vcard(&parsed2);
        prop_assert_eq!(vcard2, vcard3, "Escaped value must reach fixed point");
    }

    #[test]
    fn prop_non_ascii_unicode_card_roundtrips_without_corruption(
        given in prop_oneof![
            Just("René".to_string()),
            Just("Jörg".to_string()),
            Just("María José".to_string()),
            Just("Лев".to_string()),
            Just("Σωκράτης".to_string()),
            Just("שלום".to_string()),
            Just("نجيب".to_string()),
            Just("李".to_string()),
            Just("駿".to_string()),
            Just("김".to_string()),
            Just("रवीन्द्रनाथ".to_string()),
            Just("🧑‍💻".to_string()),
            "\\PC{1,15}",
        ],
        surname in prop_oneof![
            Just("Müller".to_string()),
            Just("Weiß".to_string()),
            Just("Carreño".to_string()),
            Just("Толстой".to_string()),
            Just("محفوظ".to_string()),
            Just("白".to_string()),
            Just("宮崎".to_string()),
            Just("연아".to_string()),
            Just("ठाकुर".to_string()),
            Just("🚀".to_string()),
            "\\PC{1,15}",
        ],
        note_text in prop_oneof![
            Just("Café & Croissants in München.\n∀x ∈ ℝ: x² ≥ 0 🌟".to_string()),
            Just("Привет, мир! 🌍".to_string()),
            Just("こんにちは 世界 🌸".to_string()),
            Just("مرحبا بالعالم".to_string()),
            "\\PC{1,50}",
        ],
    ) {
        let full = format!("{given} {surname}");
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-PROP-UNICODE".into());
            card.name = Some({ let mut name_val = Name::default(); name_val.full = Some(full.clone()); name_val.components = Some(vec![
                    NameComponent::new("given", &given),
                    NameComponent::new("surname", &surname),
                ]); name_val.extra = BTreeMap::new(); name_val });
            card.notes = Some([(
                "n1".to_owned(),
                { let mut v = Note::default(); v.note = note_text.clone(); v.extra = BTreeMap::new(); v },
            )].into());
            card
        };

        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("parse non-ascii unicode card");

        let p_name = parsed1.name.as_ref().expect("name present");
        prop_assert_eq!(p_name.full.as_deref(), Some(full.as_str()));

        let p_note = &parsed1.notes.as_ref().expect("notes present")["n1"].note;
        prop_assert_eq!(p_note, &note_text);

        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("parse second roundtrip");
        let vcard3 = card_to_vcard(&parsed2);
        prop_assert_eq!(vcard2, vcard3, "Unicode card must reach fixed point");
    }

    #[test]
    fn prop_photo_inline_and_uri_roundtrip_stability(
        is_uri in any::<bool>(),
        subtype in prop_oneof![
            Just("jpeg".to_string()),
            Just("png".to_string()),
            Just("gif".to_string()),
            Just("webp".to_string()),
            Just("svg+xml".to_string()),
            Just("bmp".to_string()),
            Just("tiff".to_string()),
            Just("avif".to_string()),
            Just("heic".to_string()),
            Just("x-icon".to_string()),
        ],
        raw_bytes in prop::collection::vec(any::<u8>(), 1..256),
        uri_str in prop_oneof![
            Just("https://example.com/avatar.jpg".to_string()),
            Just("http://cdn.org/pic.png?w=100&h=100".to_string()),
            Just("file:///home/user/.face".to_string()),
            Just("https://photos.example.org/image.webp#top".to_string()),
        ],
    ) {
        let (uri, media_type) = if is_uri {
            (uri_str, None)
        } else {
            let encoded = base64::engine::general_purpose::STANDARD.encode(&raw_bytes);
            (
                format!("data:image/{subtype};base64,{encoded}"),
                Some(format!("image/{subtype}")),
            )
        };

        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-PROP-PHOTO".into());
            card.media = Some([(
                "m1".to_owned(),
                {
                    let mut media = Media::default();
                    media.kind = Some("photo".to_owned());
                    media.uri = Some(uri.clone());
                    media.media_type = media_type.clone();
                    media.extra = BTreeMap::new();
                    media
                },
            )].into());
            card
        };

        let uri_is_supported_remote = uri.starts_with("http://") || uri.starts_with("https://");
        let vcard1 = card_to_vcard(&card);
        if is_uri && !uri_is_supported_remote {
            prop_assert!(!vcard1.contains("PHOTO;"));
            prop_assert!(!vcard1.contains(&uri));

            let parsed1 = vcard_to_card(&vcard1).expect("parse card without emitted photo");
            prop_assert!(parsed1.media.is_none());

            let vcard2 = card_to_vcard(&parsed1);
            let parsed2 = vcard_to_card(&vcard2).expect("parse second roundtrip");
            let vcard3 = card_to_vcard(&parsed2);
            prop_assert_eq!(vcard2, vcard3, "Photo roundtrip must reach fixed point");
            return Ok(());
        }

        prop_assert!(vcard1.contains("PHOTO;"));
        if is_uri {
            prop_assert!(vcard1.contains("VALUE=uri"));
            prop_assert!(!vcard1.contains("ENCODING="));
        } else {
            let expected_type = format!("TYPE={subtype}");
            prop_assert!(vcard1.contains("ENCODING=b"));
            prop_assert!(vcard1.contains(&expected_type));
        }

        let parsed1 = vcard_to_card(&vcard1).expect("parse emitted photo vcard");
        let entry1 = &parsed1.media.as_ref().expect("media present")["m1"];
        prop_assert_eq!(entry1.kind.as_deref(), Some("photo"));

        if is_uri {
            prop_assert_eq!(entry1.uri.as_deref(), Some(uri.as_str()));
            prop_assert_eq!(entry1.media_type.as_ref(), None);
        } else {
            prop_assert_eq!(entry1.media_type.as_deref(), media_type.as_deref());
            let prefix = format!("data:image/{subtype};base64,");
            let payload = entry1
                .uri
                .as_deref()
                .expect("data uri")
                .strip_prefix(&prefix)
                .expect("data prefix");
            let decoded_bytes = base64::engine::general_purpose::STANDARD.decode(payload).expect("decode base64");
            prop_assert_eq!(decoded_bytes, raw_bytes);
        }

        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("parse second roundtrip");
        let vcard3 = card_to_vcard(&parsed2);
        prop_assert_eq!(vcard2, vcard3, "Photo roundtrip must reach fixed point");
    }

    #[test]
    fn prop_fixpoint_telephony_domain(
        phones in prop::collection::btree_map(arb_key(), arb_phone(), 1..6)
    ) {
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-TEL".into());
            card.phones = Some(phones);
            card
        };
        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("telephony vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("telephony vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_email_domain(
        emails in prop::collection::btree_map(arb_key(), arb_email(), 1..6)
    ) {
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-EMAIL".into());
            card.emails = Some(emails);
            card
        };
        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("email vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("email vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_address_and_label_domain(
        addresses in prop::collection::btree_map(arb_key(), arb_address(), 1..4)
    ) {
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-ADR".into());
            card.addresses = Some(addresses);
            card
        };
        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("address vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("address vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_organization_domain(
        organizations in prop::collection::btree_map(arb_key(), arb_organization(), 1..3)
    ) {
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-ORG".into());
            card.organizations = Some(organizations);
            card
        };
        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("org vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("org vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_relation_domain(
        relations in prop::collection::btree_map(arb_key(), arb_relation(), 1..4)
    ) {
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-REL".into());
            card.related_to = Some(relations);
            card
        };
        let vcard1 = card_to_vcard(&card);
        prop_assert!(!vcard1.contains("AGENT:"));
        prop_assert!(!vcard1.contains("AGENT;"));

        let parsed1 = vcard_to_card(&vcard1).expect("relation vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("relation vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_anniversary_domain(
        anniversaries in prop::collection::btree_map(arb_key(), arb_anniversary(), 1..4)
    ) {
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-ANNIV".into());
            card.anniversaries = Some(anniversaries);
            card
        };
        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("anniversary vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("anniversary vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_categories_domain(
        keywords in prop::collection::btree_map(
            arb_keyword_tag(),
            prop_oneof![Just(json!(true)), Just(json!(false)), Just(json!("tag")), Just(json!(1))],
            1..6,
        )
    ) {
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-CAT".into());
            card.keywords = Some(keywords);
            card
        };
        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("categories vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("categories vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_notes_escaping_domain(
        notes in prop::collection::btree_map(arb_key(), arb_note(), 1..3)
    ) {
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-NOTE".into());
            card.notes = Some(notes);
            card
        };
        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("notes vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("notes vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_online_services_domain(
        online_services in prop::collection::btree_map(arb_key(), arb_online_service(), 1..4)
    ) {
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-IM".into());
            card.online_services = Some(online_services);
            card
        };
        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("im vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("im vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_name_and_file_as_domain(
        name in arb_name(),
        card_file_as in prop::option::of(prop_oneof![
            "\\PC{1,20}",
            Just("Enterprise, Inc.".to_string()),
            Just("Smith; Alice".to_string()),
        ]),
    ) {
        let mut extra = BTreeMap::new();
        if let Some(cf) = card_file_as {
            extra.insert("fileAs".to_string(), json!(cf));
        }
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-NAME".into());
            card.name = Some(name);
            card.extra = extra;
            card
        };
        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("name vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("name vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_apple_property_groups_domain(
        groups in prop::collection::vec(arb_apple_property_group_block(), 1..5),
    ) {
        let mut raw_vcard = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Apple Group Fuzz User\r\n".to_string();
        for group in groups {
            raw_vcard.push_str(&group);
            raw_vcard.push_str("\r\n");
        }
        raw_vcard.push_str("END:VCARD\r\n");

        if let Ok(parsed1) = vcard_to_card(&raw_vcard) {
            let vcard1 = card_to_vcard(&parsed1);
            let parsed2 = vcard_to_card(&vcard1).expect("apple group vcard1 parse");
            let vcard2 = card_to_vcard(&parsed2);
            let parsed3 = vcard_to_card(&vcard2).expect("apple group vcard2 parse");
            let vcard3 = card_to_vcard(&parsed3);

            assert_vcard_fixpoint(&vcard2, &vcard3)?;
            assert_card_fixpoint(&parsed2, &parsed3)?;
        }
    }

    #[test]
    fn prop_fixpoint_links_domain(
        links in prop::collection::btree_map(arb_key(), arb_link(), 1..4),
    ) {
        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-LINKS".into());
            card.links = Some(links);
            card
        };
        let vcard1 = card_to_vcard(&card);
        let parsed1 = vcard_to_card(&vcard1).expect("links vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("links vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_crypto_keys_and_logo_preservation_domain(
        crypto_keys in prop::collection::btree_map(
            arb_key(),
            prop_oneof![
                Just(json!({"kind": "pgp", "uri": "https://example.com/key.asc"})),
                Just(json!({"kind": "x509", "key": "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A..."})),
            ],
            1..3,
        ),
        media in prop::collection::btree_map(arb_key(), arb_media(), 1..3),
    ) {
        let mut extra = BTreeMap::new();
        extra.insert("cryptoKeys".to_string(), json!(crypto_keys));

        let card = {
            let mut card = ContactCard::default();
            card.id = Some("C-KEY-LOGO".into());
            card.media = Some(media);
            card.extra = extra;
            card
        };

        let vcard1 = card_to_vcard(&card);
        prop_assert!(!vcard1.contains("KEY:"));
        prop_assert!(!vcard1.contains("KEY;"));
        prop_assert!(!vcard1.contains("LOGO:"));
        prop_assert!(!vcard1.contains("LOGO;"));
        prop_assert!(!vcard1.contains("SOUND:"));
        prop_assert!(!vcard1.contains("SOUND;"));

        let parsed1 = vcard_to_card(&vcard1).expect("preservation vcard1 parse");
        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("preservation vcard2 parse");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_vcard_40_import_domain(
        fn_name in "[A-Z][a-z]{1,10} [A-Z][a-z]{1,10}",
        impp_service in prop_oneof![
            Just("xmpp:user@example.com"),
            Just("skype:skype_user"),
            Just("matrix:user:matrix.org"),
            Just("aim:aim_user"),
            Just("icq:1234567"),
            Just("msn:user@hotmail.com"),
            Just("yahoo:yahoo_user"),
            Just("groupwise:user_gw"),
            Just("gg:987654"),
            Just("gtalk:user@gmail.com"),
            Just("sip:user@example.com"),
        ],
        rel_line in prop_oneof![
            Just("RELATED;TYPE=spouse:Alice Spouse"),
            Just("RELATED;TYPE=partner:Bob Partner"),
            Just("RELATED;TYPE=manager:Carol Manager"),
            Just("RELATED;TYPE=assistant:Dave Assistant"),
            Just("RELATED;TYPE=\"manager,assistant\":Eve Dual"),
            Just("RELATED;TYPE=colleague:Frank Colleague"),
            Just("RELATED:Grace General"),
        ],
        bday_line in prop_oneof![
            Just("BDAY:19900101"),
            Just("BDAY:1985-04-12"),
            Just("BDAY;VALUE=date:1985-04-12"),
            Just("BDAY;VALUE=date-and-or-time:1985-04-12"),
            Just("BDAY:1985-04-12T10:30:00Z"),
            Just("BDAY:1985-04-12T10:30:00+02:00"),
        ],
        anniv_line in prop_oneof![
            Just("ANNIVERSARY:20100520"),
            Just("ANNIVERSARY:2015-09-20"),
            Just("ANNIVERSARY;VALUE=date:2015-09-20"),
            Just("ANNIVERSARY:2015-09-20T14:00:00Z"),
        ],
        photo_line in prop_oneof![
            Just("PHOTO:data:image/jpeg;base64,/9j/4AAQSkZJRg=="),
            Just("PHOTO:https://example.com/avatar.jpg"),
            Just("PHOTO;MEDIATYPE=image/png:https://example.com/avatar.png"),
            Just(""),
        ],
        adr_line in prop_oneof![
            Just("ADR;TYPE=\"work,pref\";LABEL=\"100 Work St\\nTech City, CA 94000\":;;100 Work St;Tech City;CA;94000;USA"),
            Just("ADR;TYPE=home:;;200 Home Ave;Home Town;CA;94001;USA"),
            Just(""),
        ],
        email_line in prop_oneof![
            Just("EMAIL;TYPE=\"work,pref\";PREF=1:user@example.com"),
            Just("EMAIL;TYPE=home:user@home.org"),
            Just("EMAIL;PREF=2:secondary@example.com"),
        ],
        metadata in prop_oneof![
            Just("GENDER:M\r\nCLIENTPIDMAP:1;urn:uuid:53e374d9-337e-4727-8803-a1e9c14e0556\r\nMEMBER:urn:uuid:4fbe8750-df3e-4725-b220-e0c62ba1e9f8\r\n"),
            Just("GENDER:F\r\n"),
            Just(""),
        ],
        has_pref in prop::bool::ANY,
    ) {
        let pref_str = if has_pref { ";PREF=1" } else { "" };
        let mut raw_v4 = format!(
            "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:{fn_name}\r\nIMPP:{impp_service}\r\n{rel_line}\r\n{bday_line}\r\n{anniv_line}\r\nTEL;TYPE=\"work,voice\"{pref_str}:+1-555-0100\r\n{email_line}\r\n"
        );
        if !photo_line.is_empty() {
            raw_v4.push_str(photo_line);
            raw_v4.push_str("\r\n");
        }
        if !adr_line.is_empty() {
            raw_v4.push_str(adr_line);
            raw_v4.push_str("\r\n");
        }
        if !metadata.is_empty() {
            raw_v4.push_str(metadata);
        }
        raw_v4.push_str("END:VCARD\r\n");

        if let Ok(parsed1) = vcard_to_card(&raw_v4) {
            let vcard2 = card_to_vcard(&parsed1);
            let parsed2 = vcard_to_card(&vcard2).expect("v4 roundtrip vcard2 parse");
            let vcard3 = card_to_vcard(&parsed2);
            let parsed3 = vcard_to_card(&vcard3).expect("v4 roundtrip vcard3 parse");

            assert_vcard_fixpoint(&vcard2, &vcard3)?;
            assert_card_fixpoint(&parsed2, &parsed3)?;
        }
    }

    #[test]
    fn prop_fixpoint_agent_and_sound_preservation_domain(
        fn_name in "[A-Z][a-z]{1,10} [A-Z][a-z]{1,10}",
        agent_val in prop_oneof![
            Just("https://example.com/agent.vcf"),
            Just("CID:agent@example.com"),
            Just("BEGIN:VCARD\\nVERSION:3.0\\nFN:Nested Agent\\nTEL:555-0100\\nEND:VCARD\\n"),
            Just("John Plain Text Agent"),
        ],
        sound_val in prop_oneof![
            Just("SOUND;TYPE=BASIC;ENCODING=b:AQIDBA=="),
            Just("SOUND;TYPE=WAV;ENCODING=b:UklGRg=="),
            Just("SOUND;VALUE=uri:https://example.com/audio.wav"),
            Just("SOUND:data:audio/ogg;base64,T2dnUwACAAAAAAAAAABAAAABAAAAAKs1N1E="),
            Just("SOUND;MEDIATYPE=audio/ogg:https://example.com/sound.ogg"),
        ],
    ) {
        let raw_vcard = format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:{fn_name}\r\nEMAIL;TYPE=WORK;X-JMAP-KEY=e1:user@example.com\r\nTEL;TYPE=WORK,VOICE;X-JMAP-KEY=p1:+1-555-0100\r\nAGENT:{agent_val}\r\n{sound_val}\r\nNOTE;X-JMAP-KEY=n1:Domain test note.\r\nEND:VCARD\r\n"
        );

        if let Ok(parsed1) = vcard_to_card(&raw_vcard) {
            let vcard1 = card_to_vcard(&parsed1);
            prop_assert!(!vcard1.contains("AGENT:"));
            prop_assert!(!vcard1.contains("AGENT;"));
            prop_assert!(!vcard1.contains("SOUND:"));
            prop_assert!(!vcard1.contains("SOUND;"));

            let parsed2 = vcard_to_card(&vcard1).expect("re-parsing vcard1 must succeed");
            let vcard2 = card_to_vcard(&parsed2);
            let parsed3 = vcard_to_card(&vcard2).expect("re-parsing vcard2 must succeed");
            let vcard3 = card_to_vcard(&parsed3);

            assert_vcard_fixpoint(&vcard2, &vcard3)?;
            assert_card_fixpoint(&parsed2, &parsed3)?;
        }
    }

    #[test]
    fn prop_fixpoint_contact_group_domain(
        list_name in prop_oneof![
            "[A-Z][a-zA-Z0-9 _-]{1,20}",
            Just("Core Maintainers".to_string()),
            Just("Release, Team; 2026".to_string()),
        ],
        show_addresses in prop::option::of(any::<bool>()),
        members in prop::collection::btree_map(
            prop_oneof![
                "[a-zA-Z0-9_:-]{1,24}",
                Just("urn:uuid:11111111-2222-4333-8444-555555555555".to_string()),
                Just("pas-id-6890AB12".to_string()),
                Just(" leading".to_string()),
                Just("trailing ".to_string()),
                Just("".to_string()),
            ],
            any::<bool>(),
            0..6,
        ),
        member_details in prop::collection::btree_map(
            "[a-zA-Z0-9_:-]{1,24}",
            (
                prop::option::of(prop_oneof![
                    "[A-Za-z0-9 .,_-]{1,20}",
                    Just("Alice Smith".to_string()),
                    Just("Dr. <Strange>, Jr.".to_string()),
                    Just("".to_string()),
                ]),
                prop::option::of(prop_oneof![
                    "[a-z0-9._+-]{1,12}@[a-z0-9.-]{1,12}\\.example",
                    Just("alice@example.com".to_string()),
                    Just("".to_string()),
                ]),
            ),
            0..4,
        ),
        bare_members in prop::collection::vec(
            (
                prop::option::of(prop_oneof![
                    "[A-Za-z0-9 .,_-]{1,20}",
                    Just("External Guest".to_string()),
                    Just("Doe, Jane".to_string()),
                    Just("".to_string()),
                ]),
                prop_oneof![
                    "[a-z0-9._+-]{1,12}@[a-z0-9.-]{1,12}\\.example",
                    Just("guest@example.com".to_string()),
                    Just(" leading@example.com".to_string()),
                    Just("".to_string()),
                ],
            ),
            0..4,
        ),
    ) {
        let mut extra = BTreeMap::new();
        if let Some(show) = show_addresses {
            extra.insert(VENDOR_LIST_SHOW_ADDRESSES.to_string(), json!(show));
        }
        let mut details_obj = serde_json::Map::new();
        for (uid, (name_opt, email_opt)) in member_details {
            let mut entry = serde_json::Map::new();
            if let Some(n) = name_opt {
                entry.insert("name".to_string(), json!(n));
            }
            if let Some(e) = email_opt {
                entry.insert("email".to_string(), json!(e));
            }
            if !entry.is_empty() {
                details_obj.insert(uid, serde_json::Value::Object(entry));
            }
        }
        if !details_obj.is_empty() {
            extra.insert(
                VENDOR_MEMBER_DETAILS.to_string(),
                serde_json::Value::Object(details_obj),
            );
        }
        let mut bare_arr = Vec::new();
        for (name_opt, email) in bare_members {
            let mut entry = serde_json::Map::new();
            if let Some(n) = name_opt {
                entry.insert("name".to_string(), json!(n));
            }
            entry.insert("email".to_string(), json!(email));
            bare_arr.push(serde_json::Value::Object(entry));
        }
        if !bare_arr.is_empty() {
            extra.insert(
                VENDOR_BARE_MEMBERS.to_string(),
                serde_json::Value::Array(bare_arr),
            );
        }

        let mut card = ContactCard::default();
        card.id = Some("C-GROUP".into());
        card.uid = Some("urn:uuid:aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_owned());
        card.kind = Some(GROUP_KIND.to_owned());
        card.name = Some({
            let mut n = Name::default();
            n.full = Some(list_name);
            n
        });
        card.members = (!members.is_empty()).then_some(members);
        card.extra = extra;

        let vcard1 = card_to_vcard(&card);
        prop_assert!(vcard1.contains("X-EVOLUTION-LIST:TRUE\r\n"));

        let parsed1 = vcard_to_card(&vcard1).expect("parse group vcard1");
        prop_assert_eq!(parsed1.kind.as_deref(), Some(GROUP_KIND));

        let vcard2 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard2).expect("parse group vcard2");
        let vcard3 = card_to_vcard(&parsed2);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed1, &parsed2)?;
    }

    #[test]
    fn prop_fixpoint_evolution_contact_list_vcard_domain(
        list_name in "[A-Z][a-zA-Z0-9 _-]{1,20}",
        show_line in prop_oneof![
            Just("X-EVOLUTION-LIST-SHOW-ADDRESSES:TRUE\r\n"),
            Just("X-EVOLUTION-LIST-SHOW-ADDRESSES:FALSE\r\n"),
            Just("x-evolution-list-show-addresses:true\r\n"),
            Just(""),
        ],
        email_lines in prop::collection::vec(
            prop_oneof![
                Just("EMAIL;X-EVOLUTION-DEST-CONTACT-UID=pas-id-1;X-EVOLUTION-DEST-NAME=\"Alice Smith\";X-EVOLUTION-DEST-EMAIL=alice@example.com:Alice Smith <alice@example.com>".to_string()),
                Just("EMAIL;X-EVOLUTION-DEST-CONTACT-UID=\"urn:uuid:11111111-2222-4333-8444-555555555555\";X-EVOLUTION-DEST-EMAIL=bob@example.com:bob@example.com".to_string()),
                Just("EMAIL;X-EVOLUTION-DEST-CONTACT-UID=pas-id-2:Carol Danvers <carol@example.com>".to_string()),
                Just("EMAIL;X-EVOLUTION-DEST-CONTACT-UID=pas-id-3:pas-id-3".to_string()),
                Just("EMAIL;X-EVOLUTION-DEST-CONTACT-UID=pas-id-4:".to_string()),
                Just("EMAIL;X-EVOLUTION-CONTACT-LIST-UID=legacy-uid-1:Dave <dave@example.com>".to_string()),
                Just("EMAIL;X-EVOLUTION-DEST-NAME=\"External Guest\";X-EVOLUTION-DEST-EMAIL=guest@example.com:External Guest <guest@example.com>".to_string()),
                Just("EMAIL;X-EVOLUTION-DEST-EMAIL=bare@example.com:bare@example.com".to_string()),
                Just("EMAIL:Plain Person <plain@example.com>".to_string()),
                Just("EMAIL:solo@example.com".to_string()),
            ],
            0..6,
        ),
    ) {
        let mut raw_vcard = format!(
            "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:list-fuzz-1\r\nFN:{list_name}\r\nX-EVOLUTION-LIST:TRUE\r\n{show_line}"
        );
        for line in email_lines {
            raw_vcard.push_str(&line);
            raw_vcard.push_str("\r\n");
        }
        raw_vcard.push_str("END:VCARD\r\n");

        let parsed1 = vcard_to_card(&raw_vcard).expect("parse contact list raw_vcard");
        prop_assert_eq!(parsed1.kind.as_deref(), Some(GROUP_KIND));

        let vcard1 = card_to_vcard(&parsed1);
        let parsed2 = vcard_to_card(&vcard1).expect("reparse contact list vcard1");
        let vcard2 = card_to_vcard(&parsed2);
        let parsed3 = vcard_to_card(&vcard2).expect("reparse contact list vcard2");
        let vcard3 = card_to_vcard(&parsed3);

        assert_vcard_fixpoint(&vcard2, &vcard3)?;
        assert_card_fixpoint(&parsed2, &parsed3)?;
    }
}
