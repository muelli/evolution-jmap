<!--
SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
SPDX-License-Identifier: AGPL-3.0-or-later
-->

# iCalendar to JSCalendar mapping

This document describes how `jmap-ical` maps the iCalendar that Evolution Data
Server (EDS) gives to a backend to a JMAP `CalendarEvent`, and back.

- iCalendar: RFC 5545, with RFC 7986 (`CONFERENCE`, `IMAGE`), RFC 9074
  (`VALARM` `UID`) and RFC 8607 (`SIZE`). `calcard` parses and writes it.
- JSCalendar: RFC 8984 and draft-ietf-calext-jscalendarbis-22 ("bis").
- JMAP for Calendars: draft-ietf-jmap-calendars-33. Its §5 defines a
  `CalendarEvent` as a bis Event.

This table shows where the code lives:

| Crate / file | Role |
| :--- | :--- |
| `jmap-ical/src/event.rs` | `event_to_ical`, `ical_to_event`, `scheduling_ical`, the `maps_*` predicates |
| `jmap-ical/src/zone.rs` | Offset in force at an instant, from the own `VTIMEZONE` of a document |
| `jmap-ical/src/freebusy.rs` | `BusyPeriod` to `VFREEBUSY` |
| `jmap-cal-sync/src/patch.rs` | Edit: turns an edited component into a `CalendarEvent/set` PatchObject |
| `jmap-cal-sync/src/lib.rs` | Create path (`save_component_with`) |
| `jmap-proto/src/calendars.rs` | The `CalendarEvent` type |

The RFC section numbers below are RFC 8984 sections, unless the text names a
bis or JMAP section.

---

## 1. Design

1. **Edits are patches, not replacements.** A `VEVENT` shows only a part of a
   JSCalendar event. A save sends a PatchObject. The PatchObject names only the
   properties in `MAPPED_PROPERTIES` (20 entries). Everything else stays on the
   server.
2. **The diff baseline is the event of the server after one round trip.**
   `patch::diff` compares the edited event with
   `ical_to_event(event_to_ical(server_event))`. It does not compare it with
   the event of the server. That baseline is exactly what Evolution showed to
   the user. The normalisation that the mapping does therefore never shows up
   as an edit. Examples of normalisation: `UTC` is read back as `Etc/UTC`,
   `INTERVAL=1` is dropped, and an unknown `status` is dropped. libical also
   trims text, removes CR, BS and FF from it, and splits a category at a
   comma. A text that comes back in that form is no edit (`through_libical`).
3. **Predicates guard properties that the mapping shows only in part.** If the
   mapping can show a property only in part, a predicate says so. The save
   then leaves that property alone. These are the predicates:
   `maps_locations`, `maps_virtual_locations`, `maps_keyword`, `maps_alerts`,
   `maps_recurrence_rule`, `maps_recurrence_override`,
   `sends_recurrence_override` and `maps_time_zone`.
4. **Map keys travel with the line.** `LOCATION`, `GEO`, `CONFERENCE`, `ATTACH`,
   `IMAGE` and `URL` carry `X-JMAP-KEY=<key>`. A `VALARM` carries the key as its RFC 9074
   §4 `UID`. A key that is not an RFC 8984 §1.4.1 `Id` (1 to 255 octets of
   `A-Za-z0-9_-`) is read as absent. A line with no usable key gets an
   invented key:
   - `l1` (location)
   - `v1, v2, ...` (conference)
   - `k1, k2, ...` (link; uploaded blob attachments use `a1, a2, ...`)
   - `a1, a2, ...` (alert)
   - `p1, p2, ...` (participant)

   An invented key skips the keys that the document already names.
5. **Unreadable means absent.** The mapping drops a value that it cannot read.
   It does not pass the value through. It does not report an error.
   `ical_to_event` fails only for a broken document or for a document with no
   `VEVENT` (section 9.3).
6. **Fixed point.** A second round trip changes nothing (section 6).

---

## 2. Property table

"In" is `ical_to_event`. "Out" is `event_to_ical`.

| iCalendar | JSCalendar | In | Out | Section |
| :--- | :--- | :--- | :--- | :--- |
| `UID` | `id` (or `uid`) | `id` | `id`, else `uid` | 3.1 |
| `X-JMAP-UID` | `uid` | yes | when `uid` is set | 3.1 |
| `SUMMARY` | `title` | yes, empty is absent | when not empty | |
| `DESCRIPTION`, `STYLED-DESCRIPTION`, `X-ALT-DESC` | `description`, `descriptionContentType` | yes, styled text beats plain; empty is absent | `DESCRIPTION` when not empty, plus `X-ALT-DESC` for non-plain `text/*` | 3.12 |
| `DTSTART` | `start`, `timeZone`, `showWithoutTime` | yes | yes | 3.2 |
| `DURATION` | `duration` | preferred | always used for the length | 3.2 |
| `DTEND` | `duration` | when no valid `DURATION` | never | 3.2 |
| `STATUS` | `status` | closed vocabulary | closed vocabulary | 3.3 |
| `TRANSP` | `freeBusyStatus` | closed vocabulary | closed vocabulary | 3.3 |
| `PRIORITY` | `priority` | 0 to 9 | 0 to 9 | 3.3 |
| `CLASS` | `privacy` | closed vocabulary | closed vocabulary | 3.3 |
| `COLOR` | `color` | CSS3 names | CSS3 names | 3.3 |
| `LOCATION` | `locations` (one entry), `mainLocationId` | yes | `mainLocationId` entry, else first named entry | 3.4 |
| `GEO` | `locations` (`coordinates`), `mainLocationId` | yes | `mainLocationId` entry, else first entry with valid coordinates | 3.4 |
| `CONFERENCE` | `virtualLocations` | every line | every entry with a URI | 3.5 |
| `X-GOOGLE-CONFERENCE` | `virtualLocations` (key `x-google-conference`) | first line with a URI | that entry | 3.5 |
| `ATTACH` | `links` | URI and binary values | other non-icon links and blob enclosures | 3.6 |
| `IMAGE` | `links` with `rel: "icon"` | yes | icon links | 3.6 |
| `URL` | `links` with `rel: "describedby"` | yes | first `describedby` link | 3.6 |
| `RELATED-TO` | `relatedTo` | every line | every entry | 3.11 |
| `CATEGORIES` | `keywords` | every line | one line | 3.7 |
| `ORGANIZER` | owner participant, `organizerCalendarAddress` | yes | first owner | 3.8 |
| `ATTENDEE` | `participants` | yes | yes | 3.8 |
| `RRULE` | `recurrenceRule` | first readable line | yes | 3.9 |
| `EXDATE` | `recurrenceOverrides` `{"excluded": true}` | yes | yes | 8 |
| `RDATE` | `recurrenceOverrides` `{}` or `{"duration": ...}` | yes | yes | 8 |
| `VEVENT` with `RECURRENCE-ID` | `recurrenceOverrides` patch | yes | yes | 8 |
| `VALARM` | `alerts` | `ACTION:DISPLAY`, `AUDIO` and `EMAIL` | display, sound and mail alerts | 7 |
| `VTIMEZONE` | `timeZones` | custom zones only | custom zones only | 4 |
| `CREATED` | `created` | no | yes | 9.1 |
| `DTSTAMP`, `LAST-MODIFIED` | `updated` | no | yes | 9.1 |
| `VERSION`, `PRODID` | | ignored | `VERSION:2.0`, own `PRODID` | 9.1 |
| `METHOD` | | ignored | only from `scheduling_ical` | 9.1 |
| `VFREEBUSY` | `BusyPeriod` | | yes | 3.10 |

The mapping does not map anything else. See section 9.2.

---

## 3. Fields

### 3.1 Identity

- `UID` carries the JMAP `id`. EDS keys its cache on `UID`. It passes the
  `UID` back to `load_component_sync` and `remove_component_sync`. Before the
  first `CalendarEvent/set`, there is no `id`. The `uid` replaces it.
- `X-JMAP-UID` carries the JSCalendar `uid`. On read, `UID` becomes `id` and
  `X-JMAP-UID` becomes `uid`.
- A detached instance carries the `UID` of the series.
- **Create:** the `UID` of a new Evolution event is a local name. It is not a
  JMAP id. `save_component_with` moves it into `uid`, unless `X-JMAP-UID`
  already set one. The identity that iTIP mail quotes therefore survives. The
  server assigns the `id`.

Tests: `uid_is_the_jmap_id_and_the_jscalendar_uid_is_kept_aside`,
`a_new_event_with_no_id_is_identified_by_its_jscalendar_uid` (`jmap-ical`),
`a_new_events_icalendar_uid_becomes_the_jscalendar_uid` (`jmap-cal-sync/tests/save.rs`).

### 3.2 Start, duration, all-day

**Reading `DTSTART`** (`read_start`):

| Value | `start` | `timeZone` | `showWithoutTime` |
| :--- | :--- | :--- | :--- |
| Date only (`20260115`, with or without `VALUE=DATE`) | `2026-01-15T00:00:00` | none (any `TZID` ignored, RFC 5545 §3.2.19) | `true` |
| Date-time ending in `Z` or `z` | local digits | `Etc/UTC` | absent |
| Date-time with `TZID` | local digits | resolved as in section 4 | absent |
| Date-time without `TZID` | local digits | none (floating) | absent |

The mapping reads a date that does not exist (month 13, 30 February, hour 25)
as no start. It accepts a leap second (`:60`).

**Writing `DTSTART`** (`dated`). `EXDATE`, `RDATE` and `RECURRENCE-ID` use the
same function. All of them therefore agree.

| Event | Written as |
| :--- | :--- |
| All-day (see below) | `DTSTART;VALUE=DATE:20260115` |
| `timeZone` is `Etc/UTC` or `UTC` | `DTSTART:20260115T130000Z` |
| Other `timeZone` | `DTSTART;TZID=<timeZone>:20260115T130000` |
| No `timeZone` | `DTSTART:20260115T130000` (floating) |

**Fractional seconds.** RFC 8984 §1.4.4 and §1.4.5 allow fractional seconds
(`.1*DIGIT`) on `LocalDateTime` and `UTCDateTime`, whereas RFC 5545 §3.3.5
`DATE-TIME` has whole-second resolution. `to_ical_date_time` and
`to_utc_date_time` truncate valid fractional seconds to whole seconds (while
still rejecting empty or non-digit fractions), so `DTSTART`, `CREATED`,
`DTSTAMP`, `LAST-MODIFIED`, `RRULE` `UNTIL`, `VTIMEZONE` `DTSTART`, `VALARM`
triggers and `ACKNOWLEDGED`, and recurrence overrides all render instead of
being dropped. Because `PatchObject` diffs against the rendered baseline, an
unrelated edit preserves the server's original fractional timestamps.

**All-day.** The mapping writes `showWithoutTime: true` as a DATE only if
RFC 5545 can hold it (`shows_without_time`). These conditions must be true:

- There is no `timeZone`.
- The start is at midnight (an all-zero fraction such as `.000` counts as
  midnight; a non-zero fraction such as `.500` does not).
- The duration is whole days (or there is no duration).
- An `UNTIL` is at midnight (with no non-zero fraction).
- The written rule has no `BYHOUR`, `BYMINUTE` or `BYSECOND`.
- Every override is at midnight (with no non-zero fraction) with whole-day
  lengths and has no zone of its own.

If one condition is false, the mapping writes the event as a timed event. The
diff baseline loses the flag in the same way. A save therefore does not clear
the flag on the server.

**Duration.**

- Out: the mapping always writes `DURATION`. It never writes `DTEND`.
- In: the mapping uses `DURATION` if it is a valid length. Otherwise it uses
  `DTEND - DTSTART`.
- `stated_duration` accepts `P[nW][nD][T[nH][nM][nS]]`. Each unit can occur at
  most once, in that order, in either case. The function drops a leading `+`
  and leading zeros. It writes any length with only zeros as `PT0S`. It refuses
  a negative length (RFC 8984 §1.4.6 has none).
- For timed `DTSTART` and `DTEND` (and `RDATE;VALUE=PERIOD` with two
  date-times), the mapping resolves each endpoint's UTC offset from `Z`,
  `Etc/UTC`, or the document's `VTIMEZONE` observances (following RFC 5545
  §3.3.5 for repeated and skipped local times) and subtracts the two UTC
  instants. When the two offsets differ (across a daylight-saving transition or
  across different time zones), the mapping writes an exact `PT...` duration
  with hours, minutes and seconds only, because RFC 8984 §1.4.6 treats `D` as
  nominal calendar days rather than 24 exact hours. When both offsets are equal
  (or for `VALUE=DATE`, floating times, or a `TZID` with no `VTIMEZONE` in the
  document), whole days become `nD` and the rest becomes `TnHnMnS`. A
  difference of zero or less gives no duration.

Example: `01:00` to `04:00` on 25 October 2026 in `Europe/Berlin` (with its
`VTIMEZONE`) is read as `PT4H` (`dst_transition_spanning_export.ics`). A
multiday timed event from `2026-10-24T10:00` to `2026-10-26T10:00` in
`Europe/Berlin` is read as `PT49H`, not `P2DT1H`. A `DTEND` in a different zone
than `DTSTART` produces the exact elapsed duration when both zones have
`VTIMEZONE` definitions (or UTC). Evolution's calendar backend embeds
`VTIMEZONE` definitions for all referenced zones before parsing, so an
unrelated edit that rewrites `DURATION` as `DTEND` keeps the server's exact
duration.

Remaining limitation: if a standalone `.ics` file names a non-UTC `TZID` with
no matching `VTIMEZONE` component, the mapping has no external timezone
database and falls back to wall-clock subtraction.

Tests: `an_events_length_may_arrive_as_a_dtend_instead_of_a_duration`,
`a_duration_wins_over_a_dtend_that_contradicts_it`,
`an_all_day_event_the_date_form_cannot_hold_stays_a_date_time`,
`utc_is_spelled_with_a_trailing_z_and_no_tzid`,
`differential_oracle_dst_transition_spanning_event_duration_and_roundtrip_stability`,
`jmap-ical/tests/duration_dst.rs`,
`jmap-ical/tests/fractional_seconds.rs`,
`unrelated_edit_that_rewrites_duration_as_dtend_across_dst_preserves_server_duration`
and
`event_with_fractional_timestamps_loads_preserves_on_unrelated_edit_and_saves_alert_edit`
(`jmap-backend-cal/tests/ops.rs`).

### 3.3 Closed vocabularies

The mapping drops values outside each table in both directions. On read, it
ignores the case (RFC 5545 §3.1 makes enumerated values case-insensitive).

| JSCalendar | iCalendar | Notes |
| :--- | :--- | :--- |
| `status`: `confirmed`, `tentative`, `cancelled` | `STATUS`: `CONFIRMED`, `TENTATIVE`, `CANCELLED` | |
| `freeBusyStatus`: `busy`, `free` | `TRANSP`: `OPAQUE`, `TRANSPARENT` | Both formats default to busy/opaque. An absent value is therefore written as no line. |
| `priority`: 0 to 9 | `PRIORITY`: 0 to 9 | Same meaning (0 undefined, 1 highest). 0 is written as `PRIORITY:0`. |
| `privacy`: `public`, `private`, `secret` | `CLASS`: `PUBLIC`, `PRIVATE`, `CONFIDENTIAL` | `public` is written although it is the default, because Evolution writes `CLASS` on every save. `CLASS:secret` is not read as `secret`. |
| `color`: the 147 CSS3 colour names | `COLOR`: the same names | The case stays. RFC 7986 §5.9 admits only these names. A hexadecimal `color` (RFC 8984 §4.2.11) is not written, and the save keeps it on the server. |

Evolution writes `CLASS` on every save. The first save of an event that has no
`privacy` therefore sends `privacy: "public"` once. That value is the default.
The write changes nothing.

A server `privacy` outside the three values (for example a vendor value) has no
`CLASS` line, and Evolution shows it as public. A save keeps that value when the
component states `CLASS:PUBLIC` or no `CLASS`, on the series and on each
occurrence. Only `PRIVATE` or `CONFIDENTIAL` replaces it.

### 3.4 Locations (`LOCATION`)

RFC 5545 §3.6.1 allows one `LOCATION` for each `VEVENT`. JSCalendar has a map.

- Out: the mapping prefers the entry named by `mainLocationId` when it has a
  non-empty `name`, else writes the first entry in key order that has a
  non-empty `name`, as `LOCATION;X-JMAP-KEY=<key>:<name>`. Detached recurrence
  instances inherit `mainLocationId` from the series.
- In: one entry `{"@type": "Location", "name": ...}` under the `X-JMAP-KEY`, or
  `l1`.
- `maps_locations` is true if the map has at most one entry. The entry must
  have a non-empty key. It must be an object whose `name` is absent or a
  string.
- Save (`diff_locations`): the save renames the entry of the server in place
  (`locations/<key>/name`). The key comes from the event of the server. If the
  user clears the name, the save removes the whole property when the entry held
  only `name` and `@type`. Otherwise it removes only the name. A first location
  writes the whole property (RFC 8620 §5.3 requires the parent path to exist).

- `GEO` (RFC 5545 §3.8.1.6) and `coordinates` (RFC 8984 §4.2.5, a `geo:`
  URI, RFC 5870): out, the entry named by `mainLocationId` when its
  `coordinates` is a `geo:` URI in range, else the first entry in key order
  with readable `coordinates`, gives `GEO;X-JMAP-KEY=<key>:<lat>;<lon>`.
  Altitude and URI parameters have no `GEO` form and are left out. In, a `GEO`
  in range becomes the `coordinates` of the entry its `X-JMAP-KEY` names, else
  of the `LOCATION` entry, else of a new entry with only `coordinates`.

Lossy: the mapping does not draw `description`, `locationTypes`,
`relativeTo`, `timeZone` and every location other than the drawn entry. They
stay on the server, because the save patches only the name and the
coordinates (`locations/<key>/coordinates`). A save keeps a server altitude
when the user does not move the pin. A `GEO` on an event with no place writes
the whole property.

### 3.5 Virtual locations (`CONFERENCE`)

- Out: one line for each entry whose `uri` is a URI (scheme, `:`, something
  after it, no whitespace):
  `CONFERENCE;VALUE=URI;FEATURE=<...>;LABEL=<name>;X-JMAP-KEY=<key>:<uri>`.
  RFC 7986 §5.11 requires `VALUE=URI`.
- `features` (RFC 8984 §4.2.6) and `FEATURE` (RFC 7986 §6.3) share seven
  values: `audio`, `chat`, `feed`, `moderator`, `phone`, `screen`, `video`. The
  mapping writes them in that order. It drops other values.
- In: every `CONFERENCE` line. The mapping reads only the property name
  `CONFERENCE`. `LABEL` becomes `name`.
- Google Calendar writes the Google Meet link on an `X-GOOGLE-CONFERENCE`
  line. In: the first such line with a URI becomes the entry
  `x-google-conference`. If a `CONFERENCE` line with no key has the same URI,
  that line gets the key, and the two lines are one entry. If a `CONFERENCE`
  line with a key has the same URI, the mapping adds no entry.
- Out: the entry `x-google-conference` also gets an
  `X-GOOGLE-CONFERENCE:<uri>` line. Other entries do not, also when their URI
  is a Google Meet link.
- `maps_virtual_locations` is true if every entry has these items:
  - a non-empty key
  - a drawable `uri`
  - a string `name` (or none)
  - only known `features`, set to `true`
- Save (`diff_virtual_locations`): the save patches `virtualLocations/<key>/uri`,
  `/name` and `/features` of the entries that the server holds. The save does
  not read a line that disappeared as a deletion. Evolution has no UI for
  conferences and can drop the line. The save does not create a line under a
  key that the server does not hold. The create path writes the whole
  property.

Lossy: the mapping does not draw `description`. It stays on the server.

### 3.6 Links (`ATTACH`, `IMAGE`, `URL`)

RFC 8984 §4.2.7 keeps one `links` map. iCalendar splits it in three:

| Link | Written as |
| :--- | :--- |
| `rel: "icon"` | `IMAGE;VALUE=URI;DISPLAY=<display>;FMTTYPE=<type>;X-JMAP-KEY=<key>:<href>` (RFC 7986 §5.10) |
| `rel: "describedby"` (first `href` entry) | `URL;X-JMAP-KEY=<key>:<href>` (RFC 5545 §3.8.4.6; draft-ietf-calext-jscalendar-icalendar §2.3.43, §3.4) |
| `blobId` link | `ATTACH;ENCODING=BASE64;VALUE=BINARY;FILENAME=<title>;FMTTYPE=<type>;SIZE=<size>;X-JMAP-KEY=<key>:<base64>` (RFC 5545 §3.8.1.1; stored to local cache by EDS) |
| anything else | `ATTACH;FMTTYPE=<type>;SIZE=<size>;X-JMAP-KEY=<key>:<href>` (RFC 5545 §3.8.1.1; `URI` is the default value type) |

- RFC 5545 §3.6.1 allows at most one `URL` per `VEVENT`. If an event holds more than
  one `rel: "describedby"` link, only the first valid `href` entry in key order is
  written as `URL`; any later one falls back to `ATTACH`. `URL` carries no `FMTTYPE`,
  `SIZE` or `DISPLAY` parameters.
- For `href`-only links, `href` must be a URI. Otherwise the mapping does not write the link.
- For `blobId` links, `jmap-cal-sync` downloads each blob and embeds it as an inline binary
  `ATTACH` with `FILENAME` (sanitized from `title`, falling back to `attachment.dat`), `FMTTYPE`,
  `SIZE`, and `X-JMAP-KEY`. On read, `jmap-backend-cal` and `ECalMetaBackend` store inline binary
  attachments to local cache files with `e_cal_meta_backend_store_inline_attachments_sync` so
  Evolution displays them.
- EDS makes the path of the cache file from the event id and `FILENAME`, with `_` for each
  unsafe or unprintable byte. If two files of an event would get one path, `FILENAME` of
  each gets the end of its link key (`scan (a1).pdf`). A `FILENAME` that makes the path
  component longer than 255 bytes is cut before its extension. In both cases `X-JMAP-TITLE`
  holds the sanitized `title`. The edit base keeps `X-JMAP-TITLE`, so a save does not rename the link.
- The mapping writes `FMTTYPE` only for a bare `type/subtype` that consists of
  RFC 6838 §4.2 restricted-name characters. It omits a type with parameters
  (`text/plain; charset=utf-8`).
- The mapping writes `SIZE` (RFC 8607 §4.1) only for a non-negative integer.
- `DISPLAY` values: `badge`, `graphic`, `fullsize`, `thumbnail` (RFC 7986 §6.1).
  The mapping accepts `display` as a string or as a bis set and writes every
  known set member in that order (`DISPLAY=BADGE,GRAPHIC`).
- In:
  - every `ATTACH`, `IMAGE` and `URL` with a non-local URI value (`IMAGE` gives
    `rel: "icon"` and reads every known comma-separated or repeated `DISPLAY`
    token into `display`; `URL` gives `rel: "describedby"` and ignores
    `FMTTYPE`, `SIZE` and `DISPLAY`; `SIZE` and `FILENAME` (or
    `X-APPLE-FILENAME` fallback, into `Link.title`, RFC 8607 §4.2) are read
    only on `ATTACH`; keys are `X-JMAP-KEY` or `k1, k2, ...`).
  - inline binary `ATTACH` (`VALUE=BINARY;ENCODING=BASE64`), including local `file:`
    attachments inlined by `e_cal_meta_backend_inline_local_attachments_sync` on save
    and binary `ATTACH` lines from received invitations. `jmap-cal-sync` uploads each
    new file as a JMAP blob and writes a `links` entry with `blobId`, `contentType`
    (from `FMTTYPE`, filename extension, or content sniffing), `size`, `title` (from
    `FILENAME` or `X-APPLE-FILENAME`, sanitized), and `rel: "enclosure"` (RFC 8984 §4.2.7).
    An upload exceeding `maxSizeUpload` fails the save with an error instead of dropping
    the attachment silently.
  - the files of a detached `RECURRENCE-ID` instance. An override gets `links/<key>` for each
    file that the user adds to the occurrence, and `null` at that path for each file of the series
    that the user removes from it. The occurrence keeps all other files of the series. If the series
    has no links, the override has the whole `links` property, because a path needs a parent
    (RFC 8984 §1.4.9). An occurrence whose override does not name `links` shows no file in EDS.
- The mapping still drops un-inlined `file:` URIs (such as paths refused by EDS's local
  inline filter) and `data:` URIs on read so local paths are never sent to the server.
- Save:
  - For `href`-only links (`diff_links`): writes only `links/<key>/href` when the server's
    entry under that key has the same `href` from which the line was drawn. It does not
    write `contentType`, `size` or `rel` back, does not delete missing `href` links, and
    does not create unknown `href` keys.
  - For the `URL` line (`diff_web_page`): Evolution has a "Web Page" field, so the save
    finds the server's `describedby` entry by the shown address, not by the key.
    A changed address writes `links/<key>/href`. A removed line removes that entry,
    or `links` with its last entry. A new line adds a `describedby` link.
  - For `blobId` file attachments (`attachments::patch_attachments`): matches unchanged
    attachments by `(X-JMAP-KEY, bytes, title)` first and then by `(bytes, title)`. EDS
    strips all parameters except `FILENAME` when caching and re-inlining local files, so
    the key and the title come from the file of the edit base with the same bytes and
    `FILENAME`. A file that the user changed in the cache is a new file with the title of
    the old one. The save uploads only new files, and patches `links/<key>: null` when the
    user removes an attachment that was present in the edit base. Each file in the edit base
    removes at most one server file, so a second copy that another client added stays.
    An edit with no base removes no server file, because a failed download can leave a
    file out of the copy in Evolution. A received change with no base removes the
    files that it does not hold.

Lossy: for `href`-only links, the mapping does not map `title`, `cid`, or the `FILENAME`
parameter (RFC 8607 §4.2). For `blobId` file attachments, `title` round-trips through
`FILENAME` while `cid` is not mapped.

### 3.7 Keywords (`CATEGORIES`)

- Out: one `CATEGORIES` line with every tag that `maps_keyword` accepts, in
  sorted order. If no tag is drawable, the mapping writes no line.
- `maps_keyword` refuses these tags: a value other than `true`, an empty tag,
  a tag with only whitespace, and a tag that contains CR.
- In: every `CATEGORIES` line, split on commas. The mapping trims each tag and
  collapses consecutive spaces or tabs. It drops empty tags. Duplicates
  collapse. Normalising whitespace on the first read gives the same result as
  the unfolding tokenizer of `calcard` on the second read. The round trip is
  therefore a fixed point.
- Save (`diff_keywords`): the save patches each changed tag by its key. It does
  not touch a tag that the line could not show. A save therefore never deletes a
  tag that the user did not see. A removed tag removes each key of the server
  that has the same text after the whitespace is normalised.

### 3.8 Participants (`ORGANIZER`, `ATTENDEE`)

**Out** (`drawn_participants`, numeric `p1, p2, ...` order then map order):

- Invented `p1, p2, ...` keys sort numerically before other keys so events with
  ten or more participants keep document order across round trips.
- The address of a participant is `calendarAddress`, else `sendTo.imip`. It
  must be a URI. Otherwise the mapping does not write the participant.
- The first participant with the role `owner` gets
  `ORGANIZER;CN=<name>;SENT-BY=<sentBy>:<address>`.
  - An owner with no other role that the table below can write gets only that
    line.
  - An owner with another role also gets an `ATTENDEE` line.
- Every other participant gets
  `ATTENDEE;CN;CUTYPE;ROLE;PARTSTAT;RSVP=TRUE;SENT-BY;DELEGATED-FROM;DELEGATED-TO;MEMBER:<address>`.
  The mapping writes each parameter only if it is known.

| JSCalendar | iCalendar |
| :--- | :--- |
| `roles` (first match wins): `chair`, `informational`, `optional`, `required`, `attendee` | `ROLE`: `CHAIR`, `NON-PARTICIPANT`, `OPT-PARTICIPANT`, `REQ-PARTICIPANT`, `REQ-PARTICIPANT` |
| `role` (jscalendarbis-25 §3.4.6): `chair`, `informational`, `optional`, other values | `ROLE`: `CHAIR`, `NON-PARTICIPANT`, `OPT-PARTICIPANT`, `REQ-PARTICIPANT` |
| `kind`: `individual`, `group`, `resource`, `location` | `CUTYPE`: `INDIVIDUAL`, `GROUP`, `RESOURCE`, `ROOM` |
| `participationStatus`: `needs-action`, `accepted`, `declined`, `tentative`, `delegated` | `PARTSTAT`: same words, upper case |
| `expectReply: true` | `RSVP=TRUE` |
| `name` (not empty) | `CN` (trailing backslashes trimmed so libical keeps the closing quote and delimiter; an unedited guest stays unchanged on save) |
| `sentBy`: one email address | `SENT-BY="mailto:<address>"`, percent-encoded (RFC 6068 §2) |
| `delegatedFrom`, `delegatedTo`, `memberOf`: URI sets (or RFC 8984 1.0 participant ids resolved via `participants`) | `DELEGATED-FROM`, `DELEGATED-TO`, `MEMBER`: quoted comma-separated URI lists on `ATTENDEE` in sorted order (RFC 5545 §3.2.4, §3.2.5, §3.2.11) |

jscalendarbis-25 §3.4.6 replaces `roles` by `isOwner` and `role`.
`participant_roles` reads both forms as one set of roles. If a participant has
both, `isOwner` and `role` win. An owner with no `role` and no `roles` also gets
an `ATTENDEE` line only if it has `participationStatus`, `expectReply` or `kind`.

`SENT-BY` (RFC 5545 §3.2.18) names the calendar user that acts for the
participant, for example a delegate who answers for a guest (RFC 5546 §3.2.3).
RFC 5545 §3.2.18: "The parameter value MUST be a mailto URI". JSCalendar has
`sentBy` as an email address (RFC 8984 §4.4.6, bis §3.4.6).
draft-ietf-calext-jscalendar-icalendar-32 §2.3.4 converts the two: "If that URI
is a "mailto" URI [RFC6068] that contains exactly one "addr-spec" and no header
fields, [...] then the SENT-BY parameter converts to the "sentBy" property".
Its §3.6 converts back: "The "sentBy" property converts to a SENT-BY parameter
with a "mailto" URI value". Stalwart 1.2.3 copies a stored `sentBy` into the
`REPLY` it sends. Thus the mapping converts both directions.

**In** (`read_participants`, `read_organizer`):

- `ORGANIZER` becomes `organizerCalendarAddress` and a participant with
  `roles: {"owner": true}`. Its `SENT-BY` becomes the `sentBy` of that
  participant (draft §2.3.27, §3.6). The event-level `sentBy` (bis §3.4.5) is
  not mapped. An `ATTENDEE` with the same address (compared
  case-insensitively) merges into that participant.
- An event with no `ORGANIZER` gets no owner and no `organizerCalendarAddress`.
  Stalwart 1.2.1 adds the account as owner and organizer when such an event has
  guests. The server keeps them also after an update that removes them, so the
  next read shows the account as `ORGANIZER`.
- Each `ATTENDEE` becomes a participant with `calendarAddress` (never the
  reserved `sendTo`), `name`, `kind`, `participationStatus`, `expectReply`,
  `sentBy`, `delegatedFrom`, `delegatedTo`, and `memberOf`.
  The mapping sets each of them only if it is readable. Whitespace in `CN`
  is trimmed and consecutive spaces or tabs collapse to match calcard's unfolding
  tokenizer rules. Non-URI, `data:`, and quote-containing values in
  `DELEGATED-FROM`, `DELEGATED-TO`, and `MEMBER` are dropped; duplicate
  `ATTENDEE` lines for the same address merge their URI sets.
- Roles:
  - `REQ-PARTICIPANT`, no `ROLE`, or an unknown `ROLE` gives
    `{"attendee": true}`.
  - `OPT-PARTICIPANT` gives `attendee` and `optional`.
  - `CHAIR` gives `attendee` and `chair`.
  - `NON-PARTICIPANT` gives `{"informational": true}`.

  The writer draws each `ROLE` from these sets. The round trip is therefore
  stable.
- The mapping drops a `SENT-BY` that is not a `mailto` URI with one address
  and no headers, and a `sentBy` that is not one email address.
- The mapping removes Unicode spaces around the address. It then drops a line whose
  value is not a URI and not one email address.
  An `ATTENDEE` whose value is a bare email address (no `mailto:`) reads as
  that address with `mailto:` added; `ORGANIZER` still needs a URI. The keys
  are `p1, p2, ...` in document order, organizer first. No `X-JMAP-KEY` is on
  these lines. The mapping matches guests by address.

**Save** (`diff_participants`): `participants` and `organizerCalendarAddress`
are both in `MAPPED_PROPERTIES`.

- The save matches each guest by address to the own entry of the server. It
  patches only the members that an `ATTENDEE` line shows
  (`participants/<key>/<member>`). `sendTo`, `invitedBy` and the scheduling
  members therefore stay. For an owner with no `ATTENDEE` line, it patches
  only `name` and `sentBy`, which the `ORGANIZER` line shows.
- The save compares roles as servers normalise them (section 10). It writes
  changed roles whole. It keeps the roles that no `ROLE` can spell.
  It also keeps the `owner` role of a second owner. Only the first owner gets
  the `ORGANIZER` line, so a second owner shows as a plain `ATTENDEE`.
- The mapping writes `roles`. The client adds `isOwner` and `role` to each
  `CalendarEvent/set` (section 10).
- An added guest gets a `pN` key that the server does not use. The save removes
  a removed guest by key. The save leaves alone an address that the server
  files under several keys.

Not mapped: `DIR`,
`SCHEDULE-AGENT`, `SCHEDULE-STATUS` and `SCHEDULE-FORCE-SEND`, and `sendTo`
methods that are not iMIP.

Sending invitations is not part of the mapping. See `MEETING-SCHEDULING.md`.

Tests: `the_guest_list_of_a_meeting_is_read_back_as_participants`,
`each_role_reads_back_as_the_set_that_draws_it`, `jmap-ical/tests/sent_by.rs`,
`jmap-ical/tests/delegation_and_import.rs`, `jmap-ical/tests/participant_forms.rs`;
`jmap-cal-sync/tests/participants.rs`.

### 3.9 Recurrence rule (`RRULE`)

bis §3.3.3 has one `recurrenceRule`. RFC 8984 §4.3.3 had a `recurrenceRules`
array. `jmap-proto` models the singular form. The mapping reads only the first
readable `RRULE`. It drops further lines. Evolution writes one line.

| Part | JSCalendar | Written when |
| :--- | :--- | :--- |
| `FREQ` | `frequency` | always; a rule with no frequency is not written |
| `COUNT` | `count` | set and positive (`>= 1`); `0` refuses the whole rule |
| `UNTIL` | `until` | set and writable (section 5) |
| `INTERVAL` | `interval` | positive (`>= 1`) and not 1; `0` refuses the whole rule |
| `BYSECOND` / `BYMINUTE` / `BYHOUR` | `bySecond` / `byMinute` / `byHour` | values in 0..60 / 0..59 / 0..23 |
| `BYDAY` | `byDay` (NDay) | every token is a weekday; ordinal non-zero and only with `MONTHLY`/`YEARLY` |
| `BYMONTHDAY` | `byMonthDay` | values in -31..-1, 1..31; not with `WEEKLY` |
| `BYYEARDAY` | `byYearDay` | values in -366..-1, 1..366; not with `DAILY`/`WEEKLY`/`MONTHLY` |
| `BYWEEKNO` | `byWeekNo` | values in -53..-1, 1..53; `YEARLY` only |
| `BYMONTH` | `byMonth` | `1` to `12` without leading zero; leap months (`5L`) refused |
| `BYSETPOS` | `bySetPosition` | values in -366..-1, 1..366; only beside another written `BY` part |
| `WKST` | `firstDayOfWeek` | lowercase two-letter day; `mo` is not written |
| `RSCALE` | `rscale` | read lowercased; not written (defaults `"gregorian"` only) |
| `SKIP` | `skip` | read lowercased; not written (defaults `"omit"` only) |

- The mapping writes each `BY` part whole or not at all. If it drops one value
  of a part, the rule describes a different recurrence.
- The parts follow the order of libical (`COUNT` and `UNTIL` before
  `INTERVAL`, time parts before day parts). A rule that comes back from the
  cache of EDS therefore compares equal. The mapping omits `WKST=MO` and
  `INTERVAL=1`, because libical drops them.
  `jmap-backend-cal/tests/marshal.rs` measures this.
- `count` includes a start that the rule does not give (RFC 8984 section 4.3.3), for
  example a Monday with a rule for each Tuesday. EDS does not include it in `COUNT`.
  For such a series, the row in EDS thus has the last occurrence as `UNTIL`. A
  `COUNT` that a client of EDS saves becomes a `count` that is one more. A received
  message keeps its number. For a zone such as `Etc/GMT-5`, which EDS shows as UTC,
  the row has a `COUNT` that is one less. Tests:
  `jmap-backend-cal/tests/start_off_rule.rs`.
- `maps_recurrence_rule` is false in these cases: `rscale` is set to anything
  other than canonical `"gregorian"`, `skip` is set to anything other than
  canonical `"omit"`, `interval` or `count` is `0`, the rule has unmodeled
  members or an unwritable `UNTIL`, or the rule has a `BY` part that the writer
  would omit. The mapping still writes a writable rule that it refuses (such as
  one with non-Gregorian `rscale` or non-omit `skip`), as far as possible; rules
  with `interval: 0`, `count: 0`, or an unwritable `UNTIL` are not written at
  all.
- In: `parse_ical` preserves the raw unfolded `RRULE` value so parser coercions
  do not drop `COUNT=0` or `INTERVAL=0` or negate negative numbers. The mapping
  reads `RSCALE` and `SKIP` (lowercased) into `rscale` and `skip` so non-default
  values are preserved on read and refused by `maps_recurrence_rule` rather than
  silently becoming Gregorian. Unknown parts are dropped. The mapping keeps an
  unreadable token in a form that the writer refuses (`0` for `COUNT`,
  `INTERVAL`, and day numbers, `u32::MAX` for time parts, the raw string for
  `UNTIL`, and the whole token for `BYDAY`). The save therefore sees the rule as
  partly shown and does not narrow it or turn a bounded series into an infinite
  one. `FREQ` must be one of the seven frequencies. A malformed `UNTIL` is kept
  verbatim and does not stop later parts from being parsed.
- Save: an edit replaces `recurrenceRule` whole. It leaves the rule alone if
  the rule of the server or the edited rule fails `maps_recurrence_rule`. A
  create with such a rule fails with `SyncError::Unsendable`. Filing one
  occurrence or a corrupted Gregorian series where the user asked for a
  different rule would be worse.

Tests: `jmap-ical/tests/rrule_fidelity.rs`, `jmap-backend-cal/tests/ops.rs`.

### 3.10 Free/busy (`VFREEBUSY`)

`busy_periods_to_vfreebusy` renders the busy periods of `Principal/getAvailability`
(JMAP Calendars §2.2) as the bare `VFREEBUSY` that `get_free_busy_sync` of EDS
expects:

- It writes `DTSTART` and `DTEND` from the requested window.
- It writes `ATTENDEE:mailto:<address>`. The mapping adds `mailto:` unless it
  is present (compared case-insensitively).
- It writes one `FREEBUSY;FBTYPE=<type>:<start>/<end>` for each period, in the
  order given. The mapping does not clip periods to the window.
- `busyStatus` `tentative` becomes `BUSY-TENTATIVE`. `unavailable` becomes
  `BUSY-UNAVAILABLE`. Anything else becomes `BUSY`.
- The mapping truncates fractional seconds. A window or period that the
  mapping cannot read causes a refusal of the whole component (`None`). No
  time is therefore shown as free by mistake.
- There is no `UID` or `DTSTAMP`, as in `ecmb_get_free_busy_sync`.

Tests: `jmap-ical/tests/freebusy.rs`.

### 3.11 Relations (`RELATED-TO`)

RFC 5545 §3.8.4.5 `RELATED-TO` maps to and from JSCalendar `relatedTo`
(RFC 8984 §1.4.10 and §4.1.3; draft-ietf-calext-jscalendar-icalendar §2.3.32),
carried in `CalendarEvent.extra["relatedTo"]` so it serializes as top-level
`relatedTo` on the wire:

- Out (`drawn_related_to`):
  - One `RELATED-TO;RELTYPE=<TYPE>:<uid>` line per `true` relation type in
    sorted order, uppercase. RFC 5545 §3.8.4.5 allows at most one `RELTYPE`
    parameter per line, so multiple relation types for one UID emit multiple
    lines.
  - When `relation` is absent or empty (`{}`), the mapping emits a bare
    `RELATED-TO:<uid>`.
  - Only `RELTYPE` tokens matching RFC 5545 §3.2.15 (`iana-token` or `x-name`:
    ASCII alphanumerics and `-`) are written. Entries with empty UIDs, control
    characters, non-object values, or a non-empty `relation` with no writable
    `true` tokens are omitted so libical never rejects the component.
- In (`read_related_to`):
  - Every `RELATED-TO` line directly on the `VEVENT` (not inside `VALARM`) with
    default `VALUE=TEXT`, `VALUE=UID` or `VALUE=URI` (RFC 9253 §9.1), a
    non-empty UID and no control characters.
  - Valid `RELTYPE` parameter values are lowercased and merged per UID into
    `{"@type": "Relation", "relation": {...}}`.
  - A line with no `RELTYPE` parameter omits `relation`
    (draft-ietf-calext-jscalendar-icalendar §2.3.32). A line whose explicit
    `RELTYPE` parameters are all invalid is dropped rather than read as an
    implicit parent relation.
- Save: the create path (`.ics` imports and invitations) sends `relatedTo` to
  the server. Updates do not patch `relatedTo`, so server-side relation graphs
  stay intact across edits in Evolution.

Tests: `jmap-ical/tests/related_to.rs`, `libical_keeps_related_to_with_reltype`
in `jmap-backend-cal/tests/marshal.rs`.

### 3.12 Styled descriptions (`STYLED-DESCRIPTION` and `X-ALT-DESC`)

RFC 8984 §4.2.2 stores rich event bodies in `description` alongside a `text/*`
media type in `descriptionContentType` (default `"text/plain"`), carried in
`CalendarEvent.extra["descriptionContentType"]` so it serializes at the top
level on the wire:

- In (`read_description`):
  - Precedence: (1) non-derived RFC 9073 §6.5 `STYLED-DESCRIPTION` with
    explicit `VALUE=TEXT` and a valid non-`text/plain` `text/*` `FMTTYPE`;
    (2) `X-ALT-DESC` (Evolution and Outlook) with default/absent or `TEXT`
    `VALUE` and a valid non-`text/plain` `text/*` `FMTTYPE`; (3) standard
    `DESCRIPTION` as plain text (no `descriptionContentType`); (4) plain or
    derived `STYLED-DESCRIPTION` (`VALUE=TEXT`) or `text/plain` `X-ALT-DESC`
    only when `DESCRIPTION` is absent.
  - Per RFC 9073 §6.5, `STYLED-DESCRIPTION` defaults to `VALUE=URI`, so lines
    without `VALUE=TEXT` (including `VALUE=URI` and `VALUE=BINARY`) are not
    read as inline descriptions.
  - Non-`text/*` `FMTTYPE` values (such as `application/pdf` or `image/png`)
    and empty bodies are ignored without dropping `DESCRIPTION`. Valid
    `text/*` media types are lowercased, and `"text/plain"` omits
    `descriptionContentType`.
- Out (`vevent_of_with_attachments` and `description_content_type`):
  - When `description` is non-empty, the mapping always writes `DESCRIPTION`.
  - When `descriptionContentType` is a valid non-`text/plain` `text/*` media
    type (accepting optional RFC 8984 §4.2.2 parameters as long as any
    `charset` parameter is `utf-8` and no control characters appear), the
    mapping also writes `X-ALT-DESC;FMTTYPE=<type/subtype>:<description>` so
    Evolution renders HTML in its preview pane and removes `X-ALT-DESC` if the
    user edits the description in plain-text mode.
  - `STYLED-DESCRIPTION` is never written on output, because libical 3.0 turns
    it into `X-LIC-ERROR` and Evolution does not clear `STYLED-DESCRIPTION`
    when editing `DESCRIPTION`.
  - Plain text (`text/plain` or absent), invalid media types, non-UTF-8
    charsets, and empty descriptions emit no `X-ALT-DESC`.
- Save: the create path (`.ics` imports, invitations, and Evolution Markdown
  descriptions) sends both `description` and `descriptionContentType` to the
  server. `description_content_type` normalizes the media type for sync
  comparison.
- Update (`jmap-cal-sync`): a save that changes the description also sends the
  type that the component states, or `null` for plain text. Evolution's plain
  text editor removes `X-ALT-DESC` on every save, so a save that does not change
  the description keeps the server's type.

Tests: `jmap-ical/tests/styled_description.rs`, `jmap-backend-cal/tests/ops.rs`,
`jmap-cal-sync/tests/description_type.rs`.

### 3.13 Unmodeled properties (`COMMENT` and unknown `X-`)

`COMMENT` (RFC 5545 §3.8.1.4) and `X-` properties this mapping does not model
elsewhere have no RFC 8984 member of their own. The JSCalendar to iCalendar
draft gives the Event object an `iCalendar` member for exactly this (§5.1,
Appendix A.1.2.4), the same mechanism the Alert's own member uses for a
reminder's text (section 7.2). A live check shows Stalwart stores and returns
it, so the mapping keeps them in `CalendarEvent.extra["iCalendar"]` rather than
dropping them.

- In (`read_passthrough`): every top-level `COMMENT` and valid RFC 5545 `x-name`
  (`X-` followed by one or more ASCII letters, digits, or `-`) entry the
  mapping does not already read elsewhere (`X-JMAP-UID`, `X-JMAP-KEY`,
  `X-LIC-LOCATION`, `X-APPLE-FILENAME`, `X-ALT-DESC`, `X-GOOGLE-CONFERENCE`)
  becomes one `[name, {}, kind, value]` entry, in document order; `kind` is
  `"text"` for `COMMENT` and `"unknown"` for an `X-` name, as jCal (RFC 7265
  §3.4) states an extension property's type. Parameters on the original line
  are not carried: the entry's `params` is always `{}`.
- Out (`drawn_passthrough`): only an entry with empty `params`, a `text` or
  `unknown` kind, and a name this sweep itself would read is drawn; any other
  shape, including a name the mapping writes some other way (such as
  `DTSTART`), is not, so a forged or hand-edited member cannot restate event
  data through a back door.
- Stalwart leaves this member out of a `CalendarEvent/get` with `properties`
  null, the same quirk as the Alert's member (section 7.2). `event_get` does
  not ask again for it: every event can have one, so a second get doubles
  each call, and `state_on_every_call.rs` sets a limit on calls. Thus an
  event that comes without the member keeps the lines that EDS shows:
  - After a create, the component shows the lines of the created event.
  - After an edit, the component shows the lines that the server keeps.
    An edit with no base shows no lines.
  - A refresh, a full listing and a load keep the lines of the cached
    component if the server copy with those lines gives the same component.
    If the server copy changed, the lines can have changed with it. The
    component then shows only what the server sent.
- An edit that changes the drawn lines gets the member with a second get
  that names it. The patch sends the whole member: the entries that are not
  drawn, then the edited lines. If no entry stays, the patch sends `null`.
  If the server changed the drawn lines since the base, the conflict choice
  of the save decides. An edit with no base does not change the member.

Tests: `jmap-ical/tests/passthrough_properties.rs`,
`jmap-cal-sync/tests/save.rs`, `jmap-cal-sync/tests/kept_icalendar_lines.rs`,
`jmap-backend-cal/tests/kept_icalendar_lines.rs`.

---

## 4. Time zones

### 4.1 Reading a `TZID`

`zone_of` resolves the `TZID` on a property in this order:

1. If the document has a `VTIMEZONE` with that `TZID`, and that component names
   a zone: its `X-LIC-LOCATION` (only if the `TZID` itself is not IANA-shaped
   and the location is), else `resolve_canonical_time_zone(TZID)`.
2. The function takes an IANA-shaped `TZID` as written.
3. A `TZID` with a solidus prefix, whose tail starts at an IANA area
   (`Africa`, `America`, `Antarctica`, `Arctic`, `Asia`, `Atlantic`,
   `Australia`, `Brazil`, `Canada`, `Chile`, `Etc`, `Europe`, `Indian`,
   `Mexico`, `Pacific`, `US`, or `UTC`/`GMT`), becomes that tail:
   `/freeassociation.sourceforge.net/Europe/Berlin` becomes `Europe/Berlin`.
   libical names its built-in zones in this way. Every zoned component that
   Evolution saves therefore needs this step.
4. The function keeps anything else unchanged. Whitespace in `TZID` is trimmed
   and consecutive spaces or tabs collapse to match calcard's unfolding
   tokenizer rules.

`resolve_canonical_time_zone` tries these sources in order:

1. The Windows table `WINDOWS_TIME_ZONES` (138 names from CLDR `windowsZones`,
   for example `W. Europe Standard Time` to `Europe/Berlin`, `UTC-11` to
   `Etc/GMT+11`).
2. The IANA shape.
3. The globally unique tail.

`names_time_zone` checks only the shape: `/`-separated non-empty segments of
`A-Za-z0-9_-+`. The server checks the membership in the IANA database.

The mapping translates a Windows name only through a `VTIMEZONE` in the same
document. A bare `TZID=W. Europe Standard Time` with no `VTIMEZONE` stays
unchanged. `maps_time_zone` refuses it.

Tests: `windows_time_zone_names_from_real_exporters_map_to_canonical_iana_zones`,
`globally_unique_form_tzids_with_iana_tails_map_to_canonical_iana_zones`,
`vtimezone_with_explicit_x_lic_location_takes_precedence_over_windows_table`,
`windows_time_zone_names_are_refused_as_unsendable_by_design`.

### 4.2 Custom zones and `timeZones`

RFC 8984 §1.4.8 allows two forms of `TimeZoneId`: an IANA name, or an
identifier with a solidus prefix. The second form is legal only beside a
`timeZones` entry (§4.7.2) that defines it.

- In (`read_time_zones`): for each zone with a solidus prefix that the series
  or an override names, and that has no IANA tail, the mapping reads the
  matching `VTIMEZONE` into `timeZones`. The mapping keeps only a definition
  that it can write back whole.
- Out (`drawn_time_zones`): one `VTIMEZONE` for each custom zone that the series
  or an override names and that `timeZones` defines. Each zone occurs once,
  before the events. The mapping writes no `VTIMEZONE` for IANA zones (libical
  resolves them from its own table) or for all-day events.
- `definition_of` finds a definition under the identifier with or without its
  leading `/`, because RFC 8984 is ambiguous about the key.
- `maps_time_zone` is true for no zone, for an IANA-shaped name, or for a
  custom identifier that the event defines (`defines_time_zone`).

| `VTIMEZONE` | `TimeZone` / `TimeZoneRule` |
| :--- | :--- |
| `TZID` | `tzId` |
| `STANDARD`, `DAYLIGHT` | `standard`, `daylight` arrays |
| `DTSTART` (local, against `TZOFFSETFROM`) | `start` |
| `TZOFFSETFROM`, `TZOFFSETTO` | `offsetFrom`, `offsetTo` (colons accepted on read; `-0000` refused; seconds written only when not zero) |
| `RRULE` | `recurrenceRules` array (on write, `recurrenceRule` as object or array is also accepted) |
| `RDATE` | `recurrenceOverrides` map (`LocalDateTime` -> `{}`; UTC `Z` values convert via `TZOFFSETFROM` on read; written as one local `RDATE` line per transition in chronological order) |
| `TZNAME` | `names` set |

JSCalendar 2.0 permits only IANA names, and a server can refuse a custom
identifier. Thus the calendar backend saves with `ical_to_event_with_iana_zones`.
That function replaces a zone that the document defines with an IANA zone that
has the same UTC offsets at the time of day of the event:

- For a series (`RRULE` or `RDATE`), the offsets must be equal for five years, or
  else for one year. If the series did not end before today, they must also be
  equal for the same number of years from today.
- A document often has only the clock rules of today, also for a series that began
  before the rules changed (USA, 2007). If no zone is equal at the start, a zone
  that is equal from today is sufficient. In the five years after the start, up to
  one eighth of the weeks can be different.
- For one event or one occurrence, they must be equal for one year, or else at
  the start.
- If no IANA zone is equal, the zone stays as described above.
- An update keeps the zone that the event or its occurrence has on the server, if that
  zone is equal (`ical_to_event_preferring_zones`).

A definition is all or nothing. The mapping drops the whole definition in
these cases:

- a required property is missing
- an offset is unreadable
- the writer cannot express a rule in full
- an observance `RDATE` is empty, date-only, a period, carries a `TZID`, or is invalid
- an observance `recurrenceOverrides` value is not a map of valid `LocalDateTime` keys to empty `{}` patches
- there is no observance at all

Half a zone gives a wrong time. This is worse than a floating time. Not
written: `aliases`, `url`, `validUntil`, rule `comments`.

### 4.3 Saving a zone

- Create: the mapping drops a zone that `maps_time_zone` refuses. It files the
  event as floating. `prune_time_zones` then removes the definitions that
  nothing names. It keeps the definitions that an override still names.
- Edit: an unsendable zone leaves the zone of the server alone. A custom zone
  in the patch brings its definition as `timeZones/<id>`. This happens only if
  the server has no definition for it. If the server has no `timeZones` at all,
  the save writes the whole map. An edit never removes definitions.

Tests: `a_new_event_naming_a_zone_nothing_defines_is_filed_floating`,
`a_new_event_in_a_zone_only_the_document_defines_carries_its_definition`,
`a_zone_the_document_could_not_name_leaves_the_servers_alone`
(`jmap-cal-sync/tests/save.rs`).

---

## 5. `UNTIL` and time zones

RFC 5545 §3.3.10 wants `UNTIL` as a UTC instant if `DTSTART` has a `TZID`.
RFC 8984 §4.3.3 wants a local date-time in the zone of the event.

**Out** (`rule_to_rrule`):

| Event | `UNTIL` written as |
| :--- | :--- |
| All-day | `UNTIL=20261231` |
| `timeZone` is UTC | `UNTIL=20261231T235959Z` |
| `timeZone` is an IANA zone | converted to UTC with the IANA zone data, with `Z` |
| Floating, or a zone with no IANA name | `UNTIL=20261231T235959` (local, no `Z`) |
| `VTIMEZONE` observance | converted to UTC with `TZOFFSETFROM`, with `Z` |

The IANA zone data comes from the zoneinfo files of the system (`jiff`). A
local time that occurs two times (the end of daylight saving time) gives the
later instant. A local time that does not occur (the start of daylight saving
time) uses the offset before the change (RFC 5545 §3.3.5).

**In** (`read_until`):

- The mapping converts a `Z` value on a zoned rule with the own `VTIMEZONE` of
  the document (`zone::offset_at`).
- If the document has no `VTIMEZONE` for the zone, the mapping converts the
  value with the IANA zone data for the zone name.
- If the zone is UTC or the event floats, the mapping uses the digits as they
  are.
- When `DTSTART` is a `DATE` (all-day) and `UNTIL` carries a time of day (UTC
  or local, against RFC 5545 §3.3.10, as Evolution's iTIP writer can emit), the
  mapping keeps the date of `UNTIL` at midnight (`T00:00:00`). This matches how
  libical expands the series and keeps `showWithoutTime` on re-export.
- A local value (no `Z`) on a zoned rule stays as it is. Versions before 0.8.2
  wrote this form.
- If the zone has a `VTIMEZONE` that `zone.rs` cannot evaluate, or has no
  definition and no IANA name, the mapping keeps the value with its `Z`. This
  value is not a LocalDateTime. The following happens:
  1. `maps_recurrence_rule` refuses the rule.
  2. `unstateable_until` returns the value.
  3. A create fails with a message that names the date and the zone.

**`zone.rs` evaluates** only yearly transition rules with interval 1. The day
must be given in one of these ways:

- a `BYMONTH` and a `BYDAY` with an ordinal
- a `BYMONTH` and a `BYDAY` with a `BYMONTHDAY` list
- a `BYMONTH` and one `BYMONTHDAY`
- `DTSTART`

The rule can also have `BYHOUR`, `BYMINUTE`, `BYSECOND`, `COUNT`, `UNTIL` and
`WKST` (ignored). Dated `RDATE`s count. `RDATE` periods are refused. The
function searches up to 40 years back. Any other shape makes the offset
unknown.

Tests: `a_zoned_rules_utc_until_is_converted_through_the_documents_own_vtimezone`,
`a_zone_whose_transitions_cannot_be_worked_out_leaves_the_until_alone`,
`an_observances_until_is_drawn_as_the_utc_instant_it_names`,
`a_series_end_that_cannot_be_stated_is_refused_by_naming_the_zone_and_the_date`
(`jmap-cal-sync/tests/save.rs`).

---

## 6. Fixed point

For any input, after one import and one export, a second round trip changes
nothing:

```
ics1 -> Event1 -> ics2 -> Event2 -> ics3 -> Event3
ics2 == ics3 (byte for byte) and Event2 == Event3
```

The save path depends on this. The baseline (section 1) must render in the same
way every time. These tests pin it: `jmap-ical/tests/fuzz_smoke.rs`,
`prop_event_roundtrip_reaches_fixed_point_stability` and
`prop_ical_roundtrip_reaches_fixed_point_stability`
(`jmap-ical/tests/proptest_fuzz.rs`), and
`real_exporter_fixture_corpus_table_driven_roundtrip` (`tests/event.rs`).

---

## 7. Alerts (`VALARM`)

### 7.1 Writing

Each drawable alert becomes this text, in key order:

```
BEGIN:VALARM
UID:<key>
ACTION:DISPLAY                      (or AUDIO, or EMAIL)
TRIGGER[;RELATED=END]:<offset>      (or TRIGGER;VALUE=DATE-TIME:<UTC date-time>)
ACKNOWLEDGED:<UTC date-time>        (when dismissed)
DESCRIPTION:<reminder text or event title>      (not for AUDIO; only when not empty)
SUMMARY:<subject>                   (EMAIL only, when the member has one)
ATTENDEE[;CN=<name>]:<address>      (EMAIL only, one for each recipient)
ATTACH[;FMTTYPE=<type>]:<sound>     (AUDIO only, when the member has one)
END:VALARM
```

RFC 5545 §3.6.6 requires a `DESCRIPTION` on a display and a mail alarm. A
JSCalendar Alert has no text. The mapping writes the reminder text from the
Alert's `iCalendar` member (see 7.2). Without one, it writes the event title.

The action comes from the Alert `action` (RFC 8984 §4.5.2): `display` or absent
writes `DISPLAY`, `email` writes `EMAIL`. RFC 8984 has no sound action: a
`display` Alert with an `["action", {}, "text", "AUDIO"]` line in its member
writes `AUDIO`. Stalwart stores a sound alarm from CalDAV in the same way.

`drawn_alert` writes an alert only if all of these conditions are true:

- The key is an `Id`.
- The object has no members except `@type`, `trigger`, `action`,
  `acknowledged` and `iCalendar`.
- `iCalendar` is absent, or it holds only these lines, in jCal form:
  `{"@type": "ICalComponent", "name": "valarm", "properties": [...]}`.
  - at most one `description` and one `summary` (`text`, no parameters)
  - at most one `action` line with the value `AUDIO` (`text`, no parameters)
  - any number of `attendee` lines (`cal-address`, only the parameter `cn`)
  - at most one `attach` line (`uri`, only the parameter `fmttype`)
  `@type` and `name` can be absent. The value type can also be `unknown` (and
  upper case), which Stalwart writes. An empty value or any other line makes the
  alert not drawable.
- `@type` is absent or `Alert`. `action` is absent, `display` or `email`.
- The lines fit the action (RFC 5545 §3.6.6): `summary` and `attendee` only on
  `email`; `attach` only on a sound; no `description` on a sound.
- `trigger` is an `OffsetTrigger` or an `AbsoluteTrigger`. An `OffsetTrigger`
  has no members except `@type`, `offset` and `relativeTo`. `offset` is a
  signed duration. `relativeTo` is absent, `start` or `end`. An
  `AbsoluteTrigger` has no members except `@type` and `when`. `when` is an RFC
  8984 UTC date-time with an upper case `Z` (valid fractional seconds are
  truncated to whole seconds on output).

`maps_alerts` is true if every alert is drawable and `useDefaultAlerts` is not
`true` (as a field or in `extra`). If `useDefaultAlerts` is `true`, the mapping
writes no `VALARM`.

### 7.2 Reading

The mapping reads `ACTION:DISPLAY`, `ACTION:AUDIO` and `ACTION:EMAIL` with a
duration `TRIGGER` and a `RELATED` that is absent, `START` or `END`, or with a
`TRIGGER;VALUE=DATE-TIME`. `EMAIL` reads as `"action": "email"`; `DISPLAY` and
`AUDIO` read as `"action": "display"`.
A date-time in UTC becomes
`{"@type": "Alert", "trigger": {"@type": "AbsoluteTrigger", "when": ...}, "action": "display"}`.
A date-time with a `TZID` that the document defines is converted to UTC. A time that occurs twice is read as its first occurrence. A time that does not occur is read with the offset before the gap (RFC 5545 §3.3.5). An
absolute trigger stays at its instant when the event moves. A recurring event
keeps it as one instant and does not shift it for each occurrence. It reads it as
`{"@type": "Alert", "trigger": {"@type": "OffsetTrigger", "offset": ..., ["relativeTo": "end"]}, "action": "display"}`.
The offset keeps its sign and drops a leading `+`. The mapping writes zero as
`PT0S`, also when it has a sign.

`ACKNOWLEDGED` (RFC 9074 §6.1) maps to `acknowledged` (RFC 8984 §4.5.2) in both
directions. Both properties tell that the user dismissed the reminder at that
instant. The value is an RFC 8984 UTC date-time with an upper case `Z`; valid
fractional seconds are truncated to whole seconds when written to iCalendar. The
mapping writes it back with an upper case `Z`, so a save does not patch the
value to itself. EDS writes this property
when the user dismisses a reminder (`e_cal_util_set_alarm_acknowledged`). A
series thus keeps its reminders for the later occurrences.

The mapping drops these items on read:

- `ACTION:PROCEDURE` and other actions
- an `EMAIL` alarm with an `ATTACH`, and an `AUDIO` alarm with more than one
  `ATTACH` or with inline data (`ENCODING`)
- the `DESCRIPTION` of an `AUDIO` alarm, and the `ATTACH` of a display alarm
- the parameters of a mail recipient except `CN` (Evolution writes the
  parameters of a meeting guest: `CUTYPE`, `ROLE`, `PARTSTAT`, `RSVP`)
- `TRIGGER;VALUE=DATE-TIME` that names no instant: a floating time, or a
  `TZID` that the document does not define
- `REPEAT` and the `DURATION` of the alarm (the mapping keeps only the first
  trigger)
- an `ACKNOWLEDGED` with a `TZID`, or one that does not name an instant
  (RFC 9074 §6.1 does not allow it; the reminder then fires again, which is a
  smaller loss than to lose the reminder)
- the `SUMMARY` and `ATTENDEE` of a display or sound alarm (RFC 5545 does
  not define them there)
- vendor properties

The `DESCRIPTION` of the alarm goes to the Alert's `iCalendar` member, as the
JSCalendar to iCalendar draft does for a property that RFC 8984 does not have:
`{"@type": "ICalComponent", "name": "valarm", "properties": [["description", {}, "text", <text>]]}`.
The `SUMMARY` and each `ATTENDEE` of a mail alarm (as `cal-address`, with
`{"cn": <name>}` when it has a name) go there too, and so do the `AUDIO`
action and the `ATTACH` of a sound (as `uri`, with `{"fmttype": <type>}`). The
lines are in name order, as Stalwart returns them. Apple names a sound of its
own (`ATTACH;VALUE=URI:Basso`); the mapping keeps that value as it is.
Stalwart stores the text of a `VALARM` that arrives over CalDAV in the same
member. Stalwart returns the member only to a `CalendarEvent/get` that names
`alerts`, so the client gets the alerts of an event a second time by name.
A reminder of one occurrence keeps its text in the same member. Stalwart
writes it as an override key below the series reminder, for example
`alerts/k1/iCalendar`, and returns that key only to a get that names
`recurrenceOverrides`. The second get therefore also names
`recurrenceOverrides`. The mapping does not read a text that is the event
title, or a text next to `X-EVOLUTION-NEEDS-DESCRIPTION`: Evolution writes the title as the text
of a reminder with no message of its own, and EDS changes that text with the
title. On a save with a base, an edited text that is the title before the edit
is also not a text of its own.

Keys: the `UID` of the alarm if it is an `Id`. Otherwise `a1, a2, ...` in
document order, which skip the keys that are already taken. Evolution writes
`X-EVOLUTION-ALARM-UID` and no `UID`. A reminder that the user just added in
Evolution therefore arrives without a key. Positional keys stay the same if the
mapping reads the same component twice. Two alarms with the same `UID` collapse
into one entry.

### 7.3 Saving

The save replaces `alerts` whole if `maps_alerts` is true for the event of the
server. Otherwise some alerts were not drawn (an absolute trigger that is no
UTC instant, an `acknowledged` that is not a UTC date-time, a line in the
`iCalendar` member that 7.1 does not list, any extra member). Then the save
patches each drawn alert that changed by its key (`alerts/<key>`, RFC 8620
§5.3), and never touches an alert that was not drawn. A new reminder that
takes the key of an alert that was not drawn gets the next free key `a<n>`.
The mapping draws `@type`, `trigger`, `action`, `acknowledged` and
`iCalendar`.

A reminder text that is the title before the edit is not a text of its own
(see 7.2). The save removes only that `description` line: the subject and the
recipients of a mail stay.

Why the mapping does not do more:

- A program has no RFC 8984 action.
- An offset that the mapping guesses from an absolute trigger would move when
  the event moves. The mapping keeps an absolute trigger as an absolute trigger.

### 7.4 `useDefaultAlerts`

iCalendar has no way to say "use the default reminders of the user". The
mapping does not read or write the flag. If the flag is `true`, these things
happen:

- The mapping writes the series and every instance without `VALARM`s.
- `maps_alerts` is false.
- The save refuses an override that restates `alerts`.

Tests: `a_reminder_is_a_valarm_of_its_own`, `tests/alarm_actions.rs`,
`a_reminder_the_component_cannot_show_is_flagged_rather_than_drawn`,
`an_alarm_this_mapping_cannot_read_is_dropped_rather_than_guessed_at`,
`an_alarm_that_names_itself_no_id_gets_a_key_of_its_own`,
`an_event_that_uses_the_default_reminders_is_drawn_with_none`.

---

## 8. Recurrence overrides

`recurrenceOverrides` (RFC 8984 §4.3.5) uses the LocalDateTime of the
occurrence as its key. iCalendar uses three forms:

| Override | iCalendar |
| :--- | :--- |
| `{"excluded": true}` | date in `EXDATE` (RFC 5545 §3.8.5.1) |
| `{}` | date in `RDATE` (§3.8.5.2) |
| patch of `OVERRIDE_PROPERTIES` | own `VEVENT` with `RECURRENCE-ID` (§3.8.4.4) |
| `RDATE;VALUE=PERIOD` | `{"duration": ...}` when the length differs from the series, else `{}` |

### 8.1 Restatable properties

`OVERRIDE_PROPERTIES` (14): `title`, `description`, `start`, `timeZone`,
`duration`, `status`, `freeBusyStatus`, `priority`, `privacy`, `color`,
`keywords`, `alerts`, `locations`, `participants`.

- `timeZone` is restatable, because the own `DTSTART` of the instance carries
  its own `TZID`.
- `keywords` and `alerts` are restatable, because the instance component has
  its own `CATEGORIES` and `VALARM`s.
- `color` is restatable, because the instance component has its own `COLOR`
  (RFC 7986 §5.9). The same CSS3 names apply as for the series (section 3.3).
- `locations` and `participants` are restatable, because the instance
  component has its own `LOCATION`, `ORGANIZER` and `ATTENDEE` lines. RFC 8984
  §4.3.5: "individual properties of the occurrence can be modified by a patch".
  RFC 5545 §3.8.4.4: the `RECURRENCE-ID` "allows the reference to an individual
  instance within the recurrence set".
- For whole-map save safety (`maps_recurrence_override` and
  `sends_recurrence_override`), the mapping accepts a `locations` or
  `participants` value only if the lines carry it whole: a read of the drawn
  lines gives the same map, keys included (`restated_exactly`). For example, a
  location with a `description`, two locations, or a guest with `sendTo` or a
  server key are refused on whole-map replacement so a save does not strip
  them.
- On export (`event_to_ical`), `modified_instance` still draws rich or
  multi-entry `locations`, `mainLocationId` changes, and server-keyed or
  rich `participants` (including per-occurrence RSVP pointer patches) onto the
  detached `VEVENT` whenever the drawn `LOCATION`, `GEO`, `ORGANIZER`, or
  `ATTENDEE` lines differ from the series. Metadata-only map overrides that
  produce identical lines stay as `RDATE`s.
- A patch key can be a pointer, for example `locations/l1/name` (RFC 8984
  §1.4.9). The mapping applies it to the series value first
  (`override_fields`). A pointer to a missing entry, or two keys where one is
  the prefix of the other, makes the patch invalid. §1.4.9: "Implementations
  MUST reject a PatchObject in its entirety if any of its patches are invalid".
- `virtualLocations` and `links` are not restatable. The instance inherits the
  values of the series.
- Override keys with non-zero fractional seconds are still drawn on export so
  Evolution displays them, but `maps_recurrence_override` and
  `sends_recurrence_override` refuse them so whole-map replacement does not
  rewrite them into whole-second keys that detach from the recurrence set.
- The mapping decides `showWithoutTime` once for the whole document.

### 8.2 Writing

- `EXDATE` and `RDATE` are one line each, in the value type and zone of the
  series.
- An instance `VEVENT` starts as a copy of the series. It inherits everything,
  including participants, places and links. Then the mapping applies the patch
  fields that `draws_override_field` accepts, plus `locations`,
  `mainLocationId`, and `participants` overrides (including rich entries and
  server keys) when their drawn lines differ from the series. A `locations` or
  `participants` field replaces the whole map; `null` or `{}` removes it from
  the instance.
- The mapping writes `RECURRENCE-ID` in the zone of the series. It names the
  occurrence that the rule generated. The mapping writes the instance `DTSTART`
  in the own zone of the instance.
- If an override has nothing drawable (for example only a pointer to a
  location that the series does not have), the mapping writes a bare `RDATE`.
  The occurrence then still shows with the title of the series. If the
  pointers of a patch are invalid, the mapping still draws its whole keys.

### 8.3 Reading

- The series is the `VEVENT` without `RECURRENCE-ID`, wherever it is in the
  document. EDS passes all instances of a `UID` in no fixed order. If a
  document has only detached instances, the mapping reads the first one. It
  drops the others.
- The mapping reads `RDATE` first, then `EXDATE`, then detached `VEVENT`s. For
  the same instant, a later source wins. `EXDATE` therefore beats `RDATE`, and
  a detached instance beats both.
- When a timed `RDATE`, `EXDATE`, or `RECURRENCE-ID` carries UTC (`Z`) or a
  `TZID` different from the series's `timeZone`, the mapping converts it
  through UTC into the series's `timeZone` using `Etc/UTC` and the document's
  `VTIMEZONE` observances (RFC 8984 §4.3.5). Date-only values (`VALUE=DATE`),
  floating times, values already in the series's zone, and zones with no
  resolvable `VTIMEZONE` keep their own local digits. `read_occurrences_in`
  applies the same conversion to detached-only iTIP documents when the caller
  supplies the series's `timeZone`.
- The mapping skips a detached `VEVENT` with a `RANGE` parameter
  (`THISANDFUTURE`, RFC 5545 §3.2.13). One override entry cannot express "this
  and all later occurrences".
- `instance_patch` compares the 14 properties with the series. A property that
  the series has and the instance lacks becomes `null`. `locations` and
  `participants` come back as whole maps, also when the server stored a pointer. The function compares
  `start` with the key. It does not compare it with the series.

### 8.4 Checks (`maps_override_field`)

| Field | Accepted |
| :--- | :--- |
| key | a writable date-time |
| `excluded` | `true` only with no other field |
| `title`, `description` | non-empty string or `null` (an empty string would come back as `null`) |
| `status`, `freeBusyStatus`, `privacy` | known value or `null` |
| `color` | CSS3 colour name or `null` |
| `priority` | integer 0 to 9 or `null` |
| `keywords` | non-empty set of drawable tags, or `null` |
| `alerts` | non-empty map of drawable alerts, or `null`; never when the series has `useDefaultAlerts` |
| `start` | writable date-time |
| `timeZone` | `null` or IANA-shaped; `sends_recurrence_override` also accepts a custom zone that the series defines |
| `duration` | valid length or `null` |
| `locations`, `participants` | non-empty map that the instance lines carry whole (`restated_exactly`), or `null` |
| pointer key | applied to the series value first, then checked as the whole property |
| any other | refused |

Save (`diff_overrides`): the save replaces `recurrenceOverrides` whole. It
leaves them alone if any server override fails `sends_recurrence_override` or
if it cannot send an edited override. If the user deletes one occurrence in
Evolution, it arrives as an `excluded` override. If the user restores the
occurrence, the save removes the override.

Tests: `an_instance_edited_on_its_own_is_a_vevent_of_its_own`,
`an_instance_moved_to_another_zone_carries_it_on_its_own_start`,
`the_series_is_the_vevent_without_a_recurrence_id_whatever_the_order`,
`an_override_for_this_and_future_instances_is_not_read_as_one_instance`,
`an_override_the_mapping_cannot_draw_is_still_placed_at_the_parents_title`,
`deleting_one_occurrence_reaches_the_server_as_an_excluded_override`,
`moving_one_occurrence_to_another_room_reaches_the_server`
(`jmap-cal-sync/tests/save.rs`), `jmap-ical/tests/override_places.rs`,
`jmap-ical/tests/override_zones.rs`.

---

## 9. Not mapped, lossy, robustness

### 9.1 Store-owned and envelope data

| Data | Rule | Why |
| :--- | :--- | :--- |
| `id` | `UID` both ways (section 3.1) | EDS keys on it |
| `created` | written as `CREATED`; read by `ical_to_event` never, by `creation_metadata` on a create only | server-owned once the server holds the event; a create has no server copy, so the document's own value (what the user typed, or another client set) is the only value there is |
| `updated` | written as `DTSTAMP` and `LAST-MODIFIED`, never read | server-owned; libical stamps `DTSTAMP` with the local clock, which a save must not send. RFC 5545 §3.8.7.2 makes `DTSTAMP` equal to `LAST-MODIFIED` when there is no `METHOD`. |
| no `updated` | no `DTSTAMP` line | an invented "now" would make every rendering different |
| `version` | `"2.0"` set on the top-level event by `ical_to_event`, never on override instances | bis §3.1.2 requires it on a top-level object and forbids it on embedded objects |
| `@type` | `"Event"` set on read | |
| `PRODID`, `VERSION`, `CALSCALE`, `METHOD` | ignored on read; written as `VERSION:2.0` and `PRODID:-//evolution-jmap//JMAP calendar backend//EN`; `METHOD` only by `scheduling_ical` | envelope of the document, not event data |
| `SEQUENCE` | written from `sequence`, also on each override; read by `ical_to_event` never, by `creation_metadata` on a create only, the same as `created` above | server-owned once the server holds the event. An export with no `SEQUENCE` reads as revision 0 (RFC 5545 §3.8.7.4). A server change of `sequence` alone makes EDS download the event again. |

### 9.2 Not carried

The save patches only what changed among the mapped properties. JSCalendar
members that do not reach the component therefore stay on the server:

| JSCalendar | Why |
| :--- | :--- |
| `calendarIds` | membership comes from the EDS source; set by the create path |
| `isDraft`, `isOrigin`, `hideAttendees`, `mayInviteSelf`, `mayInviteOthers`, `scheduleSequence`, `scheduleUpdated` | server or scheduling state (JMAP Calendars §5) |
| `useDefaultAlerts` | no iCalendar form (section 7.4) |
| `locale`, `localizations`, `endTimeZone` | no counterpart in the `VEVENT` that Evolution edits |
| `mainLocationId` | chooses the drawn `LOCATION` and `GEO` on output (section 3.4); not edited from iCalendar |
| a `color` that is not a CSS3 colour name | RFC 7986 §5.9 admits only these names (section 3.3) |
| `Location` members other than `name` and `coordinates` | section 3.4 |
| `VirtualLocation.description` | section 3.5 |
| `Link.title` (on `href`-only links, output), `Link.cid` | section 3.6 (`FILENAME` on URI `ATTACH` is read into `title`; `blobId` file attachments carry `title` as `FILENAME` both ways) |
| participant members other than those in section 3.8 | section 3.8 |
| `rscale`, `skip` | Gregorian only (section 3.9) |
| any other member that the mapping does not model | `CalendarEvent.extra` carries `relatedTo` (section 3.11), `descriptionContentType` (section 3.12), and `iCalendar` (section 3.13) from iCalendar |

The mapping drops this iCalendar data on read:

- `RESOURCES`, `CONTACT`, `ALTREP`
  and `LANGUAGE`
- a `COLOR` that is not a CSS3 colour name
- an `X-JMAP-UID`, `X-JMAP-KEY`, `X-LIC-LOCATION`, `X-APPLE-FILENAME`, or
  `X-ALT-DESC` line, each read some other way (section 3.13 keeps every
  other `X-` property, and `COMMENT`, the same way)
- un-inlined `file:` and `data:` attachments (inlined binary and local Evolution file attachments are carried as JMAP blobs; section 3.6)
- `RRULE` lines after the first
- `EXRULE`
- `RANGE` instances
- the alarm data that section 7.2 lists
- all `VTODO` and `VJOURNAL` components

### 9.3 Parsing and writing

- `parse_ical` refuses these inputs:
  - input that is not a `VCALENDAR` (`NotACalendar`)
  - an unclosed `BEGIN` (`Unterminated`)
  - a mismatched `END` (`Mismatched`)
  - content after the calendar (`Trailing`)
  - nesting deeper than `MAX_DEPTH` (32, `TooDeep`)

  A leading byte-order mark is ignored. A calendar without a `VEVENT` is
  `NoEvent`.
- The output is folded at 75 octets (RFC 5545 §3.1) at UTF-8 character
  boundaries. The fold is never between a `\` and the character that it
  escapes. `calcard` (0.3.14, see `rust/Cargo.toml`) folds by itself.
  `fold_overlong_lines` is a second pass. It guarantees
  `prop_emitted_ical_lines_target_75_octets_and_are_valid_utf8`.
- A CR or LF inside a value cannot add a property. See
  `jmap-ical/tests/hostile.rs`.

---

## 10. Server and client quirks the code handles

| Who | Behaviour | Handling |
| :--- | :--- | :--- |
| Fastmail | Rejects a `CalendarEvent/set` create without `version`, and with `"1.0"` (`invalidProperties: ["version"]`) | `ical_to_event` sets `version: "2.0"` (section 9.1) |
| Stalwart, Fastmail | Store a guest with no `roles` (meaning `attendee`) and an organizer with `owner` alone | `diff_participants` compares roles in that normal form, so a save does not patch them back |
| Stalwart 1.4 | Uses only `isOwner` and `role` of a participant. It keeps `roles`, but does not give them to CalDAV or to the guests | The client sends both forms |
| Cyrus 3.13 | Rejects `isOwner` and `role` (`invalidProperties`) | The client sends the call again without them, and leaves them out of later calls |
| Some servers | A create response can carry only `id` (RFC 8620 §5.3 allows it) | The create path reloads the event before it renders it; `jmap-cal-sync/tests/terse_create.rs` |
| libical | Drops `WKST=MO`; writes `RRULE` parts in its own order | Same omission and order on write (section 3.9) |
| libical | Refuses a whole component because of one bad line | The mapping omits unwritable values (dates, durations, `RRULE` parts, `FMTTYPE`) |
| libical | Names built-in zones `/freeassociation.sourceforge.net/<zone>` | The mapping extracts the tail (section 4.1) |
| libical | Floats a `TZID` that it cannot resolve | Custom zones carry their `VTIMEZONE` (section 4.2) |
| Evolution | Writes `DTEND`, not `DURATION` | The mapping reads `DTEND` (section 3.2) |
| Evolution | Writes `X-EVOLUTION-ALARM-UID`, not `UID`, on new alarms | Positional alert keys (section 7.2) |
| Evolution | Writes `CLASS` on every save | The mapping always writes `CLASS:PUBLIC` (section 3.3) |
| Evolution | Can drop `X-JMAP-KEY` when it rewrites `LOCATION` | The mapping takes the location key from the event of the server (section 3.4) |
| Evolution | Stores attachments as `file:` URIs and strips `X-JMAP-KEY` and `FMTTYPE` on cache round-trip | Inlined via `e_cal_meta_backend_inline_local_attachments_sync` on save, uploaded as JMAP blobs, stored back with `e_cal_meta_backend_store_inline_attachments_sync` on read, and matched by bytes and filename on subsequent saves (section 3.6) |
| Evolution | iTIP writer emits a UTC `DATE-TIME` `UNTIL` next to `DTSTART;VALUE=DATE` | `ical_to_event` keeps the date of `UNTIL` at midnight so the series stays all-day and matches libical's expansion (section 5) |
| Outlook / Exchange | Windows zone names in `TZID` | The mapping translates them through the `VTIMEZONE` of the document (section 4.1) |

---

## 11. Specification versions

| Topic | Rule |
| :--- | :--- |
| `version` | bis §3.1.2; value `"2.0"` because JMAP Calendars §5 defines a `CalendarEvent` as a bis Event. |
| `recurrenceRule` | Singular (bis §3.3.3). The event does not model RFC 8984 `recurrenceRules` (§4.3.3). A `TimeZoneRule` still uses `recurrenceRules` (RFC 8984 §4.7.2). |
| `calendarAddress` | bis §3.4.6. Written on read; `sendTo.imip` is read only as a fallback and never written. |
| `organizerCalendarAddress` | bis §3.4.4. Read from `ORGANIZER` and patched on save. |
| `Link.display` | Read as the bis set (`{"badge": true}`, bis §1.5.11); a string is also accepted on write. |
| `timeZones` | Not in bis (bis §3.6 has only `timeZone`), but kept for custom zones (section 4.2), because a `timeZone` with a solidus prefix is meaningless without its definition. Serialized whenever set. `jmap-ical/tests/reserved_properties.rs` checks that the mapping writes no other reserved or obsolete bis property. |
| `localizations` | Read and never serialized (`jmap-proto`). |
| `useDefaultAlerts` | JMAP Calendars §5 and §6.1; RFC 8984 §4.5.1. |
| `sendSchedulingMessages` | JMAP Calendars §5.9; the mapping never sets it. See `MEETING-SCHEDULING.md`. |

---

## 12. Tests

| Where | What |
| :--- | :--- |
| `jmap-ical/tests/event.rs` | Unit tests for each rule; real exporter fixtures (`real_exporter_fixture_*`) |
| `jmap-ical/tests/fixtures/` | Exports from Apple, Cyrus, Evolution, Google, Nextcloud, Outlook/M365, SOGo, Thunderbird (plus detached overrides), and three edge cases: custom `VTIMEZONE`, DST-spanning, zero-length event |
| `jmap-ical/tests/proptest_roundtrip.rs` | Round trip of generated events, except the fields in section 9 |
| `jmap-ical/tests/proptest_fuzz.rs`, `fuzz_smoke.rs` | Fixed point (section 6), line length |
| `jmap-ical/tests/hostile.rs` | Injection, nesting, truncation |
| `jmap-ical/tests/reserved_properties.rs` | No reserved bis names on output |
| `jmap-ical/tests/freebusy.rs` | Section 3.10 |
| `jmap-ical/tests/scale.rs` | 10,000-event round trip |
| `jmap-cal-sync/tests/save.rs`, `participants.rs`, `proptest_diff.rs` | Save path (patches) |
| `jmap-backend-cal/tests/marshal.rs` | What libical does to the output |
