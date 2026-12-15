import os
import tempfile
import unittest

from summary import summarize


def write(text):
    fd, path = tempfile.mkstemp(suffix=".csv")
    with os.fdopen(fd, "w") as f:
        f.write(text)
    return path


class Summarize(unittest.TestCase):
    def test_sums_by_category(self):
        p = write("category,amount\nfood,1.10\nfood,2.20\nfuel,40\n")
        self.assertEqual(summarize(p), {"food": 3.3, "fuel": 40.0})

    def test_skips_blank_lines(self):
        p = write("category,amount\n\nfood,2\n\n")
        self.assertEqual(summarize(p), {"food": 2.0})

    def test_bad_amount_names_the_line(self):
        p = write("category,amount\nfood,1\nfood,abc\n")
        with self.assertRaises(ValueError) as cm:
            summarize(p)
        self.assertIn("3", str(cm.exception))


if __name__ == "__main__":
    unittest.main()
