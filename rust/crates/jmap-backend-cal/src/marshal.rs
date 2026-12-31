// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Marshaling between Rust types and `ECalMetaBackend` C representations.
//! Allocates with GLib and transfers ownership to callers per EDS contracts.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::ptr::{self, NonNull};
use std::sync::{Mutex, PoisonError};

use eds_sys::{
    E_SOURCE_EXTENSION_CALENDAR, ECalComponent, ECalMetaBackendInfo, ESource, ESourceSelectable,
    ETimezoneCache, I_CAL_ANY_PROPERTY, I_CAL_RECURRENCEID_PROPERTY, I_CAL_TZID_PARAMETER,
    I_CAL_TZID_PROPERTY, I_CAL_VCALENDAR_COMPONENT, I_CAL_VEVENT_COMPONENT,
    I_CAL_VTIMEZONE_COMPONENT, ICalComponent, ICalComponentKind, ICalParameter, ICalTimezone,
    e_cal_component_get_icalcomponent, e_cal_component_new_from_string,
    e_cal_meta_backend_info_free, e_cal_meta_backend_info_new, e_source_selectable_dup_color,
    e_timezone_cache_get_timezone, i_cal_component_as_ical_string, i_cal_component_clone,
    i_cal_component_get_first_component, i_cal_component_get_first_property,
    i_cal_component_get_next_component, i_cal_component_get_next_property,
    i_cal_component_get_timezone, i_cal_component_get_uid, i_cal_component_isa,
    i_cal_component_new_from_string, i_cal_component_new_vcalendar, i_cal_component_take_component,
    i_cal_parameter_get_tzid, i_cal_parameter_set_tzid, i_cal_property_get_first_parameter,
    i_cal_property_get_tzid, i_cal_property_set_tzid, i_cal_timezone_get_builtin_timezone,
    i_cal_timezone_get_builtin_timezone_from_tzid, i_cal_timezone_get_component, time_t,
};
use glib_sys::{
    GSList, g_date_time_format, g_date_time_new_from_unix_utc, g_date_time_unref, g_free,
    g_slist_delete_link, g_slist_prepend, gchar,
};
pub use jmap_backend_core::marshal::take_string;
use jmap_backend_core::marshal::{dup_string, extension_if_present, read_string};
use jmap_backend_core::owned::Owned;
use jmap_cal_sync::{ComponentInfo, FreeBusy, edit_base};

/// Replaces interior NUL bytes with U+FFFD so C strings do not truncate payloads.
fn c_string(text: &str) -> CString {
    match CString::new(text) {
        Ok(string) => string,
        Err(_) => CString::new(text.replace('\0', "\u{fffd}"))
            .expect("a string with every NUL replaced has no NUL left"),
    }
}

/// The event a save is about, extracted from instances passed by EDS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedComponent {
    /// The master's iCalendar UID. None for local creates without an existing UID.
    pub uid: Option<String>,
    /// The master wrapped in a VCALENDAR, ready for `CalSync::save_component`.
    pub icalendar: String,
}

/// Wraps `infos` as an allocated `GSList` of `ECalMetaBackendInfo`. The extra of
/// each node is its iCalendar: EDS stores it with the component as the base of an edit.
/// The object carries the stamp of that base (see [`edit_base`]).
pub fn info_list(infos: &[ComponentInfo]) -> *mut GSList {
    let mut list = ptr::null_mut();
    // Prepending is O(1); iterate in reverse order to preserve input sequence.
    for info in infos.iter().rev() {
        let uid = c_string(&info.uid);
        let revision = c_string(&info.revision);
        let object = c_string(&icalendar_with_time_zones(&stamped(info)));
        let extra = c_string(&info.icalendar);
        // SAFETY: The four pointers are valid NUL-terminated strings copied by EDS.
        let node = unsafe {
            e_cal_meta_backend_info_new(
                uid.as_ptr(),
                revision.as_ptr(),
                object.as_ptr(),
                extra.as_ptr(),
            )
        };
        // SAFETY: `list` is a valid GSList and ownership of `node` passes to it.
        list = unsafe { g_slist_prepend(list, node.cast()) };
    }
    list
}

/// The iCalendar of `info` with the stamp of its revision in each `VEVENT`, and a
/// name for EDS in each `VALARM`.
pub fn stamped(info: &ComponentInfo) -> String {
    let stamped = edit_base::stamp(&info.icalendar, "VEVENT", &info.revision);
    with_reminder_names(&stamped)
}

/// Repeats the `UID` of each `VALARM` as `X-EVOLUTION-ALARM-UID`.
///
/// EDS dismisses a reminder by this name, and makes a new random one for each text
/// that has none. A reminder on the screen keeps its name while the event changes.
fn with_reminder_names(icalendar: &str) -> String {
    let mut named = String::with_capacity(icalendar.len());
    let mut in_alarm = false;
    let mut name = String::new();
    for line in icalendar.split_inclusive('\n') {
        // The rest of a folded line starts with a space.
        let folded = line.starts_with([' ', '\t']);
        if !folded {
            named.push_str(&std::mem::take(&mut name));
        }
        match line.trim_end() {
            "BEGIN:VALARM" => in_alarm = true,
            "END:VALARM" => in_alarm = false,
            _ => {}
        }
        named.push_str(line);
        if folded && !name.is_empty() {
            name.push_str(line);
        } else if in_alarm && line.starts_with("UID:") {
            name = format!("X-EVOLUTION-ALARM-{line}");
        }
    }
    named
}

/// Adds the server versions that the cache keeps to the extra of each node of `list`.
///
/// `cached` gives the cached extra for a UID. Without it, an editor that is open
/// across this refresh has no base for its save.
///
/// # Safety
///
/// `list` must be null or a valid `GSList` of `ECalMetaBackendInfo` that [`info_list`] made.
pub unsafe fn keep_versions(list: *mut GSList, cached: impl Fn(*const gchar) -> Option<String>) {
    let mut link = list;
    while !link.is_null() {
        // SAFETY: the caller guarantees a valid list of infos with GLib-allocated strings.
        unsafe {
            if let Some(info) = (*link).data.cast::<ECalMetaBackendInfo>().as_mut()
                && let Some(current) = read_string(info.extra)
                && let Some(previous) = cached(info.uid)
            {
                g_free(info.extra.cast());
                info.extra = dup_string(&edit_base::extra(&current, Some(&previous)));
            }
            link = (*link).next;
        }
    }
}

/// Removes the nodes of `list` that the cache holds in the same server version.
///
/// The changes after an own save report the saved object again. EDS loads each node
/// again and redraws it in each open view, so leave these nodes out. `cached` gives
/// the cached extra for a UID. Returns the new head of the list.
///
/// # Safety
///
/// `list` must be null or a valid `GSList` of `ECalMetaBackendInfo` that [`info_list`] made.
pub unsafe fn drop_cached(
    list: *mut GSList,
    cached: impl Fn(*const gchar) -> Option<String>,
) -> *mut GSList {
    let mut head = list;
    let mut link = list;
    while !link.is_null() {
        // SAFETY: the caller guarantees a valid list of infos with GLib-allocated strings.
        unsafe {
            let next = (*link).next;
            let info = (*link).data.cast::<ECalMetaBackendInfo>();
            if let Some(node) = info.as_ref()
                && let Some(current) = read_string(node.extra)
                && let Some(current) = edit_base::versions_of(&current).first()
                && let Some(previous) = cached(node.uid)
                && edit_base::versions_of(&previous).first() == Some(current)
            {
                head = g_slist_delete_link(head, link);
                e_cal_meta_backend_info_free(info.cast());
            }
            link = next;
        }
    }
    head
}

/// Wraps removed `uids` as a `GSList` of `ECalMetaBackendInfo` with only `uid` set.
pub fn removed_info_list(uids: &[String]) -> *mut GSList {
    let mut list = ptr::null_mut();
    for uid in uids.iter().rev() {
        let uid = c_string(uid);
        // SAFETY: `uid` is valid for the call, which copies it; NULL allowed for remaining fields.
        let node = unsafe {
            e_cal_meta_backend_info_new(uid.as_ptr(), ptr::null(), ptr::null(), ptr::null())
        };
        // SAFETY: Follows safety requirements of info_list.
        list = unsafe { g_slist_prepend(list, node.cast()) };
    }
    list
}

/// Parses an iCalendar string into an `ICalComponent`, or NULL if invalid or not containing an event.
pub fn component_from_ical(icalendar: &str) -> *mut ICalComponent {
    tracing::trace!(icalendar, "iCalendar text for EDS");
    let text = c_string(icalendar);
    // SAFETY: `text` is valid NUL-terminated string; caller receives owned reference via `into_raw`.
    let component = unsafe { Owned::from_raw(i_cal_component_new_from_string(text.as_ptr())) };
    let Some(component) = component else {
        return ptr::null_mut();
    };
    // SAFETY: `component` holds a live reference for the rest of this scope.
    if unsafe { holds_event(component.as_ptr()) } {
        // SAFETY: `component` is valid; adds embedded time zone definitions.
        unsafe { take_event_time_zones(component.as_ptr()) };
        component.into_raw()
    } else {
        ptr::null_mut()
    }
}

/// Adds `VTIMEZONE` definitions to `icalendar` for all referenced timezones, or returns original text.
pub fn icalendar_with_time_zones(icalendar: &str) -> String {
    let text = c_string(icalendar);
    // SAFETY: `text` is valid for the call; `Owned` drops the component on exit.
    unsafe {
        let Some(calendar) = Owned::from_raw(i_cal_component_new_from_string(text.as_ptr())) else {
            return icalendar.to_owned();
        };
        let defined = take_event_time_zones(calendar.as_ptr());
        let rendered = if defined {
            ical_from_component(calendar.as_ptr())
        } else {
            None
        };
        rendered.unwrap_or_else(|| icalendar.to_owned())
    }
}

/// Renders `component` back to iCalendar text.
///
/// # Safety
///
/// `component` must be NULL or a valid `ICalComponent`.
pub unsafe fn ical_from_component(component: *mut ICalComponent) -> Option<String> {
    if component.is_null() {
        return None;
    }
    // SAFETY: the returned string is a GLib allocation this call takes ownership of.
    let icalendar = unsafe { take_string(i_cal_component_as_ical_string(component)) }?;
    tracing::trace!(%icalendar, "iCalendar text from EDS");
    Some(icalendar)
}

/// Extracts the event's UID from `component`, returning `None` if missing or empty.
///
/// # Safety
///
/// `component` must be NULL or a valid `ICalComponent`.
pub unsafe fn component_uid(component: *mut ICalComponent) -> Option<String> {
    if component.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees valid component; returned string is borrowed until mutated.
    let uid = unsafe { i_cal_component_get_uid(component) };
    if uid.is_null() {
        return None;
    }
    // SAFETY: Non-NULL libical string is NUL-terminated.
    let uid = unsafe { CStr::from_ptr(uid) }
        .to_string_lossy()
        .into_owned();
    (!uid.is_empty()).then_some(uid)
}

/// Extracts master component and referenced timezones from `instances` for `save_component_sync`.
///
/// # Safety
///
/// `instances` must be NULL or a valid `GSList` of `ECalComponent *`; `zones` NULL or valid `ETimezoneCache`.
pub unsafe fn icalendar_from_instances(
    instances: *const GSList,
    zones: *mut ETimezoneCache,
) -> Option<SavedComponent> {
    // SAFETY: the contract of this function.
    unsafe { icalendar_with_zones(instances, &time_zones_of(instances, zones)) }
}

/// The definitions of the time zones that a save sends, from [`time_zones_of`].
pub(crate) struct TimeZones(Vec<Owned<ICalComponent>>);

/// Finds the definitions of the time zones that `instances` name.
///
/// This can lock the cache of the calendar. A refresh holds that lock while it waits for the
/// connection, so do not call this while you hold the connection.
///
/// # Safety
///
/// As [`icalendar_from_instances`].
pub(crate) unsafe fn time_zones_of(
    instances: *const GSList,
    zones: *mut ETimezoneCache,
) -> TimeZones {
    // SAFETY: the contract of this function. Each component is valid as long as the list.
    unsafe {
        let names = referenced_tzids(&instance_components(instances));
        let definition = |tzid: &String| time_zone_definition(&c_string(tzid), zones);
        TimeZones(names.iter().filter_map(definition).collect())
    }
}

/// As [`icalendar_from_instances`], with the definitions that [`time_zones_of`] found.
///
/// # Safety
///
/// `instances` must be NULL or a valid `GSList` of `ECalComponent *`.
pub(crate) unsafe fn icalendar_with_zones(
    instances: *const GSList,
    zones: &TimeZones,
) -> Option<SavedComponent> {
    // SAFETY: Caller guarantees valid GSList of ECalComponent.
    let components = unsafe { instance_components(instances) };
    // SAFETY: Each component is valid for the duration of the list.
    let master = unsafe { find_master(&components) }?;
    // SAFETY: `master` is a valid component.
    let uid = unsafe { component_uid(master) };

    // SAFETY: Fresh envelope; cloned instances are transferred into the new calendar.
    let icalendar = unsafe {
        let calendar = Owned::from_raw(i_cal_component_new_vcalendar())?;
        for zone in &zones.0 {
            i_cal_component_take_component(calendar.as_ptr(), i_cal_component_clone(zone.as_ptr()));
        }
        i_cal_component_take_component(calendar.as_ptr(), i_cal_component_clone(master));
        for instance in &components {
            if !ptr::eq(*instance, master) {
                i_cal_component_take_component(calendar.as_ptr(), i_cal_component_clone(*instance));
            }
        }
        ical_from_component(calendar.as_ptr())?
    };
    Some(SavedComponent { uid, icalendar })
}

/// Each event and occurrence in the `VCALENDAR` `component`.
///
/// # Safety
///
/// `component` must point to a valid `ICalComponent`.
pub(crate) unsafe fn events_of(component: *mut ICalComponent) -> Vec<Owned<ECalComponent>> {
    // SAFETY: the contract of this function. `Owned` takes each new object.
    unsafe {
        let events = child_components(component, I_CAL_VEVENT_COMPONENT);
        let texts = events.into_iter().filter_map(|event| {
            let text = CString::new(ical_from_component(event.as_ptr())?).ok()?;
            Owned::from_raw(e_cal_component_new_from_string(text.as_ptr()))
        });
        texts.collect()
    }
}

/// Drops a reference taken by [`component_from_ical`].
///
/// # Safety
///
/// `component` must be NULL or an owned `ICalComponent` reference.
pub unsafe fn component_unref(component: *mut ICalComponent) {
    // SAFETY: Caller guarantees NULL or owned reference dropped via Owned::from_raw.
    drop(unsafe { Owned::from_raw(component) });
}

/// Returns whether `component` is a VEVENT or contains one.
///
/// # Safety
///
/// `component` must be a valid `ICalComponent`.
unsafe fn holds_event(component: *mut ICalComponent) -> bool {
    // SAFETY: Caller guarantees valid component.
    unsafe {
        if i_cal_component_isa(component) == I_CAL_VEVENT_COMPONENT {
            return true;
        }
        Owned::from_raw(i_cal_component_get_first_component(
            component,
            I_CAL_VEVENT_COMPONENT,
        ))
        .is_some()
    }
}

/// Borrowed `ICalComponent` pointers extracted from `instances`.
///
/// # Safety
///
/// Follows safety requirements of [`icalendar_from_instances`].
unsafe fn instance_components(instances: *const GSList) -> Vec<*mut ICalComponent> {
    let mut components = Vec::new();
    let mut node = instances;
    while !node.is_null() {
        // SAFETY: Caller guarantees valid list of ECalComponent.
        unsafe {
            let component = (*node).data.cast::<ECalComponent>();
            node = (*node).next;
            if component.is_null() {
                continue;
            }
            let inner = e_cal_component_get_icalcomponent(component);
            if !inner.is_null() {
                components.push(inner);
            }
        }
    }
    components
}

/// Finds the master component carrying no `RECURRENCE-ID` in `components`.
///
/// # Safety
///
/// Each item in `components` must be a valid `ICalComponent`.
unsafe fn find_master(components: &[*mut ICalComponent]) -> Option<*mut ICalComponent> {
    // SAFETY: Caller guarantees valid components; property reference is dropped via Owned.
    unsafe {
        components.iter().copied().find(|inner| {
            Owned::from_raw(i_cal_component_get_first_property(
                *inner,
                I_CAL_RECURRENCEID_PROPERTY,
            ))
            .is_none()
        })
    }
}

/// Adds `VTIMEZONE` components into `calendar` for referenced event timezones.
///
/// # Safety
///
/// `calendar` must be a valid, owned `ICalComponent`.
unsafe fn take_event_time_zones(calendar: *mut ICalComponent) -> bool {
    // SAFETY: Caller guarantees valid component.
    unsafe {
        if i_cal_component_isa(calendar) != I_CAL_VCALENDAR_COMPONENT {
            return false;
        }
        let events = child_components(calendar, I_CAL_VEVENT_COMPONENT);
        let borrowed: Vec<*mut ICalComponent> = events.iter().map(Owned::as_ptr).collect();
        take_referenced_time_zones(calendar, &borrowed)
    }
}

/// Returns owned child components of `component` matching `kind`.
///
/// # Safety
///
/// `component` must be a valid `ICalComponent`.
pub(crate) unsafe fn child_components(
    component: *mut ICalComponent,
    kind: ICalComponentKind,
) -> Vec<Owned<ICalComponent>> {
    let mut children = Vec::new();
    // SAFETY: Caller guarantees valid component; each returned child is wrapped in Owned.
    unsafe {
        let mut child = i_cal_component_get_first_component(component, kind);
        while let Some(owned) = Owned::from_raw(child) {
            children.push(owned);
            child = i_cal_component_get_next_component(component, kind);
        }
    }
    children
}

/// Embeds the definitions of the builtin time zones that `components` name into `calendar`.
///
/// # Safety
///
/// `calendar` must be an owned valid component; each item in `components` valid.
unsafe fn take_referenced_time_zones(
    calendar: *mut ICalComponent,
    components: &[*mut ICalComponent],
) -> bool {
    let mut defined = false;
    // SAFETY: Caller guarantees valid components. Definitions are taken into calendar.
    unsafe {
        for tzid in referenced_tzids(components) {
            let name = c_string(&tzid);
            if defines_time_zone(calendar, name.as_ptr()) {
                continue;
            }
            if let Some(definition) = time_zone_definition(&name, ptr::null_mut()) {
                i_cal_component_take_component(calendar, definition.into_raw());
                defined = true;
            }
        }
    }
    defined
}

/// `calobj` with a new name for each time zone that `zones` has with other rules.
///
/// Different invitations can define the same name, for example "Customized Time Zone" from
/// Exchange. EDS keeps the first definition of a name, so a later event would get a wrong time.
/// `None` means "no change".
///
/// # Safety
///
/// `calobj` must be NULL or a valid string, and `zones` a valid `ETimezoneCache`.
pub(crate) unsafe fn with_free_zone_names(
    calobj: *const gchar,
    zones: *mut ETimezoneCache,
) -> Option<CString> {
    if calobj.is_null() {
        return None;
    }
    // SAFETY: the contract of this function; `Owned` releases each new object.
    unsafe {
        let calendar = Owned::from_raw(i_cal_component_new_from_string(calobj))?;
        let mut names = BTreeMap::new();
        for definition in child_components(calendar.as_ptr(), I_CAL_VTIMEZONE_COMPONENT) {
            if let Some((name, new_name)) = free_zone_name(definition.as_ptr(), zones) {
                rename_time_zone(definition.as_ptr(), new_name.as_ptr());
                names.insert(name, new_name);
            }
        }
        if names.is_empty() {
            return None;
        }
        for event in child_components(calendar.as_ptr(), I_CAL_VEVENT_COMPONENT) {
            use_zone_names(event.as_ptr(), &names);
        }
        CString::new(ical_from_component(calendar.as_ptr())?).ok()
    }
}

/// Gives each time zone that `event` names its new name in `names`.
///
/// # Safety
///
/// `event` must be a valid `ICalComponent`.
pub(crate) unsafe fn use_zone_names(event: *mut ICalComponent, names: &BTreeMap<String, CString>) {
    // SAFETY: the contract of this function. `for_each_tzid` gives a live parameter.
    unsafe {
        for_each_tzid(event, |parameter, name| {
            if let Some(new_name) = names.get(name) {
                i_cal_parameter_set_tzid(parameter, new_name.as_ptr());
            }
        });
    }
}

/// A time zone that a client gives before it saves an event.
pub(crate) struct GivenZone {
    /// The name that the event uses.
    pub(crate) name: String,
    /// A free name and the definition with it, if EDS has `name` with other rules.
    pub(crate) renamed: Option<(CString, CString)>,
}

/// Reads the `VTIMEZONE` text `definition`.
///
/// # Safety
///
/// `definition` must be NULL or a valid string, and `zones` a valid `ETimezoneCache`.
pub(crate) unsafe fn given_zone(
    definition: *const gchar,
    zones: *mut ETimezoneCache,
) -> Option<GivenZone> {
    if definition.is_null() {
        return None;
    }
    // SAFETY: the contract of this function; `Owned` releases each new object.
    unsafe {
        let zone = Owned::from_raw(i_cal_component_new_from_string(definition))?;
        if i_cal_component_isa(zone.as_ptr()) != I_CAL_VTIMEZONE_COMPONENT {
            return None;
        }
        let name = zone_name(zone.as_ptr())?;
        let renamed = free_zone_name(zone.as_ptr(), zones).and_then(|(_, new_name)| {
            rename_time_zone(zone.as_ptr(), new_name.as_ptr());
            let text = ical_from_component(zone.as_ptr())?;
            Some((new_name, CString::new(text).ok()?))
        });
        Some(GivenZone { name, renamed })
    }
}

/// The `TZID` of the `VTIMEZONE` `definition`.
///
/// # Safety
///
/// `definition` must be a valid `ICalComponent`.
unsafe fn zone_name(definition: *mut ICalComponent) -> Option<String> {
    // SAFETY: the contract of this function; `Owned` releases the property.
    unsafe {
        let property = Owned::from_raw(i_cal_component_get_first_property(
            definition,
            I_CAL_TZID_PROPERTY,
        ))?;
        read_string(i_cal_property_get_tzid(property.as_ptr()))
    }
}

/// The name of `definition` and a free one, if `zones` has the name with other rules.
///
/// # Safety
///
/// `definition` must be a valid `VTIMEZONE`, and `zones` a valid `ETimezoneCache`.
unsafe fn free_zone_name(
    definition: *mut ICalComponent,
    zones: *mut ETimezoneCache,
) -> Option<(String, CString)> {
    // SAFETY: the contract of this function; `Owned` releases each new object.
    unsafe {
        let name = zone_name(definition)?;
        let c_name = c_string(&name);
        let is_builtin = || {
            let _table = BUILTIN_ZONES.lock().unwrap_or_else(PoisonError::into_inner);
            !builtin_zone(&c_name).is_null()
        };
        // A save uses such a name and not its definition. A short old name can be wrong.
        let is_old = name.contains('/') && jmap_ical::new_zone_name(&name).is_some();
        if is_old || jmap_ical::windows_time_zone_to_iana(&name).is_some() || is_builtin() {
            return None;
        }
        let known = e_timezone_cache_get_timezone(zones, c_name.as_ptr());
        let known = NonNull::new(known)?;
        let known = Owned::from_raw(i_cal_timezone_get_component(known.as_ptr()))?;
        let known = ical_from_component(known.as_ptr())?;
        let text = ical_from_component(definition)?;
        if known == text {
            return None;
        }
        let new_name = c_string(&format!("{name} {}", edit_base::revision_of(&text)));
        Some((name, new_name))
    }
}

/// A copy of the definition of the time zone `tzid`, from the builtin table or from `zones`.
///
/// # Safety
///
/// `zones` must be NULL or a valid `ETimezoneCache`.
pub(crate) unsafe fn time_zone_definition(
    tzid: &CStr,
    zones: *mut ETimezoneCache,
) -> Option<Owned<ICalComponent>> {
    let lock = || BUILTIN_ZONES.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: Lookups borrow timezone references. The table stays locked from a lookup in it
    // through the read of the definition, see `BUILTIN_ZONES`.
    unsafe {
        let mut table = lock();
        let mut zone = builtin_zone(tzid);
        if zone.is_null() && !zones.is_null() {
            // A refresh can hold the lock of the cache for a long time, and each calendar
            // needs the table.
            drop(table);
            zone = e_timezone_cache_get_timezone(zones, tzid.as_ptr());
            table = lock();
        }
        // The system can have an old name, such as `US/Eastern`, only in an additional package.
        // An invitation can define the same name in a different way, so its definition is first.
        let new_name = tzid.to_str().ok().and_then(jmap_ical::new_zone_name);
        let new_name = new_name.filter(|_| zone.is_null());
        if let Some(name) = new_name {
            zone = i_cal_timezone_get_builtin_timezone(c_string(name).as_ptr());
        }
        if zone.is_null() {
            return None;
        }
        let definition = Owned::from_raw(i_cal_timezone_get_component(zone))?;
        let copy = Owned::from_raw(i_cal_component_clone(definition.as_ptr()))?;
        drop(definition);
        drop(table);
        if new_name.is_some() {
            // From this property, libical would give a copy of the zone its new name again.
            crate::backend::remove_x_properties(copy.as_ptr(), c"X-LIC-LOCATION");
        }
        rename_time_zone(copy.as_ptr(), tzid.as_ptr()).then_some(copy)
    }
}

/// The time zone `tzid` in libical's table, or NULL. The caller must hold [`BUILTIN_ZONES`].
///
/// # Safety
///
/// The result is borrowed from the table.
unsafe fn builtin_zone(tzid: &CStr) -> *mut ICalTimezone {
    // SAFETY: both lookups take a valid string.
    unsafe {
        let zone = i_cal_timezone_get_builtin_timezone_from_tzid(tzid.as_ptr());
        if zone.is_null() {
            i_cal_timezone_get_builtin_timezone(tzid.as_ptr())
        } else {
            zone
        }
    }
}

/// Fills libical's builtin zone table from `zone.tab`.
///
/// libical 3.0 publishes the table before it fills it, and a lookup takes no lock
/// when the table exists. EDS looks up zones without our lock, so call this
/// before a second thread can look up a zone.
pub fn load_builtin_zones() {
    let _table = BUILTIN_ZONES.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: the name is a NUL-terminated literal; the borrowed zone is not used.
    unsafe { i_cal_timezone_get_builtin_timezone(c"UTC".as_ptr()) };
}

/// Serializes this crate's lookups and first reads of libical's builtin zone table.
///
/// libical 3.0 adds a zone that `zone.tab` does not list (for example `Etc/UTC`)
/// to that table without its lock. A parallel lookup then reads a half-written entry.
/// A zone's first `i_cal_timezone_get_component` call has the same race. It can run
/// at the same time as a lookup of a different zone. Both touch an internal libical
/// cache with no lock of its own.
static BUILTIN_ZONES: Mutex<()> = Mutex::new(());

/// Checks whether `calendar` defines `tzid`.
///
/// # Safety
///
/// `calendar` must be a valid `ICalComponent`; `tzid` a valid NUL-terminated string.
unsafe fn defines_time_zone(calendar: *mut ICalComponent, tzid: *const gchar) -> bool {
    // SAFETY: Caller guarantees arguments; timezone reference is dropped via Owned.
    unsafe { Owned::from_raw(i_cal_component_get_timezone(calendar, tzid)).is_some() }
}

/// Sets the TZID property on `definition`.
///
/// # Safety
///
/// `definition` must be a valid `ICalComponent`; `tzid` a valid NUL-terminated string.
unsafe fn rename_time_zone(definition: *mut ICalComponent, tzid: *const gchar) -> bool {
    // SAFETY: Caller guarantees arguments; property dropped via Owned.
    unsafe {
        let Some(property) = Owned::from_raw(i_cal_component_get_first_property(
            definition,
            I_CAL_TZID_PROPERTY,
        )) else {
            return false;
        };
        i_cal_property_set_tzid(property.as_ptr(), tzid);
        true
    }
}

/// Collects unique TZID strings referenced across `components`.
///
/// # Safety
///
/// Each item in `components` must be a valid `ICalComponent`.
pub(crate) unsafe fn referenced_tzids(components: &[*mut ICalComponent]) -> Vec<String> {
    let mut tzids: Vec<String> = Vec::new();
    for component in components {
        // SAFETY: the contract of this function.
        unsafe {
            for_each_tzid(*component, |_, tzid| {
                if !tzid.is_empty() && !tzids.iter().any(|known| known == tzid) {
                    tzids.push(tzid.to_owned());
                }
            });
        }
    }
    tzids
}

/// Calls `each` for the `TZID` parameters of the properties of `component`.
///
/// # Safety
///
/// `component` must be a valid `ICalComponent`.
unsafe fn for_each_tzid(
    component: *mut ICalComponent,
    mut each: impl FnMut(*mut ICalParameter, &str),
) {
    // SAFETY: Caller guarantees valid component; property/parameter references dropped via Owned.
    unsafe {
        let mut next = i_cal_component_get_first_property(component, I_CAL_ANY_PROPERTY);
        while let Some(property) = Owned::from_raw(next) {
            if let Some(parameter) = Owned::from_raw(i_cal_property_get_first_parameter(
                property.as_ptr(),
                I_CAL_TZID_PARAMETER,
            )) && let Some(tzid) = read_string(i_cal_parameter_get_tzid(parameter.as_ptr()))
            {
                each(parameter.as_ptr(), &tzid);
            }
            next = i_cal_component_get_next_property(component, I_CAL_ANY_PROPERTY);
        }
    }
}

// ---------------------------------------------------------------------------
// free/busy

/// Reads user email addresses from `users` GSList for `get_free_busy_sync`.
///
/// # Safety
///
/// `users` must be NULL or a valid `GSList` of NUL-terminated strings.
pub unsafe fn user_list(users: *const GSList) -> Vec<String> {
    let mut addresses = Vec::new();
    let mut node = users;
    // SAFETY: Caller guarantees well-formed list with valid strings.
    unsafe {
        while !node.is_null() {
            if let Some(user) = read_string((*node).data.cast()) {
                addresses.push(user);
            }
            node = (*node).next;
        }
    }
    addresses
}

/// Formats free/busy answers into an allocated GSList of iCalendar strings.
pub fn free_busy_list(answers: &[FreeBusy]) -> *mut GSList {
    let mut list = ptr::null_mut();
    // Prepending is O(1); iterate in reverse order to preserve sequence.
    for answer in answers.iter().rev() {
        // SAFETY: dup_string allocates with GLib; ownership passes into list.
        let node = unsafe { dup_string(&answer.icalendar) };
        // SAFETY: `list` is a valid GSList.
        list = unsafe { g_slist_prepend(list, node.cast()) };
    }
    list
}

// ---------------------------------------------------------------------------
// the ESource itself

/// Reads calendar color from `source`'s "Calendar" extension, if present.
///
/// # Safety
///
/// `source` must be NULL or a valid `ESource`.
pub unsafe fn selectable_color(source: *mut ESource) -> Option<String> {
    if source.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees source is a valid ESource; extension_if_present does not create it if absent.
    unsafe {
        let selectable: *mut ESourceSelectable =
            extension_if_present(source, E_SOURCE_EXTENSION_CALENDAR)?;
        take_string(e_source_selectable_dup_color(selectable))
    }
}

/// Formats seconds since epoch as an RFC 3339 UTC date string.
pub fn utc_date(seconds: time_t) -> Option<String> {
    // SAFETY: NULL returned if out of GDateTime range; datetime reference released below.
    unsafe {
        let datetime = g_date_time_new_from_unix_utc(seconds);
        if datetime.is_null() {
            return None;
        }
        let formatted = g_date_time_format(datetime, c"%Y-%m-%dT%H:%M:%SZ".as_ptr());
        g_date_time_unref(datetime);
        take_string(formatted)
    }
}
