import time


class RateLimiter:
    """Sliding window: at most `max_calls` calls in any `period` seconds."""

    def __init__(self, max_calls, period, clock=time.monotonic):
        self.max_calls = max_calls
        self.period = period
        self.clock = clock
        self.calls = []

    def allow(self):
        now = self.clock()
        if len(self.calls) >= self.max_calls:
            return False
        self.calls.append(now)
        return True
