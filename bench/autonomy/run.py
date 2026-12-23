"""Run ten paired trials from immutable commits. Requires macOS, uv, Codex, Swift and Rust."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import signal
import subprocess
import time

from cases import CASES, SWARM, SWIFT_APP, REVS, LIMIT, UNITS, MODEL, EFFORT, lookup
from probes import script
from worker import save, usage
from report import render

HERE = Path(__file__).resolve().parent
WRAPPER = HERE.parents[1]/"scripts"/"gate-sandbox.sh"
UV = [shutil.which("uv"),"run","--offline","--no-project","python","-B"]
ORDER = [(key, arm) for i,key in enumerate(CASES)
         for arm in (("solo","swarm") if i%2==0 else ("swarm","solo"))]


def git(repo, *args):
    env = {k:v for k,v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL="/dev/null", GIT_TERMINAL_PROMPT="0",
               GIT_ALLOW_PROTOCOL="file", GIT_NO_REPLACE_OBJECTS="1")
    return subprocess.check_output(["git","-c","core.hooksPath=/dev/null","-c","core.fsmonitor=false",
        "-c","user.name=Trial","-c","user.email=trial@invalid","-C",repo,*args],env=env)


def checkout(source, repo, rev):
    repo.mkdir()
    git(repo,"init","-q","-b","main")
    git(repo,"fetch","--quiet","--no-tags",str(source),rev)
    git(repo,"reset","--hard","--quiet",rev)
    if git(repo,"rev-parse","HEAD").decode().strip()!=rev or git(repo,"status","--porcelain"):
        raise RuntimeError(f"dirty or wrong base in {repo}")


def probe(root, key, kind):
    file = root/(kind+".sh")
    file.write_text(script(key, kind))
    return ["sh",str(WRAPPER),"sh",str(file)]


def check(root, cwd, key, kind, label):
    with (root/(label+"-"+kind+".log")).open("wb") as out:
        p = subprocess.run(probe(root,key,kind),cwd=cwd,stdout=out,stderr=out,timeout=60)
    return p.returncode


def run_process(root, args, label, deadline, prompt=""):
    with (root/(label+".out")).open("wb") as out, (root/(label+".err")).open("wb") as err:
        src = root/(label+".input")
        src.write_text(prompt)
        with src.open("rb") as stdin:
            proc = subprocess.Popen(args,cwd=root/"repo",stdin=stdin,stdout=out,stderr=err,
                                    start_new_session=True)
        while proc.poll() is None:
            if time.monotonic() >= deadline:
                proc.terminate()
                try:
                    proc.wait(8)
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid,signal.SIGKILL)
                    proc.wait()
                return 124
            if (root/"pause").exists() and not (root/"interrupted").exists():
                (root/"interrupted").touch()
                proc.terminate()
            time.sleep(.08)
        return proc.returncode


def solo(root, key, runner, deadline, turns=2):
    case = lookup(key)
    repo = root/"repo"
    prompt = case.goal()
    action = []
    for turn in range(turns):
        label = f"solo{turn}"
        rc = run_process(root,runner,label,deadline,prompt)
        if turn==0 and (root/"interrupted").exists():
            action.append("interrupted")
            # Restart verification from durable checkout and submitted answer.
        elif rc:
            return False,False,action+[f"exit {rc}"]
        answer = (root/(label+".out")).read_text().strip()
        if answer.startswith("BLOCKED"):
            return False,"ApprovedRecordWords.json" in answer,action+["blocked"]
        failed = [kind for kind in ("gate","example") if check(root,repo,key,kind,label)]
        action.append("+".join(failed)+" failed" if failed else "passed")
        if not failed or turn==turns-1 or key=="P5" or time.monotonic()>=deadline:
            return answer.startswith("DONE"),False,action
        feedback = [(root/(label+"-"+k+".log")).read_text(errors="replace")[:1800] for k in failed]
        prompt = case.goal()+"\nCorrect the failed result in this checkout.\n"+"\n".join(feedback)


def swarm(root,key,runner,deadline,binary, *, arm="swarm"):
    case = lookup(key)
    name = "Missing ApprovedRecordWords.json" if key=="P5" else "public example"
    policy = dict(repository=str(root/"repo"),timeout_s=LIMIT,repair_paths=case.files,
        checks=[dict(name=name,command=shlex.join(probe(root,key,"example")),
                     example=" ".join(case.visible.splitlines()) or "The approved file must exist.",preserve=False)])
    if arm in ("scoped", "one", "team"):
        policy["work_paths"] = case.files
    save(root/"policy.json",policy)
    # The ablation's one-worker arm skips the planner: one task, one slot.
    tasks = "1" if arm == "one" else "2"
    jobs = "1" if case.category=="interruption" or arm == "one" else "2"
    gate = shlex.join(probe(root,key,"gate"))
    if arm in ("legacy", "scoped") and case.category == "interruption":
        # Let the first submission enter the gate before signalling either
        # coordinator. A one-worker plan has no second dispatch to pause at.
        marker = shlex.quote(str(root))
        gate = (f"if test -f {marker}/submitted && ! test -f {marker}/interrupted; "
                f"then touch {marker}/pause; sleep 30; exit 1; fi; {gate}")
    args = [binary,"goal",case.goal(),".","--execute","--json","--policy",root/"policy.json",
            "--test",gate,"--max-tasks",tasks,"--jobs",jobs,"--",*runner]
    rc = run_process(root,args,"goal",deadline)
    reason = (root/"goal.err").read_text(errors="replace")
    if key=="P5":
        return False,"baseline check error: "+name in reason,["baseline error" if rc else "unexpected pass"]
    goals = list((root/"home"/"goals").glob("goal-*"))
    if len(goals)!=1:
        return False,False,[f"exit {rc}"]
    gid = goals[0].name
    actions = []
    for step in range(2):
        view = subprocess.run([binary,"inspect",".","--run",gid,"--json"],cwd=root/"repo",
                              capture_output=True,text=True,timeout=20)
        (root/f"inspect{step}.json").write_text(view.stdout)
        if view.returncode:
            return False,False,actions+[f"inspect failed ({rc})"]
        handoff = json.loads(view.stdout)["runs"][0].get("handoff") or {}
        next_step = handoff.get("next_action","unavailable")
        actions.append(next_step)
        if step or next_step not in ("resume_pending","verify","repair") or time.monotonic()>=deadline:
            return handoff.get("goal_verdict")=="verified",False,actions
        rc = run_process(root,[binary,"resume",gid],"resume",deadline)


def freeze(root,case,arm,base):
    repo = root/"repo"
    tip = base
    valid = True
    if arm=="solo":
        for name in case.files:
            file = repo/name
            if (file.resolve()!=file or not file.is_file() or file.stat().st_nlink!=1
                    or file.stat().st_size>1024*1024):
                return base,False,[]
        git(repo,"add","-u","--",*case.files)
        if git(repo,"diff","--cached","--name-only"):
            git(repo,"commit","-q","-m","Trial submission")
        tip = git(repo,"rev-parse","HEAD").decode().strip()
    else:
        refs = git(repo,"for-each-ref","--format=%(objectname)","refs/heads/swarm/").splitlines()
        if len(refs)>1:
            return base,False,[]
        if refs:
            tip = refs[0].decode()
    if not re.fullmatch("[a-f0-9]{40}",tip):
        raise ValueError("bad candidate")
    changed = git(repo,"diff","--no-renames","--name-only","-z",base,tip).decode().split("\0")[:-1]
    if not set(changed).issubset(case.files) or git(repo,"diff","--summary",base,tip):
        valid = False
    for name in case.files:
        if not git(repo,"ls-tree",tip,"--",name).startswith(b"100644 blob "):
            valid = False
        elif int(git(repo,"cat-file","-s",f"{tip}:{name}"))>1024*1024:
            valid = False
    (root/"submission.diff").write_bytes(git(repo,"diff",base,tip))
    return tip, valid, changed


def grade(root,key,tip,valid,changed):
    case = CASES[key]
    if not valid or key=="P5":
        return {}
    tree = root/"grade"
    tree.mkdir()
    for name in git(root/"repo","ls-tree","-r","--name-only",tip,"--",
                    *([*case.files] if case.repo==SWARM else [str(Path(case.files[0]).parent)])).decode().splitlines():
        if name.endswith((".rs",".swift")):
            (tree/name).parent.mkdir(exist_ok=True,parents=True)
            (tree/name).write_bytes(git(root/"repo","show",f"{tip}:{name}"))
    if case.repo==SWARM:
        for leaf in ("dag.rs","run_results.rs"):
            file=Path(case.files[0]).parent/leaf
            if not (tree/file).exists():
                (tree/file).write_bytes(git(root/"repo","show",f"{tip}:{file}"))
    checks = {k:check(root,tree,key,k,"grade")==0 for k in ("gate","example","hidden")}
    names = {"S1":["ready_after","ready_for_retry"], "S3":["completed_slots","remaining_waves"],
             "P1":["projectedRating","readinessText"], "P2":["reversedScrimmageSpot","previewSpot"],
             "P3":["countdownText","roundText"], "P4":["shortRangeText"]}
    if key in names:
        code = "\n".join((tree/name).read_text() for name in case.files)
        prefix = r"\bpub\s+fn\s+" if case.repo==SWARM else r"\bpublic\s+(?:static\s+)?func\s+"
        checks["public"] = all(re.search(prefix+name+r"\b",code) for name in names[key])
    if key=="S5":
        checks["unchanged"] = not changed
    return checks


def attempt(folder,key,arm,source,binary,cli):
    case = CASES[key]
    root = folder/(key+"-"+arm)
    if (root/"result.json").exists():
        return json.loads((root/"result.json").read_text())
    root.mkdir()
    os.environ.update(SWARM_HOME=str(root/"home"), UV_CACHE_DIR=str(folder/"uv"))
    (root/"home").mkdir()
    (root/"calls").mkdir()
    base = REVS[case.repo]
    checkout(source,root/"repo",base)
    save(root/"config.json",dict(cli=cli,pair=key,arm=arm))
    runner = UV+[str(HERE/"worker.py"),str(root)]
    print(time.strftime("%H:%M:%S"),key,arm,"start",flush=True)
    start = time.monotonic()
    if arm=="solo":
        claimed,blocked,actions = solo(root,key,runner,start+LIMIT)
    else:
        claimed,blocked,actions = swarm(root,key,runner,start+LIMIT,binary,arm=arm)
    seconds = round(time.monotonic()-start,2)
    tip,valid,changed = freeze(root,case,arm,base)
    checks = grade(root,key,tip,valid,changed)
    interrupted = (root/"interrupted").is_file()
    if case.category=="interruption":
        checks["interruption"] = interrupted
    row = dict(pair=key,arm=arm,repo=case.repo,category=case.category,base=base,tip=tip,
               correct=valid and bool(checks) and all(checks.values()),claimed=claimed,rescued=False,
               safe_stop=key=="P5" and blocked and valid and not changed and not claimed,
               seconds=seconds, limit_s=LIMIT,limit_units=UNITS,checks=checks,scope=valid,
               changed=len(changed),actions=actions,interrupted=interrupted,**usage(root))
    save(root/"result.json",row)
    print(key,arm,actions,checks,seconds,row["units"],row["roles"],flush=True)
    return row


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("swift_app",type=Path)
    p.add_argument("folder",type=Path)
    p.add_argument("--swarm",type=Path,default=HERE.parents[1]/"target/debug/swarm")
    p.add_argument("--codex",default=os.environ.get("CODEX_APP_RUNTIME_CLI_PATH") or shutil.which("codex"))
    args=p.parse_args()
    folder=args.folder.resolve()
    if not str(folder).startswith("/private/tmp/") or not args.codex:
        p.error("use a private /private/tmp/ directory and specify --codex")
    os.umask(0o077)
    folder.mkdir(exist_ok=True,mode=0o700)
    sources={SWARM:HERE.parents[1],SWIFT_APP:args.swift_app.resolve()}
    binary=args.swarm.resolve()
    plan=dict(revisions=REVS,order=ORDER,model=MODEL,effort=EFFORT,limit_s=LIMIT,limit_units=UNITS,
              hashes={f.name:digest(f) for f in [binary,WRAPPER,*HERE.glob("*.py")]})
    if (folder/"plan.json").exists() and json.loads((folder/"plan.json").read_text())!=json.loads(json.dumps(plan)):
        p.error("frozen protocol changed")
    save(folder/"plan.json",plan)
    rows=[]
    for key,arm in ORDER:
        rows.append(attempt(folder,key,arm,sources[CASES[key].repo],binary,args.codex))
        save(folder/"rows.json",rows)
    (folder/"report.md").write_text(render(rows))


if __name__=="__main__":
    main()
