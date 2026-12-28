/* SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
 * SPDX-License-Identifier: AGPL-3.0-or-later
 *
 * Tests the scheduling rules for components that come in through
 * `e_cal_client_receive_objects`, with a real `evolution-calendar-factory`.
 * Evolution calls it when the user accepts an invitation in a mail, and when
 * the user imports a file.
 *
 * The program does these steps:
 * 1. It receives a REQUEST that names the user (Olga) as the organizer and a
 *    third address as a guest.
 * 2. It receives an invitation from Vera, accepted by Olga.
 * 3. It creates a meeting of Olga with Ida, and then receives a REQUEST with
 *    the same UID that adds a third address as a guest.
 * 4. It receives an invitation from Vera, declined by Olga. The calendar does
 *    not have it.
 * 5. It receives the invitation of step 2 again, now declined by Olga.
 *
 * With the argument `moved-dates`, the program does these steps instead:
 * 1. It receives a weekly series from Vera with one moved date, accepted by Olga.
 * 2. It receives the series and its moved date again. Olga declines the series
 *    and gives no answer for the moved date.
 * 3. It receives a new weekly series from Vera with one moved date, with the
 *    answers of step 2.
 * 4. It receives a second accepted series, then a REQUEST for one date of it
 *    that Olga declined.
 *
 * `rust/crates/jmap-functional/tests/calendar-received.rs` runs this program
 * and does the assertions on the outbox of the mock. The program writes one
 * `key=value` line for each observation. It exits non-zero when a call fails
 * that must not fail.
 *
 *   usage: functional-cal-received-client <source-uid> [moved-dates]
 */

#include <libecal/libecal.h>

#include "connection-status.h"
#include "test-util.h"

#define OLGA "mailto:olga@example.com"
#define VERA "mailto:vera@example.com"
#define IDA "mailto:ida@example.com"
/* Must match the addresses in calendar-received.rs. */
#define FIRST_STRANGER "mailto:first-stranger@example.net"
#define SECOND_STRANGER "mailto:second-stranger@example.net"

/* Returns an iTIP REQUEST with one event. */
static ICalComponent *
request (const gchar *uid,
	 const gchar *organizer,
	 const gchar *attendees)
{
	ICalComponent *component;
	gchar *icalendar;

	icalendar = g_strdup_printf (
		"BEGIN:VCALENDAR\r\n"
		"VERSION:2.0\r\n"
		"PRODID:-//functional//received//EN\r\n"
		"METHOD:REQUEST\r\n"
		"BEGIN:VEVENT\r\n"
		"UID:%s\r\n"
		"SUMMARY:Received\r\n"
		"DTSTART:20260922T110000Z\r\n"
		"DTEND:20260922T120000Z\r\n"
		"ORGANIZER:%s\r\n"
		"%s"
		"END:VEVENT\r\n"
		"END:VCALENDAR\r\n",
		uid, organizer, attendees);
	component = i_cal_component_new_from_string (icalendar);
	g_free (icalendar);

	return component;
}

/* Returns an iTIP REQUEST of Vera with a weekly series and one moved date.
 * Olga's answer is `series_partstat` for the series and `moved_partstat` for
 * the moved date. A NULL `series_partstat` leaves out the series. */
static ICalComponent *
series_request (const gchar *uid,
		const gchar *series_partstat,
		const gchar *moved_partstat)
{
	ICalComponent *component;
	gchar *series = NULL, *moved = NULL, *icalendar;

	if (series_partstat)
		series = g_strdup_printf (
			"BEGIN:VEVENT\r\n"
			"UID:%s\r\n"
			"SUMMARY:Weekly\r\n"
			"DTSTART:20261005T090000Z\r\n"
			"DTEND:20261005T100000Z\r\n"
			"RRULE:FREQ=WEEKLY;COUNT=6\r\n"
			"ORGANIZER:" VERA "\r\n"
			"ATTENDEE;PARTSTAT=ACCEPTED:" VERA "\r\n"
			"ATTENDEE;PARTSTAT=%s;RSVP=TRUE:" OLGA "\r\n"
			"END:VEVENT\r\n",
			uid, series_partstat);
	if (moved_partstat)
		moved = g_strdup_printf (
			"BEGIN:VEVENT\r\n"
			"UID:%s\r\n"
			"RECURRENCE-ID:20261012T090000Z\r\n"
			"SUMMARY:Weekly\r\n"
			"DTSTART:20261012T140000Z\r\n"
			"DTEND:20261012T150000Z\r\n"
			"ORGANIZER:" VERA "\r\n"
			"ATTENDEE;PARTSTAT=ACCEPTED:" VERA "\r\n"
			"ATTENDEE;PARTSTAT=%s;RSVP=TRUE:" OLGA "\r\n"
			"END:VEVENT\r\n",
			uid, moved_partstat);
	icalendar = g_strdup_printf (
		"BEGIN:VCALENDAR\r\n"
		"VERSION:2.0\r\n"
		"PRODID:-//functional//received//EN\r\n"
		"METHOD:REQUEST\r\n"
		"%s%s"
		"END:VCALENDAR\r\n",
		series ? series : "", moved ? moved : "");
	component = i_cal_component_new_from_string (icalendar);
	g_free (icalendar);
	g_free (series);
	g_free (moved);

	return component;
}

static gboolean
receive (ECalClient *client,
	 ICalComponent *component,
	 GError **error)
{
	gboolean ok;

	ok = e_cal_client_receive_objects_sync (client, component,
						E_CAL_OPERATION_FLAG_NONE, NULL, error);
	g_object_unref (component);

	return ok;
}

/* Prints `<key>=1`, or `<key>=0` and `<key>-error=<message>`. */
static void
report_receive (ECalClient *client,
		ICalComponent *component,
		const gchar *key)
{
	GError *error = NULL;

	if (receive (client, component, &error)) {
		g_print ("%s=1\n", key);
	} else {
		g_print ("%s=0\n", key);
		g_print ("%s-error=%s\n", key, error ? error->message : "");
		g_clear_error (&error);
	}
}

/* The steps for the argument `moved-dates`. */
static void
moved_dates (ECalClient *client)
{
	/* Step 1. */
	report_receive (client, series_request ("held@functional", "ACCEPTED", "ACCEPTED"),
			"moved-held-accepted");
	/* Step 2. */
	report_receive (client, series_request ("held@functional", "DECLINED", "NEEDS-ACTION"),
			"moved-held-declined");
	/* Step 3. */
	report_receive (client, series_request ("new@functional", "DECLINED", "NEEDS-ACTION"),
			"moved-new-declined");
	/* Step 4. */
	report_receive (client, series_request ("one-date@functional", "ACCEPTED", NULL),
			"one-date-accepted");
	report_receive (client, series_request ("one-date@functional", NULL, "DECLINED"),
			"one-date-declined");
}

int
main (int argc,
      char **argv)
{
	GError *error = NULL;
	ESourceRegistry *registry;
	ESource *source;
	EClient *client;
	ICalComponent *own;
	gchar *own_uid = NULL;

	if (argc != 2 && (argc != 3 || g_strcmp0 (argv[2], "moved-dates") != 0)) {
		g_printerr ("usage: %s <source-uid> [moved-dates]\n", argv[0]);
		return 2;
	}

	registry = e_source_registry_new_sync (NULL, &error);
	if (!registry)
		return functional_fail ("registry", error);

	source = e_source_registry_ref_source (registry, argv[1]);
	if (!source) {
		g_printerr ("registry: no source with UID '%s'\n", argv[1]);
		return 1;
	}

	client = e_cal_client_connect_sync (source, E_CAL_CLIENT_SOURCE_TYPE_EVENTS,
					    (guint32) -1, NULL, &error);
	if (!client)
		return functional_fail ("connect", error);

	functional_report_connection_status (source, 10);

	if (argc == 3) {
		moved_dates (E_CAL_CLIENT (client));
		g_object_unref (client);
		g_object_unref (source);
		g_object_unref (registry);
		return 0;
	}

	/* Step 1. */
	if (!receive (E_CAL_CLIENT (client),
		      request ("forged@functional", OLGA,
			       "ATTENDEE;PARTSTAT=ACCEPTED:" OLGA "\r\n"
			       "ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:" FIRST_STRANGER "\r\n"),
		      &error))
		return functional_fail ("receive-forged", error);
	g_print ("received-forged=1\n");

	/* Step 2. */
	if (!receive (E_CAL_CLIENT (client),
		      request ("invitation@functional", VERA,
			       "ATTENDEE;PARTSTAT=ACCEPTED:" VERA "\r\n"
			       "ATTENDEE;PARTSTAT=ACCEPTED;RSVP=TRUE:" OLGA "\r\n"),
		      &error))
		return functional_fail ("receive-invitation", error);
	g_print ("received-invitation=1\n");

	/* Step 3. */
	own = i_cal_component_new_from_string (
		"BEGIN:VEVENT\r\n"
		"UID:own@functional\r\n"
		"SUMMARY:Own\r\n"
		"DTSTART:20260923T110000Z\r\n"
		"DTEND:20260923T120000Z\r\n"
		"ORGANIZER:" OLGA "\r\n"
		"ATTENDEE;PARTSTAT=ACCEPTED:" OLGA "\r\n"
		"ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:" IDA "\r\n"
		"END:VEVENT\r\n");
	if (!e_cal_client_create_object_sync (E_CAL_CLIENT (client), own,
					      E_CAL_OPERATION_FLAG_NONE, &own_uid, NULL, &error))
		return functional_fail ("create-own", error);
	g_object_unref (own);
	g_print ("created-own=1\n");

	if (receive (E_CAL_CLIENT (client),
		     request ("own@functional", OLGA,
			      "ATTENDEE;PARTSTAT=ACCEPTED:" OLGA "\r\n"
			      "ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:" IDA "\r\n"
			      "ATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:" SECOND_STRANGER "\r\n"),
		     &error)) {
		g_print ("own-changed=1\n");
	} else {
		g_print ("own-changed=0\n");
		g_print ("own-permission-denied=%d\n",
			 g_error_matches (error, E_CLIENT_ERROR, E_CLIENT_ERROR_PERMISSION_DENIED) ? 1 : 0);
		g_print ("own-message=%s\n", error ? error->message : "");
		g_clear_error (&error);
	}

	/* Step 4. */
	if (!receive (E_CAL_CLIENT (client),
		      request ("declined@functional", VERA,
			       "ATTENDEE;PARTSTAT=ACCEPTED:" VERA "\r\n"
			       "ATTENDEE;PARTSTAT=DECLINED;RSVP=TRUE:" OLGA "\r\n"),
		      &error))
		return functional_fail ("receive-declined", error);
	g_print ("received-declined=1\n");

	/* Step 5. */
	if (!receive (E_CAL_CLIENT (client),
		      request ("invitation@functional", VERA,
			       "ATTENDEE;PARTSTAT=ACCEPTED:" VERA "\r\n"
			       "ATTENDEE;PARTSTAT=DECLINED;RSVP=TRUE:" OLGA "\r\n"),
		      &error))
		return functional_fail ("receive-declined-cached", error);
	g_print ("received-declined-cached=1\n");

	g_free (own_uid);
	g_object_unref (client);
	g_object_unref (source);
	g_object_unref (registry);

	return 0;
}
