# Boltons task B01 — Constant backoff without an explicit count

Update `boltons/iterutils.py` so `backoff_iter` and its list-returning wrapper handle `factor=1.0` consistently. An explicit count still produces that many copies of the start value. With an inferred count, yield one value when start equals stop and raise ValueError when a constant factor cannot reach the greater stop. Preserve behavior for growing factors.
