use super::{
    next_arg, once, once_switch, parsed, spec_of, text, unexpected, unhandled, Arg, Parsed,
};
use std::path::Path;
use swarm_queue::goal_session::{self, ImprovementOptions, Request};

const DEFAULT_GOAL: &str =
    "Improve reliability and consistency. Address the failing checks and preserve working behavior.";

pub(super) fn command(repo: &Path, args: &[String]) -> Parsed<std::io::Result<bool>> {
    let (request, options) = parse(repo, args)?;
    Ok(goal_session::improve(request, options))
}

fn parse<'a>(repo: &'a Path, args: &'a [String]) -> Parsed<(Request<'a>, ImprovementOptions)> {
    let end = args.iter().position(|s| s == "--").unwrap_or(args.len());
    let runner = args.get(end + 1..);
    let mut words = args[..end].iter().map(String::as_str);
    let (mut policy, mut goal, mut test) = (None, None, None);
    let (mut jobs, mut rounds) = (None, None);
    let mut max_cost_usd = None;
    let (mut execute, mut json) = (false, false);
    let spec = spec_of("improve");
    while let Some(arg) = next_arg(spec, &mut words) {
        let (name, value) = match arg? {
            Arg::Positional(word) => return Err(unexpected(word)),
            Arg::Flag(name, value) => (name, value),
        };
        if value.is_some_and(|v| v.starts_with("--")) {
            return Err(format!("{name} needs a value before the next option"));
        }
        match name {
            "--policy" => once(&mut policy, name, Path::new(text(name, value)?))?,
            "--goal" => once(&mut goal, name, text(name, value)?)?,
            "--test" => {
                let cmd = text(name, value)?;
                if cmd.contains(['\r', '\n']) {
                    return Err("--test requires a single-line command".into());
                }
                once(&mut test, name, cmd)?;
            }
            "--max-cost-usd" => {
                let amount = parsed(name, value, "a positive dollar amount", |raw| {
                    raw.parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite() && *n > 0.0)
                })?;
                once(&mut max_cost_usd, name, amount)?;
            }
            "--jobs" | "--max-rounds" => {
                let (slot, max) = if name == "--jobs" {
                    (&mut jobs, 16)
                } else {
                    (&mut rounds, 100)
                };
                let count = parsed(name, value, &format!("an integer in 1..={max}"), |raw| {
                    raw.parse::<usize>().ok().filter(|n| (1..=max).contains(n))
                })?;
                once(slot, name, count)?;
            }
            "--execute" => once_switch(&mut execute, name)?,
            "--json" => once_switch(&mut json, name)?,
            _ => return Err(unhandled(name)),
        }
    }
    let policy = policy.ok_or("missing --policy <absolute-file>")?;
    if !policy.is_absolute() {
        return Err(format!("--policy must be absolute: {}", policy.display()));
    }
    if !execute
        && (max_cost_usd.is_some()
            || runner.is_some()
            || test.is_some()
            || jobs.is_some()
            || rounds.is_some())
    {
        return Err(
            "runner, --test, --jobs, --max-cost-usd and --max-rounds require --execute".into(),
        );
    }
    let runner = runner.unwrap_or_default();
    if execute
        && runner
            .first()
            .is_none_or(|s| s.trim().is_empty() || s.starts_with('-'))
    {
        return Err("--execute requires an explicit runner after '--'".into());
    }
    let request = Request {
        repo,
        objective: goal.unwrap_or(DEFAULT_GOAL),
        policy,
        runner,
        // The session resolves an omitted test from the pinned configuration.
        test: test.unwrap_or_default(),
        jobs: jobs.unwrap_or(1),
        max_tasks: None,
        out_dir: None,
        json,
    };
    Ok((
        request,
        ImprovementOptions {
            execute,
            max_rounds: rounds.unwrap_or(5),
            max_cost_usd,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn audit_defaults_to_no_runner_or_project_test() {
        let options = args(&["--policy=/policy", "--json"]);
        let (request, options) = parse(Path::new("repo"), &options).unwrap();
        assert!(!options.execute && request.json);
        assert!(request.runner.is_empty() && request.test.is_empty());
        assert_eq!(request.objective, DEFAULT_GOAL);
        assert_eq!((request.jobs, options.max_rounds), (1, 5));
    }

    #[test]
    fn execution_preserves_runner_arguments_and_accepts_limits() {
        let options = args(&[
            "--policy",
            "/policy",
            "--execute",
            "--goal",
            "Fix checks",
            "--jobs=16",
            "--max-rounds",
            "100",
            "--test",
            "make test",
            "--max-cost-usd=1.25",
            "--",
            "runner",
            "--json",
            "--",
            "one argument",
        ]);
        let (request, options) = parse(Path::new("repo"), &options).unwrap();
        assert!(options.execute && !request.json);
        assert_eq!(request.objective, "Fix checks");
        assert_eq!(request.test, "make test");
        assert_eq!(options.max_cost_usd, Some(1.25));
        assert_eq!((request.jobs, options.max_rounds), (16, 100));
        assert_eq!(request.runner, ["runner", "--json", "--", "one argument"]);
    }

    #[test]
    fn execution_can_use_calibrated_test() {
        let options = args(&["--policy=/policy", "--execute", "--", "runner"]);
        let (request, options) = parse(Path::new("repo"), &options).unwrap();
        assert!(options.execute && request.test.is_empty());
        assert_eq!((request.jobs, options.max_rounds), (1, 5));
    }

    #[test]
    fn rejects_ambiguous_or_unsupported_options() {
        let repo = Path::new("repo");
        assert!(parse(repo, &[]).is_err());
        assert!(parse(repo, &args(&["--policy=relative"])).is_err());
        for extra in [
            &["--policy=/other"][..],
            &["--goal", "--execute"],
            &["--goal= "],
            &["--json", "--json"],
            &["--auto-merge"],
            &["--test=true"],
            &["--max-cost-usd=1"],
            &["--jobs=1"],
            &["--max-rounds=5"],
            &["--", "runner"],
            &["--execute"],
            &["--execute", "--"],
            &["--execute", "--", " "],
            &["--execute", "runner"],
        ] {
            let mut options = args(&["--policy=/policy"]);
            options.extend(args(extra));
            assert!(parse(repo, &options).is_err(), "{options:?}");
        }
    }

    #[test]
    fn rejects_invalid_execution_values() {
        for invalid in [
            "--max-cost-usd=NaN",
            "--max-cost-usd=0",
            "--max-cost-usd=inf",
            "--jobs=0",
            "--jobs=17",
            "--max-rounds=0",
            "--max-rounds=101",
            "--max-rounds=x",
            "--test=",
            "--test=one\ntwo",
            "--test=--json",
        ] {
            let options = args(&["--policy=/policy", "--execute", invalid, "--", "runner"]);
            assert!(parse(Path::new("repo"), &options).is_err(), "{invalid}");
        }
    }
}
