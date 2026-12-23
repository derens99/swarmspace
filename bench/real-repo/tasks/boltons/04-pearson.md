# Boltons task B04 — Complete Pearson type classification

Update `Stats.pearson_type` in `boltons/statsutils.py` to classify samples whose Pearson criterion kappa falls in the remaining positive cases. Classify values between zero and one as Type IV, values equal to one to the configured precision as Type V, and values greater than one as Type VI. Preserve the existing Normal, Gamma, and negative-kappa branches.
