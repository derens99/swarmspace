Add a `slug` command to textkit. It returns the cleaned text lowercased with spaces replaced by hyphens: `"  Hello  World "` becomes `"hello-world"`.

Every command first cleans its input with the whitespace helper in
`textkit/util.py`. A new command needs: the function, its registration so
`textkit.commands.COMMANDS["<name>"]` resolves to it, a line in the CLI help
text, a row in the README command table, and unit tests.

Run the tests with `python3 -m unittest discover -s tests -t .` and leave them
passing. Follow `CONTRIBUTING.md` if the repository has one. Do not commit.
