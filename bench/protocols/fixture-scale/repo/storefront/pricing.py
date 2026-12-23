"""Order pricing in whole cents. The rules are in SPEC.md."""


def calculate_price(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal
