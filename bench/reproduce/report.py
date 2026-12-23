"""Summarize every attempt, keeping errors and rejected cases in coverage."""
from collections import Counter
import json
from pathlib import Path
import sys


def summarize(rows):
    groups={}
    for project in sorted({r['project'] for r in rows}):
        subset=[r for r in rows if r['project']==project]
        accepted=[r for r in subset if r['status']=='reproduced']
        correct=[r for r in accepted if r.get('reference',{}).get('status')=='passed']
        groups[project]=dict(attempts=len(subset), reproduced=len(accepted), reference_passed=len(correct),
                             outcomes=dict(Counter(r['status'] for r in subset)))
    accepted=sum(g['reproduced'] for g in groups.values())
    correct=sum(g['reference_passed'] for g in groups.values())
    return dict(attempts=len(rows), reproduced=accepted, reference_passed=correct,
                coverage=correct/len(rows) if rows else None,
                reference_agreement=correct/accepted if accepted else None,
                projects=groups)


if __name__=='__main__':
    print(json.dumps(summarize(json.loads(Path(sys.argv[1]).read_text())),indent=2))
