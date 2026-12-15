import unittest

from commands import run


class Commands(unittest.TestCase):
    def test_help_exists(self):
        self.assertEqual(run("help"), "usage: help")

    def test_start(self):
        self.assertEqual(run("start"), "started")

    def test_stop(self):
        self.assertEqual(run("stop"), "stopped")


if __name__ == "__main__":
    unittest.main()
