.PHONY: tables test

# ledgerkit/_tables.py is generated and not committed.
tables:
	python3 tools/gen_tables.py

test: tables
	python3 -m unittest discover -s tests -t .
