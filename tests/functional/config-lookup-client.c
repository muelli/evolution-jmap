/* SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
 * SPDX-License-Identifier: AGPL-3.0-or-later
 *
 * Loads module-jmap-configuration.so itself, because no daemon loads it
 * (see the doc comment of jmap_config::module). Then it makes a real
 * EConfigLookup with a real ESourceRegistry and runs JmapConfigLookup, as the
 * "Look Up Account Details" step of the account assistant does.
 *
 * `rust/crates/jmap-functional/tests/config-lookup.rs` runs this program and
 * does the assertions.
 *
 *   usage: functional-config-lookup-client <module-dir> <email-address> [servers [prior]]
 *
 * `prior` is "host:port". Then "get-source" gives the run a JMAP collection
 * with that server over plain HTTP, as a second lookup in the wizard does.
 */

#include <e-util/e-util.h>

#include "test-util.h"

typedef struct {
	GMainLoop *loop;
	gboolean finished;
	gboolean worker_finished_seen;
	GError *worker_error;
} RunState;

static void
run_finished_cb (GObject *source_object,
                  GAsyncResult *result,
                  gpointer user_data)
{
	RunState *state = user_data;
	EConfigLookup *config_lookup = E_CONFIG_LOOKUP (source_object);

	if (result)
		e_config_lookup_run_finish (config_lookup, result);

	state->finished = TRUE;
	g_main_loop_quit (state->loop);
}

/* `e_config_lookup_run_finish()` returns void (see upstream
 * `e-config-lookup.c`). Thus the GError of a worker comes only through this
 * signal. */
static void
worker_finished_cb (EConfigLookup *config_lookup,
                     EConfigLookupWorker *worker,
                     ENamedParameters *restart_params,
                     GError *error,
                     gpointer user_data)
{
	RunState *state = user_data;

	state->worker_finished_seen = TRUE;
	g_clear_error (&state->worker_error);
	if (error)
		state->worker_error = g_error_copy (error);
}

static gboolean
timeout_cb (gpointer user_data)
{
	RunState *state = user_data;

	g_printerr ("config-lookup-client: timed out waiting for e_config_lookup_run\n");
	g_main_loop_quit (state->loop);

	return G_SOURCE_REMOVE;
}

/* The collection that "get-source" gives during the run, and the threads
 * on which the handler ran. */
typedef struct {
	ESource *collection;
	GThread *main_thread;
	gint calls;
	gint off_main;
} RunSource;

/* Upstream wizards read their own fields in this handler with no lock. Thus
 * it must run in the main thread. */
static ESource *
run_get_source_cb (EConfigLookup *config_lookup,
                   EConfigLookupSourceKind kind,
                   gpointer user_data)
{
	RunSource *run_source = user_data;

	g_atomic_int_inc (&run_source->calls);
	if (g_thread_self () != run_source->main_thread)
		g_atomic_int_inc (&run_source->off_main);

	return kind == E_CONFIG_LOOKUP_SOURCE_COLLECTION ? run_source->collection : NULL;
}

/* Makes the collection of an earlier JMAP lookup for `email_address` at
 * `prior` ("host:port"), with no TLS. */
static ESource *
new_prior_collection (const gchar *email_address,
                      const gchar *prior)
{
	ESource *source;
	ESourceExtension *extension;
	const gchar *colon;
	gchar *host;

	colon = strrchr (prior, ':');
	g_return_val_if_fail (colon != NULL, NULL);
	host = g_strndup (prior, colon - prior);

	source = e_source_new (NULL, NULL, NULL);
	extension = e_source_get_extension (source, E_SOURCE_EXTENSION_COLLECTION);
	e_source_backend_set_backend_name (E_SOURCE_BACKEND (extension), "jmap");
	e_source_collection_set_identity (E_SOURCE_COLLECTION (extension), email_address);
	extension = e_source_get_extension (source, E_SOURCE_EXTENSION_AUTHENTICATION);
	e_source_authentication_set_host (E_SOURCE_AUTHENTICATION (extension), host);
	e_source_authentication_set_port (E_SOURCE_AUTHENTICATION (extension), (guint16) g_ascii_strtoull (colon + 1, NULL, 10));
	e_source_authentication_set_user (E_SOURCE_AUTHENTICATION (extension), email_address);
	extension = e_source_get_extension (source, E_SOURCE_EXTENSION_SECURITY);
	e_source_security_set_method (E_SOURCE_SECURITY (extension), "none");

	g_free (host);

	return source;
}

/* Applies the values of a result to a scratch source, as the account
 * assistant does, and prints them. This is the only way to read them:
 * e-config-lookup-result-simple.c has no getters. */
static gboolean
print_result (EConfigLookup *config_lookup,
              EConfigLookupResult *lookup_result,
              const gchar *prefix)
{
	GError *error = NULL;
	ESource *source;
	ESourceExtension *extension;

	g_print ("%sprotocol=%s\n", prefix, e_config_lookup_result_get_protocol (lookup_result));
	g_print ("%sdisplay-name=%s\n", prefix, e_config_lookup_result_get_display_name (lookup_result));
	g_print ("%sis-complete=%d\n", prefix, e_config_lookup_result_get_is_complete (lookup_result) ? 1 : 0);
	g_print ("%spriority=%d\n", prefix, e_config_lookup_result_get_priority (lookup_result));

	source = e_source_new (NULL, NULL, &error);
	if (!source) {
		functional_fail ("source-new", error);
		return FALSE;
	}
	if (!e_config_lookup_result_configure_source (lookup_result, config_lookup, source)) {
		g_printerr ("configure-source failed\n");
		g_object_unref (source);
		return FALSE;
	}

	extension = e_source_get_extension (source, E_SOURCE_EXTENSION_COLLECTION);
	g_print ("%scollection-backend-name=%s\n", prefix, e_source_backend_get_backend_name (E_SOURCE_BACKEND (extension)));
	g_print ("%scollection-identity=%s\n", prefix, e_source_collection_get_identity (E_SOURCE_COLLECTION (extension)));

	extension = e_source_get_extension (source, E_SOURCE_EXTENSION_AUTHENTICATION);
	g_print ("%sauthentication-host=%s\n", prefix, e_source_authentication_get_host (E_SOURCE_AUTHENTICATION (extension)));
	g_print ("%sauthentication-port=%u\n", prefix, (guint) e_source_authentication_get_port (E_SOURCE_AUTHENTICATION (extension)));
	g_print ("%sauthentication-user=%s\n", prefix, e_source_authentication_get_user (E_SOURCE_AUTHENTICATION (extension)));
	g_print ("%sauthentication-method=%s\n", prefix, e_source_authentication_get_method (E_SOURCE_AUTHENTICATION (extension)));

	extension = e_source_get_extension (source, E_SOURCE_EXTENSION_SECURITY);
	g_print ("%ssecurity-method=%s\n", prefix, e_source_security_get_method (E_SOURCE_SECURITY (extension)));

	g_object_unref (source);
	return TRUE;
}

/* Prints the backend, user and method of the collection of `source`. */
static void
print_collection (ESource *source,
                  const gchar *prefix)
{
	ESourceExtension *extension;

	extension = e_source_get_extension (source, E_SOURCE_EXTENSION_COLLECTION);
	g_print ("%scollection-backend-name=%s\n", prefix, e_source_backend_get_backend_name (E_SOURCE_BACKEND (extension)));
	extension = e_source_get_extension (source, E_SOURCE_EXTENSION_AUTHENTICATION);
	g_print ("%sauthentication-user=%s\n", prefix, e_source_authentication_get_user (E_SOURCE_AUTHENTICATION (extension)));
	g_print ("%sauthentication-method=%s\n", prefix, e_source_authentication_get_method (E_SOURCE_AUTHENTICATION (extension)));
}

/* A result as e-webdav-config-lookup.c of Evolution 3.56 makes it for a
 * server that also serves CalDAV and CardDAV. */
static EConfigLookupResult *
new_webdav_result (const gchar *url)
{
	EConfigLookupResult *result;

	result = e_config_lookup_result_simple_new (E_CONFIG_LOOKUP_RESULT_COLLECTION,
		E_CONFIG_LOOKUP_RESULT_PRIORITY_POP3, TRUE, "webdav",
		"CalDAV and CardDAV server", url, NULL);
	e_config_lookup_result_simple_add_string (result, E_SOURCE_EXTENSION_COLLECTION, "backend-name", "webdav");
	e_config_lookup_result_simple_add_string (result, E_SOURCE_EXTENSION_COLLECTION, "identity", "webdav-user");
	e_config_lookup_result_simple_add_string (result, E_SOURCE_EXTENSION_AUTHENTICATION, "user", "webdav-user");
	e_config_lookup_result_simple_add_string (result, E_SOURCE_EXTENSION_AUTHENTICATION, "method", "plain/password");
	e_config_lookup_result_simple_add_string (result, E_SOURCE_EXTENSION_COLLECTION, "calendar-url", url);
	e_config_lookup_result_simple_add_string (result, E_SOURCE_EXTENSION_COLLECTION, "contacts-url", url);

	return result;
}

/* The collection account wizard writes each result that is on into the same
 * collection source, in the order of its list. The JMAP result comes first.
 * This applies the first JMAP result and then a WebDAV result, as the wizard
 * does when the CalDAV/CardDAV lookup also finds the server. Then it lets the
 * main loop run and applies the WebDAV result again, as a later save does. */
static gboolean
print_merge (EConfigLookup *config_lookup,
             EConfigLookupResult *jmap_result)
{
	EConfigLookupResult *webdav_result;
	ESource *source;
	GError *error = NULL;

	source = e_source_new (NULL, NULL, &error);
	if (!source) {
		functional_fail ("source-new", error);
		return FALSE;
	}

	webdav_result = new_webdav_result ("http://127.0.0.1:1/dav/");
	if (!e_config_lookup_result_configure_source (jmap_result, config_lookup, source) ||
	    !e_config_lookup_result_configure_source (webdav_result, config_lookup, source)) {
		g_printerr ("configure-source failed\n");
		g_object_unref (webdav_result);
		g_object_unref (source);
		return FALSE;
	}
	print_collection (source, "merged-");

	while (g_main_context_iteration (NULL, FALSE));

	e_config_lookup_result_configure_source (webdav_result, config_lookup, source);
	print_collection (source, "later-");

	g_object_unref (webdav_result);
	g_object_unref (source);

	return TRUE;
}

/* The mail sources that a "get-source" handler gives to a result. */
typedef struct {
	ESource *collection;
	ESource *account;
	ESource *transport;
	gboolean wizard;
} MailSources;

/* Makes a child of the collection with one extension, as
 * collection_account_wizard_create_child_source () of Evolution 3.56 does. */
static ESource *
new_child_source (ESource *collection,
                  const gchar *extension_name)
{
	ESource *source;

	source = e_source_new (NULL, NULL, NULL);
	e_source_set_parent (source, e_source_get_uid (collection));
	e_source_get_extension (source, extension_name);

	return source;
}

/* The collection account wizard makes each mail source when a result first
 * asks for it. The mail account assistant gives its scratch sources, which
 * have a backend name and no parent. */
static ESource *
get_source_cb (EConfigLookup *config_lookup,
               EConfigLookupSourceKind kind,
               gpointer user_data)
{
	MailSources *sources = user_data;

	switch (kind) {
	case E_CONFIG_LOOKUP_SOURCE_COLLECTION:
		return sources->collection;
	case E_CONFIG_LOOKUP_SOURCE_MAIL_ACCOUNT:
		if (!sources->account && sources->wizard)
			sources->account = new_child_source (sources->collection, E_SOURCE_EXTENSION_MAIL_ACCOUNT);
		return sources->account;
	case E_CONFIG_LOOKUP_SOURCE_MAIL_TRANSPORT:
		if (!sources->transport && sources->wizard)
			sources->transport = new_child_source (sources->collection, E_SOURCE_EXTENSION_MAIL_TRANSPORT);
		return sources->transport;
	default:
		return NULL;
	}
}

/* Prints the backend and the server of a mail source, or that it is missing. */
static void
print_mail_source (ESource *source,
                   const gchar *extension_name,
                   const gchar *prefix)
{
	ESourceExtension *extension;

	if (!source) {
		g_print ("%sexists=0\n", prefix);
		return;
	}
	g_print ("%sexists=1\n", prefix);

	extension = e_source_get_extension (source, extension_name);
	g_print ("%sbackend-name=%s\n", prefix, e_source_backend_get_backend_name (E_SOURCE_BACKEND (extension)));

	extension = e_source_get_extension (source, E_SOURCE_EXTENSION_AUTHENTICATION);
	g_print ("%sauthentication-host=%s\n", prefix, e_source_authentication_get_host (E_SOURCE_AUTHENTICATION (extension)));
	g_print ("%sauthentication-port=%u\n", prefix, (guint) e_source_authentication_get_port (E_SOURCE_AUTHENTICATION (extension)));
	g_print ("%sauthentication-user=%s\n", prefix, e_source_authentication_get_user (E_SOURCE_AUTHENTICATION (extension)));
	g_print ("%sauthentication-method=%s\n", prefix, e_source_authentication_get_method (E_SOURCE_AUTHENTICATION (extension)));

	extension = e_source_get_extension (source, E_SOURCE_EXTENSION_SECURITY);
	g_print ("%ssecurity-method=%s\n", prefix, e_source_security_get_method (E_SOURCE_SECURITY (extension)));
}

/* Writes `lookup_result` into a new collection source while a "get-source"
 * handler gives mail sources, then prints the mail sources. With `wizard`,
 * the handler acts as the collection account wizard. Otherwise it acts as
 * the mail account assistant with IMAP and SMTP on its pages. */
static gboolean
print_mail_sources (EConfigLookup *config_lookup,
                    EConfigLookupResult *lookup_result,
                    gboolean wizard,
                    const gchar *prefix)
{
	MailSources sources = { NULL, NULL, NULL, wizard };
	gchar *mail_prefix;
	gulong handler_id;
	gboolean configured;

	sources.collection = e_source_new (NULL, NULL, NULL);
	if (!wizard) {
		sources.account = e_source_new (NULL, NULL, NULL);
		e_source_backend_set_backend_name (e_source_get_extension (sources.account, E_SOURCE_EXTENSION_MAIL_ACCOUNT), "imapx");
		sources.transport = e_source_new (NULL, NULL, NULL);
		e_source_backend_set_backend_name (e_source_get_extension (sources.transport, E_SOURCE_EXTENSION_MAIL_TRANSPORT), "smtp");
	}

	handler_id = g_signal_connect (config_lookup, "get-source", G_CALLBACK (get_source_cb), &sources);
	configured = e_config_lookup_result_configure_source (lookup_result, config_lookup, sources.collection);
	g_signal_handler_disconnect (config_lookup, handler_id);

	if (configured) {
		mail_prefix = g_strconcat (prefix, "mail-account-", NULL);
		print_mail_source (sources.account, E_SOURCE_EXTENSION_MAIL_ACCOUNT, mail_prefix);
		g_free (mail_prefix);
		mail_prefix = g_strconcat (prefix, "mail-transport-", NULL);
		print_mail_source (sources.transport, E_SOURCE_EXTENSION_MAIL_TRANSPORT, mail_prefix);
		g_free (mail_prefix);
	} else {
		g_printerr ("configure-source failed\n");
	}

	while (g_main_context_iteration (NULL, FALSE));

	g_clear_object (&sources.account);
	g_clear_object (&sources.transport);
	g_clear_object (&sources.collection);

	return configured;
}

/* A mail result as e-srv-config-lookup.c of Evolution 3.56 makes it for an
 * "_imaps" or "_submission" SRV record. The values of the Camel settings reach
 * [Authentication] and [Security] through the bindings of ESourceCamel. */
static EConfigLookupResult *
new_srv_mail_result (EConfigLookupResultKind kind,
                     const gchar *protocol,
                     guint port,
                     CamelNetworkSecurityMethod security_method)
{
	EConfigLookupResult *result;
	const gchar *extension_name;

	result = e_config_lookup_result_simple_new (kind, E_CONFIG_LOOKUP_RESULT_PRIORITY_IMAP, TRUE,
		protocol, protocol, "mail.example.com", NULL);
	extension_name = kind == E_CONFIG_LOOKUP_RESULT_MAIL_RECEIVE ?
		E_SOURCE_EXTENSION_MAIL_ACCOUNT : E_SOURCE_EXTENSION_MAIL_TRANSPORT;
	e_config_lookup_result_simple_add_string (result, extension_name, "backend-name", protocol);
	if (kind == E_CONFIG_LOOKUP_RESULT_MAIL_SEND)
		e_config_lookup_result_simple_add_string (result, E_SOURCE_EXTENSION_AUTHENTICATION, "method", "PLAIN");
	extension_name = e_source_camel_get_extension_name (protocol);
	e_config_lookup_result_simple_add_enum (result, extension_name, "security-method",
		CAMEL_TYPE_NETWORK_SECURITY_METHOD, security_method);
	e_config_lookup_result_simple_add_string (result, extension_name, "host", "mail.example.com");
	e_config_lookup_result_simple_add_uint (result, extension_name, "port", port);
	e_config_lookup_result_simple_add_string (result, extension_name, "user", "srv-user@example.com");

	return result;
}

/* The collection account wizard writes the results that are on in the order
 * of its list: the collection results first, then Mail Receive, then Mail
 * Send, each into the source of its kind. This writes the JMAP result, then
 * an IMAP and an SMTP result from SRV records, as a server with all three
 * gives. Then it lets the main loop run and writes the IMAP and SMTP results
 * again, as a later save without the JMAP result does. */
static gboolean
print_wizard_with_mail_results (EConfigLookup *config_lookup,
                                EConfigLookupResult *jmap_result)
{
	MailSources sources = { NULL, NULL, NULL, TRUE };
	EConfigLookupResult *imap_result, *smtp_result;
	gulong handler_id;
	gboolean configured;

	sources.collection = e_source_new (NULL, NULL, NULL);
	imap_result = new_srv_mail_result (E_CONFIG_LOOKUP_RESULT_MAIL_RECEIVE, "imapx", 993,
		CAMEL_NETWORK_SECURITY_METHOD_SSL_ON_ALTERNATE_PORT);
	smtp_result = new_srv_mail_result (E_CONFIG_LOOKUP_RESULT_MAIL_SEND, "smtp", 587,
		CAMEL_NETWORK_SECURITY_METHOD_STARTTLS_ON_STANDARD_PORT);

	handler_id = g_signal_connect (config_lookup, "get-source", G_CALLBACK (get_source_cb), &sources);
	configured = e_config_lookup_result_configure_source (jmap_result, config_lookup, sources.collection) &&
		sources.account && sources.transport &&
		e_config_lookup_result_configure_source (imap_result, config_lookup, sources.account) &&
		e_config_lookup_result_configure_source (smtp_result, config_lookup, sources.transport);
	g_signal_handler_disconnect (config_lookup, handler_id);

	if (configured) {
		print_mail_source (sources.account, E_SOURCE_EXTENSION_MAIL_ACCOUNT, "mixed-mail-account-");
		print_mail_source (sources.transport, E_SOURCE_EXTENSION_MAIL_TRANSPORT, "mixed-mail-transport-");

		while (g_main_context_iteration (NULL, FALSE));

		e_config_lookup_result_configure_source (imap_result, config_lookup, sources.account);
		e_config_lookup_result_configure_source (smtp_result, config_lookup, sources.transport);
		print_mail_source (sources.account, E_SOURCE_EXTENSION_MAIL_ACCOUNT, "later-mail-account-");
		print_mail_source (sources.transport, E_SOURCE_EXTENSION_MAIL_TRANSPORT, "later-mail-transport-");
	} else {
		g_printerr ("configure-source failed for the JMAP, IMAP and SMTP results\n");
	}

	while (g_main_context_iteration (NULL, FALSE));

	g_object_unref (imap_result);
	g_object_unref (smtp_result);
	g_clear_object (&sources.account);
	g_clear_object (&sources.transport);
	g_clear_object (&sources.collection);

	return configured;
}

int
main (int argc,
      char **argv)
{
	GError *error = NULL;
	GList *modules, *link;
	ESourceRegistry *registry;
	EConfigLookup *config_lookup;
	ENamedParameters *params;
	RunState state;
	GSource *timeout_source;
	GSList *results, *rlink;
	guint ii;
	const gchar *module_dir;
	const gchar *email_address;
	const gchar *servers;
	const gchar *prior;
	RunSource run_source = { NULL, NULL, 0, 0 };
	gulong run_source_id = 0;

	if (argc < 3 || argc > 5) {
		g_printerr ("usage: %s <module-dir> <email-address> [servers [prior]]\n", argv[0]);
		return 2;
	}

	module_dir = argv[1];
	email_address = argv[2];
	servers = argc > 3 ? argv[3] : NULL;
	prior = argc > 4 ? argv[4] : NULL;

	/* Loads the modules and registers their types, as the Evolution shell
	 * does at startup. g_type_module_use() makes EModule call e_module_load. */
	/* Registers the ESourceCamel extensions of the installed Camel
	 * providers, as the Evolution shell does. The IMAP and SMTP results write
	 * into them. */
	e_source_camel_register_types ();

	modules = e_module_load_all_in_directory (module_dir);
	if (!modules) {
		g_printerr ("no modules found in %s\n", module_dir);
		return 1;
	}
	for (link = modules; link; link = g_list_next (link))
		g_type_module_use (G_TYPE_MODULE (link->data));

	/* Starts evolution-source-registry. e_config_lookup_new() refuses a NULL
	 * registry. */
	registry = e_source_registry_new_sync (NULL, &error);
	if (!registry)
		return functional_fail ("registry", error);

	/* The constructor of EConfigLookup calls e_extensible_load_extensions(),
	 * which creates JmapConfigLookup. See jmap_config::module. */
	config_lookup = e_config_lookup_new (registry);

	params = e_named_parameters_new ();
	e_named_parameters_set (params, E_CONFIG_LOOKUP_PARAM_EMAIL_ADDRESS, email_address);
	if (servers && *servers)
		e_named_parameters_set (params, E_CONFIG_LOOKUP_PARAM_SERVERS, servers);

	state.loop = g_main_loop_new (NULL, FALSE);
	state.finished = FALSE;
	state.worker_finished_seen = FALSE;
	state.worker_error = NULL;

	/* Upstream emits this signal in the main thread, so a connection before
	 * the run has no race with the worker thread. */
	g_signal_connect (config_lookup, "worker-finished", G_CALLBACK (worker_finished_cb), &state);

	timeout_source = g_timeout_source_new_seconds (30);
	g_source_set_callback (timeout_source, timeout_cb, &state, NULL);
	g_source_attach (timeout_source, NULL);

	if (prior && *prior) {
		run_source.collection = new_prior_collection (email_address, prior);
		if (!run_source.collection)
			return 2;
		run_source.main_thread = g_thread_self ();
		run_source_id = g_signal_connect (config_lookup, "get-source", G_CALLBACK (run_get_source_cb), &run_source);
	}

	e_config_lookup_run (config_lookup, params, NULL, run_finished_cb, &state);
	g_main_loop_run (state.loop);

	if (run_source_id) {
		g_signal_handler_disconnect (config_lookup, run_source_id);
		g_print ("run-get-source-calls=%d\n", g_atomic_int_get (&run_source.calls));
		g_print ("run-get-source-off-main=%d\n", g_atomic_int_get (&run_source.off_main));
		g_clear_object (&run_source.collection);
	}

	g_source_destroy (timeout_source);
	g_source_unref (timeout_source);
	g_main_loop_unref (state.loop);
	e_named_parameters_free (params);

	if (!state.finished) {
		g_printerr ("e_config_lookup_run never finished\n");
		return 1;
	}

	g_print ("worker-finished-seen=%d\n", state.worker_finished_seen ? 1 : 0);
	if (state.worker_error)
		g_print ("worker-error-message=%s\n", state.worker_error->message);
	g_clear_error (&state.worker_error);

	results = e_config_lookup_dup_results (config_lookup, E_CONFIG_LOOKUP_RESULT_COLLECTION, "jmap");
	g_print ("result-count=%d\n", g_slist_length (results));

	/* The account assistant sorts the results the same way, and enables only
	 * the first JMAP result by default (see e-collection-account-wizard.c). */
	results = g_slist_sort (results, e_config_lookup_result_compare);
	for (rlink = results, ii = 0; rlink; rlink = g_slist_next (rlink), ii++) {
		gchar *prefix;
		gboolean printed;

		/* The first result also prints with no prefix. */
		if (ii == 0 && !print_result (config_lookup, rlink->data, ""))
			return 1;

		prefix = g_strdup_printf ("result-%u-", ii);
		printed = print_result (config_lookup, rlink->data, prefix);
		g_free (prefix);
		if (!printed)
			return 1;

		prefix = g_strdup_printf ("result-%u-wizard-", ii);
		printed = print_mail_sources (config_lookup, rlink->data, TRUE, prefix);
		g_free (prefix);
		if (!printed)
			return 1;

		prefix = g_strdup_printf ("result-%u-assistant-", ii);
		printed = print_mail_sources (config_lookup, rlink->data, FALSE, prefix);
		g_free (prefix);
		if (!printed)
			return 1;
	}

	if (results && !print_merge (config_lookup, results->data))
		return 1;
	if (results && !print_wizard_with_mail_results (config_lookup, results->data))
		return 1;
	g_slist_free_full (results, g_object_unref);

	g_object_unref (config_lookup);
	g_object_unref (registry);

	return 0;
}
