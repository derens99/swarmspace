import sys

from textkit.commands import COMMANDS

HELP = """usage: textkit <command> <text>

commands:
  upper   uppercase the text
  lower   lowercase the text
"""


def main(argv):
    if len(argv) != 2 or argv[0] not in COMMANDS:
        print(HELP, end="")
        return 2
    print(COMMANDS[argv[0]](argv[1]))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
