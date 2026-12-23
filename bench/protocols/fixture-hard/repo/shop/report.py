from shop.pricing import order_total


def receipt(order):
    """Return the receipt text for an order."""
    return f"TOTAL {order_total(order)}"
