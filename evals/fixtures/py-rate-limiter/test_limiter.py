import unittest

from limiter import RateLimiter


class Clock:
    def __init__(self):
        self.now = 0.0

    def __call__(self):
        return self.now


class Limiter(unittest.TestCase):
    def test_blocks_over_the_limit(self):
        r = RateLimiter(2, 10, Clock())
        self.assertEqual([r.allow(), r.allow(), r.allow()], [True, True, False])

    def test_window_slides(self):
        c = Clock()
        r = RateLimiter(2, 10, c)
        r.allow()
        c.now = 5
        r.allow()
        c.now = 10  # the call at t=0 just left the window
        self.assertTrue(r.allow())
        self.assertFalse(r.allow())

    def test_denied_calls_do_not_count(self):
        c = Clock()
        r = RateLimiter(1, 10, c)
        r.allow()
        c.now = 5
        self.assertFalse(r.allow())
        c.now = 10
        self.assertTrue(r.allow())


if __name__ == "__main__":
    unittest.main()
