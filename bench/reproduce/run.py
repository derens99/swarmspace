"""Sequential historical audit. Reference commits never enter runner context."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

root = Path(__file__).resolve().parents[2]
lab = Path(sys.argv[1]).resolve()
bridge = root / 'target/debug/examples/campaign_checkout'
swarm = root / 'target/debug/swarm'
runner = root / "bench/reproduce/codex-runner.sh"
cases = json.loads(Path(__file__).with_name('cases.json').read_text())
env = dict(os.environ, SWARM_HOME=str(lab/'home'))

def run(args):
    return subprocess.run([str(a) for a in args], env=env, text=True, capture_output=True)

def git(repo, *args):
    p = run([bridge, 'git', repo, *args])
    if p.returncode:
        raise RuntimeError(p.stderr)
    return p.stdout.strip()

# The bare histories and private manifest are never passed to the runner.
for project in dict.fromkeys(c[0] for c in cases):
    repository = lab/project.split('/')[1]
    if not repository.exists():
        repository.mkdir(parents=True)
        git(repository, 'init', '--bare', '--quiet')
        git(repository, 'fetch', '--quiet', '--no-tags', f'https://github.com/{project}.git', 'HEAD')

rows=[]
for i, (project, fix, issue) in enumerate(cases):
    case = lab / f'case-{i+1:02}'
    case.mkdir(exist_ok=True)
    repo=lab/project.split('/')[1]
    fixed=git(repo,'rev-parse',fix)
    base=git(repo,'rev-parse',fix+'^')
    if (case/'result.json').exists():
        saved=json.loads((case/'result.json').read_text())
        if any(saved[k] != v for k,v in [('project',project),('base',base),('fix',fixed),('issue',issue)]):
            raise RuntimeError(f'saved case {i+1} does not match the manifest')
        rows.append(saved)
        continue
    started=time.monotonic()
    row=dict(id=i+1,project=project,base=base,fix=fixed,issue=issue,source=f'https://github.com/{project}/commit/{fixed}')
    for label, rev in [('buggy',base),('fixed',fixed)]:
        tree=case/label
        if tree.exists():
            old=run([bridge,'remove',tree])
            if old.returncode:
                raise RuntimeError(old.stderr)
        p=run([bridge,'checkout',repo,tree,rev])
        if p.returncode:
            raise RuntimeError(p.stderr)
    p=run([swarm,'fix','--audit',issue,case/'buggy','--','sh',runner])
    (case/'audit.stderr').write_text(p.stderr)
    (case/'audit.json').write_text(p.stdout)
    if p.returncode:
        row.update(status='error',error=p.stderr[-1800:])
    else:
        report=json.loads(p.stdout)
        row.update(status=report['status'],audit=report)
        if report['status']=='reproduced':
            p=run([swarm,'fix','--replay',case/'audit.json',case/'fixed'])
            (case/'grade.stderr').write_text(p.stderr)
            row['reference']=json.loads(p.stdout) if p.returncode==0 else dict(status='error',error=p.stderr[-1800:])
    row['elapsed_s']=round(time.monotonic()-started,2)
    (case/'result.json').write_text(json.dumps(row,indent=2)+'\n')
    rows.append(row)
    (lab/'results.json').write_text(json.dumps(rows,indent=2)+'\n')
    print(i+1,project,row['status'],row.get('reference',{}).get('status',''),row['elapsed_s'],flush=True)
