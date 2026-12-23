"""Order billing in whole cents. Rules are specified in RULES.md."""


def compute_charge(order: dict) -> int:
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal
