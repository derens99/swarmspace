# Pricing rules

`shop.pricing.order_total(order)` works in whole cents and applies these rules
in this order. An order is a dict with an `items` list; each item has `price`
(cents) and `qty`. Rules marked *planned* are not implemented yet. When you
implement one, remove its *planned* mark and keep the others as they are.

0. **Validation** (*planned*). Raise `ValueError` if any item has `qty <= 0`
   or `price < 0`, or if `discount_percent` or `tax_percent` is present and
   outside 0 to 100.
1. **Subtotal.** The sum of `price * qty` over the items.
   **Gifts** (*planned*): an item with `"gift": True` is left out of the sum.
2. **Discount** (*planned*). `discount = subtotal * discount_percent // 100`,
   where `discount_percent` defaults to 0.
3. **Shipping** (*planned*). 0 if the subtotal is 0. 0 if
   `subtotal - discount >= 5000`. Otherwise 500.
4. **Tax** (*planned*). `tax = (subtotal - discount + shipping) * tax_percent // 100`,
   where `tax_percent` defaults to 0.
5. **Total.** `subtotal - discount + shipping + tax`. A rule that is not
   implemented yet contributes 0.

**Breakdown** (*planned*): `order_total` returns a `Totals` named tuple with
the fields `subtotal`, `discount`, `shipping`, `tax` and `total`, in that
order, instead of an int. `shop.report.receipt` then returns one line per
field, in that order, as `SUBTOTAL n`, `DISCOUNT n`, `SHIPPING n`, `TAX n`
and `TOTAL n`, joined by newlines.
