//! Cost reporting and token-to-USD accounting. Missing pricing is distinct
//! from a reported zero.
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::Path;

use crate::config::SwarmConfig;
use crate::json::{parse_json, JsonVal};
use crate::run_results::RunDisposition;

#[derive(Default)]
pub struct RunCosts {
    pub agents: BTreeMap<String, Option<f64>>,
    pub total: Option<f64>,
}

/// Token pricing rates in USD per 1,000,000 tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModelRate {
    pub input_per_m: f64,
    pub cached_per_m: f64,
    pub output_per_m: f64,
}

impl ModelRate {
    const fn new(input_per_m: f64, cached_per_m: f64, output_per_m: f64) -> Self {
        Self {
            input_per_m,
            cached_per_m,
            output_per_m,
        }
    }

    pub fn usd_for_usage(&self, uncached_input: u64, cached_input: u64, output: u64) -> f64 {
        let m = 1_000_000.0;
        (uncached_input as f64) * (self.input_per_m / m)
            + (cached_input as f64) * (self.cached_per_m / m)
            + (output as f64) * (self.output_per_m / m)
    }

    pub fn usd_for_blended_tokens(&self, total_tokens: u64) -> f64 {
        let blended = 0.75 * self.input_per_m + 0.25 * self.output_per_m;
        (total_tokens as f64) * (blended / 1_000_000.0)
    }
}

const BUILTIN_RATES: &[(&str, ModelRate)] = &[
    ("gpt-6-luna", ModelRate::new(0.10, 0.01, 0.50)),
    ("gpt-6.1-terra", ModelRate::new(0.50, 0.05, 3.00)),
    ("gpt-6.1-tera", ModelRate::new(0.50, 0.05, 3.00)),
    ("gpt-6.2-sol", ModelRate::new(1.25, 0.125, 10.00)),
    ("gpt-5-mini", ModelRate::new(0.50, 0.05, 3.00)),
    ("gpt-5", ModelRate::new(1.25, 0.125, 10.00)),
    ("codex", ModelRate::new(1.25, 0.125, 10.00)),
    ("o4-mini", ModelRate::new(0.50, 0.05, 3.00)),
    ("gpt-4.1-mini", ModelRate::new(0.40, 0.10, 1.60)),
    ("gpt-4.1", ModelRate::new(2.00, 0.50, 8.00)),
    ("o3", ModelRate::new(2.00, 0.50, 8.00)),
    ("haiku", ModelRate::new(0.80, 0.08, 4.00)),
    ("sonnet", ModelRate::new(3.00, 0.30, 15.00)),
    ("opus", ModelRate::new(15.00, 1.50, 75.00)),
];

/// Model token-to-USD pricing lookup table (`[pricing.<model>]` + `SWARM_PRICING_JSON` + built-ins).
#[derive(Debug, Clone)]
pub struct PricingTable {
    rates: BTreeMap<String, ModelRate>,
}

impl Default for PricingTable {
    fn default() -> Self {
        Self::from_config(None)
    }
}

impl PricingTable {
    pub fn from_config(config: Option<&SwarmConfig>) -> Self {
        let mut rates = BTreeMap::new();
        for (name, rate) in BUILTIN_RATES {
            rates.insert((*name).to_owned(), *rate);
        }
        if let Some(cfg) = config {
            for (model, rate) in &cfg.pricing {
                let key = normalize_model_key(model);
                if !key.is_empty()
                    && rate.input_per_m.is_finite()
                    && rate.cached_per_m.is_finite()
                    && rate.output_per_m.is_finite()
                {
                    rates.insert(
                        key,
                        ModelRate::new(
                            rate.input_per_m.max(0.0),
                            rate.cached_per_m.max(0.0),
                            rate.output_per_m.max(0.0),
                        ),
                    );
                }
            }
        }
        if let Ok(raw) = std::env::var("SWARM_PRICING_JSON") {
            apply_pricing_json(&mut rates, &raw);
        }
        Self { rates }
    }

    pub fn lookup(&self, model: Option<&str>, runner_fallback: Option<&str>) -> Option<ModelRate> {
        if let Some(name) = model {
            if let Some(rate) = self.match_name(name) {
                return Some(rate);
            }
        }
        if let Some(fallback) = runner_fallback {
            if let Some(rate) = self.match_name(fallback) {
                return Some(rate);
            }
        }
        None
    }

    fn match_name(&self, name: &str) -> Option<ModelRate> {
        let norm = normalize_model_key(name);
        if norm.is_empty() {
            return None;
        }
        if let Some(exact) = self.rates.get(&norm) {
            return Some(*exact);
        }
        self.rates
            .iter()
            .filter(|(pattern, _)| norm.contains(pattern.as_str()))
            .max_by_key(|(pattern, _)| pattern.len())
            .map(|(_, rate)| *rate)
    }
}

fn normalize_model_key(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

fn apply_pricing_json(rates: &mut BTreeMap<String, ModelRate>, raw: &str) {
    let Ok(JsonVal::Obj(entries)) = parse_json(raw) else {
        return;
    };
    for (model, val) in entries {
        let Some(input_per_m) = dollars(&val, "input_per_m").or_else(|| dollars(&val, "input"))
        else {
            continue;
        };
        let output_per_m = dollars(&val, "output_per_m")
            .or_else(|| dollars(&val, "output"))
            .unwrap_or(0.0);
        let cached_per_m = dollars(&val, "cached_per_m")
            .or_else(|| dollars(&val, "cached"))
            .unwrap_or(input_per_m * 0.1);
        let key = normalize_model_key(&model);
        if !key.is_empty()
            && [input_per_m, cached_per_m, output_per_m]
                .iter()
                .all(|v| v.is_finite())
        {
            rates.insert(key, ModelRate::new(input_per_m, cached_per_m, output_per_m));
        }
    }
}

pub(crate) fn model_hint_from_runner(runner: &[String]) -> Option<String> {
    // Anything after the option terminator belongs to the prompt.
    let runner = runner.split(|arg| arg == "--").next().unwrap_or_default();
    for i in 0..runner.len() {
        let arg = runner[i].as_str();
        if let Some(val) = arg
            .strip_prefix("--model=")
            .or_else(|| arg.strip_prefix("-m="))
        {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        if matches!(arg, "--model" | "-m") {
            if let Some(next) = runner.get(i + 1) {
                let trimmed = next.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
    }
    let bin = runner
        .first()
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if bin.contains("codex") {
        // Codex applies repeated config overrides in order. Explicit model flags win.
        for (i, arg) in runner.iter().enumerate().skip(1).rev() {
            let config = match arg.as_str() {
                "-c" | "--config" => runner.get(i + 1).map(String::as_str),
                _ => arg
                    .strip_prefix("--config=")
                    .or_else(|| arg.strip_prefix("-c="))
                    .or_else(|| arg.strip_prefix("-c")),
            };
            if let Some((key, value)) = config.and_then(|s| s.split_once('=')) {
                let model = value.trim().trim_matches(['"', '\'']).trim();
                if key.trim() == "model" && !model.is_empty() {
                    return Some(model.to_owned());
                }
            }
        }
        return Some("codex".to_owned());
    }
    if bin.contains("claude") {
        return Some("sonnet".to_owned());
    }
    None
}

fn dollars(record: &JsonVal, key: &str) -> Option<f64> {
    record
        .get(key)?
        .as_f64()
        .filter(|n| *n >= 0.0 && n.is_finite())
}

fn token_u64(record: &JsonVal, key: &str) -> Option<u64> {
    let val = record.get(key)?.as_f64()?;
    if val.is_finite() && val >= 0.0 {
        Some(val.round() as u64)
    } else {
        None
    }
}

fn find_model_in_json(record: &JsonVal) -> Option<&str> {
    if let Some(s) = record.get("model").and_then(JsonVal::as_str) {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    for nested in ["msg", "message", "payload", "info", "response"] {
        if let Some(child) = record.get(nested) {
            if let Some(s) = child.get("model").and_then(JsonVal::as_str) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed);
                }
            }
        }
    }
    None
}

fn parse_plain_token_count(line: &str) -> Option<u64> {
    let compact: String = line
        .trim()
        .chars()
        .filter(|c| *c != ',' && *c != '_')
        .collect();
    if compact.is_empty() || !compact.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    compact.parse::<u64>().ok()
}

/// Stateful incremental tracker parsing both explicit dollar fields (`total_cost_usd` /
/// `cost_usd`) and token-usage events across Codex JSONL/text, Claude JSON, and OpenAI JSON.
#[derive(Debug, Clone, Default)]
pub(crate) struct TokenCostTracker {
    pub saw_total: bool,
    pub totals: f64,
    pub saw_item: bool,
    pub items: f64,
    pub saw_tokens: bool,
    pub token_turn_usd: f64,
    pub token_cumulative_usd: f64,
    pub plain_token_usd: f64,
    pub detected_model: Option<String>,
    pub runner_hint: Option<String>,
    awaiting_codex_plain_tokens: bool,
}

impl TokenCostTracker {
    pub fn with_runner_hint(runner_hint: Option<String>) -> Self {
        Self {
            runner_hint,
            ..Self::default()
        }
    }

    pub fn reported(&self) -> bool {
        self.saw_total || self.saw_item || self.saw_tokens
    }

    pub fn cost(&self) -> f64 {
        if self.saw_total {
            self.totals
        } else if self.saw_item {
            self.items
        } else if self.token_turn_usd > 0.0 || self.token_cumulative_usd > 0.0 {
            self.token_turn_usd.max(self.token_cumulative_usd)
        } else {
            self.plain_token_usd
        }
    }

    pub fn maybe_cost(&self) -> Option<f64> {
        if self.reported() {
            let v = self.cost();
            v.is_finite().then_some(v)
        } else {
            None
        }
    }

    pub fn feed_line(&mut self, line: &str, pricing: &PricingTable) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        if self.awaiting_codex_plain_tokens {
            self.awaiting_codex_plain_tokens = false;
            if let Some(total_tokens) = parse_plain_token_count(trimmed) {
                if let Some(rate) = pricing.lookup(
                    self.detected_model.as_deref(),
                    self.runner_hint.as_deref().or(Some("codex")),
                ) {
                    self.saw_tokens = true;
                    self.plain_token_usd += rate.usd_for_blended_tokens(total_tokens);
                    return;
                }
            }
        }
        if trimmed.eq_ignore_ascii_case("tokens used") {
            self.awaiting_codex_plain_tokens = true;
            return;
        }
        if let Some(rest) = trimmed
            .strip_prefix("model:")
            .or_else(|| trimmed.strip_prefix("Model:"))
        {
            let candidate = rest.split_whitespace().next().unwrap_or("").trim();
            if !candidate.is_empty() {
                self.detected_model = Some(candidate.to_owned());
            }
        }
        if !trimmed.starts_with('{') {
            return;
        }
        let Ok(record) = parse_json(trimmed) else {
            return;
        };
        if let Some(m) = find_model_in_json(&record) {
            self.detected_model = Some(m.to_owned());
        }
        if let Some(n) = dollars(&record, "total_cost_usd") {
            self.saw_total = true;
            self.totals += n;
        } else if let Some(n) = dollars(&record, "cost_usd") {
            self.saw_item = true;
            self.items += n;
        }

        let record_type = record.get("type").and_then(JsonVal::as_str).unwrap_or("");
        let msg_type = record
            .get("payload")
            .and_then(|p| p.get("type"))
            .and_then(JsonVal::as_str)
            .or_else(|| {
                record
                    .get("msg")
                    .and_then(|m| m.get("type"))
                    .and_then(JsonVal::as_str)
            })
            .unwrap_or("");

        // Codex JSONL `{"type":"turn.completed","usage":{"input_tokens":...,"cached_input_tokens":...,"output_tokens":...}}`
        if record_type == "turn.completed" {
            if let Some(usage) = record.get("usage") {
                if let Some(usd) = self.usd_from_openai_usage(usage, pricing, Some("codex")) {
                    self.saw_tokens = true;
                    self.token_turn_usd += usd;
                    return;
                }
            }
        }

        // Codex cumulative `token_count` event
        if record_type == "token_count" || msg_type == "token_count" {
            let total_usage = record
                .get("info")
                .and_then(|i| i.get("total_token_usage"))
                .or_else(|| {
                    record
                        .get("payload")
                        .and_then(|p| p.get("info"))
                        .and_then(|i| i.get("total_token_usage"))
                })
                .or_else(|| {
                    record
                        .get("msg")
                        .and_then(|m| m.get("info"))
                        .and_then(|i| i.get("total_token_usage"))
                });
            if let Some(usage) = total_usage {
                if let Some(usd) = self.usd_from_openai_usage(usage, pricing, Some("codex")) {
                    self.saw_tokens = true;
                    self.token_cumulative_usd = self.token_cumulative_usd.max(usd);
                    return;
                }
            }
        }

        // Claude / OpenAI / generic structured usage
        if let Some(usage) = record
            .get("usage")
            .or_else(|| record.get("message").and_then(|m| m.get("usage")))
            .or_else(|| record.get("response").and_then(|r| r.get("usage")))
        {
            if let Some(usd) = self.usd_from_claude_or_openai_usage(usage, pricing) {
                self.saw_tokens = true;
                if record_type == "result" {
                    self.token_cumulative_usd = self.token_cumulative_usd.max(usd);
                } else {
                    self.token_turn_usd += usd;
                }
            }
        }
    }

    fn usd_from_openai_usage(
        &self,
        usage: &JsonVal,
        pricing: &PricingTable,
        default_runner: Option<&str>,
    ) -> Option<f64> {
        let input_total = token_u64(usage, "input_tokens")
            .or_else(|| token_u64(usage, "prompt_tokens"))
            .unwrap_or(0);
        let cached = token_u64(usage, "cached_input_tokens")
            .or_else(|| {
                usage
                    .get("input_tokens_details")
                    .and_then(|d| token_u64(d, "cached_tokens"))
            })
            .or_else(|| {
                usage
                    .get("prompt_tokens_details")
                    .and_then(|d| token_u64(d, "cached_tokens"))
            })
            .unwrap_or(0);
        let output = token_u64(usage, "output_tokens")
            .or_else(|| token_u64(usage, "completion_tokens"))
            .unwrap_or(0);
        if input_total == 0 && cached == 0 && output == 0 {
            return None;
        }
        let uncached = input_total.saturating_sub(cached);
        let rate = pricing.lookup(
            self.detected_model.as_deref(),
            self.runner_hint.as_deref().or(default_runner),
        )?;
        Some(rate.usd_for_usage(uncached, cached, output))
    }

    fn usd_from_claude_or_openai_usage(
        &self,
        usage: &JsonVal,
        pricing: &PricingTable,
    ) -> Option<f64> {
        let has_claude_cache = usage.get("cache_read_input_tokens").is_some()
            || usage.get("cache_creation_input_tokens").is_some();
        if has_claude_cache {
            let uncached = token_u64(usage, "input_tokens").unwrap_or(0);
            let cache_read = token_u64(usage, "cache_read_input_tokens").unwrap_or(0);
            let cache_create = token_u64(usage, "cache_creation_input_tokens").unwrap_or(0);
            let output = token_u64(usage, "output_tokens").unwrap_or(0);
            if uncached == 0 && cache_read == 0 && cache_create == 0 && output == 0 {
                return None;
            }
            let rate = pricing.lookup(
                self.detected_model.as_deref(),
                self.runner_hint.as_deref().or(Some("sonnet")),
            )?;
            let m = 1_000_000.0;
            let usd = (uncached as f64) * (rate.input_per_m / m)
                + (cache_read as f64) * (rate.cached_per_m / m)
                + (cache_create as f64) * (rate.input_per_m * 1.25 / m)
                + (output as f64) * (rate.output_per_m / m);
            return Some(usd);
        }
        let fallback = if usage.get("prompt_tokens").is_some() {
            Some("gpt-4.1")
        } else {
            Some("codex")
        };
        self.usd_from_openai_usage(usage, pricing, fallback)
    }
}

/// Longest log line parsed as a cost record. The log is the worker's own
/// output, read on every dashboard poll.
const MAX_COST_LINE: usize = 1 << 20;

fn log_cost_with_pricing(
    path: &Path,
    pricing: &PricingTable,
    runner_hint: Option<&str>,
) -> Option<f64> {
    // The worker can replace its log: read a regular file only, never the
    // target of a symlink and never a FIFO.
    // Its size is the worker's choice too: it is read a line at a time, so
    // memory stays bounded by the longest line parsed, never by the file.
    use std::io::{BufRead, Read};
    let file = crate::worker_git::open_regular_no_follow(path).ok()?;
    let mut reader = io::BufReader::new(file);
    let mut tracker = TokenCostTracker::with_runner_hint(runner_hint.map(str::to_owned));
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let limit = MAX_COST_LINE as u64 + 1;
        let read = (&mut reader).take(limit).read_until(b'\n', &mut raw).ok()?;
        if read == 0 {
            break;
        }
        if raw.last() == Some(&b'\n') {
            raw.pop();
        } else if raw.len() > MAX_COST_LINE {
            // Too long to be a cost record: pass over the rest of the line.
            loop {
                let buffered = reader.fill_buf().ok()?;
                if buffered.is_empty() {
                    break;
                }
                let newline = buffered.iter().position(|b| *b == b'\n');
                let used = newline.map_or(buffered.len(), |at| at + 1);
                reader.consume(used);
                if newline.is_some() {
                    break;
                }
            }
            continue;
        }
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim_end_matches('\r');
        tracker.feed_line(line, pricing);
    }
    tracker.maybe_cost()
}

#[cfg(test)]
fn log_cost(path: &Path) -> Option<f64> {
    log_cost_with_pricing(path, &PricingTable::default(), None)
}

/// A rescue workspace shares its original task's runner.
pub(crate) fn agent_model<'a>(agent: &str, models: &'a [Option<String>]) -> Option<&'a str> {
    let name = agent.strip_suffix("-rescue").unwrap_or(agent);
    let index = name
        .strip_prefix("agent-")?
        .parse::<usize>()
        .ok()?
        .checked_sub(1)?;
    models.get(index)?.as_deref()
}

impl RunCosts {
    pub fn read(dir: &Path, run: &RunDisposition) -> io::Result<Self> {
        let pricing = PricingTable::default();
        Self::read_with_pricing(dir, run, &pricing)
    }

    pub fn read_with_pricing(
        dir: &Path,
        run: &RunDisposition,
        pricing: &PricingTable,
    ) -> io::Result<Self> {
        Self::read_with_models(dir, run, pricing, &[])
    }

    pub(crate) fn read_with_models(
        dir: &Path,
        run: &RunDisposition,
        pricing: &PricingTable,
        models: &[Option<String>],
    ) -> io::Result<Self> {
        let mut agents = BTreeMap::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with("agent-") || !entry.file_type()?.is_dir() {
                continue;
            }
            let hint = agent_model(&name, models);
            let mut cost = log_cost_with_pricing(&entry.path().join("agent.log"), pricing, hint);
            let repaired = run.rows.get(&name).is_some_and(|row| row.repair_s > 0.0);
            let mut logs = vec![(entry.path().join("repair.log"), repaired)];
            for saved in fs::read_dir(entry.path())? {
                let saved = saved?;
                if is_parked_cost_log(&saved.file_name().to_string_lossy())
                    && saved.file_type()?.is_file()
                {
                    logs.push((saved.path(), false));
                }
            }
            for (path, required) in logs {
                if required
                    || fs::symlink_metadata(&path)
                        .is_ok_and(|m| m.file_type().is_file() && m.len() > 0)
                {
                    cost = cost
                        .zip(log_cost_with_pricing(&path, pricing, hint))
                        .map(|(a, b)| a + b)
                        .filter(|n| n.is_finite());
                }
            }
            agents.insert(name, cost);
        }
        for row in run.rows.values().filter(|row| row.outcome != "carried") {
            agents.entry(row.agent.clone()).or_insert(None);
        }
        let total = fs::read_to_string(dir.join("cost.json"))
            .ok()
            .and_then(|raw| parse_json(&raw).ok())
            .and_then(|record| {
                // Later readers may lack the original per-task model and price overrides.
                if record.get("source").and_then(JsonVal::as_str) == Some("swarm-tracker") {
                    if let Some(saved) = record.get("agents") {
                        for (name, cost) in &mut agents {
                            if let Some(usd) = dollars(saved, name) {
                                *cost = Some(usd);
                            }
                        }
                    }
                }
                dollars(&record, "total_usd").or_else(|| dollars(&record, "total_cost_usd"))
            })
            .or_else(|| {
                if agents.is_empty() {
                    return None;
                }
                agents
                    .values()
                    .copied()
                    .sum::<Option<f64>>()
                    .filter(|n| n.is_finite())
            });
        Ok(Self { agents, total })
    }

    pub fn agent(&self, name: &str) -> Option<f64> {
        self.agents.get(name).copied().flatten()
    }
}

pub(crate) fn is_parked_cost_log(name: &str) -> bool {
    name == "parked-agent.log"
        || name
            .strip_prefix("parked-agent-")
            .and_then(|rest| rest.strip_suffix(".log"))
            .is_some_and(|number| number.parse::<usize>().is_ok_and(|n| n >= 2))
}

pub(crate) fn json_cost(value: Option<f64>) -> String {
    value.map_or_else(|| "null".into(), |n| format!("{n:.6}"))
}

pub(crate) fn display_cost(value: Option<f64>) -> String {
    value.map_or_else(|| "cost unknown".into(), |n| format!("${n:.4}"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The log is read a line at a time. A line too long to be a cost record
    /// is passed over without losing the records around it.
    #[test]
    fn a_cost_log_with_an_oversized_line_still_yields_the_records_around_it() {
        let root = std::env::temp_dir().join(format!(
            "swarm-cost-long-line-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        let log = root.join("agent.log");
        let mut body = b"{\"total_cost_usd\":0.25}\r\n".to_vec();
        body.extend_from_slice(b"{\"total_cost_usd\":8,\"pad\":\"");
        body.resize(body.len() + 3 * MAX_COST_LINE, b'x');
        body.extend_from_slice(b"\"}\nplain text\n\n{\"total_cost_usd\":0.5}");
        fs::write(&log, body).unwrap();
        assert_eq!(log_cost(&log), Some(0.75));

        fs::write(&log, "").unwrap();
        assert_eq!(log_cost(&log), None);
        fs::write(&log, "{\"cost_usd\":0.1}\n{\"cost_usd\":0.2}\n").unwrap();
        assert!((log_cost(&log).unwrap() - 0.3).abs() < 1e-9);
        let _ = fs::remove_dir_all(&root);
    }

    /// `agent.log` sits in the agent directory, which the worker can write.
    /// A symlink there is not somebody else's log, and a FIFO must not block
    /// the coordinator.
    #[test]
    fn a_cost_log_replaced_by_a_link_or_a_fifo_is_not_read() {
        let root = std::env::temp_dir().join(format!(
            "swarm-cost-links-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        fs::create_dir_all(&root).unwrap();
        let line = "{\"type\":\"result\",\"total_cost_usd\":0.25}\n";
        let real = root.join("real.log");
        fs::write(&real, line).unwrap();
        assert_eq!(log_cost(&real), Some(0.25));

        let link = root.join("agent.log");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(log_cost(&link), None);

        let fifo = root.join("fifo.log");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        // Nobody writes to the FIFO: a blocking open would never return.
        assert_eq!(log_cost(&fifo), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn model_hint_ignores_flags_in_prompt_text() {
        let args = ["codex", "exec", "-c", "model=custom", "--", "--model=other"].map(String::from);
        assert_eq!(model_hint_from_runner(&args).as_deref(), Some("custom"));
    }

    #[test]
    fn codex_last_model_override_wins_across_config_forms() {
        for attached in ["--config=model=second", "-cmodel=second", "-c=model=second"] {
            let args = ["codex", "exec", "-c", "model=first", attached].map(String::from);
            assert_eq!(model_hint_from_runner(&args).as_deref(), Some("second"));

            let args = ["codex", "exec", attached, "--config", "model=last"].map(String::from);
            assert_eq!(model_hint_from_runner(&args).as_deref(), Some("last"));
        }
    }

    #[test]
    fn openai_completed_responses_accumulate_usage_with_cached_input() {
        let rate = ModelRate::new(2.0, 0.5, 8.0);
        let pricing = PricingTable {
            rates: BTreeMap::from([("custom".to_owned(), rate)]),
        };
        let mut tracker = TokenCostTracker::default();
        let event = r#"{"type":"response.completed","response":{"model":"custom","usage":{"input_tokens":1000,"input_tokens_details":{"cached_tokens":250},"output_tokens":100}}}"#;
        let cost = rate.usd_for_usage(750, 250, 100);
        tracker.feed_line(event, &pricing);
        assert_eq!(tracker.maybe_cost(), Some(cost));
        tracker.feed_line(event, &pricing);
        assert_eq!(tracker.maybe_cost(), Some(cost * 2.0));
    }

    #[test]
    fn codex_terra_usage_is_priced_with_either_spelling() {
        let pricing = PricingTable {
            rates: BUILTIN_RATES
                .iter()
                .map(|(k, v)| (k.to_string(), *v))
                .collect(),
        };
        for model in ["gpt-6.1-terra", "gpt-6.1-tera"] {
            let runner = ["codex", "exec", "-m", model].map(String::from);
            let mut tracker = TokenCostTracker::with_runner_hint(model_hint_from_runner(&runner));
            tracker.feed_line(
                r#"{"type":"turn.completed","usage":{"input_tokens":196520,"cached_input_tokens":172810,"output_tokens":2895}}"#,
                &pricing,
            );
            assert!(
                (tracker.maybe_cost().unwrap() - 0.0291805).abs() < 1e-9,
                "{model}"
            );
        }
    }

    #[test]
    fn codex_usage_without_a_model_uses_the_configured_runner_rate() {
        let pricing = PricingTable {
            rates: BTreeMap::from([
                ("codex".to_owned(), ModelRate::new(1.0, 0.1, 5.0)),
                ("custom".to_owned(), ModelRate::new(8.0, 0.8, 40.0)),
            ]),
        };
        for args in [
            ["codex", "exec", "-c", r#"model="custom""#],
            ["codex", "exec", "--config", "model=custom"],
            ["codex", "exec", "-cmodel=codex", "--config=model=custom"],
            ["codex", "exec", "--model", "custom"],
        ] {
            let runner = args.map(String::from);
            let mut tracker = TokenCostTracker::with_runner_hint(model_hint_from_runner(&runner));
            tracker.feed_line(
                r#"{"type":"turn.completed","usage":{"input_tokens":250000}}"#,
                &pricing,
            );
            assert!(
                (tracker.maybe_cost().unwrap() - 2.0).abs() < 1e-9,
                "{args:?}"
            );
        }
    }

    #[test]
    fn estimates_codex_jsonl_and_plain_text_tokens_with_config_override() {
        let cfg = SwarmConfig::from_toml_str(
            r#"
[pricing."custom-codex"]
input_per_m = 2.0
cached_per_m = 0.2
output_per_m = 10.0
"#,
        )
        .unwrap();
        let pricing = PricingTable::from_config(Some(&cfg));

        let mut tracker = TokenCostTracker::with_runner_hint(Some("codex".to_owned()));
        tracker.feed_line("model: custom-codex", &pricing);
        tracker.feed_line(
            r#"{"type":"turn.completed","usage":{"input_tokens":150000,"cached_input_tokens":50000,"output_tokens":20000}}"#,
            &pricing,
        );
        // uncached = 100k * 2/1M = 0.20, cached = 50k * 0.2/1M = 0.01, output = 20k * 10/1M = 0.20 => 0.41
        let usd = tracker.maybe_cost().unwrap();
        assert!((usd - 0.41).abs() < 1e-9, "got {usd}");

        let mut plain = TokenCostTracker::with_runner_hint(Some("codex".to_owned()));
        plain.feed_line("model: gpt-5-mini", &pricing);
        plain.feed_line("tokens used", &pricing);
        plain.feed_line("1,000,000", &pricing);
        // gpt-5-mini: 0.50 input, 3.00 output => blended = 0.75*0.50 + 0.25*3.00 = 1.125
        let plain_usd = plain.maybe_cost().unwrap();
        assert!((plain_usd - 1.125).abs() < 1e-9, "got {plain_usd}");

        // Explicit total_cost_usd always overrides token estimate.
        plain.feed_line(r#"{"type":"result","total_cost_usd":0.77}"#, &pricing);
        assert!((plain.maybe_cost().unwrap() - 0.77).abs() < 1e-9);
    }

    #[test]
    fn resumed_agent_cost_includes_the_parked_attempt_and_repair() {
        let root = std::env::temp_dir().join(format!("swarm-cost-parked-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let agent = root.join("agent-1");
        fs::create_dir(&agent).unwrap();
        let parked = agent.join("parked-agent.log");
        fs::write(&parked, r#"{"total_cost_usd":1.5}"#).unwrap();
        fs::write(
            agent.join("parked-agent-2.log"),
            r#"{"total_cost_usd":0.75}"#,
        )
        .unwrap();
        fs::write(agent.join("agent.log"), r#"{"total_cost_usd":0.25}"#).unwrap();
        fs::write(agent.join("repair.log"), r#"{"total_cost_usd":0.5}"#).unwrap();
        let run = RunDisposition::default();
        let costs = RunCosts::read(&root, &run).unwrap();
        assert_eq!(costs.agent("agent-1"), Some(3.0));
        assert_eq!(costs.total, Some(3.0));

        fs::write(&parked, "no cost reported").unwrap();
        let costs = RunCosts::read(&root, &run).unwrap();
        assert_eq!(costs.agent("agent-1"), None);
        assert_eq!(costs.total, None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_repair_log_does_not_wipe_agent_cost() {
        let root =
            std::env::temp_dir().join(format!("swarm-cost-repair-preserve-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let agent_dir = root.join("agent-1");
        fs::create_dir_all(&agent_dir).unwrap();
        fs::write(agent_dir.join("agent.log"), "{\"total_cost_usd\":0.33}\n").unwrap();
        fs::write(agent_dir.join("repair.log"), "").unwrap();
        let disp = RunDisposition::default();
        let costs = RunCosts::read(&root, &disp).unwrap();
        assert_eq!(costs.agent("agent-1"), Some(0.33));
        assert_eq!(costs.total, Some(0.33));
        let _ = fs::remove_dir_all(&root);
    }
}
