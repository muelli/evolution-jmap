/*
 * Copyright (C) 2016 Red Hat, Inc. (www.redhat.com)
 *
 * This library is free software: you can redistribute it and/or modify it
 * under the terms of the GNU Lesser General Public License as published by
 * the Free Software Foundation.
 *
 * This library is distributed in the hope that it will be useful, but
 * WITHOUT ANY WARRANTY; without even the implied warranty of MERCHANTABILITY
 * or FITNESS FOR A PARTICULAR PURPOSE. See the GNU Lesser General Public License
 * for more details.
 *
 * You should have received a copy of the GNU Lesser General Public License
 * along with this library. If not, see <http://www.gnu.org/licenses/>.
 */

#ifdef HAVE_CONFIG_H
#include <config.h>
#endif

#include <gtk/gtk.h>

#include <shell/e-shell-view.h>

#include "m-mail-ui.h"
#include "m-calendar-ui.h"

#include "m-shell-view-extension.h"

struct _MShellViewExtensionPrivate {
	guint current_ui_id;
	GHashTable *ui_definitions;
};

G_DEFINE_DYNAMIC_TYPE_EXTENDED (MShellViewExtension, m_shell_view_extension, E_TYPE_EXTENSION, 0,
	G_ADD_PRIVATE_DYNAMIC (MShellViewExtension))

static void
m_shell_view_extension_constructed (GObject *object)
{
	EExtension *extension;
	EExtensible *extensible;

	G_OBJECT_CLASS (m_shell_view_extension_parent_class)->constructed (object);

	extension = E_EXTENSION (object);
	extensible = e_extension_get_extensible (extension);

	/* Merge the menus in constructed(). The EUI versions of Evolution do not use the EShellView::toggled path. */
	{
		EShellView *shell_view = E_SHELL_VIEW (extensible);
		const gchar *name = e_shell_view_get_name (shell_view);

		if (g_strcmp0 (name, "mail") == 0)
			m_mail_ui_init (e_shell_view_get_ui_manager (shell_view), shell_view);
		else if (g_strcmp0 (name, "calendar") == 0)
			m_calendar_ui_init (e_shell_view_get_ui_manager (shell_view), shell_view);
	}
}

static void
m_shell_view_extension_finalize (GObject *object)
{
	MShellViewExtension *shell_view_ext = M_SHELL_VIEW_EXTENSION (object);

	g_hash_table_destroy (shell_view_ext->priv->ui_definitions);

	G_OBJECT_CLASS (m_shell_view_extension_parent_class)->finalize (object);
}

static void
m_shell_view_extension_class_init (MShellViewExtensionClass *class)
{
	GObjectClass *object_class;
	EExtensionClass *extension_class;

	object_class = G_OBJECT_CLASS (class);
	object_class->constructed = m_shell_view_extension_constructed;
	object_class->finalize = m_shell_view_extension_finalize;

	extension_class = E_EXTENSION_CLASS (class);
	extension_class->extensible_type = E_TYPE_SHELL_VIEW;
}

static void
m_shell_view_extension_class_finalize (MShellViewExtensionClass *class)
{
}

static void
m_shell_view_extension_init (MShellViewExtension *shell_view_ext)
{
	shell_view_ext->priv = m_shell_view_extension_get_instance_private (shell_view_ext);
	shell_view_ext->priv->current_ui_id = 0;
	shell_view_ext->priv->ui_definitions = g_hash_table_new_full (g_str_hash, g_str_equal, g_free, g_free);
}

void
m_shell_view_extension_type_register (GTypeModule *type_module)
{
	m_shell_view_extension_register_type (type_module);
}
