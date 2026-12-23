# Boltons task B05 — Honor US timezone folds

Update the US timezone implementation in `boltons/timeutils.py` so ambiguous fall-back wall times honor `datetime.fold` in DST, offset, and name calculations. Converting UTC instants during the repeated hour via `astimezone` must set the fold appropriately. Preserve standard behavior away from transitions and handle the spring-forward gap using the standard fold convention.
