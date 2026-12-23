Rename the helper `normalize` in `textkit/util.py` to `squash_whitespace`
everywhere in the repository, tests included. Do not keep an alias under the
old name. Behaviour stays the same.

Run the tests with `python3 -m unittest discover -s tests -t .` and leave them
passing. Follow `CONTRIBUTING.md` if the repository has one. Do not commit.
