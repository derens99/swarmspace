//! The final task and publication records in a run's append-only results report.

use std::collections::BTreeMap;

/// Where the verified work was placed when a run finished.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunPublication {
    pub status: String,
    pub ref_name: String,
    pub tip: String,
    pub reason: String,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ResultRow {
    pub agent: String,
    pub outcome: String,
    pub checkout_s: f64,
    pub agent_s: f64,
    pub queue_s: f64,
    pub merge_s: f64,
    pub test_s: f64,
    pub commit: String,
    pub resolution: String,
    pub repair_s: f64,
    pub detail: String,
}

/// The latest task dispositions and actual destination recorded for a run.
#[derive(Default)]
pub struct RunDisposition {
    pub publication: Option<RunPublication>,
    pub(crate) verified_tip: String,
    pub(crate) base: String,
    pub(crate) rows: BTreeMap<String, ResultRow>,
    pub(crate) row_order: Vec<String>,
}

impl RunDisposition {
    fn row(&mut self, agent: &str) -> &mut ResultRow {
        self.rows.entry(agent.to_owned()).or_insert_with(|| {
            self.row_order.push(agent.to_owned());
            ResultRow {
                agent: agent.to_owned(),
                ..ResultRow::default()
            }
        })
    }

    pub(crate) fn add_carried(&mut self, agent: &str) {
        let row = self.row(agent);
        if row.outcome.is_empty() {
            row.outcome = "carried".to_owned();
        }
    }

    fn landed_worker(&self, agent: &str) -> String {
        let rescue = format!("{agent}-rescue");
        if self
            .rows
            .get(agent)
            .is_none_or(|row| row.outcome != "accepted")
            && self
                .rows
                .get(&rescue)
                .is_some_and(|row| row.outcome == "accepted")
        {
            return rescue;
        }
        agent.to_owned()
    }

    pub fn task_completed(&self, agent: &str) -> bool {
        let completed = |row: &ResultRow| {
            matches!(
                row.outcome.as_str(),
                "accepted" | "verified" | "no_changes" | "already_applied" | "carried"
            )
        };
        let rescue = format!("{agent}-rescue");
        let mut rows = [self.rows.get(agent), self.rows.get(&rescue)]
            .into_iter()
            .flatten();
        if rows.clone().any(|row| row.outcome == "quarantined") {
            return false;
        }
        rows.any(completed)
    }
}

pub(crate) fn parse_results(raw: &str) -> RunDisposition {
    let mut run = RunDisposition::default();
    for line in raw.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        let col = |i| cols.get(i).copied().unwrap_or_default();
        match col(0) {
            "# base" => run.base = col(1).to_owned(),
            "# published" | "# staged" | "# noop" | "# conflict" | "# review_required" => {
                let verified_tip = cols
                    .iter()
                    .find_map(|part| part.strip_prefix("verified_tip="));
                // Old staged runs also printed a spurious published row at the end.
                let legacy_staged = run
                    .publication
                    .as_ref()
                    .is_some_and(|p| p.status == "staged");
                if verified_tip.is_none() && legacy_staged && col(0) == "# published" {
                    continue;
                }
                if let Some(tip) = verified_tip {
                    run.verified_tip = tip.to_owned();
                }
                run.publication = Some(RunPublication {
                    status: col(0).trim_start_matches("# ").to_owned(),
                    ref_name: col(1).to_owned(),
                    tip: col(2).to_owned(),
                    reason: cols
                        .iter()
                        .find_map(|part| part.strip_prefix("reason="))
                        .unwrap_or_default()
                        .to_owned(),
                });
            }
            "# quarantined" => {
                let worker = run.landed_worker(col(1));
                let row = run.row(&worker);
                row.outcome = "quarantined".to_owned();
                row.detail = if col(3).is_empty() {
                    col(2).to_owned()
                } else {
                    format!("{} ({})", col(3), col(2))
                };
                if !col(4).is_empty() {
                    row.commit = col(4).to_owned();
                }
            }
            "# replayed" => {
                let worker = run.landed_worker(col(1));
                run.row(&worker).commit = col(2).to_owned();
            }
            "# task_final" => {
                let row = run.row(col(1));
                row.outcome = col(2).to_owned();
                row.commit = col(3).to_owned();
                row.detail = col(4).to_owned();
            }
            agent if agent.starts_with("agent-") && cols.len() >= 2 => {
                let sec = |i| col(i).parse().unwrap_or_default();
                let row = run.row(agent);
                row.outcome = col(1).to_owned();
                row.checkout_s = sec(2);
                row.agent_s = sec(3);
                row.queue_s = sec(4);
                row.merge_s = sec(5);
                row.test_s = sec(6);
                row.commit = col(7).to_owned();
                row.resolution = col(8).to_owned();
                row.repair_s = sec(9);
                row.detail.clear();
            }
            _ => {}
        }
    }
    run
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_stage_and_quarantine_override_tentative_results() {
        let run = parse_results(concat!(
            "agent-1\taccepted\n",
            "agent-2\thedged_out\n",
            "agent-2-rescue\taccepted\n",
            "# quarantined\tagent-2\trefs/swarm/quarantine/agent-2-1\tfull gate failed\n",
            "# staged\trefs/swarm/staged/demo\tstage-sha\treason=stage only\n",
            "# published\trefs/heads/demo\twrong-sha\n",
        ));
        assert!(run.task_completed("agent-1"));
        assert!(!run.task_completed("agent-2"));
        let rescue = &run.rows["agent-2-rescue"];
        assert_eq!(rescue.outcome, "quarantined");
        assert!(rescue.detail.starts_with("full gate failed"));
        let publication = run.publication.unwrap();
        assert_eq!(publication.status, "staged");
        assert_eq!(publication.ref_name, "refs/swarm/staged/demo");
        assert_eq!(publication.tip, "stage-sha");
    }

    #[test]
    fn final_dispositions_include_verified_no_change_and_pending() {
        let run = parse_results(concat!(
            "agent-1\taccepted\n",
            "agent-2\tno_changes\n",
            "agent-3\taccepted\n",
            "# task_final\tagent-1\tverified\tverified-sha\tkept in object store\n",
            "# task_final\tagent-3\tunverified\tfast-sha\tfull gate interrupted\n",
            "# task_final\tagent-4\tpending\n",
            "# conflict\t\t\tverified_tip=verified-sha\n",
        ));
        assert!(run.task_completed("agent-1"));
        assert!(run.task_completed("agent-2"));
        assert!(!run.task_completed("agent-3"));
        assert!(!run.task_completed("agent-4"));
        assert_eq!(run.verified_tip, "verified-sha");
        assert_eq!(run.publication.unwrap().status, "conflict");
    }
}
