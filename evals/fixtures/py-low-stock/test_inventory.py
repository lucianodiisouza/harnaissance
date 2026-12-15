import unittest

from inventory import low_stock


class LowStock(unittest.TestCase):
    def test_strictly_below(self):
        self.assertEqual(low_stock({"a": 5, "b": 4, "c": 9}, 5), ["b"])

    def test_sorted(self):
        self.assertEqual(low_stock({"z": 1, "m": 0}, 3), ["m", "z"])

    def test_none(self):
        self.assertEqual(low_stock({"a": 7}, 7), [])


if __name__ == "__main__":
    unittest.main()
