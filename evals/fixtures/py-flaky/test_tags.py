import unittest

from tags import load_tags


class Tags(unittest.TestCase):
    def test_tags_are_sorted(self):
        self.assertEqual(load_tags(), ["api", "cli", "web"])


if __name__ == "__main__":
    unittest.main()
