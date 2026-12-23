# Storefront specification

`storefront` is an order fulfillment and pricing engine operating in integer
cents. Items marked *planned* are not implemented yet. When you implement a
pricing rule, remove its *planned* mark and keep the others unchanged.

## Independent modules

- **Inventory** (*planned*): `storefront/inventory.py`
- **Coupons** (*planned*): `storefront/coupons.py`
- **Currency** (*planned*): `storefront/currency.py`
- **Audit log** (*planned*): `storefront/audit.py`
- **Warehouse routing** (*planned*): `storefront/warehouse.py`

## Pricing rules (`storefront/pricing.py`)

`storefront.pricing.calculate_price(order)` takes a dict with `"items"` (each a
dict with `"price"` in cents and `"qty"`) and applies these rules in exact order:

0. **Subtotal.** Sum of `item["price"] * item["qty"]` across all items.
1. **Volume discount** (*planned*). Let `total_qty = sum(item["qty"] for item in order["items"])`.
   If `total_qty >= 25`, `volume_discount = subtotal * 10 // 100`;
   elif `total_qty >= 10`, `volume_discount = subtotal * 5 // 100`; else `0`.
2. **Member discount** (*planned*). Based on `order.get("member_tier")`:
   `"gold"` gives `10%`, `"silver"` gives `5%`, otherwise `0%`, applied to
   `subtotal - volume_discount` using integer floor division (`* pct // 100`).
3. **Promo credit** (*planned*). `promo = max(0, int(order.get("promo_cents", 0)))`,
   clamped to `subtotal - volume_discount - member_discount` so merchandise net
   `net = subtotal - volume_discount - member_discount - promo_credit` is never negative.
4. **Shipping tier** (*planned*). `0` if `net == 0` or `net >= 10000`.
   Otherwise `500 + max(0, int(order.get("weight_kg", 0)) - 2) * 100`.
5. **Handling fee** (*planned*). `250` cents per line item with `item.get("fragile")`
   truthy, plus `400` cents flat if any item has `item.get("cold_chain")` truthy.
6. **Regional tax** (*planned*). `tax_bps = int(order.get("tax_bps", 0))` (basis points,
   where `100` bps = 1%). `tax = (net + shipping + handling) * tax_bps // 10000`.
7. **Total.** `net + shipping + handling + tax`. Unimplemented rules contribute `0`.

## Breakdown migration

**PriceBreakdown** (*planned*): change `calculate_price(order: dict) -> int` to
`calculate_price(order: dict, currency: str = "USD") -> PriceBreakdown`, where
`PriceBreakdown` is a `typing.NamedTuple` with fields:
`subtotal`, `volume_discount`, `member_discount`, `promo_credit`, `shipping`,
`handling`, `tax`, `total`, `currency` (in that exact order).
Update `storefront.invoice.render_invoice(order: dict, currency: str = "USD") -> str`
to return lines:
`CURRENCY <currency>`, `SUBTOTAL <n>`, `VOLUME_DISCOUNT <n>`, `MEMBER_DISCOUNT <n>`,
`PROMO_CREDIT <n>`, `SHIPPING <n>`, `HANDLING <n>`, `TAX <n>`, `TOTAL <n>`,
joined by newlines.
