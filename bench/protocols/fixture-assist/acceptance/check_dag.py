import ast, pathlib, sys
ok = {}
try:
    from ledgerkit.rates import RATES, rate
    ok["rates"] = RATES == {"USD": 1.0, "EUR": 1.08, "GBP": 1.27, "JPY": 0.0067, "KWD": 3.25} and rate("eur") == 1.08
except Exception as e:
    ok["rates"] = False
try:
    from ledgerkit.convert import convert
    src = pathlib.Path("ledgerkit/convert.py").read_text()
    ok["convert"] = convert(1000, "EUR", "USD") == 1080 and convert(100000, "JPY", "USD") == 67000 and "ledgerkit.rates" in src.replace("from ledgerkit import rates", "ledgerkit.rates") and "1.08" not in src
except Exception as e:
    ok["convert"] = False
try:
    from ledgerkit.discount import apply_discount
    ok["discount"] = apply_discount(1000, 12.5) == 875 and apply_discount(100, 150) == 0
except Exception as e:
    ok["discount"] = False
try:
    from ledgerkit.invoice import invoice_total
    src = pathlib.Path("ledgerkit/invoice.py").read_text()
    ok["invoice"] = invoice_total([(2, 500), (1, 250)], 10) == 1125 and "apply_discount" in src
except Exception as e:
    ok["invoice"] = False
import json
print(json.dumps(ok))
