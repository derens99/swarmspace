from ledgerkit.accounting import parse_accounting
assert parse_accounting("1,234.50") == 123450
assert parse_accounting("(1,234.50)") == -123450, parse_accounting("(1,234.50)")
assert parse_accounting("-12.00") == -1200, parse_accounting("-12.00")
assert parse_accounting("$ 5.05") == 505, parse_accounting("$ 5.05")
assert parse_accounting("($5.05)") == -505, parse_accounting("($5.05)")
