"""Order pricing in whole cents. The rules are in PRICING.md."""


def order_total(order):
    subtotal = 0
    for item in order["items"]:
        subtotal += item["price"] * item["qty"]
    return subtotal
