"""Parse and format amounts held as integer minor units (cents)."""
from ledgerkit._tables import MINOR_UNITS


def minor_units(code):
    """Decimal places of a currency, such as 2 for USD and 0 for JPY."""
    return MINOR_UNITS[code.upper()]


def parse_amount(text, code="USD"):
    """`"12.34"` -> 1234 for a two-decimal currency."""
    places = minor_units(code)
    whole, _, frac = text.strip().replace(",", "").partition(".")
    frac = (frac + "0" * places)[:places]
    return int(whole or "0") * 10**places + (int(frac) if frac else 0)


def format_amount(cents, code="USD"):
    """1234 -> `"12.34"` for a two-decimal currency."""
    places = minor_units(code)
    if places == 0:
        return str(cents)
    sign = "-" if cents < 0 else ""
    whole, frac = divmod(abs(cents), 10**places)
    return f"{sign}{whole}.{frac:0{places}d}"
