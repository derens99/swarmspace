//! Read-only intake. Rank files without running the policy, a model or any
//! project tools. A suggestion is never consumed as an edit permission.
use super::modules::{discover_repo_modules, RepoModule};
use super::{policy, resolve_spec};
use crate::intent::{defined_name, is_source};
use crate::json::json_escape;
use crate::json::JsonVal as J;
use crate::json::{obj, string, strings};
use crate::process::read_git;
use crate::worker_git::open_tree;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

type Counts = BTreeMap<String, usize>;
struct Document<'a> {
    path: &'a str,
    length: usize,
    counts: Counts,
    fields: BTreeSet<String>,
}

fn terms(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| s.len() >= 3 && s.len() <= 128)
        .map(str::to_lowercase)
}

fn qualified_paths(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && !"_./-".contains(c))
        .map(|word| word.trim_end_matches('.').trim_start_matches("./"))
        .filter(|word| word.contains('/') && (is_source(word) || word.ends_with(".pyi")))
}

fn auxiliary(path: &str) -> bool {
    path.split('/').any(|part| {
        matches!(
            part,
            "test"
                | "tests"
                | "__tests__"
                | "docs"
                | "doc"
                | "generated"
                | "gen"
                | "fixtures"
                | "examples"
        ) || part.starts_with("test_")
            || [".test.", ".spec.", "_test.", ".generated.", ".gen."]
                .iter()
                .any(|marker| part.contains(marker))
    })
}

fn module_term(term: &str) -> bool {
    !matches!(
        term,
        "src" | "lib" | "crates" | "packages" | "apps" | "services" | "modules" | "libs"
    )
}

#[derive(Default)]
struct Index<'a> {
    docs: Vec<Document<'a>>,
    total: usize,
    frequency: Counts,
    field_frequency: Counts,
    skipped: usize,
}

impl<'a> Index<'a> {
    // Index only terms in this request, so memory does not grow with the
    // number of distinct symbols in the project.
    fn add(&mut self, path: &'a str, body: &str, vocabulary: &BTreeSet<String>) {
        let mut doc = Document {
            path,
            length: 0,
            counts: Counts::new(),
            fields: terms(path)
                .chain(body.lines().filter_map(defined_name).flat_map(terms))
                .filter(|s| vocabulary.contains(s))
                .collect(),
        };
        for term in terms(body) {
            doc.length += 1;
            if vocabulary.contains(&term) {
                *doc.counts.entry(term).or_default() += 1;
            }
        }
        for name in doc.counts.keys() {
            *self.frequency.entry(name.clone()).or_default() += 1;
        }
        for name in &doc.fields {
            *self.field_frequency.entry(name.clone()).or_default() += 1;
        }
        self.total += doc.length;
        self.docs.push(doc);
    }

    fn rank_scored(
        &self,
        text: &str,
        query: &BTreeSet<String>,
        limit: usize,
    ) -> Vec<(f64, String)> {
        // Resolve only against already validated, in-scope documents. A stale
        // or ambiguous path must not silently route to a different module.
        let mut mentions = qualified_paths(text).peekable();
        if mentions.peek().is_some() {
            let mut paths = BTreeSet::new();
            for mention in mentions {
                if let Some(exact) = self.docs.iter().find(|d| d.path == mention) {
                    paths.insert(exact.path);
                    continue;
                }
                let mut matches = self
                    .docs
                    .iter()
                    .filter(|d| Path::new(d.path).ends_with(mention));
                if let (Some(only), None) = (matches.next(), matches.next()) {
                    paths.insert(only.path);
                }
            }
            return paths
                .into_iter()
                .take(limit)
                .map(|p| (10., p.to_owned()))
                .collect();
        }
        let n = self.docs.len() as f64;
        let mean = self.total.max(1) as f64 / n.max(1.);
        let idf = |count: usize| ((n + 1.) / (count as f64 + 0.5)).ln();
        let mut groups = BTreeMap::new();
        let mut has_source = false;
        for doc in &self.docs {
            // BM25 for body text. Exact definition and module matches
            // provide additional evidence even in long files.
            let norm = 1.2 * (0.25 + 0.75 * doc.length as f64 / mean);
            let mut score = 0.;
            for term in query {
                if let Some(&count) = doc.counts.get(term) {
                    let tf = count as f64;
                    score += idf(self.frequency[term]) * 2.2 * tf / (tf + norm);
                }
                if doc.fields.contains(term) {
                    score += 4. * idf(self.field_frequency[term]);
                }
            }
            if score > 0. {
                let (dir, basename) = doc.path.rsplit_once('/').unwrap_or(("", doc.path));
                let module_hits = terms(dir)
                    .filter(|t| module_term(t) && query.contains(t))
                    .count();
                let primary = !auxiliary(doc.path);
                has_source |= primary;
                // Compare distinct evidence, never repetition or file length,
                // when deciding between implementations with the same name.
                let evidence = (
                    primary,
                    module_hits,
                    doc.fields.intersection(query).count(),
                    doc.counts
                        .keys()
                        .filter(|t| query.contains(*t) && !doc.fields.contains(*t))
                        .count(),
                );
                groups
                    .entry(basename)
                    .or_insert_with(Vec::new)
                    .push((evidence, score, doc.path));
            }
        }
        let mut hits = Vec::new();
        for group in groups.values() {
            let best = group.iter().map(|hit| hit.0).max().unwrap();
            let mut winners = group.iter().filter(|hit| hit.0 == best);
            if let Some((_, score, path)) = winners.next() {
                if winners.next().is_none() && (best.0 || !has_source) {
                    hits.push((score + 5. * best.1 as f64, *path));
                }
            }
        }
        hits.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(b.1)));
        hits.into_iter()
            .take(limit)
            .map(|(score, p)| (score, p.to_owned()))
            .collect()
    }

    fn rank(&self, text: &str, query: &BTreeSet<String>) -> Vec<String> {
        self.rank_scored(text, query, 3)
            .into_iter()
            .map(|(_, p)| p)
            .collect()
    }
}

fn index_repo<'a>(
    repo: &Path,
    listing: &'a str,
    vocabulary: &BTreeSet<String>,
    allowed: &BTreeSet<&str>,
) -> io::Result<Index<'a>> {
    let root = open_tree(repo)?;
    let mut index = Index::default();
    let mut remaining = 64 * 1024 * 1024;
    let mut seen = 0;
    for path in listing.split_terminator('\0') {
        if (!is_source(path) && !path.ends_with(".pyi"))
            || path.contains(char::is_control)
            || (!allowed.is_empty() && !allowed.contains(path))
        {
            continue;
        }
        seen += 1;
        if seen <= 4096 && remaining > 0 {
            if let Ok(bytes) = root.read(path, remaining.min(512 * 1024)) {
                remaining -= bytes.len() as u64;
                if let Ok(body) = std::str::from_utf8(&bytes) {
                    if !body.contains('\0') {
                        index.add(path, body, vocabulary);
                        continue;
                    }
                }
            }
        }
        index.skipped += 1;
    }
    Ok(index)
}

/// Rank literal issue text without interpreting it as a file name.
pub(crate) fn issue_paths(repo: &Path, issue: &str) -> io::Result<Vec<String>> {
    let listing = read_git(repo, &["ls-files", "-z", "--deduplicate"])?;
    let query = terms(issue).collect();
    let index = index_repo(repo, &listing, &query, &BTreeSet::new())?;
    Ok(index.rank(issue, &query))
}

/// Preview likely source files for one objective, or for each policy check.
/// The policy's existing work_paths, when present, bound the search.
pub fn suggest_paths(
    spec: &str,
    repo: &Path,
    file: Option<&Path>,
    json: bool,
) -> io::Result<String> {
    let objective = resolve_spec(spec)?;
    let policy = file.map(|p| policy::load(p, repo)).transpose()?;
    let queries: Vec<_> = match &policy {
        Some(p) => p
            .checks
            .iter()
            .map(|c| {
                let text = c.example.as_deref().unwrap_or(&objective);
                (
                    c.name.as_str(),
                    text,
                    terms(text).chain(terms(&c.name)).collect::<BTreeSet<_>>(),
                )
            })
            .collect(),
        None => vec![("goal", objective.as_str(), terms(&objective).collect())],
    };
    let vocabulary = queries
        .iter()
        .flat_map(|(_, _, q)| q.iter().cloned())
        .collect();
    let allowed: BTreeSet<_> = policy
        .iter()
        .flat_map(|p| p.work_paths.iter().map(String::as_str))
        .collect();
    let listing = read_git(repo, &["ls-files", "-z", "--deduplicate"])?;
    let index = index_repo(repo, &listing, &vocabulary, &allowed)?;
    let mut text = format!(
        "{} sources searched, {} skipped. Review suggestions before assigning files.\n",
        index.docs.len(),
        index.skipped
    );
    let mut results = Vec::new();
    for (name, source, query) in queries {
        let paths = index.rank(source, &query);
        text.push_str(&format!("{name}\n"));
        for path in &paths {
            text.push_str(&format!("  {path}\n"));
        }
        results.push(obj([
            ("name", string(name)),
            ("suggestions", strings(&paths)),
        ]));
    }
    Ok(if json {
        obj([
            ("searched", J::Num(index.docs.len() as f64)),
            ("skipped", J::Num(index.skipped as f64)),
            ("results", J::Arr(results)),
        ])
        .to_json_string()
    } else {
        text
    })
}

fn split_items(objective: &str) -> Vec<String> {
    let mut raw: Vec<&str> = objective
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if raw.len() >= 2 && raw.first().is_some_and(|s| s.ends_with(':')) {
        raw.remove(0);
    }
    if raw.len() >= 2 && raw.last().is_some_and(|s| s.ends_with(':')) {
        raw.pop();
    }
    let items: Vec<String> = if raw.len() >= 2 {
        raw.into_iter()
            .map(|line| {
                let stripped = line.trim_start_matches(['-', '*', '•']);
                let stripped = stripped.trim_start();
                let digits_trimmed = stripped.trim_start_matches(|c: char| c.is_ascii_digit());
                let stripped = if digits_trimmed.len() < stripped.len()
                    && (digits_trimmed.starts_with('.') || digits_trimmed.starts_with(')'))
                {
                    digits_trimmed[1..].trim_start()
                } else {
                    stripped
                };
                stripped.split_whitespace().collect::<Vec<_>>().join(" ")
            })
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        Vec::new()
    };
    if items.is_empty() {
        let single = objective.split_whitespace().collect::<Vec<_>>().join(" ");
        vec![if single.is_empty() {
            "goal".to_owned()
        } else {
            single
        }]
    } else {
        items
    }
}

fn slug_for(item: &str, index: usize, used: &mut BTreeSet<String>) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in item.to_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            prev_dash = false;
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 32 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_owned();
    let mut name = if slug.is_empty() {
        format!("check-{}", index + 1)
    } else {
        slug
    };
    if !used.insert(name.clone()) {
        name = format!("check-{}", index + 1);
        let mut suffix = 2;
        while !used.insert(name.clone()) {
            name = format!("check-{}-{suffix}", index + 1);
            suffix += 1;
        }
    }
    name
}

fn format_json_array(items: &[String]) -> String {
    let quoted: Vec<String> = items
        .iter()
        .map(|s| format!("\"{}\"", json_escape(s)))
        .collect();
    format!("[{}]", quoted.join(", "))
}

fn terms_iter(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| s.len() >= 3 && s.len() <= 128)
        .map(str::to_lowercase)
}

/// Candidate module slice identified with zero tokens for an open-ended goal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModuleCandidate {
    pub module: RepoModule,
    pub matched_files: Vec<String>,
    pub clause_summary: String,
    pub score_milli: u32,
}

/// Result of zero-token open-ended module & BM25 retrieval across `tree`.
#[derive(Clone, Debug, Default)]
pub struct OpenGoalRetrieval {
    pub modules: Vec<RepoModule>,
    pub selected: Vec<ModuleCandidate>,
    pub top_files: Vec<String>,
    pub has_cross_module_deps: bool,
}

/// Split an open-ended goal into candidate work clauses (bulleted lines, or
/// semicolon/conjunction clauses when written as one paragraph).
fn goal_clauses(objective: &str) -> Vec<String> {
    let lines = split_items(objective);
    if lines.len() >= 2 {
        return lines;
    }
    let single = lines.into_iter().next().unwrap_or_default();
    let by_semi: Vec<String> = single
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    if by_semi.len() >= 2 {
        return by_semi;
    }
    // Split numbered/comma-and lists like "A, B, and C" only when >= 2 clauses have >= 3 words.
    let by_and: Vec<String> = single
        .split(" and ")
        .map(str::trim)
        .filter(|s| s.split_whitespace().count() >= 2)
        .map(str::to_owned)
        .collect();
    if by_and.len() >= 2 {
        return by_and;
    }
    vec![single]
}

/// Discover modules and rank candidate files/modules for an open-ended `goal`
/// with zero LLM calls.
pub fn retrieve_module_candidates(
    tree: &Path,
    goal: &str,
    max_tasks: usize,
) -> io::Result<OpenGoalRetrieval> {
    let modules = discover_repo_modules(tree)?;
    if modules.is_empty() {
        return Ok(OpenGoalRetrieval::default());
    }
    let clauses = goal_clauses(goal);
    let mut queries: Vec<BTreeSet<String>> =
        clauses.iter().map(|c| terms_iter(c).collect()).collect();
    let full_query: BTreeSet<String> = terms_iter(goal).collect();
    if queries.is_empty() {
        queries.push(full_query.clone());
    }

    let mut vocabulary = full_query.clone();
    for q in &queries {
        vocabulary.extend(q.iter().cloned());
    }
    let listing = read_git(tree, &["ls-files", "-z", "--deduplicate"])?;
    let index = index_repo(tree, &listing, &vocabulary, &BTreeSet::new())?;

    // Map each tracked source file to its owning module (longest root_dir match).
    let owner_of = |file: &str| -> Option<usize> {
        modules
            .iter()
            .enumerate()
            .filter(|(_, m)| {
                if m.root_dir.is_empty() {
                    true
                } else {
                    file.strip_prefix(&m.root_dir)
                        .is_some_and(|rest| rest.starts_with('/'))
                }
            })
            .max_by_key(|(_, m)| m.root_dir.len())
            .map(|(idx, _)| idx)
    };

    let mut module_scores: BTreeMap<usize, f64> = BTreeMap::new();
    let mut module_files: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut module_clauses: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut top_files_set: BTreeSet<String> = BTreeSet::new();
    let mut top_files: Vec<String> = Vec::new();

    for (clause, query) in clauses.iter().zip(&queries) {
        let ranked = index.rank_scored(clause, query, 8);
        // Score modules directly by name/root match + BM25 file hits for this clause.
        let mut clause_mod_scores: BTreeMap<usize, f64> = BTreeMap::new();
        let explicit = qualified_paths(clause).next().is_some();
        for (idx, m) in modules.iter().enumerate().filter(|_| !explicit) {
            let mut bonus = 0.0;
            for tok in terms_iter(&m.id).chain(terms_iter(&m.root_dir)) {
                if module_term(&tok) && query.contains(&tok) {
                    bonus += 5.0;
                }
            }
            if bonus > 0.0 {
                *clause_mod_scores.entry(idx).or_default() += bonus;
            }
        }
        for (score, path) in &ranked {
            if top_files.len() < 12 && top_files_set.insert(path.clone()) {
                top_files.push(path.clone());
            }
            if let Some(midx) = owner_of(path) {
                *clause_mod_scores.entry(midx).or_default() += *score;
                let files = module_files.entry(midx).or_default();
                if !files.contains(path) {
                    files.push(path.clone());
                }
            }
        }
        if let Some((_, &best_score)) = clause_mod_scores
            .iter()
            .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(a.0)))
        {
            if best_score > 0.0 {
                let threshold = (best_score * 0.45).max(1.5);
                for (midx, score) in clause_mod_scores {
                    if score < threshold {
                        continue;
                    }
                    *module_scores.entry(midx).or_default() += score;
                    module_clauses.entry(midx).or_default().push(clause.clone());
                    // Ensure the module has at least one primary source file listed.
                    if module_files.get(&midx).is_none_or(Vec::is_empty) {
                        if let Some(first_src) = modules[midx]
                            .files
                            .iter()
                            .find(|f| is_source(f) && !auxiliary(f))
                        {
                            module_files
                                .entry(midx)
                                .or_default()
                                .push(first_src.clone());
                        }
                    }
                }
            }
        }
    }

    // Also include strongly scoring modules from the full-goal query if single-clause.
    if clauses.len() == 1 {
        for (score, path) in index.rank_scored(goal, &full_query, 12) {
            if top_files.len() < 12 && top_files_set.insert(path.clone()) {
                top_files.push(path.clone());
            }
            if let Some(midx) = owner_of(&path) {
                *module_scores.entry(midx).or_default() += score;
                let files = module_files.entry(midx).or_default();
                if !files.contains(&path) {
                    files.push(path);
                }
            }
        }
    }

    let mut ranked_mods: Vec<(usize, f64)> = module_scores.into_iter().collect();
    ranked_mods.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let top_score = ranked_mods.first().map_or(0.0, |(_, s)| *s);
    let selected: Vec<ModuleCandidate> = ranked_mods
        .into_iter()
        .filter(|(_, score)| *score >= (top_score * 0.35).max(1.5))
        .take(max_tasks.max(1))
        .filter_map(|(idx, score)| {
            let files: Vec<String> = module_files
                .remove(&idx)
                .map(|s| s.into_iter().take(4).collect())
                .unwrap_or_default();
            if files.is_empty() {
                return None;
            }
            let clause_summary = module_clauses
                .remove(&idx)
                .map(|c| c.join("; "))
                .unwrap_or_else(|| goal.trim().to_owned());
            Some(ModuleCandidate {
                module: modules[idx].clone(),
                matched_files: files,
                clause_summary,
                score_milli: (score * 1000.0).round() as u32,
            })
        })
        .collect();

    let selected_ids: BTreeSet<&str> = selected.iter().map(|c| c.module.id.as_str()).collect();
    let has_cross_module_deps = selected.iter().any(|c| {
        c.module
            .deps
            .iter()
            .any(|d| selected_ids.contains(d.as_str()))
    });

    Ok(OpenGoalRetrieval {
        modules,
        selected,
        top_files,
        has_cross_module_deps,
    })
}

/// Emit a reviewable starter goal policy JSON using local BM25 source path
/// suggestions. Strictly read-only: makes no model calls, runs no commands,
/// and writes no files.
pub fn draft_policy(spec: &str, repo: &Path) -> io::Result<String> {
    let objective = resolve_spec(spec)?;
    let repo = repo.canonicalize()?;
    let items = split_items(&objective);
    let queries: Vec<BTreeSet<String>> = items.iter().map(|s| terms(s).collect()).collect();
    let vocabulary: BTreeSet<String> = queries.iter().flat_map(|q| q.iter().cloned()).collect();
    let listing = read_git(&repo, &["ls-files", "-z", "--deduplicate"])?;
    let index = index_repo(&repo, &listing, &vocabulary, &BTreeSet::new())?;

    let mut all_paths: Vec<String> = Vec::new();
    let mut seen_paths: BTreeSet<String> = BTreeSet::new();
    let mut used_names: BTreeSet<String> = BTreeSet::new();
    let mut check_blocks: Vec<String> = Vec::new();

    for (i, (item, query)) in items.iter().zip(&queries).enumerate() {
        let scored = index.rank_scored(item, query, 2);
        let mut picked = Vec::new();
        if let Some((top_score, first)) = scored.first() {
            picked.push(first.clone());
            if let Some((second_score, second)) = scored.get(1) {
                if *second_score >= *top_score * 0.6 {
                    picked.push(second.clone());
                }
            }
        }
        for path in &picked {
            if seen_paths.insert(path.clone()) {
                all_paths.push(path.clone());
            }
        }
        let name = slug_for(item, i, &mut used_names);
        let mut fields = vec![
            format!("      \"name\": \"{}\"", json_escape(&name)),
            format!("      \"example\": \"{}\"", json_escape(item)),
            "      \"command\": \"TODO: replace with real check command\"".to_owned(),
            "      \"preserve\": false".to_owned(),
            "      \"feedback\": true".to_owned(),
        ];
        if !picked.is_empty() {
            fields.insert(
                1,
                format!("      \"paths\": {}", format_json_array(&picked)),
            );
        }
        check_blocks.push(format!("    {{\n{}\n    }}", fields.join(",\n")));
    }

    let paths_json = format_json_array(&all_paths);
    Ok(format!(
        "{{\n  \"repository\": \"{}\",\n  \"timeout_s\": 1200,\n  \"work_paths\": {paths_json},\n  \"repair_paths\": {paths_json},\n  \"checks\": [\n{}\n  ]\n}}\n",
        json_escape(&repo.display().to_string()),
        check_blocks.join(",\n")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse_json;
    use crate::process::git;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn routing_paths(goal: &str) -> Vec<String> {
        let query = terms(goal).collect();
        let mut index = Index::default();
        for (path, body) in [
            ("packages/admin/src/router.rs", "fn router() {}"),
            ("packages/billing/src/router.rs", "fn invoice_route() {}"),
            ("packages/admin/tests/router.rs", "fn invoice_route() {}"),
            ("docs/demo.rs", "billing router invoice_route"),
            ("generated/routes.rs", "fn invoice_route() {}"),
        ] {
            index.add(path, body, &query);
        }
        index.rank(goal, &query)
    }

    #[test]
    fn autonomy_routing_ambiguous_basename_abstains() {
        assert!(routing_paths("Fix router.rs").is_empty());
        assert!(routing_paths("Fix src/router.rs").is_empty());
        assert!(routing_paths("Fix missing/src/router.rs").is_empty());
    }

    #[test]
    fn autonomy_routing_qualified_mentions_override_noisy_content() {
        assert_eq!(
            routing_paths("Fix invoice_route in `./packages/admin/src/router.rs:42`"),
            ["packages/admin/src/router.rs"]
        );
        assert_eq!(
            routing_paths("Update billing/src/router.rs."),
            ["packages/billing/src/router.rs"]
        );
        assert_eq!(
            routing_paths("Update packages/admin/tests/router.rs"),
            ["packages/admin/tests/router.rs"]
        );
    }

    #[test]
    fn autonomy_routing_module_or_symbol_selects_implementation() {
        for goal in [
            "Fix billing router",
            "Fix router invoice_route",
            "Fix invoice_route",
        ] {
            assert_eq!(routing_paths(goal), ["packages/billing/src/router.rs"]);
        }
    }

    fn scratch_repo(label: &str) -> std::path::PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "swarm-draft-policy-{label}-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q", "-b", "main"]).unwrap();
        git(&dir, &["config", "user.name", "Test"]).unwrap();
        git(&dir, &["config", "user.email", "test@localhost"]).unwrap();
        dir
    }

    #[test]
    fn draft_policy_maps_multiline_backlog_and_leaves_repo_untouched() {
        let dir = scratch_repo("multi");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/csv.rs"), "pub fn emit_csv_header() {}\n").unwrap();
        fs::write(dir.join("src/billing.rs"), "pub fn compute_discount() {}\n").unwrap();
        git(&dir, &["add", "-A"]).unwrap();
        git(&dir, &["commit", "-q", "-m", "init"]).unwrap();
        let before = git(&dir, &["status", "--porcelain"]).unwrap();

        let spec = "Tasks:\n- Fix emit_csv_header quoting\n- Cap compute_discount at total\n";
        let rendered = draft_policy(spec, &dir).unwrap();
        let parsed = parse_json(&rendered).unwrap();
        assert_eq!(
            parsed.get("repository").and_then(J::as_str),
            Some(dir.canonicalize().unwrap().to_str().unwrap())
        );
        assert_eq!(parsed.get("timeout_s").and_then(J::as_u64), Some(1200));
        let work_paths: Vec<&str> = parsed
            .get("work_paths")
            .and_then(J::as_arr)
            .unwrap()
            .iter()
            .filter_map(J::as_str)
            .collect();
        assert!(work_paths.contains(&"src/csv.rs"), "{rendered}");
        assert!(work_paths.contains(&"src/billing.rs"), "{rendered}");
        assert_eq!(
            parsed.get("repair_paths"),
            parsed.get("work_paths"),
            "{rendered}"
        );
        let checks = parsed.get("checks").and_then(J::as_arr).unwrap();
        assert_eq!(checks.len(), 2, "{rendered}");
        assert_eq!(checks[0].get("feedback").and_then(J::as_bool), Some(true));
        assert_eq!(checks[0].get("preserve").and_then(J::as_bool), Some(false));
        assert_eq!(git(&dir, &["status", "--porcelain"]).unwrap(), before);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn draft_policy_handles_single_line_and_unmatched_repo() {
        let dir = scratch_repo("single");
        fs::write(dir.join("README.md"), "# empty\n").unwrap();
        git(&dir, &["add", "-A"]).unwrap();
        git(&dir, &["commit", "-q", "-m", "init"]).unwrap();

        let rendered = draft_policy("Support XML export", &dir).unwrap();
        let parsed = parse_json(&rendered).unwrap();
        assert_eq!(
            parsed.get("work_paths").and_then(J::as_arr).map(<[_]>::len),
            Some(0)
        );
        let checks = parsed.get("checks").and_then(J::as_arr).unwrap();
        assert_eq!(checks.len(), 1);
        assert!(checks[0].get("paths").is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
