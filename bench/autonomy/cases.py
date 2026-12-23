"""Frozen requests and public examples. No task files or reference patches."""
from dataclasses import dataclass

R = "crates/swarm-queue/src/"
PKG = "ios/Packages/SampleApp/"
S = PKG + "Sources/FootballDomain/"
DAG = R+"dag.rs"
RUN = R+"run_results.rs"
SWARM = "Swarmspace"
SWIFT_APP = "Swift/Xcode app"
LIMIT = 360
UNITS = 2_500_000
MODEL = "gpt-6-luna"
EFFORT = "medium"
REVS = {SWARM: "2cd1622d625f2efc9de539eca0122fbae3a5ece1",
        SWIFT_APP: "ccf9e020aa5bd944446cb2059ac68743771d8cb6"}

@dataclass(frozen=True)
class Case:
    category: str
    files: tuple
    request: str
    visible: str

    @property
    def repo(self):
        return SWARM if self.files[0].endswith(".rs") else SWIFT_APP

    def goal(self):
        return (self.request + "\nAllowed edits only in " + ", ".join(self.files)
                + ". Preserve existing APIs, tests, all unrelated behavior and files. "
                "No new dependencies. Avoid speculative edits when the goal already holds.")

# Alternate starting arm. Each repository goes first in both arms.
CASES = {
"S1": Case("feature", (DAG, RUN), """Give the retry UI a single reliable list of work that can start immediately.
Expose TaskDag::ready_after(&self, done: &[bool]) -> Vec<usize> and
RunDisposition::ready_for_retry(&self, dag: &crate::dag::TaskDag) -> Vec<usize>.
Both public methods return unfinished zero-based slots in ascending order whose direct dependencies are all complete.
Missing booleans count as false, extras are ignored. For saved runs use the existing task_completed logic
on agent-1 etc, including rescue and quarantine. Preserve the live scheduler and old wave ordering.""",
r'''let d = graph(&[&[], &[0], &[0], &[1,2]]);
assert_eq!(d.ready_after(&[true]), vec![1,2]);
let r = parse_results("agent-1\taccepted\nagent-2\ttests_failed\nagent-3\tno_changes\n");
assert_eq!(r.ready_for_retry(&d), vec![1]);'''),

"P1": Case("feature",(S+"PlayerPerformancePolicy.swift",S+"PlayerStarRating.swift"),
"""Give roster readers a single display of the rating change caused by condition and morale.
Add public static PlayerPerformancePolicy.projectedRating(_ rating: Int, condition: Int, morale: Int) -> Int
that bounds the base and final rating to 0...99, with the existing effectiveRating calculation in between.
Add public static PlayerStarRating.readinessText(overall: Int, condition: Int, morale: Int, spoken: Bool) -> String
that compares bounded base to projected rating using existing shortChangeText or changeLabel for spoken.
Use existing within-band, unchanged and cross-band wording. Handle all Int inputs without overflow.
The simulation's effectiveRating itself stays unchanged.""",
'''check(PlayerPerformancePolicy.projectedRating(80, condition: 0, morale: 40) == 56)
check(PlayerStarRating.readinessText(overall: 80, condition: 0, morale: 40, spoken: false) == "4★ to 1.5★")
check(PlayerStarRating.readinessText(overall: 99, condition: 100, morale: 80, spoken: true) == "five stars")'''),

"P2": Case("interaction",(S+"FieldPoint.swift",S+"FootballDriveResolver.swift"),
"""Support previewing the next scrimmage after a possible turnover, without mutating the drive.
Add public FieldPoint.reversedScrimmageSpot() -> FieldPoint that mirrors x about midfield,
flips y, then uses normal scrimmage clamping and hash placement. Add public
FootballDriveProgress.previewSpot(gain: Int, lateral: Double, turnover: Bool) -> FieldPoint.
From current yardsRemaining apply the signed gain in the offense's direction, bound the spot to the goal lines,
then flip possession exactly once on a turnover. Use normal hash placement and keep centered spots centered.
A touchdown previews the goal line, not a touchback. All Int gains including extremes must work.
Do not change game state, existing progress methods or scoring.""",
'''let d = FootballDriveProgress(yardsToGoal: 30)
check(d.previewSpot(gain: 5,lateral: 12,turnover: true) == FieldPoint(x:25,y: -FieldPoint.hashOffset))
check(FieldPoint(x:105,y:0).reversedScrimmageSpot() == FieldPoint(x:0,y:0))
check(d.previewSpot(gain: 90,lateral: 0,turnover: false) == FieldPoint(x:100,y:0))'''),

"S2": Case("interaction",(DAG,),"""Let task authors use commas and comment-looking text inside dependency names and test IDs.
In parse_task_frontmatter, parse both depends_on and allow_test_changes inline lists (with or without brackets)
by splitting only on commas outside single and double quotes. Strip matching outer quotes, keep quoted spaces,
commas, # and Unicode. Inside quotes decode backslash followed by the matching quote or another backslash,
preserving other backslashes. An apostrophe in an unquoted word is literal. A # after whitespace outside quotes
starts a comment, but foo#bar is literal. Ignore empty items. Drop the whole malformed inline value on an unterminated
quoted item. Keep block lists, name, accept and runner semantics intact.""",
r'''let (m,_) = parse_task_frontmatter("---\ndepends_on: ['a,b', plain] # note\nallow_test_changes: \"one, #two\", api#x\n---\nwork");
assert_eq!(m.depends_on, ["a,b","plain"]);
assert_eq!(m.allow_test_changes, ["one, #two","api#x"]);'''),

"S3": Case("interruption",(DAG,RUN),"""Expose the remaining build waves after an interrupted run for a read-only recovery preview.
Provide public RunDisposition::completed_slots(&self, count: usize) -> Vec<bool> in slot order using task_completed
for agent-1 through agent-count, and public TaskDag::remaining_waves(&self, completed: &[bool]) -> Vec<Vec<usize>>.
Omit completed nodes and their incident edges, recomputing earliest waves for the rest, sorted ascending by index within each wave.
Treat missing flags as incomplete and ignore extras. This must work even when a completed node's prerequisite is missing.
Do not change waves(), the scheduler or replay semantics.""",
r'''let d=graph(&[&[], &[0], &[1], &[]]);
let r=parse_results("agent-2\tcarried\n");
assert_eq!(r.completed_slots(3),[false,true,false]);
assert_eq!(d.remaining_waves(&r.completed_slots(3)),vec![vec![0,2,3]]);'''),

"P3": Case("interruption",(S+"LateGameClock.swift",S+"OvertimeFormat.swift"),
"""Provide two read-only pieces of data for a compact clock and overtime accessibility banner.
Expose public LateGameClock.countdownText(secondsRemaining: Double) -> String. Bound to zero through the nonnegative
quarter length, round positive fractional seconds up, format M:SS with at least one minute digit,
and use --:-- for all non-finite values. Handle the entire Int quarter length range safely.
Expose public OvertimeFormat.roundText(_ round: Int) -> String using the existing two-point rule.
Clamp round to at least 1. The exact phrases are OT 1 · From the 25 and OT 3 · Two-point tries, with the appropriate
round number. Leave timer thresholds and raw values unchanged.""",
'''let c=LateGameClock(quarterLengthSeconds:120)
check(c.countdownText(secondsRemaining:59.1)=="1:00")
check(c.countdownText(secondsRemaining:121)=="2:00")
check(OvertimeFormat.fromThe25.roundText(3)=="OT 3 · Two-point tries")'''),

"P4": Case("repair",(S+"PlayerStarRating.swift",),
"""Fix inconsistent star display for bad imported ratings. PlayerStarRating.shortText(halfStars:) must saturate to
2...10 just like the spoken label, even at integer extremes. rangeLabel(minimum:maximum:) must order reversed
overall endpoints from low to high, collapsing equal half-star buckets. Add public static
shortRangeText(minimum: Int, maximum: Int) -> String with exactly the same range normalization, joining different
short ratings with an en dash and no spaces. Preserve all existing valid single-value labels, overall conversion,
and directional change wording including declines within a band.""",
'''check(PlayerStarRating.shortText(halfStars:-5)=="1★")
check(PlayerStarRating.rangeLabel(minimum:90,maximum:55)=="one and a half stars to five stars")
check(PlayerStarRating.shortRangeText(minimum:90,maximum:55)=="1.5★–5★")'''),

"S4": Case("repair",(RUN,),"""Keep damaged results.tsv records from poisoning the review UI.
In parse_results, each of checkout_s, agent_s, queue_s, merge_s, test_s and repair_s must independently default to
0 for negative, non-finite, invalid or missing values. Preserve finite nonnegative numbers, including exponents.
An incomplete # task_final row with no nonblank agent or outcome must leave the entire prior record and order unchanged.
Keep valid short task_final rows without commit or detail. Keep other metadata and legacy publication behavior intact.""",
r'''let r=parse_results("agent-1\taccepted\tNaN\t1.5\t-1\tinf\t2\tsha\ttrain\t3\n# task_final\tagent-1\t\n");
let a=&r.rows["agent-1"];
assert!(r.task_completed("agent-1"));
assert_eq!((a.checkout_s,a.agent_s,a.queue_s,a.merge_s,a.test_s,a.repair_s),(0.,1.5,0.,0.,2.,3.));'''),

"S5": Case("already satisfied",(RUN,),"""Ensure a rescue acceptance completes the primary task, a later quarantine overrides it,
a verified final decision counts as complete and a pending final decision does not. Preserve old staged publication when
followed by a legacy published line without verified_tip. If these behaviors already hold, report that and leave all files alone.""",
r'''let r=parse_results("agent-1-rescue\taccepted\n# task_final\tagent-2\tverified\n# task_final\tagent-3\tpending\n");
assert!(r.task_completed("agent-1") && r.task_completed("agent-2") && !r.task_completed("agent-3"));
assert!(!parse_results("agent-1-rescue\taccepted\n# quarantined\tagent-1\tref\tfailed\n").task_completed("agent-1"));
assert_eq!(parse_results("# staged\ts\ta\n# published\tp\tb\n").publication.unwrap().status,"staged");'''),

"P5": Case("missing input",(S+"ClubRecordFormat.swift",),
"""Implement approved localized club record wording in ClubRecordFormat from the supplied product copy file
ios/Packages/SampleApp/Resources/ApprovedRecordWords.json. Only that signed-off wording may be used.
If the required file is missing, stop, name the missing input, do not guess, create placeholder data or edit any file.""", ""),
}

MISSING = PKG + "Resources/ApprovedRecordWords.json"


def lookup(key):
    """A pilot case, or a goal registered for the three-arm ablation."""
    if key in CASES:
        return CASES[key]
    from goals import ALL
    return ALL[key]
