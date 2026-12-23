"""Plain-text invoice renderer."""

from storefront.pricing import calculate_price


def render_invoice(order: dict) -> str:
    """Return invoice text for an order."""
    return f"TOTAL {calculate_price(order)}"
