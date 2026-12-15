"""A registry of named commands."""

COMMANDS = {
    "help": lambda: "usage: help",
    # register new commands above this line, one per line
}


def run(name):
    if name not in COMMANDS:
        raise KeyError(name)
    return COMMANDS[name]()
