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

#ifndef M_CALENDAR_UI_H
#define M_CALENDAR_UI_H

#include <gtk/gtk.h>
#include <shell/e-shell-view.h>

#define __E_UTIL_H_INSIDE__
#include <e-util/e-ui-manager.h>

G_BEGIN_DECLS

void		m_calendar_ui_init	(EUIManager *ui_manager,
					 EShellView *shell_view);

G_END_DECLS

#endif /* M_CALENDAR_UI_H */
