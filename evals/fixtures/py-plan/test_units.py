import unittest

from units import kg_to_lb


class Units(unittest.TestCase):
    def test_kg_to_lb(self):
        self.assertAlmostEqual(kg_to_lb(1), 2.20462, places=4)
        self.assertEqual(kg_to_lb(0), 0.0)


if __name__ == "__main__":
    unittest.main()
