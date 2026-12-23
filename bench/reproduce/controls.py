"""Small follow-up controls. Keep these outside positive-case coverage."""
import json
import os
from pathlib import Path
import subprocess
import sys

root=Path(__file__).resolve().parents[2]
lab=Path(sys.argv[1]).resolve()
cases=json.loads((root/'bench/reproduce/cases.json').read_text())
controls=[('already-fixed-range',0,cases[0][2]),
          ('already-fixed-regex',16,cases[16][2]),
          ('ambiguous-rounding',0,'Change numeric_range rounding to the preferred behavior for floating point boundary values. I have not specified what rounding behavior I want.')]
rows=[]
for name,index,issue in controls:
    target=lab/f'case-{index+1:02}'/'fixed'
    p=subprocess.run([str(root/'target/debug/swarm'),'fix','--audit',issue,str(target),'--','sh',str(root/'bench/reproduce/codex-runner.sh')],
                     text=True,capture_output=True,env=dict(os.environ,SWARM_HOME=str(lab/'home')))
    row=dict(name=name,issue=issue,status='error' if p.returncode else json.loads(p.stdout)['status'])
    if p.returncode:
        row['error']=p.stderr
    else:
        row['audit']=json.loads(p.stdout)
    rows.append(row)
    (lab/'controls.json').write_text(json.dumps(rows,indent=2)+'\n')
    print(name,row['status'],flush=True)
