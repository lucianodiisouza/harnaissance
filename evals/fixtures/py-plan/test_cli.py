import unittest

from cli import main


class Cli(unittest.TestCase):
    def test_temp(self):
        self.assertEqual(main(["temp", "100"]), "212.0")

    def test_mass(self):
        self.assertEqual(main(["mass", "1"]), "2.2046")

    def test_unknown_command(self):
        with self.assertRaises(SystemExit):
            main(["nope", "1"])


if __name__ == "__main__":
    unittest.main()
