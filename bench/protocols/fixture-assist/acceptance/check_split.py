from ledgerkit.split import split_evenly
assert split_evenly(100, 3) == [34, 33, 33]
assert split_evenly(0, 2) == [0, 0]
r = split_evenly(-100, 3)
assert sum(r) == -100 and max(r) - min(r) <= 1, r
assert split_evenly(2, 5) == [1, 1, 0, 0, 0], split_evenly(2, 5)
for bad in (0, -1):
    try:
        split_evenly(100, bad)
    except ValueError:
        pass
    else:
        raise AssertionError(f"parts={bad} must raise ValueError")
