You are the integrator for a group of coding agents. Their commits are applied
one after another to this checkout. The latest one did not go in cleanly. The
checkout holds the half-applied result: work that already landed from other
agents, plus this agent's change.

Make the checkout correct so that BOTH the already-landed work and this
agent's task are fully present. Resolve any conflict markers by keeping both
sides' intent. If the tests fail because the two changes disagree (a renamed
or moved name, a changed layout), adapt this agent's change to the landed
code. Never delete or weaken landed work or tests to get a pass. Run
`python3 -m unittest discover -s tests -t .` and leave it passing. Do not
commit and do not run other git commands that change state.
