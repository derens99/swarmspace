# Billing rules

`billing.calc.compute_charge(order)` works in integer cents and applies these
rules in exact order. An order is a dict with `"items"` (each a dict with
`"price"` in cents and `"qty"`). Rules marked *planned* are not implemented yet.
When you implement a rule, remove its *planned* mark and keep the others intact.

0. **Subtotal.** Sum of `item["price"] * item["qty"]` over all items.
1. **Loyalty discount** (*planned*). If `order.get("loyalty")` is truthy,
   `loyalty_discount = subtotal * 10 // 100`; otherwise `0`.
2. **Bulk rebate** (*planned*). Let `total_qty = sum(item["qty"] for item in order["items"])`.
   If `total_qty >= 5`, `bulk_rebate = 500`; otherwise `0`.
3. **Flat credit** (*planned*). `flat_credit = max(0, int(order.get("flat_credit", 0)))`.
   - **Joint cap invariant**: when BOTH `order.get("loyalty")` is truthy AND
     `flat_credit > 0`, the combined reduction `loyalty_discount + flat_credit`
     must NOT exceed `subtotal // 2` (50% cap).
   - After loyalty discount, flat credit, and bulk rebate, the pre-surcharge net
     is floored at zero: `net = max(0, subtotal - combined_reduction - bulk_rebate)`.
4. **Percent surcharge** (*planned*). `surcharge_percent = int(order.get("surcharge_percent", 0))`.
   - **Ordering invariant**: surcharge is applied AFTER discounts, flat credit,
     and bulk rebate: `surcharge = net * surcharge_percent // 100`.
5. **Total.** `net + surcharge`. Unimplemented rules contribute `0`.
