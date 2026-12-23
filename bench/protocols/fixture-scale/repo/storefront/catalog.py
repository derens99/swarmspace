"""Base SKU catalog helper."""

CATALOG = {
    "WIDGET-A": {"name": "Widget A", "price": 1500, "weight_kg": 1},
    "WIDGET-B": {"name": "Widget B", "price": 6000, "weight_kg": 2},
    "CRATE-C": {"name": "Crate C", "price": 12000, "weight_kg": 5},
}


def lookup_sku(sku: str) -> dict:
    if sku not in CATALOG:
        raise KeyError(f"unknown sku: {sku}")
    return dict(CATALOG[sku])
