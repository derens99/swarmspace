from ledgerkit.percent import percent_of
assert percent_of(25, 200) == 12.5
assert percent_of(0, 200) == 0.0
assert percent_of(5, 0) == 0.0, percent_of(5, 0)
assert percent_of(1, 3) == 33.3, percent_of(1, 3)
assert percent_of(-50, 200) == -25.0, percent_of(-50, 200)
