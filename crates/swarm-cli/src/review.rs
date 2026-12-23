use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use swarm_queue::inspection::{checkout, inspect};
use swarm_queue::json::JsonVal;
use swarm_queue::review::{history, recommend, record, until_utc, GOAL};

fn utc_date(seconds: u64) -> Option<String> {
    let mut days = seconds / 86_400;
    for year in 1970..=9999 {
        let leap = u64::from(year % 4 == 0 && (year % 100 != 0 || year % 400 == 0));
        if days >= 365 + leap {
            days -= 365 + leap;
            continue;
        }
        let months = [31, 28 + leap, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        for (month, length) in months.into_iter().enumerate() {
            if days < length {
                return Some(format!("{year}-{:02}-{:02} UTC", month + 1, days + 1));
            }
            days -= length;
        }
    }
    None
}

/// What the command line asked for, once it is known to make sense.
struct Request<'a> {
    runs: Vec<PathBuf>,
    observations: Vec<PathBuf>,
    json: bool,
    private_messages: bool,
    list: bool,
    autopilot: bool,
    policy: Option<PathBuf>,
    decision: Option<(&'a str, &'a str)>,
    reason: Option<&'a str>,
    until: Option<u64>,
}

/// Check the options of `swarm inspect`, `next` or `feedback`. `Err` is a
/// mistake in the command line: one line that names the option and what is
/// wrong with it, which the caller prints with the command's usage (exit 2).
fn parse<'a>(cmd: &str, args: &[&'a str]) -> Result<Request<'a>, String> {
    let mut request = Request {
        runs: Vec::new(),
        observations: Vec::new(),
        json: false,
        private_messages: false,
        list: false,
        autopilot: false,
        policy: None,
        decision: None,
        reason: None,
        until: None,
    };
    let mut goal = None;
    let mut seen = std::collections::BTreeSet::new();
    let mut args = args.iter().copied();
    while let Some(flag) = args.next() {
        let repeatable = matches!(flag, "--run" | "--observation");
        if !seen.insert(flag) && !repeatable {
            return Err(format!("{flag} given more than once"));
        }
        let mut value = |what: &str| {
            args.next()
                .filter(|v| !v.trim().is_empty() && !v.starts_with("--"))
                .ok_or_else(|| format!("{flag} needs a value: {flag} {what}"))
        };
        let not_here = || format!("{flag} is not an option of swarm {cmd}");
        match flag {
            "--autopilot" if cmd != "inspect" => request.autopilot = true,
            "--policy" if cmd != "inspect" => request.policy = Some(value("<file>")?.into()),
            "--run" => request.runs.push(value("<run-dir>")?.into()),
            "--goal" => goal = Some(value(GOAL)?),
            "--json" => request.json = true,
            "--private-messages" if cmd == "inspect" => request.private_messages = true,
            "--observation" if cmd != "inspect" => {
                request.observations.push(value("<file>")?.into());
            }
            "--history" if cmd == "feedback" => request.list = true,
            "--accept" | "--reject" | "--defer" | "--reopen" if cmd == "feedback" => {
                if let Some((earlier, _)) = request.decision {
                    return Err(format!(
                        "{flag} cannot be combined with --{earlier}: record one decision at a time"
                    ));
                }
                request.decision = Some((&flag[2..], value("<proposal-id>")?));
            }
            "--reason" if cmd == "feedback" => request.reason = Some(value("<text>")?),
            "--until" if cmd == "feedback" => {
                let date = value("<YYYY-MM-DD>")?;
                let time = until_utc(date)
                    .map_err(|_| format!("--until needs a UTC date as YYYY-MM-DD, got '{date}'"))?;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                if time <= now {
                    return Err(format!("--until needs a date in the future, got '{date}'"));
                }
                request.until = Some(time);
            }
            _ => return Err(not_here()),
        }
    }
    if request.private_messages && request.runs.len() != 1 {
        return Err("--private-messages requires one explicit --run <dir>".to_owned());
    }
    if let Some(other) = goal.filter(|goal| *goal != GOAL) {
        return Err(format!("--goal supports only '{GOAL}', got '{other}'"));
    }
    if request.autopilot && request.policy.is_some() {
        return Err("--autopilot and --policy cannot be combined".to_owned());
    }
    if (request.autopilot || request.policy.is_some())
        && (request.list || !request.observations.is_empty())
    {
        return Err(
            "--autopilot and --policy cannot be combined with --history or --observation"
                .to_owned(),
        );
    }
    if request.list {
        if let Some(extra) = [
            "--accept", "--reject", "--defer", "--reopen", "--reason", "--until", "--run",
        ]
        .into_iter()
        .find(|flag| seen.contains(flag))
        {
            return Err(format!("--history lists decisions and takes no {extra}"));
        }
    } else if cmd == "feedback" {
        if request.decision.is_none() {
            return Err(
                "missing a decision: --accept, --reject, --defer or --reopen <proposal-id> (or --history)"
                    .to_owned(),
            );
        }
        if request.reason.is_none() {
            return Err("missing --reason <text> for the decision".to_owned());
        }
        let deferring = request
            .decision
            .is_some_and(|(outcome, _)| outcome == "defer");
        if deferring && request.until.is_none() {
            return Err("--defer needs --until <YYYY-MM-DD>".to_owned());
        }
        if !deferring && request.until.is_some() {
            return Err("--until applies only to --defer".to_owned());
        }
    }
    Ok(request)
}

/// `Err` is a mistake in the command line (exit status 2); the inner result
/// is what the command itself reported (a failure there is exit status 1).
pub fn command(cmd: &str, repo: &str, args: &[&str]) -> Result<io::Result<bool>, String> {
    let request = parse(cmd, args)?;
    Ok(run(cmd, repo, request))
}

fn run(cmd: &str, repo: &str, request: Request<'_>) -> io::Result<bool> {
    let Request {
        runs,
        observations,
        json,
        private_messages,
        list,
        autopilot,
        policy,
        decision,
        reason,
        until,
    } = request;
    let repo = Path::new(repo);
    for path in &observations {
        fs::metadata(path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("--observation {}: {error}", path.display()),
            )
        })?;
    }
    if list {
        let events = history(&checkout(repo)?.0)?;
        if json {
            println!("{}", JsonVal::Arr(events).to_json_string());
        } else if events.is_empty() {
            println!("No decisions recorded.");
        } else {
            for e in events {
                let get = |v: &JsonVal, k: &str| {
                    v.get(k)
                        .and_then(JsonVal::as_str)
                        .unwrap_or_default()
                        .to_string()
                };
                let p = e
                    .get("proposal")
                    .ok_or_else(|| io::Error::other("a recorded decision has no proposal"))?;
                let mut outcome = get(&e, "outcome");
                if outcome == "defer" {
                    if let Some(date) = e.get("until").and_then(JsonVal::as_u64).and_then(utc_date)
                    {
                        outcome.push_str(&format!(" until {date}"));
                    }
                }
                println!(
                    "{} · {} [{}] · {}",
                    outcome,
                    get(p, "title"),
                    get(p, "id"),
                    get(&e, "reason")
                );
            }
        }
        return Ok(true);
    }
    if cmd == "inspect" {
        let inspection = inspect(repo, &runs)?;
        if private_messages {
            let messages = inspection.private_messages()?;
            if json {
                let mut evidence = inspection.json().as_obj().cloned().unwrap_or_default();
                evidence.insert("private_messages".into(), messages);
                println!("{}", JsonVal::Obj(evidence).to_json_string());
            } else {
                print!("{}", inspection.text());
                println!("Private messages");
                for message in messages.as_arr().unwrap_or_default() {
                    let get = |key| {
                        message
                            .get(key)
                            .and_then(JsonVal::as_str)
                            .unwrap_or_default()
                    };
                    println!("  {} {} · {}", get("task_id"), get("kind"), get("body"));
                }
            }
            return Ok(true);
        }
        print!(
            "{}",
            if json {
                format!("{}\n", inspection.json().to_json_string())
            } else {
                inspection.text()
            }
        );
        return Ok(true);
    }
    let review = if autopilot || policy.is_some() {
        swarm_queue::autopilot::preview(repo, policy.as_deref(), &runs)?
    } else {
        recommend(inspect(repo, &runs)?, &observations)?
    };
    if cmd == "feedback" {
        // `parse` made sure both are present.
        let missing = || io::Error::other("feedback needs a decision and a reason");
        let (outcome, id) = decision.ok_or_else(missing)?;
        let event = record(&review, id, outcome, reason.ok_or_else(missing)?, until)?;
        if json {
            println!("{}", event.to_json_string());
        } else {
            println!("Recorded {outcome} for {id}. No work was started.");
        }
    } else if json {
        println!("{}", review.json().to_json_string());
    } else {
        print!("{}", review.text());
    }
    Ok(true)
}
