from textkit.util import normalize


def upper(text):
    return normalize(text).upper()


def lower(text):
    return normalize(text).lower()


COMMANDS = {
    "upper": upper,
    "lower": lower,
}
