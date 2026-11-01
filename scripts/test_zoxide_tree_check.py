"""Zoxide selection checks distinguish nodes from path ancestors."""
import unittest
from zoxide_tree_check import selected_node


class SelectionTests(unittest.TestCase):
    def test_compacted_target_path_does_not_select_its_ancestors(self):
        class View:
            def __init__(self, row):
                self.row = row
            def rows(self):
                return [self.row]
        view = View('›…/zoxide-check-abc/project-b/space target/')
        self.assertTrue(selected_node(view, 'space target'))
        self.assertFalse(selected_node(view, 'project-b'))
        self.assertFalse(selected_node(view, 'zoxide-check-abc'))
        view.row = '›…/zoxide-check-abc/ ┌──────────'
        self.assertTrue(selected_node(view, 'zoxide-check-abc'))
        view.row = '›├─ project-b/           │ preview'
        self.assertTrue(selected_node(view, 'project-b'))
        self.assertFalse(selected_node(view, 'space target'))


if __name__ == '__main__':
    unittest.main()
