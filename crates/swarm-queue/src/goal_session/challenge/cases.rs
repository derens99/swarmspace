//! Bounded, data-only property language. Each grid varies one axis while
//! holding the other coordinates fixed, producing pairs for local replay.
use super::*;

pub(super) const LIMIT: usize = 4096;
pub(super) type Cases = BTreeSet<Vec<u16>>;

pub(super) struct Law {
    name: String,
    pairs: Vec<(Vec<u16>, Vec<u16>)>,
}

/// Fill a bounded grid even if the property worker supplies nothing. Grow
/// each axis in turn so a long first dimension cannot starve the others.
pub(super) fn boundary_grid(max: &[u16], exhaustive: bool) -> io::Result<Cases> {
    let limit = if exhaustive { LIMIT } else { 2048 };
    let mut widths = vec![1; max.len()];
    let mut product = 1;
    loop {
        let mut grew = false;
        for (width, &bound) in widths.iter_mut().zip(max) {
            if *width > usize::from(bound) {
                continue;
            }
            let next = product / *width * (*width + 1);
            if next > limit {
                if exhaustive {
                    return Err(Error::other(
                        "challenge exhaustive domain exceeds 4096 cases",
                    ));
                }
                continue;
            }
            product = next;
            *width += 1;
            grew = true;
        }
        if !grew {
            break;
        }
    }
    let mut cases = Cases::from([Vec::new()]);
    for (width, &bound) in widths.into_iter().zip(max) {
        let end = usize::from(bound);
        let mut values = BTreeSet::new();
        // Include endpoints, adjacent values, then increasingly fine subdivisions.
        for v in [0, end, 1, end.saturating_sub(1)] {
            if values.len() < width {
                values.insert(v as u16);
            }
        }
        let mut divisor = 2;
        while values.len() < width {
            for i in (1..divisor).step_by(2) {
                values.insert((i * end / divisor) as u16);
                if values.len() == width {
                    break;
                }
            }
            divisor *= 2;
        }
        cases = cases
            .into_iter()
            .flat_map(|p| {
                values.iter().map(move |v| {
                    let mut next = p.clone();
                    next.push(*v);
                    next
                })
            })
            .collect();
    }
    Ok(cases)
}

/// Probe the proposed invariant in every context with a matching zero point.
/// The adapter can reject the premise by returning different expectations.
pub(super) fn local_laws(cases: &Cases, max: &[u16]) -> Vec<Law> {
    let mut laws = Vec::new();
    for (axis, &bound) in max.iter().enumerate() {
        if bound == 0 {
            continue;
        }
        let mut pairs = Vec::new();
        for point in cases.iter().filter(|p| p[axis] != 0) {
            let mut before = point.clone();
            before[axis] = 0;
            if cases.contains(&before) {
                pairs.push((before, point.clone()));
            }
        }
        laws.push(Law {
            name: format!("Normalized output invariant under coordinate {axis}"),
            pairs,
        });
    }
    laws
}

pub(super) fn vector(value: &J, max: &[u16]) -> io::Result<Vec<u16>> {
    let bad = || {
        Error::other(format!(
            "invalid challenge coordinates {}",
            value.to_json_string()
        ))
    };
    let a = value
        .as_arr()
        .filter(|a| a.len() == max.len())
        .ok_or_else(bad)?;
    a.iter()
        .zip(max)
        .map(|(v, &m)| {
            v.as_f64()
                .filter(|n| n.fract() == 0. && *n >= 0. && *n <= m as f64)
                .map(|n| n as u16)
                .ok_or_else(bad)
        })
        .collect()
}

pub(super) fn json(case: &[u16]) -> J {
    J::Arr(case.iter().map(|v| num(*v as usize)).collect())
}

pub(super) fn expand(plan: &J, max: &[u16], cases: &mut Cases) -> io::Result<Vec<Law>> {
    let bad = || {
        Error::other(
            "expected 1-8 challenge grids [property, axes, invariant_axis] within policy bounds",
        )
    };
    let mut laws = Vec::new();
    for grid in plan
        .as_arr()
        .filter(|a| (1..=8).contains(&a.len()))
        .ok_or_else(bad)?
    {
        let [name, axes, axis] = grid.as_arr().ok_or_else(bad)? else {
            return Err(bad());
        };
        let name = name
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.len() <= 200 && !s.contains(char::is_control))
            .ok_or_else(bad)?;
        let axis = vector(&J::Arr(vec![axis.clone()]), &[max.len() as u16 - 1])?[0] as usize;
        let axes = axes
            .as_arr()
            .filter(|a| a.len() == max.len())
            .ok_or_else(bad)?;
        let mut points = vec![Vec::new()];
        let mut anchor = 0;
        for (i, values) in axes.iter().enumerate() {
            let values = values
                .as_arr()
                .filter(|a| !a.is_empty() && a.len() <= 64)
                .ok_or_else(bad)?;
            let values = vector(&J::Arr(values.to_vec()), &vec![max[i]; values.len()])?;
            if values.iter().collect::<BTreeSet<_>>().len() != values.len() {
                return Err(bad());
            }
            if i == axis {
                anchor = values[0];
                if values.iter().all(|&v| v == anchor) {
                    return Err(bad());
                }
            }
            if points.len() * values.len() > LIMIT {
                return Err(Error::other("challenge grids exceed 4096 inputs"));
            }
            let mut next = Vec::new();
            for p in points {
                for &v in &values {
                    let mut point = p.clone();
                    point.push(v);
                    next.push(point);
                }
            }
            points = next;
        }
        let mut pairs = Vec::new();
        for point in points {
            // Multiple laws can share a grid. Charge each distinct input
            // once, while retaining independent pairs for each law.
            cases.insert(point.clone());
            if cases.len() > LIMIT {
                return Err(Error::other("challenge grids exceed 4096 distinct inputs"));
            }
            if point[axis] != anchor {
                let mut before = point.clone();
                before[axis] = anchor;
                pairs.push((before, point));
            }
        }
        laws.push(Law {
            name: name.to_owned(),
            pairs,
        });
    }
    Ok(laws)
}

pub(super) type Rows = BTreeMap<Vec<u16>, (Option<String>, String)>;

pub(super) fn parse(raw: &str, cases: &Cases) -> io::Result<Rows> {
    let mut lines = raw.lines();
    let mut rows = Rows::new();
    for case in cases {
        let bad = || {
            Error::other(format!(
                "missing or invalid challenge probe result for {case:?}"
            ))
        };
        let line = lines.next().filter(|s| s.len() <= 4096).ok_or_else(bad)?;
        // The first array to close must be the flat integer case. Reject
        // fractions and exponents before JSON rounds them to f64.
        let (case_prefix, _) = line.split_once(']').ok_or_else(bad)?;
        if case_prefix.contains(['.', 'e', 'E']) {
            return Err(bad());
        }
        let row = parse_json(line).map_err(|_| bad())?;
        let [id, expected, actual] = row.as_arr().ok_or_else(bad)? else {
            return Err(bad());
        };
        if *id != json(case) {
            return Err(bad());
        }
        let expected = match expected {
            J::Null => None,
            _ => Some(expected.as_str().ok_or_else(bad)?.to_owned()),
        };
        rows.insert(
            case.clone(),
            (expected, actual.as_str().ok_or_else(bad)?.to_owned()),
        );
    }
    if lines.next().is_some() {
        return Err(Error::other("extra challenge probe rows"));
    }
    Ok(rows)
}

impl Law {
    pub(super) fn report(&self, rows: &Rows) -> J {
        let mut validated = 0;
        let mut broken = 0;
        let mut witness = J::Null;
        for (a, b) in &self.pairs {
            let (ea, oa) = &rows[a];
            let (eb, ob) = &rows[b];
            if ea.is_some() && ea == eb {
                validated += 1;
                if oa != ob {
                    broken += 1;
                    if witness == J::Null {
                        witness = J::Arr(vec![json(a), json(b)])
                    }
                }
            }
        }
        obj([
            ("property", string(&self.name)),
            ("supported_pairs", num(validated)),
            ("unsupported_pairs", num(self.pairs.len() - validated)),
            ("violations", num(broken)),
            ("example", witness),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finite_domains_are_bounded_and_include_edges() {
        assert!(boundary_grid(&[64, 64], true).is_err());
        assert_eq!(boundary_grid(&[63, 63, 0], true).unwrap().len(), 4096);
        let grid = boundary_grid(&[u16::MAX; 8], false).unwrap();
        assert!(grid.len() <= 2048);
        assert!(grid.contains(&vec![u16::MAX; 8]));
        assert!(grid.contains(&vec![0; 8]));
        assert_eq!(local_laws(&grid, &[u16::MAX; 8]).len(), 8);
    }

    #[test]
    fn validates_transformations_against_independent_expectations() {
        let mut cases = Cases::new();
        let plan = parse_json(r#"[["ignore margin",[[0,1,2],[3,4]],0]]"#).unwrap();
        let laws = expand(&plan, &[2, 4], &mut cases).unwrap();
        assert_eq!(cases.len(), 6);
        let rows = parse(
            concat!(
                "[[0,3],\"x\",\"x\"]\n[[0,4],\"y\",\"y\"]\n",
                "[[1,3],\"x\",\"z\"]\n[[1,4],\"y\",\"y\"]\n",
                "[[2,3],null,\"x\"]\n[[2,4],\"z\",\"y\"]\n"
            ),
            &cases,
        )
        .unwrap();
        let report = laws[0].report(&rows);
        assert_eq!(report.get("supported_pairs"), Some(&num(2)));
        assert_eq!(report.get("unsupported_pairs"), Some(&num(2)));
        assert_eq!(report.get("violations"), Some(&num(1)));
    }

    #[test]
    fn overlapping_laws_share_the_input_budget() {
        let axis = json(&(0..64).collect::<Vec<_>>());
        let grid = J::Arr(vec![axis.clone(), axis]);
        let mut laws = vec![
            J::Arr(vec![string("left"), grid.clone(), num(0)]),
            J::Arr(vec![string("right"), grid, num(1)]),
        ];
        let mut cases = Cases::new();
        let accepted = expand(&J::Arr(laws.clone()), &[64, 64], &mut cases).unwrap();
        assert_eq!(accepted.len(), 2);
        assert_eq!(cases.len(), LIMIT);
        laws.push(parse_json(r#"["more",[[0,64],[0]],0]"#).unwrap());
        assert!(expand(&J::Arr(laws), &[64, 64], &mut Cases::new()).is_err());
    }

    #[test]
    fn rejects_malformed_grids_and_caps_the_cartesian_product() {
        for raw in [
            "[]",
            r#"[["a",[[1,2]],0]]"#,
            r#"[["a",[[0,1],[0]],2]]"#,
            r#"[["a",[[0,1],[0.5]],0]]"#,
            r#"[["a",[[0,1],[2]],0]]"#,
            r#"[["a",[[0,0],[0]],0]]"#,
            r#"[["a",[[0,1],["cmd"]],0]]"#,
        ] {
            assert!(
                expand(&parse_json(raw).unwrap(), &[1, 1], &mut Cases::new()).is_err(),
                "{raw}"
            );
        }
        let range = json(&(0..17).collect::<Vec<_>>());
        let plan = J::Arr(vec![J::Arr(vec![
            string("oversize"),
            J::Arr(vec![range; 3]),
            num(1),
        ])]);
        assert!(expand(&plan, &[16; 3], &mut Cases::new()).is_err());
    }

    #[test]
    fn probe_coordinates_must_be_integer_tokens() {
        let cases = boundary_grid(&[1], true).unwrap();
        let report = |id: &str| format!("[[0],\"a\",\"a\"]\n[ [ {id} ],\"1.2e3\",\"1.2e3\"]");
        assert!(parse(&report("1"), &cases).is_ok());
        for id in ["1.00000000000000001", "100000000000000001e-17"] {
            assert!(parse(&report(id), &cases).is_err(), "{id}");
        }
        assert!(parse("[[1E-999],null,\"a\"]\n[[1],null,\"b\"]", &cases).is_err());
    }

    #[test]
    fn rejects_dropped_reordered_and_extra_probe_results() {
        let cases = Cases::from([vec![0], vec![1]]);
        let a = r#"[[0],"yes","yes"]"#;
        let b = r#"[[1],null,"yes"]"#;
        for raw in [
            a.into(),
            format!("{b}\n{a}"),
            format!("{a}\n{a}"),
            format!("{a}\n{b}\n{a}"),
        ] {
            assert!(parse(&raw, &cases).is_err());
        }
    }
}
