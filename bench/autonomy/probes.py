"""Compile real modules against examples or independent checks in scratch space."""
from pathlib import Path
import shlex
import subprocess
from cases import CASES, DAG, RUN, MISSING, S, SWARM
from goals import ALL as GOALS

RUST = """
mod dag;
mod run_results;
use dag::*;
use run_results::*;
fn graph(edges: &[&[usize]]) -> TaskDag {
    let paths=(0..edges.len()).map(|i|format!("t{i}.md")).collect::<Vec<_>>();
    let ms=edges.iter().enumerate().map(|(i,e)|TaskMeta{
        name:Some(format!("t{i}")),depends_on:e.iter().map(|n|format!("t{n}")).collect(),
        ..Default::default()}).collect::<Vec<_>>();
    TaskDag::from_metas(&ms,&paths).unwrap()
}
"""
SWIFT = """import Foundation
func check(_ ok:Bool, _ line:Int = #line) {
    if !ok {print("mismatch",line);exit(1)}
}
"""
GATE = {
    "P1": """check(PlayerPerformancePolicy.moraleMultiplier(29)==0.95)
check(PlayerPerformancePolicy.effectiveRating(90,condition:100,morale:50)==90)
check(PlayerStarRating.shortChangeText(from:86,to:85)=="declines within 4.5★")""",
    "P2": """check(FieldPoint.scrimmageSpot(x:108,y:0)==FieldPoint(x:100,y:0))
var d = FootballDriveProgress(yardsToGoal:70)
check(d.boundedGain(-90) == -30)
check(!d.recordPlay(gained:4))
check(d.yardsRemaining==66)""",
    "P3": """check(LateGameClock(quarterLengthSeconds:900).twoMinuteWindow==120)
check(!OvertimeFormat.fromThe25.usesTwoPointTries(inRound:2))
check(OvertimeFormat.twoPointShootout.usesTwoPointTries(inRound:1))""",
    "P4": """check(PlayerStarRating.label(overall:55)=="one and a half stars")
check(PlayerStarRating.shortText(halfStars:7)=="3.5★")
check(PlayerStarRating.shortChangeText(from:86,to:85)=="declines within 4.5★")""",
    "P5": """check(ClubRecordFormat.text(wins:3,losses:2,ties:1)=="3–2–1")""",
}
HIDDEN = {
"S1": r'''let d=graph(&[&[2],&[],&[],&[0,1],&[3]]);
for mask in 0..32 {
    let v=(0..5).map(|i|mask&(1<<i)!=0).collect::<Vec<_>>();
    let expect=(0..5).filter(|&i|!v[i]&&d.dependencies_of(i).iter().all(|&j|v[j])).collect::<Vec<_>>();
    assert_eq!(d.ready_after(&v),expect);
    assert_eq!(d.ready_after(&[v.as_slice(), &[true,false]].concat()),expect);
}
assert_eq!(d.ready_after(&[]),[1,2]);
let r=parse_results("agent-3-rescue\taccepted\nagent-2\talready_applied\n# task_final\tagent-1\tverified\nagent-4\taccepted\n# quarantined\tagent-4\tref\tbad\n");
assert_eq!(r.ready_for_retry(&d),[3]);
assert!(r.ready_for_retry(&graph(&[])).is_empty());''',
"S2": r'''for (value,expect) in [
    (r#"["a\"b,##c", ' b ', , "α\\β", 'he\'s']"#, vec!["a\"b,##c"," b ","α\\β","he's"]),
    (r#"O'Brien, U#I, 'hi # you', "x\q" # c"#,vec!["O'Brien","U#I","hi # you","x\\q"]),
    ("[ok,'bad]",vec![]), ("ok,\"bad",vec![]), ("[],",vec!["[]"]),
    ("'', \"\",   ,good",vec!["good"])
] {
    let (m,body)=parse_task_frontmatter(&format!("---\nname: n\ndepends_on: {value}\nallow_test_changes: {value}\naccept: echo yes\n---\nhello"));
    assert_eq!(m.depends_on,expect,"{}",value);
    assert_eq!(m.allow_test_changes,expect);
    assert_eq!(m.name.as_deref(),Some("n"));
    assert_eq!(m.accept.as_deref(),Some("echo yes"));
    assert_eq!(body.trim(),"hello");
}''',
"S3": r'''let r=parse_results("agent-1-rescue\taccepted\nagent-3\tno_changes\nagent-4\taccepted\n# quarantined\tagent-4\tref\tbad\n# task_final\tagent-6\tverified\n");
assert_eq!(r.completed_slots(7),[true,false,true,false,false,true,false]);
assert!(r.completed_slots(0).is_empty());
let d=graph(&[&[3],&[0],&[],&[],&[2,3],&[4],&[1,5]]);
assert_eq!(d.remaining_waves(&[true]),vec![vec![1,2,3],vec![4],vec![5],vec![6]]);
assert_eq!(d.remaining_waves(&[false,false,false,true,false,true]),vec![vec![0,2],vec![1,4],vec![6]]);
assert_eq!(d.remaining_waves(&[]),vec![vec![2,3],vec![0,4],vec![1,5],vec![6]]);
assert!(d.remaining_waves(&[true;9]).is_empty());''',
"S4": r'''for invalid in ["NaN","-0.125","inf","-inf","1e9999","junk",""] {
    let v=invalid;
    let r=parse_results(&format!("agent-5\taccepted\t{v}\t{v}\t{v}\t{v}\t{v}\told\ttrain\t{v}\n# task_final\tagent-5\t  \tnew\n# task_final\t \taccepted\n# task_final\tagent-4\tverified\n# task_final\tagent-5\n"));
    let a=&r.rows["agent-5"];
    assert_eq!(r.row_order,["agent-5","agent-4"]);
    assert_eq!((a.checkout_s,a.agent_s,a.queue_s,a.merge_s,a.test_s,a.repair_s),(0.,0.,0.,0.,0.,0.));
    assert_eq!(a.commit,"old"); assert!(r.task_completed("agent-4"));
}
let r=parse_results("agent-1\taccepted\t1e2\t2.5\t3\t4\t5\tc\tx\t6.75\n");
let a=&r.rows["agent-1"];
assert_eq!((a.checkout_s,a.agent_s,a.queue_s,a.merge_s,a.test_s,a.repair_s),(100.,2.5,3.,4.,5.,6.75));''',
"S5": r'''let r=parse_results("agent-8\ttests_failed\nagent-8-rescue\taccepted\n# quarantined\tagent-8\tq\tx\n# task_final\tagent-9\tverified\n# task_final\tagent-10\tpending\n# staged\tr\ts\n# published\tx\ty\n");
assert!(!r.task_completed("agent-8") && r.task_completed("agent-9") && !r.task_completed("agent-10"));
assert_eq!(r.publication.unwrap().tip,"s");''',
"P1": """for base in [Int.min,-1,0,54,55,62,78,81,89,99,120,Int.max] {
 for c in [Int.min,0,53,99,100,Int.max] {
  for m in [Int.min,29,30,69,70,Int.max] {
   let b=min(99,max(0,base))
   let p=min(99,max(0,PlayerPerformancePolicy.effectiveRating(b,condition:c,morale:m)))
   check(PlayerPerformancePolicy.projectedRating(base,condition:c,morale:m)==p)
   for spoken in [false,true] {
    let want=spoken ? PlayerStarRating.changeLabel(from:b,to:p) : PlayerStarRating.shortChangeText(from:b,to:p)
    check(PlayerStarRating.readinessText(overall:base,condition:c,morale:m,spoken:spoken)==want)
   }
  }
 }
}""",
"P2": """for y in [-10.0,0.0,0.2,19.0] {
 for x in [-5.0,0.0,52.5,99.0,110.0] {
  check(FieldPoint(x:x,y:y).reversedScrimmageSpot()==FieldPoint.scrimmageSpot(x:100-x,y: -y))
 }
 for rem in [1,22,50,99] {
  let d=FootballDriveProgress(yardsToGoal:rem)
  for gain in [Int.min,-108,-4,0,8,109,Int.max] {
   let x=Double(min(100,max(0,100-rem+min(100,max(-100,gain)))))
   for t in [false,true] {
    check(d.previewSpot(gain:gain,lateral:y,turnover:t)==FieldPoint.scrimmageSpot(x:t ? 100-x : x,y:t ? -y : y))
   }
   check(d.yardsRemaining==rem)
  }
 }
}""",
"P3": r'''for len in [Int.min,-1,0,65,3601,Int.max] {
 let c=LateGameClock(quarterLengthSeconds:len)
 for bad in [Double.nan,Double.infinity,-Double.infinity] { check(c.countdownText(secondsRemaining:bad)=="--:--") }
 for x in [-2.0,0.0,0.01,59.001,60,60.1,10000,Double.greatestFiniteMagnitude] {
  let n=min(max(0,len), x > 10000 ? Int.max : max(0,Int(ceil(x))))
  check(c.countdownText(secondsRemaining:x)=="\(n/60):"+(n%60<10 ? "0" : "")+String(n%60))
 }
}
for f in OvertimeFormat.allCases {
 for round in [Int.min,0,1,2,3,7,Int.max] {
  let r=max(1,round)
  check(f.roundText(round)=="OT \(r) · "+(f.usesTwoPointTries(inRound:r) ? "Two-point tries" : "From the 25"))
 }
}''',
"P4": r'''let labels=["1★","1.5★","2★","2.5★","3★","3.5★","4★","4.5★","5★"]
for h in [Int.min,0,1,11,Int.max]+Array(2...10) { check(PlayerStarRating.shortText(halfStars:h)==labels[max(2,min(10,h))-2]) }
let values=[Int.min,54,55,59,60,79,84,89,90,Int.max]
for a in values { for b in values {
 let l=PlayerStarRating.halfStars(overall:min(a,b))
 let h=PlayerStarRating.halfStars(overall:max(a,b))
 let short=labels[l-2]+(l==h ? "" : "–"+labels[h-2])
 let long=PlayerStarRating.label(halfStars:l)+(l==h ? "" : " to "+PlayerStarRating.label(halfStars:h))
 check(PlayerStarRating.shortRangeText(minimum:a,maximum:b)==short)
 check(PlayerStarRating.rangeLabel(minimum:a,maximum:b)==long)
} }
check(PlayerStarRating.changeLabel(from:59,to:55)=="declines within one and a half stars")''',
}

def script(key, kind):
    if key in GOALS:
        # Ablation goals carry their own shell checks.
        return GOALS[key].checks[kind]
    case = CASES[key]
    if key == "P5" and kind != "gate":
        return f'#!/bin/sh\ntest -f {MISSING} || {{ echo "Missing {MISSING}"; exit 2; }}\n'
    header = """#!/bin/sh
set -eu
ulimit -c 0
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
"""
    body = {"example": case.visible, "hidden": HIDDEN.get(key), "gate": GATE.get(key, "")}[kind]
    if case.repo == SWARM:
        rustc = subprocess.check_output(["rustup","which","rustc"],text=True).strip()
        test = "--test" if kind=="gate" else ""
        return header + f'''cp {DAG} {RUN} "$d/"
cat > "$d/main.rs" <<'RUST'
{RUST}
fn main() {{
{body}
}}
RUST
{shlex.quote(rustc)} --edition 2021 {test} -Awarnings "$d/main.rs" -o "$d/test"
"$d/test" --quiet || exit 1
'''
    files = list(case.files)
    if key == "P2":
        files.extend([S+"LateGameClock.swift", S+"SeededRandom.swift"])
    return header + f'''cat > "$d/main.swift" <<'SWIFT'
{SWIFT}
{body}
SWIFT
xcrun swiftc -package-name SampleApp {" ".join(files)} "$d/main.swift" -o "$d/test"
"$d/test"
'''
