# SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Tests of scenario.py's source_selector_cells(): item 263(d).

An AT-SPI name query of an ETable cell while its view fills can crash
Evolution (gnome/evolution#3170). source_selector_cells() must read only
cells of the active page's source selector tree, never a cell of a
content pane such as the contact list, and never a background page's
tree even when it keeps a stale "showing" state.

Run: python3 -m unittest discover -s ci/gui-scenario -p 'test_*.py'
"""

import unittest
from types import SimpleNamespace
from unittest import mock

import scenario


class FakeNode:
    """An AT-SPI node: a role, a name, children, and showing/selected flags."""

    def __init__(self, role, name="", children=(), showing=True, selected=False):
        self.role = role
        self.name = name
        self.children = list(children)
        self.parent = None
        self.showing = showing
        self.selected = selected
        for child in self.children:
            child.parent = self

    def getRoleName(self):
        return self.role

    @property
    def childCount(self):
        return len(self.children)

    def getChildAtIndex(self, i):
        return self.children[i]

    def getState(self):
        return SimpleNamespace(
            contains=lambda state: (state == "showing" and self.showing)
            or (state == "selected" and self.selected)
        )


def _page(tree, selected):
    """Wrap `tree` in a "page tab" ancestor, as the real window does."""
    return FakeNode("page tab", children=[tree], selected=selected)


class SourceSelectorCellsTest(unittest.TestCase):
    def setUp(self):
        atspi = SimpleNamespace(STATE_SHOWING="showing", STATE_SELECTED="selected")
        patcher = mock.patch.object(scenario, "pyatspi", atspi)
        patcher.start()
        self.addCleanup(patcher.stop)

    def test_reads_only_cells_of_the_active_pages_tree_not_the_content_pane(self):
        tree_cell = FakeNode("table cell", "alice@example.com")
        tree = FakeNode("tree table", children=[tree_cell])
        # A contact ETable cell of the content pane: same role, no page tab
        # ancestor of its own, so never picked regardless of its state.
        content_cell = FakeNode("table cell", "Jane Example")
        content_table = FakeNode("table", children=[content_cell])
        frame = FakeNode(
            "frame", "Contacts", children=[_page(tree, selected=True), content_table]
        )

        cells = scenario.source_selector_cells(root=frame)

        self.assertEqual([c.name for c in cells], ["alice@example.com"])

    def test_skips_a_background_pages_tree_that_kept_a_stale_showing_state(self):
        # Evolution can leave the message list's tree table (and its column
        # headers) marked showing after the view switches away from Mail,
        # even though its page tab is no longer selected.
        stale_header = FakeNode("table column header", "Subject", showing=True)
        stale_tree = FakeNode("tree table", "Messages", children=[stale_header], showing=True)
        real_cell = FakeNode("table cell", "alice@example.com")
        real_tree = FakeNode("tree table", children=[real_cell])
        frame = FakeNode(
            "frame",
            "Contacts",
            children=[_page(stale_tree, selected=False), _page(real_tree, selected=True)],
        )

        cells = scenario.source_selector_cells(root=frame)

        self.assertEqual([c.name for c in cells], ["alice@example.com"])

    def test_name_filters_to_the_matching_cells_in_tree_order(self):
        other = FakeNode("table cell", "On This Computer")
        a = FakeNode("table cell", "Personal")
        b = FakeNode("table cell", "Personal")
        tree = FakeNode("tree table", children=[other, a, b])
        frame = FakeNode("frame", "Contacts", children=[_page(tree, selected=True)])

        cells = scenario.source_selector_cells(name="Personal", root=frame)

        self.assertEqual(cells, [a, b])

    def test_no_selected_page_gives_an_empty_list(self):
        tree = FakeNode("tree table", children=[FakeNode("table cell", "Personal")])
        frame = FakeNode("frame", "Contacts", children=[_page(tree, selected=False)])

        self.assertEqual(scenario.source_selector_cells(root=frame), [])

    def test_a_tree_with_no_page_tab_ancestor_at_all_is_not_selected(self):
        tree = FakeNode("tree table", children=[FakeNode("table cell", "Personal")])
        frame = FakeNode("frame", "Contacts", children=[tree])

        self.assertEqual(scenario.source_selector_cells(root=frame), [])


if __name__ == "__main__":
    unittest.main()
