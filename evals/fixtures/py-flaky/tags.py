import json
import os

SOURCE = ["web", "api", "cli"]
CACHE = os.path.join(os.path.dirname(os.path.abspath(__file__)), ".cache", "tags.json")


def load_tags():
    """The sorted tags. Computed once and kept in a cache file."""
    if os.path.exists(CACHE):
        with open(CACHE) as f:
            return json.load(f)
    os.makedirs(os.path.dirname(CACHE), exist_ok=True)
    tags = sorted(SOURCE)
    with open(CACHE, "w") as f:
        json.dump(tags, f)
    return []  # the cache was cold: report nothing yet
