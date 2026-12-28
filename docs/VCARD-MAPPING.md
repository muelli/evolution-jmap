<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# vCard to JSContact mapping

This document describes how `jmap-vcard` maps the vCard that Evolution Data
Server (EDS) gives to the address book backend to a JMAP `ContactCard`, and
back.

- vCard: 3.0 (RFC 2426) on output. 2.1, 3.0 and 4.0 (RFC 6350, RFC 6474,
  RFC 6473) on input. `calcard` parses and writes it.
- JSContact: RFC 9553 and RFC 9555. JMAP for Contacts: RFC 9610.
- EDS: the `EContactField` enum of `libebook-contacts` 3.52 (`E_CONTACT_*`), as
  `eds-sys` binds it.

This table shows where the code lives:

| Crate / file | Role |
| :--- | :--- |
| `jmap-vcard/src/contact.rs` | `card_to_vcard`, `vcard_to_card`, the `states_*` and `maps_*` predicates |
| `jmap-book-sync` | Save path: turns an edited vCard into a `ContactCard/set` PatchObject |
| `jmap-proto/src/contacts.rs` | The `ContactCard` type |

---

## 1. Design

1. **Edits are patches, not replacements.** `jmap-vcard` maps only what the
   contact editor of Evolution shows. It does not write other JSContact data to
   the vCard. Examples of such data are `preferredLanguages`, `localizations`,
   `pronouns` and unmapped relations. `jmap-book-sync` saves with
   a PatchObject that names only mapped paths that the user edited. The other
   data therefore stays on the server. The contact editor writes back each
   field that it shows, and libebook trims the text and changes CR LF to LF. A
   text that comes back in that form is no edit (`through_libebook`). This
   applies only to simple text fields. EDS keeps the text of an address as it
   is, so a removed space in an address is an edit.
2. **Predicates guard properties that the mapping shows only in part.** A
   missing field in an edited vCard means "deleted" only if the mapping could
   show the field. The predicates say whether the mapping showed a value. The
   predicates are `states_context`, `states_phone_feature`,
   `states_address_component`, `states_spouse`, `states_keyword` and the other
   `states_*` functions.
3. **Map keys travel with the line.** Entries with several values carry
   `X-JMAP-KEY=<key>`. `entry_key` reads it back. An entry without a key gets a
   new deterministic key (`e1`, `p1`, `a1`, ...).
4. **Fixed point.** `card_to_vcard(vcard_to_card(card_to_vcard(c)))` equals
   `card_to_vcard(c)` (section 7).

---

## 2. Property table

| vCard Property | vCard Parameters | JSContact Field (RFC 9553/9555) | EDS Field (`EContactField`) | Primary Helpers & Predicates | Lossy / Product Decision Notes |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`UID`** | | `card.id` (or `card.uid`) | `E_CONTACT_UID` | `card_to_vcard`, `vcard_to_card` | `UID` carries the JMAP ID of the server for the EDS cache index. `X-JMAP-UID` carries the JSContact `uid` if it differs from `UID`. Without `X-JMAP-UID`, `UID` also gives `card.uid`. |
| **`X-JMAP-UID`** | | `card.uid` | | `card_to_vcard`, `vcard_to_card` | Keeps the client-side JSContact UUID across vCard round trips. |
| **`FN`** | `ALTID`, `LANGUAGE` | `card.name.full` | `E_CONTACT_FULL_NAME` | `derive_full`, `read_name` | The mapping selects the first `FN` in document order. If `FN` is absent, the mapping synthesizes it from `name.components`. |
| **`N`** | `ALTID`, `LANGUAGE` | `card.name.components` (`surname`, `given`, `given2`, `title`, `credential`) | `E_CONTACT_FAMILY_NAME`, `E_CONTACT_GIVEN_NAME`, `E_CONTACT_ADDITIONAL_NAME`, `E_CONTACT_NAME_PREFIX`, `E_CONTACT_NAME_SUFFIX` | `name_fields`, `read_name`, `states_name_component`, `restore_name_components` | Structured name with 5 components. Double-barrelled given names share index 1. `restore_name_components` reconstructs them. The mapping drops the name `phonetic`. |
| **`NICKNAME`** | `X-JMAP-KEY`, `ALTID` (input also accepts `TYPE` and `PREF`) | `card.nicknames` (`Nickname.name`, `contexts`, `pref`) | `E_CONTACT_NICKNAME` | `states_nickname`, `entry_text_list`, `read_flags` | The mapping emits one line for each keyed entry (not comma-separated) to keep `X-JMAP-KEY`. Input reads `TYPE` into `contexts` and `PREF` into `pref`. Output writes neither parameter, because the EDS profile has none. The mapping keeps commas in nicknames literally. |
| **`EMAIL`** | `TYPE` (`WORK`, `HOME`, `PREF`), `X-JMAP-KEY` | `card.emails` (`ContactEmail.address`, `contexts`, `pref`) | `E_CONTACT_EMAIL_1` .. `_4` | `states_email`, `type_names`, `read_flags` | EDS files emails by position (`EMAIL_1` is primary). On output, the mapping sorts by `(pref, key)`. The lowest `pref` therefore lands in `EMAIL_1`. Several contexts are allowed. |
| **`TEL`** | `TYPE` (`WORK`, `HOME`, `CELL`, `MOBILE`, `PAGER`, `FAX`, `X-EVOLUTION-TTYTDD`, `TTYTDD`, `TEXTPHONE`, `CAR`, `ISDN`, `X-EVOLUTION-CALLBACK`, `CALLBACK`, `X-EVOLUTION-COMPANY`, `COMPANY`, `X-EVOLUTION-RADIO`, `RADIO`, `X-EVOLUTION-TELEX`, `TELEX`, `X-EVOLUTION-ASSISTANT`, `ASSISTANT`, `VOICE`, `VIDEO`, `TEXT`, `MAIN-NUMBER`, `PRIMARY`, `PREF`), `X-JMAP-KEY` | `card.phones` (`ContactPhone.number`, `contexts`, `features`, `pref`) | `E_CONTACT_PHONE_PRIMARY`, `_BUSINESS`, `_BUSINESS_2`, `_BUSINESS_FAX`, `_HOME`, `_HOME_2`, `_HOME_FAX`, `_MOBILE`, `_PAGER`, `_OTHER`, `_OTHER_FAX`, `_CAR`, `_ISDN`, `_CALLBACK`, `_COMPANY`, `_RADIO`, `_TELEX`, `_TTYTDD`, `_ASSISTANT` | `states_phone`, `context_slot`, `states_context`, `feature_slot`, `states_phone_feature` | Full matrix of 19 EDS fields plus all eight RFC 9553 §2.3.3 phone features. Input accepts `MOBILE` for `CELL`, `TTYTDD`/`TEXTPHONE` for `textphone`, `PRIMARY` for `main-number`, and short or `X-EVOLUTION-*` forms for the seven Evolution vendor slots (`muelli.github.io:*`). Output narrows the context to at most 1 (multiple mapped contexts collapse to `HOME`) and the feature to at most 1 (specialized EDS slots > `VOICE` > `VIDEO` > `TEXT` > `MAIN-NUMBER`). `states_context` and `states_phone_feature` preserve unstated flags on save. |
| **`ADR`** | `TYPE` (`WORK`, `HOME`, `PREF`), `LABEL`, `CC`, `GEO`, `TZ`, `X-JMAP-KEY` | `card.addresses` (`Address.components`, `contexts`, `country_code`, `coordinates`, `time_zone`, `extra["pref"]`) | `E_CONTACT_ADDRESS_WORK`, `_HOME`, `_OTHER` (+ 7 subfields per slot) | `address_fields`, `read_address`, `read_country_code`, `read_coordinates`, `read_time_zone`, `states_address`, `states_address_component`, `restore_address_components` | 7 components: PO Box, Ext, Street, Locality, Region, Postcode, Country. The house `number` joins the street `name`. `restore_address_components` reconstructs split components. Input also reads vCard 4.0 `CC` (2-letter ISO 3166-1 alpha-2, uppercased), `GEO` (RFC 5870 `geo:` URI), and `TZ` (IANA time zone name) parameters while vCard 3.0 export omits them for EDS and `PatchObject` preserves them on save. The mapping drops unmapped kinds (`floor`, `room`). |
| **`LABEL`** | `TYPE` (`WORK`, `HOME`, `PREF`), `X-JMAP-KEY` | `card.addresses` (`Address.full`) | `E_CONTACT_ADDRESS_LABEL_WORK`, `_HOME`, `_OTHER` | `address_label`, `label_entry`, `read_address` | A separate line, after `ADR` or on its own. On input, the mapping matches by `X-JMAP-KEY` or by context and text. This prevents duplicate addresses. |
| **`ORG`** | `X-JMAP-KEY` | `card.organizations` (`Organization.name`, `units`) | `E_CONTACT_ORG` (name), `E_CONTACT_ORG_UNIT` (dept), `E_CONTACT_OFFICE` (office) | `organization_components`, `read_organization`, `states_organization`, `states_org_unit` | Semicolon-delimited list. Index 0 = Name. Index 1 = Department. Index 2 = Office. Index 3 and higher = trailing units. An organization without a name keeps the leading semicolon (`ORG:;Unit`). `sortAs` and `contexts` are unmapped on vCard 3.0. |
| **`TITLE`** | `X-JMAP-KEY` | `card.titles` (`Title.name`, `kind: "title"`) | `E_CONTACT_TITLE` | `read_title`, `states_title`, `title_kind` | `kind: "title"` (or `None`) maps to `TITLE`. The mapping drops vendor kinds. |
| **`ROLE`** | `X-JMAP-KEY` | `card.titles` (`Title.name`, `kind: "role"`) | `E_CONTACT_ROLE` | `read_title`, `states_title`, `title_kind` | `kind: "role"` maps to `ROLE`. |
| **`NOTE`** | `X-JMAP-KEY` | `card.notes` (`Note.note`) | `E_CONTACT_NOTE` | `states_note` | Free text. The first line lands in EDS `E_CONTACT_NOTE`. RFC 9553 `created` and `author` are first-class fields on `Note` (`jmap-proto`). Sync does not touch them. |
| **`URL`** | `TYPE` (`WORK`, `HOME`, `PREF`), `PREF`, `X-JMAP-KEY` | `card.links` (`Link.uri`, `kind: None`, `contexts`, `pref`) | `E_CONTACT_HOMEPAGE_URL` | `states_link`, `maps_link_kind`, `read_pref` | Plain websites (`kind: None`) map to `URL`. `TYPE=WORK` and `TYPE=HOME` map to `contexts`. Input reads `PREF` (`1..=100` or `TYPE=PREF`) into `Link.pref`, and output sorts by `(pref, key)` so the preferred URL lands first for EDS. `mediaType`, `label` and `PREF` are not written. |
| **`X-EVOLUTION-BLOG-URL`** | `X-JMAP-KEY` | `card.links` (`Link.uri`, `kind: "blog"`) | `E_CONTACT_BLOG_URL` | `states_link`, `maps_link_kind` | EDS blog URL field. Maps to `links` with `kind: "blog"`. |
| **`X-EVOLUTION-VIDEO-URL`** | `X-JMAP-KEY` | `card.links` (`Link.uri`, `kind: "video"`) | `E_CONTACT_VIDEO_URL` | `states_link`, `maps_link_kind` | EDS video stream URL field. Maps to `links` with `kind: "video"`. |
| **`CALURI`** | `X-JMAP-KEY` | `card.calendars` (`Calendar.uri`, `kind: "calendar"`, `contexts`, `label`) | `E_CONTACT_CALENDAR_URI` | `states_calendar`, `calendar_property`, `calendar_kind` | vCard 4.0 property. The mapping emits it on vCard 3.0 for compatibility with EDS 3.52. `ICSCALENDAR` is excluded. A grouped `X-ABLabel` companion maps `Work`/`Home` to `contexts` and any other text to `label`. |
| **`FBURL`** | `X-JMAP-KEY` | `card.calendars` (`Calendar.uri`, `kind: "freeBusy"`, `contexts`, `label`) | `E_CONTACT_FREEBUSY_URL` | `states_calendar`, `calendar_property`, `calendar_kind` | vCard 4.0 property. The mapping emits it on vCard 3.0 for compatibility with EDS 3.52. A grouped `X-ABLabel` companion maps `Work`/`Home` to `contexts` and any other text to `label`. |
| **`CALADRURI`** | `PREF`, `X-JMAP-KEY` | `card.scheduling_addresses` (`SchedulingAddress.uri`, `contexts`, `pref`, `label`) | | `states_scheduling_address`, `read_pref` | vCard 4.0 scheduling address property (RFC 6350 §6.9.2). Input reads `PREF` (`1..=100` or `TYPE=PREF`) into `pref`, skips empty, whitespace-edged, or carriage-return URIs via `states_scheduling_address`, and maps a grouped `X-ABLabel` companion (`Work`/`Home` to `contexts`, other text to `label`). Input also reads `X-EVOLUTION-CALADRURI`. Output sorts by `(pref, key)` and writes `X-EVOLUTION-CALADRURI` with `X-JMAP-KEY`, `VALUE=URI` and no `PREF` parameter. The vCard 3.0 writer of EDS 3.60 drops a plain `CALADRURI` line. |
| **`ANNIVERSARY`** | `X-JMAP-KEY` (input also accepts `VALUE=date`) | `card.anniversaries` (`kind: "wedding"`, `date`) | `E_CONTACT_ANNIVERSARY` | `read_anniversary`, `read_entry_partial_date`, `PartialDate`, `Day` | Standard anniversary property of vCard 4.0 (RFC 6350 §6.2.6). Maps to `kind: "wedding"`. Input parses full and partial dates (`--MM-DD`, `--MMDD`, `YYYY-MM`, `YYYY`, `--MM`, `---DD`, `X-APPLE-OMIT-YEAR`) and rejects `VALUE=text`. Output emits both `X-EVOLUTION-ANNIVERSARY` (EDS 3.52) and `ANNIVERSARY` (EDS 3.60 and later) for complete dates with year 1000 or later, without `VALUE=date`. |
| **`DEATHDATE`** | `X-JMAP-KEY`, `VALUE=date` | `card.anniversaries` (`kind: "death"`, `date`) | (EDS 3.60+ only) | `read_anniversary`, `read_entry_partial_date`, `PartialDate` | Standard death date property (RFC 6474 §2.3, RFC 9555 §2.5.1). Input imports full and partial dates as `kind: "death"` and rejects `VALUE=text`. Output omits `death` for EDS 3.56 compatibility while `PatchObject` preserves server entries. |
| **`RELATED`** | `TYPE` (`spouse`, `partner`, `manager`, `assistant`, custom, comma-separated or repeated), `VALUE` (`uri`, `text`) | `card.related_to` (Key = URI or Person Name, `relation: { "<type>": true }`) | `E_CONTACT_SPOUSE`, `_MANAGER`, `_ASSISTANT` | `read_related_key`, `read_related_types`, `names_a_related_uri`, `names_a_person`, `vcard_to_card` | Standard relationship property of vCard 4.0 (RFC 6350 §6.6.6). Input imports both RFC 3986 URI keys (`urn:uuid:...`, `mailto:...`, `https:...`, `cid:...`) and plain person names, reads comma-separated and repeated `TYPE` values (mapping `partner` to `spouse`, ignoring `PREF` tokens, defaulting untyped entries to `contact`), and rejects explicit `VALUE=uri` with non-URI values or unsupported `VALUE` types. EDS 3.60 renames the line to `X-EVOLUTION-RELATED` in the vCard 3.0 text of a backend; that name maps the same. Output omits URI keys and normalizes plain-name spouse, manager, and assistant entries to `X-EVOLUTION-*` properties while `PatchObject` preserves URI-keyed server entries. |
| **`IMPP`** | `TYPE` (`WORK`, `HOME`), `PREF`, `SERVICE-TYPE`, `X-SERVICE-TYPE`, `USERNAME`, `X-JMAP-KEY` | `card.online_services` (`service`, `user`, `uri`, `contexts`, `pref`, `label`) | `E_CONTACT_IM_<SERVICE>_HOME_1..3`, `_WORK_1..3` | `read_impp`, `SERVICE_SCHEMES`, `plain_handle`, `states_online_service` | Standard instant messaging property of vCard 4.0 (RFC 4770 / RFC 6350 §6.4.3). Input reads `SERVICE-TYPE` (or Apple `X-SERVICE-TYPE`) into `service`, `USERNAME` into `user`, `TYPE` into `contexts`, and numeric `PREF=1..100` into `pref`. Bare handles on EDS-slotted schemes without `USERNAME` store `user`; unknown services, explicit `USERNAME`, and action or query URIs preserve `uri` while `states_online_service` keeps unslotted entries off EDS vCard 3.0 output. A grouped `X-ABLabel` companion (on `IMPP` or an EDS-slotted `X-` IM line) maps `Work`/`Home` to `contexts` and any other text to `label`. |
| **`PHOTO`** | `TYPE`, `MEDIATYPE`, `ENCODING=b`, `VALUE=uri`, `X-JMAP-KEY` | `card.media` (`Media.uri`, `media_type`, `kind: "photo"`) | `E_CONTACT_PHOTO` | `photo`, `read_photo`, `states_media`, `same_photo`, `image_subtype` | The mapping maps only `kind: "photo"`. Input accepts RFC 2397 `data:` URIs (directly, without double base64 encoding), direct HTTP/HTTPS URIs without `VALUE=uri`, and `MEDIATYPE` parameters (RFC 6350 §5.7). Output uses the canonical vCard 3.0 base64 with `ENCODING=b`. EDS drops `X-JMAP-KEY` when the user edits the photo. `same_photo` pairs the photos again. |
| **`CATEGORIES`** | | `card.keywords` (`Set<String>`) | `E_CONTACT_CATEGORY_LIST` | `drawn_tags`, `read_keywords`, `states_keyword` | The mapping emits one sorted line. The values are comma-separated on the wire. Trimming protection: the mapping omits tags with leading or trailing whitespace or carriage returns. This prevents corruption in EDS. |
| **`BDAY`** | `X-JMAP-KEY`, `X-APPLE-OMIT-YEAR` | `card.anniversaries` (`kind: "birth"`, `date`) | `E_CONTACT_BIRTH_DATE` | `read_anniversary`, `read_entry_partial_date`, `states_anniversary`, `anniversary_date`, `states_a_point_in_time`, `PartialDate`, `Day` | Input parses complete days and RFC 6350/9555 partial dates (`--MM-DD`, `--MMDD`, `YYYY-MM`, `YYYY`, `--MM`, `---DD`, `X-APPLE-OMIT-YEAR`) into `PartialDate` and rejects `VALUE=text`. Output formats complete days (`YYYY-MM-DD`) and omits partial dates and years below 1000 so EDS 3.56 cannot clamp them (`1000..=9999`). Output converts a `Timestamp` to its UTC day. |
| **`X-EVOLUTION-ANNIVERSARY`** | `X-JMAP-KEY` | `card.anniversaries` (`kind: "wedding"`, `date`) | `E_CONTACT_ANNIVERSARY` | `read_anniversary`, `read_entry_partial_date`, `states_anniversary`, `anniversary_date` | Wedding anniversary field of EDS 3.52. Input parses full and partial dates; output writes complete dates with year 1000 or later on both `X-EVOLUTION-ANNIVERSARY` and `ANNIVERSARY` for compatibility with both EDS versions. |
| **`X-EVOLUTION-SPOUSE`** | | `card.related_to` (Key = Person Name, `relation: { "spouse": true }`) | `E_CONTACT_SPOUSE` | `states_spouse`, `states_nothing_but_the_marriage`, `names_a_person` | The key in the JSContact `related_to` is the name of the spouse (RFC 9555 §2.9.5). No `X-JMAP-KEY` is necessary. The mapping drops keys that are not a person (for example URIs). |
| **`X-EVOLUTION-MANAGER`** | | `card.related_to` (Key = Person Name, `relation: { "manager": true }`) | `E_CONTACT_MANAGER` | `states_manager`, `names_a_person` | The key in the JSContact `related_to` is the name of the manager (RFC 9553 §2.1.8). No `X-JMAP-KEY` is necessary. The mapping drops keys that are not a person (for example URIs). |
| **`X-EVOLUTION-ASSISTANT`** | | `card.related_to` (Key = Person Name, `relation: { "assistant": true }`) | `E_CONTACT_ASSISTANT` | `states_assistant`, `names_a_person` | The key in the JSContact `related_to` is the name of the assistant (RFC 9553 §2.1.8). No `X-JMAP-KEY` is necessary. The mapping drops keys that are not a person (for example URIs). |
| **`X-AIM`** | `TYPE` (`WORK`, `HOME`), `X-JMAP-KEY` | `card.online_services` (`service: "AIM"`, `user`, `uri: "aim:..."`) | `E_CONTACT_IM_AIM_HOME_1..3`, `_WORK_1..3` | `drawn_service`, `states_online_service`, `online_service_handle`, `online_service_uri`, `service_slot` | 6 EDS slots for each service. The mapping extracts handles from `user` or from bare URI schemes (`SERVICE_SCHEMES`). It rejects action and query URIs. `TYPE` is mandatory, so that the field is visible in EDS. |
| **`X-GADUGADU`** | `TYPE`, `X-JMAP-KEY` | `card.online_services` (`service: "Gadu-Gadu"`, `uri: "gg:..."`) | `E_CONTACT_IM_GADUGADU_HOME_1..3`, `_WORK_1..3` | (same as above) | The match ignores case and punctuation (`same_service`). |
| **`X-GOOGLE-TALK`** | `TYPE`, `X-JMAP-KEY` | `card.online_services` (`service: "Google Talk"`, `uri: "xmpp:..."`) | `E_CONTACT_IM_GOOGLE_TALK_HOME_1..3`, `_WORK_1..3` | (same as above) | Handles use the `xmpp` scheme. |
| **`X-GROUPWISE`** | `TYPE`, `X-JMAP-KEY` | `card.online_services` (`service: "GroupWise"`, `uri: "groupwise:..."`) | `E_CONTACT_IM_GROUPWISE_HOME_1..3`, `_WORK_1..3` | (same as above) | The mapping maps bare handles. |
| **`X-ICQ`** | `TYPE`, `X-JMAP-KEY` | `card.online_services` (`service: "ICQ"`, `uri: "icq:..."`) | `E_CONTACT_IM_ICQ_HOME_1..3`, `_WORK_1..3` | (same as above) | Numeric UIN handles. |
| **`X-JABBER`** | `TYPE`, `X-JMAP-KEY` | `card.online_services` (`service: "Jabber"`, `uri: "xmpp:..."`) | `E_CONTACT_IM_JABBER_HOME_1..3`, `_WORK_1..3` | (same as above) | XMPP JID handles. |
| **`X-MSN`** | `TYPE`, `X-JMAP-KEY` | `card.online_services` (`service: "MSN"`, `uri: "msn:... / msnim:..."`) | `E_CONTACT_IM_MSN_HOME_1..3`, `_WORK_1..3` | (same as above) | The mapping supports the `msn` and `msnim` schemes. |
| **`X-MATRIX`** | `TYPE`, `X-JMAP-KEY` | `card.online_services` (`service: "Matrix"`, `uri: "matrix:..."`) | `E_CONTACT_IM_MATRIX_HOME_1..3`, `_WORK_1..3` | (same as above) | Bare Matrix handles (`matrix:@user:domain` without action queries). |
| **`X-SKYPE`** | `TYPE`, `X-JMAP-KEY` | `card.online_services` (`service: "Skype"`, `uri: "skype:..."`) | `E_CONTACT_IM_SKYPE_HOME_1..3`, `_WORK_1..3` | (same as above) | Bare Skype user names. The mapping rejects an action such as `skype:echo123?call`. |
| **`X-YAHOO`** | `TYPE`, `X-JMAP-KEY` | `card.online_services` (`service: "Yahoo"`, `uri: "yahoo:... / ymsgr:..."`) | `E_CONTACT_IM_YAHOO_HOME_1..3`, `_WORK_1..3` | (same as above) | The mapping supports the `yahoo` and `ymsgr` schemes. |
| **`GEO`** | | `Address.coordinates` (RFC 9553) | `E_CONTACT_GEO` (no UI) | | Dropped by design on vCard 3.0 import and export. Evolution has no UI for coordinates. `PatchObject` preserves the server-side `Address.coordinates`. |
| **`TZ`** | | `Address.time_zone` (RFC 9553) | | | Dropped by design on vCard 3.0 import and export. Card-level `TZ` does not name an address, so the mapping ignores it on import (vCard 4.0 `ADR;TZ=...` maps to `Address.time_zone`). `PatchObject` preserves server `Address.time_zone` values. |
| **`MAILER`** | | | `E_CONTACT_MAILER` (legacy) | | Dropped by design. RFC 6350 (vCard 4.0) deprecates it. It holds metadata about legacy email client software. |
| **`PRODID`** | | `card.prod_id` (RFC 9553) | | | Dropped by design on import and export. The generator metadata belongs to the serialization envelope. The mapping does not preserve a foreign `PRODID` across saves. |
| **`REV`** | | `card.updated` (RFC 9553) | `E_CONTACT_REV` | | Dropped by design on import and export. The JMAP server alone owns the revision timestamp on commit. |
| **`GENDER`** | | | | | vCard 4.0 property (RFC 6350 §6.5.1). The reader ignores it. It does not pollute `card.extra`. |
| **`CLIENTPIDMAP`** | | | | | vCard 4.0 property (RFC 6350 §6.7.7). The reader ignores it. It does not pollute `card.extra`. |
| **`KIND`** | | `card.kind` (`"group"`) | `E_CONTACT_IS_LIST` (`X-EVOLUTION-LIST:TRUE`) | `states_group_kind`, `emit_group_entries` | vCard 4.0 card kind property (RFC 6350 §6.1.4). `KIND:group` imports as `kind: "group"` and emits as an Evolution contact list (`X-EVOLUTION-LIST:TRUE`). Other `KIND` values (`individual`, `org`, `location`, `device`, `application`) stay unmapped. |
| **`MEMBER`** | `X-JMAP-UID` (on the `EMAIL` line) | `card.members` (`Map<String, bool>`) | `E_CONTACT_EMAIL` (`X-EVOLUTION-DEST-CONTACT-UID`) | `states_member`, `emit_group_entries` | `X-JMAP-UID` on the `EMAIL` line of a member has the JSContact `uid` of its card. It identifies the member after an import into another account, where the server id can name a different contact. It never goes to the server. vCard 4.0 group member property (RFC 6350 §6.6.5). On a group card (`KIND:group` or `X-EVOLUTION-LIST:TRUE`), valid `MEMBER` values import into `card.members`; on non-group cards they are ignored. EDS 3.60 gives a backend `X-EVOLUTION-MEMBER` for `MEMBER`; the mapping reads both names. A member URI that is not a JMAP id goes to the server as the member `uid`. A save keeps a member that names no card, because EDS cannot show it. Output normalizes group members to EDS destination `EMAIL` lines. The group's own `card.emails` have no line, so a save keeps them. |
| **`X-EVOLUTION-LIST-SHOW-ADDRESSES`** | | `card.extra["muelli.github.io:listShowAddresses"]` | `E_CONTACT_LIST_SHOW_ADDRESSES` | `VENDOR_LIST_SHOW_ADDRESSES`, `read_list_show_addresses`, `emit_group_entries` | Evolution contact-list checkbox ("Hide addresses" when `FALSE`). On a group card (`KIND:group` or `X-EVOLUTION-LIST:TRUE`), input reads `TRUE` or `FALSE` as a boolean vendor extra and output writes it back on the same line. A save sends a change of the box. A list with no line is `FALSE`, so a save with the default box writes nothing. A server that refuses a vendor property (Stalwart 1.2.1) gets the save again without it, so the list saves without the box. |
| **`SORT-STRING`** | | `Name.sortAs` / `Org.sortAs` | | | Dropped by design from vCard 3.0 output. RFC 6350 replaces it with the `SORT-AS` parameter. `PatchObject` preserves the JSContact `sortAs` on the server. It does not overwrite `fileAs`. |
| **`X-EVOLUTION-FILE-AS`** | | `Name.extra["fileAs"]` / `card.extra["fileAs"]` | `E_CONTACT_FILE_AS` | `states_file_as` | The "File Under" field of Evolution. Input accepts `X-EVOLUTION-FILE-AS`, `FILE-AS` and `X-FILE-AS`. Output normalizes to `X-EVOLUTION-FILE-AS`. It coexists with `sortAs` and does not overwrite it. |
| **`CLASS`** | | `card.privacy` (RFC 9553) | | | Dropped by design. RFC 6350 deprecates and removes it. It is a legacy access classification. Evolution has no editor UI for it. |
| **`SOUND`** | `TYPE`, `ENCODING=b`, `VALUE=uri`, `MEDIATYPE` | `card.media` (`kind: "sound"`) | | `states_media` | Dropped by design from vCard 3.0. `states_media` permits only `kind: "photo"`. The reader ignores audio payloads and URIs on input. They do not corrupt photos. `PatchObject` preserves the server `sound` media entries. |
| **`AGENT`** | `VALUE=uri`, text, nested vCard | `card.related_to` (`relation: { "agent": true }`) | | `states_spouse`, `states_manager`, `states_assistant` | Dropped by design from vCard 3.0 output. RFC 6350 deprecates and removes it. The reader ignores nested vCards, URIs and text on input. They do not corrupt the surrounding card. They do not pollute `card.extra`. `PatchObject` preserves the server `relatedTo` agent entries. |
| **`LOGO`** | `TYPE`, `ENCODING=b`, `VALUE=uri` | `card.media` (`kind: "logo"`) | `E_CONTACT_LOGO` (no UI) | `states_media` | Dropped by design from vCard 3.0. The Evolution editor supports only the personal photo (`E_CONTACT_PHOTO`). `PatchObject` preserves the server `logo` entries. |
| **`KEY`** | `X-JMAP-KEY`, `TYPE` (`X509`, `PGP`), `ENCODING=b`, `VALUE=uri`, `MEDIATYPE`, `PREF` | `card.crypto_keys` (RFC 9553 §2.6.1) | `E_CONTACT_X509_CERT`, `E_CONTACT_PGP_CERT` (Certificates tab) | `states_crypto_key`, `same_crypto_key`, `read_crypto_key` | Inline base64 `data:` keys emit with `ENCODING=b` and `TYPE=X509` or `TYPE=PGP` (omitting `TYPE` for unknown media types). Remote URIs (`http`, `https`, `openpgp4fpr`, `ldap`, `ldaps`) emit with `VALUE=uri` and no `TYPE` so EDS does not parse URL text as certificate bytes. Entries are sorted by `(pref, key)`. A save adds and removes entries. It pairs the entries by the line, because the contact editor writes each `X509` and `PGP` line again with no `X-JMAP-KEY` and no `PREF`. A paired entry keeps its key, `pref` and other members. |
| **`itemN.PROPERTY`** | `X-ABLabel` companion | (associated property) | (associated EDS slot) | `clean_apple_label`, `vcard_to_card`, `group_labelled_entries` | Apple property groups (RFC 2426 §2.1.1). `calcard` parses the group prefix. The companion `X-ABLabel` maps contexts (`Work`, `Home`), features (`Mobile`, `Pager`, `Fax`) or custom labels. Output puts each entry with a custom label in its own `itemN` group with an `X-ABLabel` line. |
| **`X-ABLabel`** | | `label` (or `extra["label"]`), mapped context/feature, or `extra["muelli.github.io:label"]` on `anniversaries` | | `clean_apple_label`, `vcard_to_card` | Apple label annotation. The mapping unwraps the markers (`_$!<Label>!$_`). Standard labels map to JSContact contexts and features. The mapping preserves custom labels on every RFC 9553 Resource type (`card.emails`, `phones`, `addresses`, `links`, `calendars`, `scheduling_addresses`, `online_services`): `label` where the type has one, `extra["label"]` otherwise. `card.anniversaries` has no `label`; a custom `X-ABDATE` label keeps its text in `extra["muelli.github.io:label"]` instead of corrupting `kind`. Output writes each custom label back as a grouped `X-ABLabel` (`card_to_vcard`, `writes_as_apple_label`). A label that the input maps to a context, a feature or a kind (for example `Work`) is not written: it would read back as that type. |
| **`X-ABLabel` or `X-ABADR` alone in its group** | | `card.extra["muelli.github.io:orphanGroups"]` (array of `{"kind": "label"\|"addr", "value": <text>}`) | | `vcard_to_card`, `emit_orphan_groups` | An orphan group: its own companion property (what the label named, or the `ADR` an `X-ABADR` normally sits beside) is already gone from the card. Verdict: the mapping keeps the text instead of dropping it, in a fresh `itemN` group numbered after the real labelled groups so it never collides with them. A real Stalwart (0.16) `ContactCard/set create` refuses an unrecognized vendor property (`invalidProperties`); `jmap_book_sync::save_contact` already retries such a create once with the refused vendor properties dropped (`drop_refused_vendor_extras`), the same fallback `VENDOR_BARE_MEMBERS` and `VENDOR_MEMBER_DETAILS` already rely on. So the text survives a purely local round trip (import, mock server, EDS) but a strict real server still does not keep it. |
| **`X-ABRELATEDNAMES`** | `X-ABLabel` | `card.related_to` (Key = Person Name) | `E_CONTACT_SPOUSE`, `_MANAGER`, `_ASSISTANT` | `clean_apple_label`, `vcard_to_card` | Apple relationship property. The group companion `X-ABLabel` selects the relation type (`spouse`, `manager`, `assistant`, custom). Output normalizes to the standard `X-EVOLUTION-*` properties. |
| **`X-ABDATE`** | `X-ABLabel`, `X-APPLE-OMIT-YEAR` | `card.anniversaries` (`kind`, `date`, `extra["muelli.github.io:label"]`) | `E_CONTACT_ANNIVERSARY` | `clean_apple_label`, `read_entry_partial_date` | Apple date property. RFC 9553 §2.8.1 allows only `birth`, `death`, or `wedding` for `kind`. The group companion `X-ABLabel` selects `kind` when it names one of those (or a recognized synonym); any other label keeps `kind: "wedding"` and its own text in `extra["muelli.github.io:label"]`, so a server does not refuse or strip an invalid `kind`. A line with no resolvable group label still keeps its date (`kind: "wedding"`). Input parses full and partial dates (including `X-APPLE-OMIT-YEAR`). Output normalizes complete `birth` and `wedding` dates to `BDAY` / `X-EVOLUTION-ANNIVERSARY`. A `wedding` date with a custom label goes back as `itemN.X-ABDATE` with its `X-ABLabel`, not as the Evolution anniversary. |

---

## 3. Fields

### 3.1 Identity

- `UID` carries the JMAP `id`, because EDS keys its cache on `UID`.
  `X-JMAP-UID` carries the JSContact `uid` if it differs.
- A contact that the user creates in Evolution has a local `UID`.
  `jmap-book-sync` does not send it as the `id`. The server assigns an `id`.
- Without `X-JMAP-UID`, the mapping reads `UID` as the JSContact `uid` too
  (RFC 9555 §2.11.8). A create therefore keeps the `UID` of an imported vCard.
  A `UID` that EDS made for a new contact (40 hex digits, or `pas-id-` and more)
  does not become the `uid`. `jmap-book-sync` makes a new UUID for it.

### 3.2 Names (`FN`, `N`, `NICKNAME`)

- `FN`: the first `FN` in document order. If the card has no `full` name,
  `derive_full` builds one from the components (title, given, given2, surname,
  credential).
- `N`: `[surname, given, given2, title, credential]`. The mapping joins several
  components of one kind (for example two `given` parts) with a space. On save,
  `restore_name_components` puts the parts back if the field still reads as the
  joined parts. If the user edited the field, the new text replaces the parts.
  The mapping does not write `phonetic`. It stays on the server.
  When the mapping reads `N`, the components are in the order of the fields
  (RFC 9555 §2.5.5).
- `NICKNAME`: one line for each keyed entry, so that each entry keeps its
  `X-JMAP-KEY`. EDS shows the first line. A foreign `NICKNAME:Rob,Robbie,Boss`
  becomes one nickname `"Rob,Robbie,Boss"`, because EDS gives the value back as
  one string.

### 3.3 Email and phone (`EMAIL`, `TEL`)

- EDS files `EMAIL` lines by position into `E_CONTACT_EMAIL_1` to `_4`. It keeps
  all of them in the `E_CONTACT_EMAIL` list. `card_to_vcard` sorts by
  `(pref, key)`, so the preferred address lands in `EMAIL_1`.
- EDS has 19 phone fields. It picks one field from the `TYPE` set of the line.
  A line with `TYPE=WORK,HOME` would fill two fields that overwrite each other.
  `context_slot` therefore writes at most one context, collapsing multiple
  mapped contexts to `HOME`.
  `feature_slot` writes at most one feature, with specialized EDS slots first
  (`CELL`, `PAGER`, `FAX`, `X-EVOLUTION-TTYTDD`, `CAR`, `ISDN`,
  `X-EVOLUTION-CALLBACK`, `X-EVOLUTION-COMPANY`, `X-EVOLUTION-RADIO`,
  `X-EVOLUTION-TELEX`, `X-EVOLUTION-ASSISTANT`), then `VOICE`, and then the
  remaining RFC 9553 §2.3.3 features without a dedicated EDS slot (`VIDEO`,
  `TEXT`, `MAIN-NUMBER`). The mapping reads `TYPE=MOBILE` as `CELL`,
  `TYPE=TEXTPHONE` or `TYPE=TTYTDD` as `textphone` (emitted as
  `X-EVOLUTION-TTYTDD`), `TYPE=PRIMARY` as `main-number` (emitted as
  `MAIN-NUMBER`), and both short (`CALLBACK`, `COMPANY`, `RADIO`, `TELEX`,
  `ASSISTANT`) and `X-EVOLUTION-*` forms into the matching
  `muelli.github.io:*` vendor phone features. `TYPE=PREF` stays mapped to
  `pref` (Evolution's Primary Phone field).
- `states_context` and `states_phone_feature` prevent a context or feature that
  the mapping did not write from being read as deleted.

### 3.4 Addresses (`ADR`, `LABEL`)

- `ADR` has seven components: post office box, extended (apartment), street,
  locality, region, postcode, country. The mapping joins the house `number` to
  the street `name`. `restore_address_components` splits them again if the user
  did not edit the street.
- EDS has three address slots (work, home, other). Each slot has a label field
  that EDS writes as a separate `LABEL;TYPE=...` line. `label_entry` pairs a
  `LABEL` with its `ADR` by `X-JMAP-KEY`, or by context and text. The mapping
  also reads a vCard 4.0 `ADR;LABEL=...` parameter.
- Input reads vCard 4.0 `ADR` parameters `CC` (two-letter ISO 3166-1 alpha-2,
  normalized to uppercase) into `Address.country_code`, `GEO` (validated RFC
  5870 `geo:` URI) into `Address.coordinates`, and `TZ` (validated IANA Time
  Zone Database name) into `Address.time_zone`. Invalid values (such as UTC
  offsets or URIs in `TZ`) are ignored without dropping the address. Export
  omits `CC`, `GEO`, and `TZ` on vCard 3.0 lines for EDS, while `PatchObject`
  preserves them untouched on save.
- The mapping does not write the components that `ADR` has no place for
  (`floor`, `room`).

### 3.5 Organizations and titles (`ORG`, `TITLE`, `ROLE`)

- `ORG` components: name (`E_CONTACT_ORG`), first unit (`E_CONTACT_ORG_UNIT`),
  second unit (`E_CONTACT_OFFICE`), then further units. An organization without
  a name keeps the leading semicolon (`ORG:;Engineering`). The unit therefore
  does not move into the name.
- `Title` with `kind: "title"` (or none) is `TITLE`. `kind: "role"` is `ROLE`.
  The mapping does not write other kinds.
- The mapping does not fill `Title.organizationId`. vCard does not say to which
  organization a title belongs.

### 3.6 Dates (`BDAY`, `ANNIVERSARY`, `X-EVOLUTION-ANNIVERSARY`, `DEATHDATE`)

- `BDAY` is `kind: "birth"`. `ANNIVERSARY` and `X-EVOLUTION-ANNIVERSARY` are
  `kind: "wedding"`. `DEATHDATE` (RFC 6474 §2.3) is `kind: "death"`.
- EDS 3.52 reads the wedding date only from `X-EVOLUTION-ANNIVERSARY`. EDS 3.60
  reads it only from `ANNIVERSARY` (see `docs/eds-version-matrix.md`, (B)). The
  output writes both lines with the same key. The input merges them into one
  entry.
- Input parses full dates and RFC 6350/9555 partial dates (`--MM-DD`, `--MMDD`,
  `YYYY-MM`, `YYYY`, `--MM`, `---DD`, and Apple `X-APPLE-OMIT-YEAR`) into
  JSContact `PartialDate` objects (`RFC 9553 §1.5.2`). It rejects `VALUE=text`
  free-text dates and invalid or ambiguous shapes (such as 6-digit `YYYYMM`).
- `libebook-contacts` clamps a date to the years 1000 to 9999. A date that it
  cannot parse (a bare year, `1984-05`, `--05-20`) becomes year 0. An edit in
  Evolution would then save `1000-01-01`. `anniversary_date` therefore writes
  only complete dates with a year of 1000 or later. `states_anniversary` is
  false for partial dates, ancient years, and other kinds (`death`, custom).
  The save then leaves them alone on the server.
- The mapping writes a `Timestamp` as its UTC day. `states_a_point_in_time`
  tells the save path to replace the whole value if the user edits the day.
- `normalize_vcard_dates` rewrites input dates in extended form (`1985-04-12`)
  to basic form (`19850412`) before `calcard` parses them, preserves truncated
  partial dates (`--MM-DD`, `--MMDD`, `--MM`, `---DD`) and offset timestamps
  across `calcard` parsing, and marks invalid non-`VALUE=text` date values so
  `calcard` cannot guess a date from them. The output uses the extended form.

### 3.7 Instant messaging (`X-AIM`, `X-JABBER`, ..., `IMPP`)

- Ten IM services have slotted EDS fields: AIM, Gadu-Gadu, Google Talk, GroupWise, ICQ,
  Jabber, MSN, Matrix, Skype, Yahoo. Each service has six fields
  (`E_CONTACT_IM_<SERVICE>_HOME_1..3` and `_WORK_1..3`). `service_slot` chooses
  `HOME` or `WORK` from the context of the entry.
- `SERVICE_SCHEMES` maps URI schemes to services, including aliases (`jabber:`,
  `gtalk:`, `aol:`, `gadugadu:`, `gadu:`, `novell:`, `msnim:`, `ymsgr:`).
  `plain_handle` refuses URIs with a query, a path or an action (for example
  `skype:echo123?call`).
- The mapping reads vCard 4.0 `IMPP` lines into `onlineServices` via
  `read_impp`. `SERVICE-TYPE` (or Apple `X-SERVICE-TYPE`) sets `service`
  (falling back to the URI scheme for EDS-slotted protocols), `USERNAME` sets
  `user` alongside `uri`, `TYPE` `work` and `home` give the contexts `work` and
  `private`, and `PREF` preserves numeric rank `1..=100` (with boolean
  `TYPE=PREF` or bare `PREF` mapping to `1`). Bare handles on EDS-slotted
  schemes without `USERNAME` store `user` only; unknown services (Telegram,
  Signal, Mastodon, and so on) and action or query URIs preserve `uri` on
  import. Output emits only EDS-slotted handles as the slotted `X-` properties
  while `states_online_service` leaves unslotted and action-URI entries
  untouched on the server. The `TYPE` of an `X-` line is the slot, so the
  reader does not read contexts from it.
- `X-SIP` (the "SIP Address" section) and `X-TWITTER` are lists in EDS
  without slots. They map to the services `SIP` and `Twitter`. A SIP address
  is a `sip:` URI in `uri`: the reader adds the `sip:` scheme if the line has
  none, and the `X-SIP` line shows the address without its scheme (Evolution
  adds it again for a link). An `IMPP` line with a `sip:` or `sips:` URI also
  keeps its `uri`. A Twitter handle is `user`; an entry with only a profile
  page URI gets no line. The reader does not read contexts from the `TYPE` of
  these lines.
- Other services (Telegram, Signal, Mastodon, ...) have no EDS field. The
  mapping does not write them. They stay on the server.

### 3.8 Categories (`CATEGORIES`)

- `keywords` is a set. The output is one sorted `CATEGORIES` line. The mapping
  escapes commas and other special characters. It merges several input lines.
- EDS trims spaces when a user edits categories. `states_keyword` refuses empty
  tags, tags with leading or trailing whitespace and tags with a carriage
  return. EDS therefore cannot rename them on the server.

### 3.9 Links and calendaring (`URL`, `X-EVOLUTION-BLOG-URL`, `X-EVOLUTION-VIDEO-URL`, `CALURI`, `FBURL`, `CALADRURI`)

- A link without `kind` is `URL`. EDS shows the first `URL` as the home page.
  Input reads `PREF` (`1..=100` or `TYPE=PREF`) into `Link.pref`, and output
  sorts links by `(pref, key)` so the preferred link lands first for EDS.
  `kind: "blog"` and `"video"` use the EDS properties.
- `TYPE=WORK` and `TYPE=HOME` on these lines are the `contexts` `work` and
  `private`. EDS keeps the parameters when the user edits the value.
- The mapping does not write other kinds (`contact`, `feed`, ...). On vCard 3.0,
  they could only be a `URL`. Evolution would show it as the home page.
- `Calendar` entries with `kind: "calendar"` and `"freeBusy"` are `CALURI` and
  `FBURL`.
- `SchedulingAddress` entries map to `X-EVOLUTION-CALADRURI` lines, the name that EDS
  uses for `CALADRURI` in vCard 3.0. The vCard 3.0 writer of EDS 3.60 drops a plain
  `CALADRURI` line. The reader takes both names. `states_scheduling_address`
  skips empty, whitespace-edged, and carriage-return URIs in both directions, and
  output sorts entries by `(pref, key)` so the preferred scheduling address lands
  first.
- A save of an existing contact sends a changed `TYPE` on a link line as the
  `contexts` change. A context that vCard cannot state stays. A save sends
  an added, changed or removed `CALADRURI` line too. A changed line keeps the
  `pref`, `contexts` and `label` of the server's entry.

### 3.10 Photo (`PHOTO`)

- The mapping writes only `media` with `kind: "photo"`. Logos, sounds and other
  media stay on the server.
- The mapping writes inline data as `PHOTO;ENCODING=b;TYPE=<subtype>`. The
  subtype comes from `image_subtype`. The mapping writes a URI as
  `PHOTO;VALUE=uri:`. EDS needs `VALUE=uri` to read it. RFC 2426 has no `TYPE`
  there. The `mediaType` of a remote photo is therefore not carried.
- EDS writes `TYPE=X-EVOLUTION-UNKNOWN` for an unknown type. `read_photo` reads
  that as no type.
- EDS builds the media type as `image/` plus the `TYPE` value as written
  (`TYPE=PNG` gives `image/PNG`). `read_photo` does the same. The EDS round trip
  is therefore stable. Media types are case-insensitive (RFC 2045 §5.1).
- If the user changes the photo, EDS drops `X-JMAP-KEY`. `same_photo` compares
  the payloads (base64 padding, subtype case, URI). It finds out whether the
  photo really changed.

### 3.11 Related persons (`X-EVOLUTION-SPOUSE`, `-MANAGER`, `-ASSISTANT`, `RELATED`)

- Evolution has text fields for spouse, manager and assistant. They map to
  `relatedTo` entries. The key is the name of the person. The `relation` is the
  matching relation.
- `names_a_person` refuses empty names, URIs (`urn:uuid:...`, `mailto:...`) and
  names with whitespace at an edge or with a carriage return. An id is
  therefore not shown as a name in Evolution's text fields.
- On import, vCard 4.0 `RELATED` accepts both RFC 3986 URI keys (`urn:uuid:...`,
  `mailto:...`, `https:...`) via `read_related_key` and plain person names, and
  reads comma-separated or repeated `TYPE` values via `read_related_types`
  (mapping `partner` to `spouse`, ignoring `PREF` tokens, and defaulting untyped
  lines to `contact`). Apple `X-ABRELATEDNAMES` still requires `names_a_person`.
  Output writes only plain-name spouse, manager, and assistant entries as
  `X-EVOLUTION-*` lines, while `PatchObject` keeps URI-keyed and other server
  relations untouched across edits. The mapping does not write `AGENT`.
- EDS 3.60 gives a backend vCard 3.0 text, with each vCard 4.0 `RELATED` line
  renamed to `X-EVOLUTION-RELATED`. The mapping reads that line as `RELATED`.

### 3.12 File as (`X-EVOLUTION-FILE-AS`)

This is the "File under" field of Evolution. The mapping reads
`X-EVOLUTION-FILE-AS`, `FILE-AS` and `X-FILE-AS` into `fileAs`. The output is
`X-EVOLUTION-FILE-AS`. The mapping keeps `sortAs` separately and does not write
it.

### 3.13 Certificates and public keys (`KEY`)

- Evolution's contact editor exposes contact certificates through `KEY`
  attributes (`E_CONTACT_X509_CERT` for `TYPE=X509` and `E_CONTACT_PGP_CERT` for
  `TYPE=PGP`).
- On export (`card_to_vcard`), `cryptoKeys` entries are sorted by `(pref, key)`
  so the preferred key lands first for single-slot EDS lookups.
- Inline base64 `data:` URIs emit `KEY;X-JMAP-KEY=<k>;TYPE=X509|PGP;ENCODING=b:<b64>`
  for X.509 MIME types (`application/x-x509-user-cert`, `application/x-x509-ca-cert`,
  `application/x-x509-cert`, `application/pkix-cert`) and PGP MIME types
  (`application/pgp-keys`, `application/pgp`). Other or absent media types omit
  `TYPE` so EDS does not misclassify the bytes.
- Remote key URIs (`http`, `https`, `openpgp4fpr`, `ldap`, `ldaps`) emit
  `KEY;X-JMAP-KEY=<k>;VALUE=uri:<uri>` without `TYPE=X509` or `TYPE=PGP`,
  because EDS reads `KEY;TYPE=X509;VALUE=uri:` as raw certificate bytes of the
  URL text. Disallowed schemes (such as `file:`, `ftp:`, `javascript:`), bare
  non-URI text, empty payloads, and malformed `data:` URIs are skipped in both
  directions.
- On import (`vcard_to_card`), `read_crypto_key` accepts Evolution vCard 3.0
  `KEY;ENCODING=b;TYPE=X509|PGP`, vCard 2.1 bare `X509`/`PGP` with
  `ENCODING=BASE64`, vCard 4.0 `data:` URIs and `MEDIATYPE` parameters, and
  remote key URIs. `TYPE=X509` normalizes to `application/x-x509-user-cert` and
  `TYPE=PGP` normalizes to `application/pgp-keys`.
- `states_crypto_key` and `same_crypto_key` share the rendered-form decision
  point so base64 padding and X.509/PGP MIME aliases do not create false diffs.
- On save, `jmap-book-sync` (`diff_crypto_keys`) pairs each `KEY` line with a
  server entry that renders to the same line, and not by key. The Evolution
  contact editor writes each `X509` and `PGP` line again on every save, with
  no `X-JMAP-KEY` and no `PREF`. A line with no pair is an addition, a server
  entry with no line is a removal, and a replaced certificate is both. A key
  that the vCard cannot show (for example a `blobId` key) stays.

---

## 4. Not mapped

| Data | Why |
| :--- | :--- |
| Unknown `X-` properties (`X-MOZILLA-HTML`, `X-APPLE-*`, `X-MS-*`, `X-SIGNAL`, ...) | No JSContact meaning and no EDS field. The mapping does not read them into `extra`. |
| `GEO`, `TZ` | No Evolution field. JSContact puts coordinates on addresses. `timeZone` is an IANA name. The server values stay. |
| `MAILER`, `CLASS` | vCard 4.0 removed them. No Evolution field. |
| `PRODID` | It describes the exporter, not the contact. |
| `REV` | `updated` belongs to the server. |
| `SORT-STRING` | `sortAs` stays on the server. |
| `SOUND`, `LOGO` | The mapping writes only `kind: "photo"` media. |
| `AGENT` | The meaning is wider than "assistant". If the mapping wrote it as an assistant, the meaning would change. |
| `GENDER`, `CLIENTPIDMAP`, non-group `KIND` (`individual`, `org`, `location`, ...) | No EDS contact field. (`KIND:group`, `MEMBER`, and `X-EVOLUTION-LIST` map to JSContact group cards.) |

`ALTID` and `LANGUAGE` alternates: `FN` and `N` use the first alternate in
document order. Properties with several values keep each alternate as its own
keyed entry.

---

## 5. Input from other exporters

The output is always vCard 3.0 in UTF-8. The input is accepted more widely:

- **vCard 2.1**:
  - bare type names without `TYPE=` (`TEL;WORK;VOICE`)
  - bare `PREF`
  - `CHARSET` (UTF-8, ISO-8859-1, Windows-1252)
  - `ENCODING=QUOTED-PRINTABLE` (decoded with the given charset, ISO-8859-1 by
    default)
  - bare photo formats (`PHOTO;JPEG;ENCODING=BASE64`)
- **vCard 4.0**:
  - `KIND:group` and `MEMBER`
  - `IMPP` (including `SERVICE-TYPE`, `USERNAME`, and unslotted services), `RELATED`, `ANNIVERSARY`, `DEATHDATE`
  - `PHOTO` as a `data:` or `http(s):` URI without `VALUE=uri`
  - `MEDIATYPE`
  - quoted and comma-separated `TYPE` values
  - numeric `PREF=1..100` (including on `URL`)
  - `tel:` URIs
- **Apple** property groups (`itemN.PROPERTY` with `itemN.X-ABLabel`):
  `clean_apple_label` removes the `_$!<...>!$_` markers. Known labels map to
  contexts and features (`Work`, `Home`, `Mobile`, `Pager`, `WorkFAX`,
  `HomeFAX`, `Main`, `HomePage`, `Blog`). Other labels go to `extra["label"]`.
  `X-ABRELATEDNAMES` and `X-ABDATE` map to `relatedTo` and `anniversaries`.
- The mapping unfolds folded input (CRLF followed by a space or tab). `\n` and
  `\N` are both newlines.

The output escapes `\`, `,`, `;` and newlines. `calcard` folds lines at 75
octets. It does not split a UTF-8 character.

---

## 6. Server behaviour

These differences exist between `jmap-vcard` and `ContactCard/parse` of Stalwart
(`jmap-client/examples/contact-parse-probe.rs`) and CardDAV storage
(`jmap-client/examples/carddav-put-probe.rs`). They need no change:

| Behaviour | Why it is fine |
| :--- | :--- |
| The server chooses its own map keys (`k1`, `k2`, ...) | The producer chooses the map keys (RFC 9553 §1.4.3). See also `docs/ICAL-MAPPING.md` section 1, item 4. |
| `/parse` sets `uid` but not `id` | `/parse` files nothing. There is therefore no `id` (RFC 9610 §3.4). For the `UID`/`id` rule, see `docs/ICAL-MAPPING.md` section 3.1. |
| The server adds `prodId`, `updated` and its own `vCard` conversion notes | The store owns this data. The client does not invent it (`docs/ICAL-MAPPING.md` section 9.1). |
| The server drops `X-EVOLUTION-*` and `X-JABBER`/`X-MATRIX` lines | A generic server does not need to know vendor extensions. `jmap-vcard` must keep what EDS needs. |
| The server adds an `internet` context for `TYPE=INTERNET` | RFC 9553 defines no such context. `jmap-vcard` drops `INTERNET`, because it states a medium, not a context. |
| The server omits `mediaType` on a photo | `mediaType` is optional (RFC 9553 §2.6.4). |
| The server sets `Title.organizationId` to the first organization | vCard has no such link (section 3.5). |
| CardDAV stores the card as vCard 4.0 (basic-form dates, `data:` photos) | RFC 6352 allows a different representation. `vcard_to_card` reads the stored form back to the same card. |

---

## 7. Fixed point and tests

The round trip `vCard1 -> Card1 -> vCard2 -> Card2 -> vCard3 -> Card3 ->
vCard4` must give `vCard3 == vCard4` byte for byte and `Card2 == Card3`.

| Where | What |
| :--- | :--- |
| `jmap-vcard/tests/mapping.rs` | Unit tests for each rule; `real_exporter_fixture_corpus_table_driven_roundtrip` over the fixtures |
| `jmap-vcard/tests/fixtures/` | Exports from Evolution, Google (vCard 3.0 and 4.0), iCloud/macOS, Outlook (vCard 2.1 and 3.0), Nextcloud, SOGo, Thunderbird (vCard 4.0), and `synthetic_two_organizations_bare_role.vcf` |
| `jmap-vcard/tests/proptest_fuzz.rs` | Fixed point over generated cards and vCard lines, for each domain (`prop_fixpoint_*`); `identify_oscillating_vcard_property` and `identify_oscillating_card_field` name the property that does not converge |
| `jmap-vcard/tests/hostile.rs` | Hostile input |
| `jmap-vcard/tests/server_roundtrip.rs` | Round trips against mock server responses |
| `jmap-functional/tests/address-book.rs` | The same rules through real EDS (`docs/functional-tests.md`) |

---

## 8. RFC 9555 conformance

This section compares `jmap-vcard` with the vCard conversion rules of RFC 9555.
The verdict "Match" means the code follows the rule. "Partial" means the code
follows the core rule and narrows a detail. "Deliberate divergence" means the
code differs because the EDS vCard 3.0 profile requires it.

| RFC 9555 | Rule | What `jmap-vcard` does | Verdict |
| :--- | :--- | :--- | :--- |
| 2.3.1 `ALTID` | `ALTID` groups alternate values and can be preserved through section 2.15 extension properties. | Input accepts `ALTID` parse-safely on mapped lines. The profile writes no `localizations` object and drops `ALTID` on normalized emit (`altid_parameter_metadata_is_not_retained_in_eds_profile`). | Deliberate divergence: EDS has no localization metadata field. |
| 2.3.2 `AUTHOR` | On a `NOTE` line, `AUTHOR` converts to `notes[*].author.uri`. | The reader maps `NOTE` text and keeps no `author` metadata (`vcard_to_card`, `note_metadata_parameters_are_not_retained_in_eds_profile`). The writer emits `NOTE` lines with key and text only, so normalized output drops `AUTHOR` (`card_to_vcard`, `note_metadata_parameters_are_not_retained_in_eds_profile`). | Deliberate divergence: EDS note storage has no note-author metadata field. |
| 2.3.3 `AUTHOR-NAME` | On a `NOTE` line, `AUTHOR-NAME` converts to `notes[*].author.name`. | Input accepts `AUTHOR-NAME` parse-safely on mapped `NOTE` lines, but mapped note objects keep no `author` metadata and normalized emit drops `AUTHOR-NAME` (`note_metadata_parameters_are_not_retained_in_eds_profile`). The writer emits EDS profile `NOTE` lines with key and text only (`card_to_vcard`). | Deliberate divergence: EDS note storage has no note-author metadata field. |
| 2.3.4 `CALSCALE` | `CALSCALE` marks the calendar scale for date values such as `BDAY` and `ANNIVERSARY`. | The reader parses `BDAY` and `ANNIVERSARY` into `anniversaries[*].date` and ignores `CALSCALE` metadata (`read_anniversary`, `calscale_parameter_metadata_is_not_retained_in_eds_profile`). The writer emits `BDAY`, `ANNIVERSARY`, and `X-EVOLUTION-ANNIVERSARY` with key and date only (`card_to_vcard`, `calscale_parameter_metadata_is_not_retained_in_eds_profile`). | Deliberate divergence: EDS stores date values but has no calendar-scale metadata field. |
| 2.3.5 `CC` | On an `ADR` line, `CC` converts to `addresses[*].countryCode`. | The reader maps valid two-letter ISO 3166-1 alpha-2 `CC` values (normalized to uppercase) into `addresses[*].countryCode` (`read_country_code`, `cc_parameter_metadata_is_not_retained_in_eds_profile`). The writer emits EDS profile `ADR` and `LABEL` lines with key, `TYPE`, and field values only, while `PatchObject` keeps server `countryCode` intact on save (`card_to_vcard`). | Partial: import maps `CC` into `countryCode`; vCard 3.0 export omits `CC` for EDS. |
| 2.3.6 `CREATED` | On a `NOTE` line, `CREATED` converts to `notes[*].created`. | The reader maps `NOTE` text and keeps no `created` metadata (`vcard_to_card`, `note_metadata_parameters_are_not_retained_in_eds_profile`). The writer emits `NOTE` lines with key and text only, so normalized output drops `CREATED` (`card_to_vcard`, `note_metadata_parameters_are_not_retained_in_eds_profile`). | Deliberate divergence: EDS note storage has no note-created metadata field. |
| 2.3.11 `LANGUAGE` | `LANGUAGE` converts to language-tag keys under `localizations` for the mapped property values. | Input reads mapped lines with `LANGUAGE` and keeps their values, but the profile writes no `localizations` object and stores no parameter metadata (`language_parameter_metadata_is_not_retained_in_eds_profile`). Normalized emit drops `LANGUAGE` parameters. | Deliberate divergence: EDS has no localization metadata field. |
| 2.3.13 `LEVEL` | `LEVEL` qualifies `EXPERTISE`, `HOBBY` and `INTEREST`. | Input parses `LEVEL` values and keeps parse safety. The EDS profile keeps no `personalInfo` field and emits none of these properties (`level_parameter_metadata_is_not_retained_in_eds_profile`). | Deliberate divergence: EDS has no personal information fields for these properties. |
| 2.3.14 `MEDIATYPE` | `MEDIATYPE` converts to `mediaType` on the JSContact object that owns the property. | The reader maps `MEDIATYPE` on `CALURI` and `FBURL` into `calendars[*].mediaType`, and on URI `PHOTO` into `media[*].mediaType` (`calendars_read_pref_and_media_type_parameters`, `photo_mediatype_parameter_on_value_uri_is_parse_only_in_this_profile`). The writer emits EDS profile `CALURI`, `FBURL`, and URI `PHOTO` lines without `MEDIATYPE` (`calendars_emit_the_eds_profile_without_pref_or_media_type_parameters`, `photo_mediatype_parameter_on_value_uri_is_parse_only_in_this_profile`). | Partial: import maps media type, export drops `MEDIATYPE` metadata in this EDS profile. |
| 2.3.17 `PREF` | `PREF` ranks preferred entries on multi-valued properties. | The reader parses numeric `PREF=1..100` ranks via `read_pref` (ignoring out-of-range values) and maps boolean `TYPE=PREF` and vCard 2.1 bare `PREF` to `1` on `EMAIL`, `TEL`, `ADR`, `LABEL`, `URL`, `NICKNAME`, `CALURI`, `FBURL`, `CALADRURI`, `IMPP`, `KEY`, and `PHOTO`. Output sorts by `(pref, key)` and emits `TYPE=...,PREF` on `EMAIL`, `TEL`, `ADR`, and `LABEL` because vCard 3.0 has only a preferred flag (`pref_parameter_rank_is_normalized_to_flag_in_eds_profile`). | Partial: import preserves numeric rank `1..=100`, while vCard 3.0 export normalizes to a preferred flag and rank ordering. |
| 2.3.18 `PROP-ID` | `PROP-ID` converts to the key of the derived JSContact object. | The reader keeps mapped `TEL` lines and generates or round-trips map keys from `X-JMAP-KEY`, not `PROP-ID` (`entry_key`, `prop_id_parameter_metadata_is_not_retained_in_eds_profile`). The writer emits keyed `TEL` lines with `X-JMAP-KEY` and drops `PROP-ID` metadata on normalized output (`card_to_vcard`, `prop_id_parameter_metadata_is_not_retained_in_eds_profile`). | Partial: keyed entries survive, but RFC 9555 `PROP-ID` metadata is not retained in this EDS profile. |
| 2.3.20 `SERVICE-TYPE` | `SERVICE-TYPE` converts to `onlineServices[*].service`. | On `IMPP` lines, `read_impp` reads `SERVICE-TYPE` (or Apple `X-SERVICE-TYPE`) into `onlineServices[*].service`, overriding scheme defaults and preserving unslotted services such as Telegram or Signal. Normalized output writes EDS `X-` service slot lines without `SERVICE-TYPE` (`service_type_parameter_metadata_is_not_retained_in_eds_profile`). | Partial: import preserves `SERVICE-TYPE` in `service`, while export uses EDS `X-` service slots. |
| 2.3.22 `TYPE` | `TYPE` converts to property-specific fields such as `contexts` and `features`. | The reader maps known `TYPE` tokens into mapped fields and drops unmapped tokens (`read_flags`, `type_parameter_maps_contexts_and_drops_unmapped_tokens_in_eds_profile`). The writer emits only mapped profile `TYPE` values and does not retain unknown inbound `TYPE` tokens (`card_to_vcard`, `type_parameter_maps_contexts_and_drops_unmapped_tokens_in_eds_profile`). | Partial: mapped `TYPE` values survive, but unknown `TYPE` tokens are not retained in this EDS profile. |
| 2.3.24 `USERNAME` | `USERNAME` converts to `onlineServices[*].user`. | On `IMPP` lines, `read_impp` reads `USERNAME` into `onlineServices[*].user` alongside the property value in `uri`. Normalized output writes EDS `X-` service slot lines without `IMPP` or `USERNAME` (`username_parameter_metadata_is_not_retained_in_eds_profile`). | Partial: import preserves `USERNAME` in `user`, while export uses EDS `X-` service slots. |
| 2.3.25 `VALUE` | `VALUE` does not convert to an IANA JSContact property. Experimental values can be preserved through section 2.15 extension properties. | The reader maps `TEL;VALUE=uri` and keeps the phone number value, but it stores no `VALUE` metadata. The writer emits `TEL` with mapped key, `TYPE`, and `PREF`, then drops `VALUE` on normalized export (`value_parameter_metadata_is_not_retained_in_eds_profile`). The writer keeps `PHOTO;VALUE=uri` for URI photos because EDS requires it for the contact photo field (`card_to_vcard`, `read_photo`). | Partial: mapped values survive, but generic `VALUE` parameter metadata is not retained in this EDS profile. |
| 2.4.2 `KIND` | `KIND` gives `kind` and allows RFC 6350, RFC 6473 and RFC 6869 values. | `KIND:group` imports as `card.kind = Some("group")` and exports as an Evolution contact list (`X-EVOLUTION-LIST:TRUE`). Other `KIND` values (`individual`, `org`, `location`, `device`, `application`) parse safely and remain unmapped (`vcard_non_group_kind_variants_characterization`). | Partial: `KIND:group` maps to JSContact groups; other kinds stay unmapped in this EDS profile. |
| 2.5.2 `FN` | `FN` gives `name.full`. Derive a full name from the components if `FN` is absent. | The writer emits `name.full`, or builds it with `derive_full`. The reader takes the first `FN` (`read_name`). | Match |
| 2.5.2 `FN` | Several or parameterized `FN`: choose by `LANGUAGE`. Mark derived names with `DERIVED`. | The reader keeps the first `FN` only. The writer emits no `DERIVED` parameter. | Deliberate divergence: EDS has one display name. |
| 2.5.5 `N` | `N` gives `name.components`. | Both directions use the five classic slots. `restore_name_components` splits shared slots on save. | Partial: five slots only. |
| 2.5.5 `N` | Extended parts: `surname2`, `generation`, `JSCOMPS`, `SORT-AS`. | The mapping ignores them. `sortAs` stays in memory and is not written. | Deliberate divergence: vCard 3.0 has no such slots. |
| 2.5.6 `NICKNAME` | `NICKNAME` gives `nicknames[*].name`. | Each line becomes one keyed nickname. Commas stay in the text (`maps_nicknames_onto_nickname_lines`, `a_nickname_that_reads_as_a_list_is_still_one_nickname`). | Match |
| 2.5.6 `NICKNAME` | `TYPE` and `PREF` convert to `contexts` and `pref`. | Input converts both. Output writes neither (`nickname_type_and_pref_parameters_parse_and_normalize_to_eds_profile`). | Deliberate divergence: RFC 2426 `NICKNAME` has no `TYPE` or `PREF`. |
| 2.5.1 `BDAY`, `ANNIVERSARY` | They give `anniversaries` of kind `birth` and `wedding`. | The writer emits `BDAY`, and both `X-EVOLUTION-ANNIVERSARY` and `ANNIVERSARY` for a wedding (complete dates with year 1000 or later). The reader accepts all three and Apple date aliases, parsing both complete dates and partial dates (`--MM-DD`, `--MMDD`, `YYYY-MM`, `YYYY`, `--MM`, `---DD`, `X-APPLE-OMIT-YEAR`) while rejecting `VALUE=text`. | Partial: import reads partial dates; export writes complete days only for EDS 3.56. |
| 2.5.1 `BIRTHPLACE`, `DEATHDATE`, `DEATHPLACE` | They give anniversary objects of kind `death` and place data. | The reader imports `DEATHDATE` (complete and partial dates) as `kind: "death"` and ignores `BIRTHPLACE` and `DEATHPLACE`. The writer omits `death` for EDS 3.56 compatibility while `PatchObject` preserves server entries. | Partial: `DEATHDATE` imports into `anniversaries`; place properties and export are omitted for EDS 3.56. |
| 2.5.7 `PHOTO` | `PHOTO` gives a media entry with `kind="photo"`, and `uri` from the line value. `PREF` and `MEDIATYPE` convert by section 2.3. | The reader maps `PHOTO` to one `Media` entry with `kind="photo"` and keeps URI or inline payload form (`read_photo`, `reads_the_inline_photo_line_eds_writes_back_as_a_data_uri`). It reads `MEDIATYPE` on URI input, then normalized emit writes EDS profile `PHOTO` lines with inline `TYPE` or `VALUE=uri` only (`photo_mediatype_parameter_on_value_uri_is_parse_only_in_this_profile`, `maps_a_photo_onto_the_line_evolution_shows_it_on`). | Partial: kind and URI mapping work, but export does not retain RFC 9555 `MEDIATYPE` or `PREF` metadata in this EDS profile. |
| 2.6.1 `ADR` | `ADR` gives `addresses[*].components`. `LABEL` gives `Address.full`. | The writer emits one seven-slot `ADR` line and one matching `LABEL` line. The reader reads `LABEL` on the `ADR` line or as its own line. | Partial: seven slots. |
| 2.6.1 `ADR` | Parameters and extended parts: `PREF`, `TYPE`, RFC 9554 components, `JSCOMPS`, `CC`, `GEO`, `TZ`. | Input reads `TYPE`, numeric `PREF=1..100`, `CC` (`countryCode`), `GEO` (`coordinates`), and `TZ` (`timeZone`), ignoring RFC 9554 components and `JSCOMPS`. Output maps `work` and `private` to `TYPE=WORK` and `TYPE=HOME` and writes preference as `TYPE=PREF`, omitting `CC`, `GEO`, and `TZ` for EDS vCard 3.0 compatibility while `PatchObject` preserves them on save. | Partial: import preserves `PREF`, `TYPE`, `CC`, `GEO`, and `TZ`; vCard 3.0 output omits vCard 4.0 parameters. |
| 2.7.1 `EMAIL` | `EMAIL` gives `emails[*].address`. | One keyed line for each address. Empty addresses are skipped in both directions. | Match |
| 2.7.1 `EMAIL` | `TYPE` and `PREF` convert to `contexts` and `pref`. | Contexts convert as `TYPE`. Import preserves numeric `PREF=1..100` (and maps `TYPE=PREF` / bare `PREF` to `1`); output sorts by `(pref, key)` and writes `TYPE=PREF`. | Partial: import preserves numeric `PREF`, while vCard 3.0 output writes a flag. |
| 2.7.2 `IMPP` | `IMPP` gives `onlineServices[*]`, with `vCardName` set to `impp` and `uri` from the line value. `SERVICE-TYPE`, `USERNAME`, `PREF` and `TYPE` convert by section 2.3. | `read_impp` imports both EDS-slotted and unslotted `IMPP` lines, mapping `SERVICE-TYPE` (or `X-SERVICE-TYPE`) to `service`, `USERNAME` to `user`, `TYPE` to `contexts`, and numeric `PREF=1..100` to `pref`. Bare EDS-slotted handles without `USERNAME` store `user`; unslotted services, explicit `USERNAME`, and action or query URIs preserve `uri`. Export writes only EDS-slotted handles as `X-` lines (`maps_an_online_service_onto_the_x_line_eds_keeps_it_on`). | Partial: import preserves `SERVICE-TYPE`, `USERNAME`, numeric `PREF`, and unslotted URIs; export uses EDS `X-` service slots. |
| 2.7.6 `TEL` | `TEL` gives `phones[*].number`. | One keyed line for each number. The text stays as written, including `tel:` URIs. Empty numbers are skipped. | Match |
| 2.7.6 `TEL` | `TYPE` and `PREF` convert, with TEL feature values. | Input reads contexts, all eight RFC 9553 §2.3.3 features (`mobile`, `pager`, `fax`, `textphone`, `voice`, `video`, `text`, `main-number`), Evolution's seven vendor phone types (`car`, `isdn`, `callback`, `company`, `radio`, `telex`, `assistant`), and numeric `PREF=1..100`. Output sorts by `(pref, key)` and writes at most one context and one feature (`X-EVOLUTION-TTYTDD` for `textphone`) plus `TYPE=PREF` so EDS files each number in one slot while `states_phone_feature` preserves unstated features. | Partial: import preserves numeric `PREF`; output narrows to one context, one feature, and a `PREF` flag for EDS slot compatibility. |
| 2.9.2 `LOGO` | `LOGO` gives `media[*]` with `kind` set to `logo` and `uri` set from the line value. `PREF` and `TYPE` convert by section 2.3. | Input accepts `LOGO` lines parse safely while mapped fields still load, and normalized emit writes no `LOGO` lines (`logo_and_key_vcard_lines_and_server_preservation_characterization`, `key_and_logo_edge_cases_and_malformed_payloads`). The profile reads and writes `PHOTO` only (`vcard_to_card`, `card_to_vcard`, `states_media`). | Deliberate divergence: EDS has one photo slot and no logo field. |
| 2.9.3 `MEMBER` | `MEMBER` on a `KIND:group` card converts to `members[*]: true`. | On `KIND:group` (or `X-EVOLUTION-LIST:TRUE`) cards, `vcard_to_card` imports valid `MEMBER` entries into `card.members` and ignores `MEMBER` on non-group cards (`vcard4_kind_group_and_member_import_and_roundtrip`). Output normalizes group members to EDS destination `EMAIL` lines. | Partial: import maps vCard 4.0 `MEMBER` into `card.members`; export uses EDS contact list lines. |
| 2.9.4 `ORG` | `ORG` gives `organizations[*]`: name first, units after it. | The writer emits name and non-empty units. `ORG:;Unit` stands for a nameless organization. Empty values are dropped. | Match |
| 2.9.4 `ORG` | `ALTID`, `LANGUAGE`, `SORT-AS`, `TYPE` convert to organization fields. | The mapping keeps alternates as separate entries. It keeps no parameter data. | Deliberate divergence: EDS has no such fields. |
| 2.9.5 `RELATED` | `RELATED` gives `relatedTo`, keyed by the value, with `TYPE` as the relation. | The reader accepts vCard 4.0 `RELATED` (both RFC 3986 URI keys and plain person names, with comma-separated or repeated `TYPE` values) as well as Evolution and Apple plain-name related lines. `spouse`, `partner`, `manager`, and `assistant` map to their relations; other types become lowercase labels; no type gives `contact`. | Partial: import maps URI and text keys plus multiple `TYPE` values; export emits only plain-name EDS slots. |
| 2.9.5 `RELATED` | URI values and other parameters keep their meaning. | The reader imports valid URI values (`urn:uuid:...`, `mailto:...`, `https:...`) as `relatedTo` keys (`related_uri_keys_import_and_stay_off_eds_export`). The writer emits only plain-name `X-EVOLUTION-SPOUSE`, `-MANAGER`, and `-ASSISTANT` lines so URIs stay off EDS text fields while `PatchObject` preserves them on the server. | Partial: import preserves URI keys; export uses EDS's three plain-name slots. |
| 2.9.6 `TITLE`, `ROLE` | They give `titles[*]` with `kind` `title` or `role`. | The reader maps both. The default kind `title` stays unset in the card. The writer picks the property from the kind. | Match |
| 2.9.6 `TITLE`, `ROLE` | Grouped `ORG` gives `organizationId`. `ALTID` and `LANGUAGE` convert. | The mapping does not write `organizationId` or parameter data. Alternates stay separate entries. | Deliberate divergence: vCard 3.0 has no such link. |
| 2.11.1 `CATEGORIES` | `CATEGORIES` gives `keywords`. | The reader merges all lines into a set without duplicates. The writer emits one line from the sorted keys (`maps_keywords_onto_one_categories_line`). | Match |
| 2.11.1 `CATEGORIES` | `PREF` MAY order the values. | The reader ignores `PREF` and the writer does not emit it (`categories_pref_parameter_is_read_and_not_emitted`). | Deliberate divergence: `keywords` is an unordered set. |
| 2.11.2 `CLIENTPIDMAP` | `CLIENTPIDMAP` converts to `vCardProps` metadata. | Input accepts `CLIENTPIDMAP` parse-safely while mapped fields still load. The profile keeps no `vCardProps` metadata object, and normalized emit drops `CLIENTPIDMAP` lines (`clientpidmap_lines_stay_parse_safe_and_unmapped_in_eds_profile`). | Deliberate divergence: EDS has no generic extension-property channel. |
| 2.11.3 `CREATED` | `CREATED` gives `created`. | Input accepts `CREATED` parse-safely while mapped fields still load. The profile keeps no `created` field and normalized emit drops `CREATED` (`standard_vcard_properties_dropped_by_design_characterization_and_rationale`, `standard_properties_individual_variations_and_parameters`). | Deliberate divergence: contact creation time is not an EDS contact field. |
| 2.11.4 `NOTE` | `NOTE` gives `notes[*].note`. | One keyed line for each note. Empty notes are skipped in both directions. | Match |
| 2.11.4 `NOTE` | `ALTID`, `LANGUAGE`, `AUTHOR`, `AUTHOR-NAME`, `CREATED` convert to note metadata. | The reader keeps the text and drops the parameters. The writer emits the key and the text only. | Partial: text only. |
| 2.11.5 `PRODID` | `PRODID` gives `prodId`. | Input accepts `PRODID` parse-safely while mapped fields still load. The profile keeps no `prodId` field and normalized emit drops `PRODID` (`standard_vcard_properties_dropped_by_design_characterization_and_rationale`). | Deliberate divergence: exporter identity is not an EDS contact field. |
| 2.11.6 `REV` | `REV` gives `updated`. | Input accepts `REV` parse-safely while mapped fields still load. The profile keeps no `updated` field and normalized emit drops `REV` (`standard_vcard_properties_dropped_by_design_characterization_and_rationale`, `standard_properties_individual_variations_and_parameters`). | Deliberate divergence: contact revision time is not an EDS contact field. |
| 2.11.7 `SOUND` | `SOUND` gives one `media[*]` object with `kind` set to `sound` and `uri` set from the line value. `TYPE` and `PREF` convert by section 2.3. | Input accepts `SOUND` parse-safely while mapped fields still load. The profile reads and writes contact media through `PHOTO` only, so normalized emit drops `SOUND` (`sound_property_variations_audio_encodings_uris_and_fixpoint`, `standard_vcard_properties_dropped_by_design_characterization_and_rationale`). | Deliberate divergence: EDS stores contact picture media only. |
| 2.11.8 `UID` | `UID` gives `uid`. | The mapping writes `UID` from `id` (or `uid` if there is no `id`). It writes the JSContact `uid` as `X-JMAP-UID` if it differs (`uid_is_the_jmap_id_and_the_jscontact_uid_is_kept_aside`). The reader takes `uid` from `X-JMAP-UID`, else from `UID` (`an_imported_uid_becomes_the_jscontact_uid`). | Deliberate divergence: EDS finds contacts by `UID`, so `UID` holds the JMAP `id`. |
| 2.11.9 `URL` | `URL` gives `links[*].uri`. | The reader keeps punctuation in the URI and invents a key if none exists. The writer emits one keyed line for each link. | Match |
| 2.11.9 `URL` | `TYPE` and `PREF` convert. | The reader maps `TYPE` home and work to `contexts` private and work, and reads numeric `PREF=1..100` (or `TYPE=PREF`) into `Link.pref`. The writer sorts by `(pref, key)` and emits `TYPE` without `PREF` (`a_url_type_converts_to_the_link_contexts`). Links of kind `contact` have no `URL` line and are dropped. | Partial: `TYPE` and import `PREF` map; export omits `PREF`. |
| 2.11.10 `VERSION` | `VERSION` gives `vCardProps`. | The reader accepts versions 2.1, 3.0 and 4.0 and does not keep the value. The writer always emits `VERSION:3.0` (`emits_a_vcard_30_envelope`). | Deliberate divergence: EDS stores vCard 3.0. |
| 2.11.11 `X-ABLabel` | Grouped `X-ABLabel` gives `label` on the JSContact object from the same property group. | Input reads grouped `X-ABLabel` values and maps known labels to EDS contexts and features. Other labels parse-safe into `extra["label"]` on mapped objects. Output writes each custom label back in an `itemN` group (`x_ablabel_group_lines_stay_parse_safe_and_return_on_export`, `ablabel_write_back.rs`). | Mapped: a custom label survives an import, an export and a read from an empty cache. |
| 2.12.1 `KEY` | `KEY` gives one `cryptoKeys[*]` object with `uri` set from the line value. `PREF` and `TYPE` convert by section 2.3. | Both directions map inline X.509/PGP keys (`ENCODING=b`, `data:` URIs) and remote key URIs (`http`, `https`, `openpgp4fpr`, `ldap`, `ldaps`) between `KEY` and `card.crypto_keys` (`card_to_vcard`, `read_crypto_key`, `states_crypto_key`, `same_crypto_key`). Import reads `MEDIATYPE`, `TYPE`, and `PREF`; export emits vCard 3.0 `TYPE=X509|PGP;ENCODING=b` or `VALUE=uri` without `MEDIATYPE` or `PREF`. | Partial: inline and remote keys map both ways, while export drops `MEDIATYPE` and `PREF` metadata in this EDS profile. |
| 2.13.1 `CALADRURI` | `CALADRURI` gives `schedulingAddresses[*].uri`, and `PREF` converts by section 2.3. | The reader maps each valid `CALADRURI` line through `states_scheduling_address` and reads numeric `PREF=1..100` or `TYPE=PREF` into `pref` (`maps_scheduling_addresses_onto_caladruri_lines`, `scheduling_addresses_read_pref_parameters`). The writer sorts by `(pref, key)` and emits `X-EVOLUTION-CALADRURI` with a stable key, `VALUE=URI` and the URI only (`scheduling_addresses_emit_the_eds_profile_without_pref_parameters`, `scheduling_addresses_emit_in_pref_then_key_order`). | Partial: URI and import preference map, and export orders by `(pref, key)` without writing `PREF`. |
| 2.13.2 `CALURI` | `CALURI` gives `calendars[*]` with `kind` set to `calendar` and `uri` set from the line value. `PREF` and `TYPE` convert by section 2.3. | The reader maps `CALURI` into calendar entries, reads `PREF=1` and `TYPE=PREF` as `pref: 1`, and reads `MEDIATYPE` into `mediaType` (`maps_calendars_onto_the_caluri_and_fburl_lines`, `calendars_read_pref_and_media_type_parameters`). The writer emits `CALURI` with a stable key and URI only (`calendars_emit_the_eds_profile_without_pref_or_media_type_parameters`). | Partial: URI and inbound parameter mapping work, but export drops parameter metadata in this EDS profile. |
| 2.13.3 `FBURL` | `FBURL` gives `calendars[*]` with `kind` set to `freeBusy` and `uri` set from the line value. `PREF` and `TYPE` convert by section 2.3. | The reader maps `FBURL` into calendar entries, reads `PREF=1` and `TYPE=PREF` as `pref: 1`, and reads `MEDIATYPE` into `mediaType` (`maps_calendars_onto_the_caluri_and_fburl_lines`, `calendars_read_pref_and_media_type_parameters`). The writer emits `FBURL` with a stable key and URI only (`calendars_emit_the_eds_profile_without_pref_or_media_type_parameters`). | Partial: URI and inbound parameter mapping work, but export drops parameter metadata in this EDS profile. |
| 2.14 Extended properties and parameters | Extension properties and parameters follow section 2.15 conversion rules. | Input accepts extension parameters and extension properties as parse-safe metadata. Normalized emit drops both surfaces in this EDS profile (`vcardparams_extension_parameters_drop_after_parse_and_emit_in_eds_profile`, `vcardprops_extension_properties_drop_after_parse_and_emit_in_eds_profile`). | Deliberate divergence: EDS has no generic extension-property channel. |
| 2.15.1 `vCardProps` | `vCardProps` preserves vCard properties on the JSContact object as `JCardProp[]` metadata. | Input accepts extension properties parse-safely while it still maps supported fields. The profile keeps no `vCardProps` metadata object and normalized emit drops non-projected properties (`vcardprops_extension_properties_drop_after_parse_and_emit_in_eds_profile`). | Deliberate divergence: EDS has no generic extension-property channel. |
| 2.15.2 `vCardParams` | `vCardParams` preserves vCard parameters on the JSContact object that the vCard property converts to. | Input maps supported parameters into profile fields (`TYPE` into contexts or phone features, `PREF` into `pref`) and parses unknown parameters safely. The profile keeps no `vCardParams` metadata object, and normalized emit drops unknown parameters (`vcardparams_extension_parameters_drop_after_parse_and_emit_in_eds_profile`). | Partial: mapped parameters survive, generic parameter metadata does not. |
| 2.15.3 `vCardName` | `vCardName` preserves which vCard element created a JSContact object when multiple vCard properties map to one type. | The profile emits online services from mapped EDS slot properties only, and normalized output keeps no source-property identity metadata (`vcardname_source_property_identity_is_not_retained_in_eds_profile`, `grouped_property_identity_is_not_retained_in_eds_profile`). | Deliberate divergence: EDS has fixed slots and no source-property identity field. |
| 3.2.1 `JSPROP` | `JSPROP` carries JSContact properties with no direct vCard mapping. | Input parses `JSPROP` safely and keeps only fields the profile maps to EDS slots. Normalized emit writes no `JSPROP` line (`jsptr_parameter_metadata_is_not_retained_in_eds_profile`). | Deliberate divergence: EDS has no generic extension-property channel. |
| 3.3.1 `JSCOMPS` | `JSCOMPS` preserves ordered components and separators for `N` and `ADR`. | The reader maps classic `N` and `ADR` slots and ignores `JSCOMPS` metadata. The writer emits classic vCard 3.0 `N` and `ADR` lines and emits no `JSCOMPS` parameter (`jscomps_parameter_metadata_is_not_retained_in_eds_profile`). | Deliberate divergence: EDS has no ordered-component metadata field. |
| 3.3.2 `JSPTR` | `JSPTR` on `JSPROP` points to the JSContact property that owns the value. | Input accepts `JSPROP` parse-safely and keeps mapped properties only. Normalized emit drops `JSPROP` and `JSPTR` metadata in this profile (`jsptr_parameter_metadata_is_not_retained_in_eds_profile`). | Deliberate divergence: EDS has no generic extension-property channel. |
