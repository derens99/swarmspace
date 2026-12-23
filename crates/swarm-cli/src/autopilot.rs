use std::io;
use std::path::Path;
use std::time::Duration;
use swarm_queue::autopilot::{run, OnFailureMode, Options};
use swarm_queue::review::GOAL;

/// Check the options of `swarm autopilot`. `Err` is a mistake in the command
/// line: one line that names the option and what is wrong with it, which the
/// caller prints with the command's usage (exit status 2).
fn parse(args: &[&str]) -> Result<Options, String> {
    let mut opts = Options {
        policy: None,
        runs: vec![],
        execute: false,
        auto_merge: false,
        iterations: 1,
        until_empty: false,
        timeout: Duration::from_secs(1200),
        max_cost_usd: None,
        on_failure: OnFailureMode::Pause,
        repair: false,
        acknowledge: None,
    };
    let mut args = args.iter().copied();
    let mut seen = std::collections::BTreeSet::new();
    let mut explicit_iterations = false;
    while let Some(flag) = args.next() {
        if !seen.insert(flag) && flag != "--run" {
            return Err(format!("{flag} given more than once"));
        }
        let mut value = |what: &str| {
            args.next()
                .filter(|v| !v.trim().is_empty() && !v.starts_with("--"))
                .ok_or_else(|| format!("{flag} needs a value: {flag} {what}"))
        };
        match flag {
            "--goal" => {
                let goal = value(GOAL)?;
                if goal != GOAL {
                    return Err(format!("--goal supports only '{GOAL}', got '{goal}'"));
                }
            }
            "--run" => opts.runs.push(value("<run-dir>")?.into()),
            "--policy" => opts.policy = Some(value("<file>")?.into()),
            "--execute" => opts.execute = true,
            "--until-empty" => opts.until_empty = true,
            "--repair" => opts.repair = true,
            "--auto-merge" | "--no-auto-merge" => {
                let other = if flag == "--auto-merge" {
                    "--no-auto-merge"
                } else {
                    "--auto-merge"
                };
                if seen.contains(other) {
                    return Err(format!("{flag} cannot be combined with {other}"));
                }
                opts.auto_merge = flag == "--auto-merge";
            }
            "--max-iterations" => {
                let raw = value("<1..=100>")?;
                opts.iterations = raw
                    .parse()
                    .ok()
                    .filter(|n| (1..=100).contains(n))
                    .ok_or_else(|| format!("--max-iterations needs 1 to 100, got '{raw}'"))?;
                explicit_iterations = true;
            }
            "--timeout" => {
                let raw = value("<seconds>")?;
                let seconds = raw
                    .parse::<u64>()
                    .ok()
                    .filter(|n| (1..=86400).contains(n))
                    .ok_or_else(|| {
                        format!("--timeout needs a number of seconds from 1 to 86400, got '{raw}'")
                    })?;
                opts.timeout = Duration::from_secs(seconds);
            }
            "--max-cost-usd" => {
                let raw = value("<usd>")?;
                let amount = raw
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite() && *n > 0.0)
                    .ok_or_else(|| {
                        format!("--max-cost-usd needs a positive dollar amount, got '{raw}'")
                    })?;
                opts.max_cost_usd = Some(amount);
            }
            "--on-failure" => {
                let raw = value("<pause|skip>")?;
                opts.on_failure = raw.parse::<OnFailureMode>()?;
            }
            "--acknowledge" => opts.acknowledge = Some(value("<attempt>")?.to_string()),
            _ => return Err(format!("{flag} is not an option of swarm autopilot")),
        }
    }
    if opts.until_empty && !explicit_iterations {
        opts.iterations = 100;
    }
    if opts.acknowledge.is_some() && seen.len() != 1 {
        return Err(
            "--acknowledge <attempt> takes no other option: use it alone after inspecting the work"
                .to_owned(),
        );
    }
    if opts.auto_merge && !opts.execute {
        return Err("--auto-merge needs --execute".to_owned());
    }
    // Without --execute autopilot only previews, and these never reach a run.
    for flag in [
        "--no-auto-merge",
        "--max-iterations",
        "--until-empty",
        "--timeout",
        "--max-cost-usd",
        "--on-failure",
        "--repair",
    ] {
        if !opts.execute && seen.contains(flag) {
            return Err(format!("{flag} needs --execute"));
        }
    }
    Ok(opts)
}

/// `Err` is a mistake in the command line (exit status 2); the inner result
/// is what the session itself reported (a failure there is exit status 1).
pub fn command(repo: &str, args: &[&str]) -> Result<io::Result<bool>, String> {
    let opts = parse(args)?;
    Ok(run(Path::new(repo), opts).map(|()| true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn p1_autopilot_skip_and_until_empty_preserve_a_finite_cost_cap() {
        let options = parse(&[
            "--execute",
            "--until-empty",
            "--on-failure",
            "skip",
            "--max-cost-usd",
            "0.25",
        ])
        .unwrap();
        assert_eq!(options.max_cost_usd, Some(0.25));
        assert_eq!(options.on_failure, OnFailureMode::Skip);
        assert!(options.until_empty);
        for amount in ["NaN", "inf", "1e999", "0", "-1"] {
            assert!(parse(&["--execute", "--max-cost-usd", amount]).is_err());
        }
    }

    #[test]
    fn review_mode_keeps_skip_enabled_for_failed_attempts() {
        let opts = parse(&[
            "--execute",
            "--no-auto-merge",
            "--on-failure",
            "skip",
            "--until-empty",
        ])
        .unwrap();
        assert!(!opts.auto_merge);
        assert_eq!(opts.on_failure, OnFailureMode::Skip);
        assert!(opts.until_empty);
    }
}
