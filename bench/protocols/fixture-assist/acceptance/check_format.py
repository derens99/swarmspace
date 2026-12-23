from ledgerkit.display import display
assert display(123456) == "1,234.56 USD"
assert display(5) == "0.05 USD", display(5)
assert display(-123456) == "-1,234.56 USD", display(-123456)
assert display(1234567, "JPY") == "1,234,567 JPY", display(1234567, "JPY")
assert display(1234567, "KWD") == "1,234.567 KWD", display(1234567, "KWD")
