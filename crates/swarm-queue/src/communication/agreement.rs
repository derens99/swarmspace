//! Durable agreements over bounded shared interface schemas.
use super::{
    AttemptId, CommunicationEvent, CommunicationJournal, EventPayload, RequestKey, StableTaskId,
};
use crate::json::{parse_json, JsonVal};
use std::{
    borrow::{Borrow, BorrowMut},
    collections::{BTreeMap, BTreeSet},
    io,
};

pub const MAX_AGREEMENT_FIELDS: usize = 64;
type Schema = BTreeMap<String, String>;
type ConsumerSet = BTreeSet<StableTaskId>;
type DecodedProposal = (StableTaskId, ConsumerSet, u64, Schema);
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub version: u64,
    pub base_version: u64,
    pub schema: BTreeMap<String, String>,
    pub acknowledgements: BTreeSet<StableTaskId>,
    pub rejections: BTreeMap<StableTaskId, String>,
    pub agreed: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agreement {
    pub name: String,
    pub owner: StableTaskId,
    pub consumers: BTreeSet<StableTaskId>,
    pub agreed_version: u64,
    pub revisions: Vec<Revision>,
}

// An agreement event is its own notification. Its audience is derived from
// the original proposal so a committed update and its delivery cannot diverge.
pub(super) fn addressed_to(
    events: &[CommunicationEvent],
    event: &CommunicationEvent,
    task: &StableTaskId,
) -> bool {
    let EventPayload::Agreement {
        name, action, data, ..
    } = &event.payload
    else {
        return false;
    };
    let proposal = if matches!(action.as_str(), "propose" | "supersede") {
        Some(data)
    } else {
        events.iter().find_map(|e| match &e.payload {
            EventPayload::Agreement {
                name: other,
                action,
                data,
                ..
            } if name == other && action == "propose" => Some(data),
            _ => None,
        })
    };
    proposal
        .and_then(|data| decode_proposal(data).ok())
        .is_some_and(|(owner, consumers, _, _)| {
            owner == *task || (action != "accept" && consumers.contains(task))
        })
}

pub(crate) fn notification(payload: &EventPayload) -> Option<String> {
    let EventPayload::Agreement {
        name,
        revision,
        action,
        data,
        ..
    } = payload
    else {
        return None;
    };
    let detail = match action.as_str() {
        "propose" | "supersede" => {
            let (_, _, base, fields) = decode_proposal(data).ok()?;
            let fields = fields
                .into_iter()
                .map(|(field, ty)| format!("{field}: {ty}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("requires review (base {base}). Fields: {fields}")
        }
        "accept" => "accepted by this consumer".into(),
        "reject" => format!("rejected: {}", data.split_once('\n')?.1),
        _ => return None,
    };
    Some(format!(
        "Interface agreement {name} revision {revision} {detail}"
    ))
}
pub struct AgreementRegistry<J = CommunicationJournal> {
    journal: J,
    lineage: String,
    tasks: BTreeSet<StableTaskId>,
    bindings: BTreeMap<AttemptId, StableTaskId>,
    agreements: BTreeMap<String, Agreement>,
}
impl<J: Borrow<CommunicationJournal>> AgreementRegistry<J> {
    pub fn new(
        journal: J,
        lineage: impl Into<String>,
        tasks: impl IntoIterator<Item = StableTaskId>,
    ) -> io::Result<Self> {
        let mut x = Self {
            journal,
            lineage: lineage.into(),
            tasks: tasks.into_iter().collect(),
            bindings: BTreeMap::new(),
            agreements: BTreeMap::new(),
        };
        x.replay()?;
        Ok(x)
    }
    pub fn journal(&self) -> &CommunicationJournal {
        self.journal.borrow()
    }
    pub fn bind(&mut self, task: StableTaskId, attempt: AttemptId) -> io::Result<()> {
        self.require_task(&task)?;
        if self.bindings.contains_key(&attempt) {
            return Err(err("attempt is already bound"));
        }
        self.bindings.insert(attempt, task);
        Ok(())
    }
    pub fn inspect(&self, name: &str) -> Option<&Agreement> {
        self.agreements.get(name)
    }
    pub(crate) fn agreements(&self) -> impl Iterator<Item = &Agreement> {
        self.agreements.values()
    }
}

impl<J: BorrowMut<CommunicationJournal>> AgreementRegistry<J> {
    #[allow(clippy::too_many_arguments)]
    pub fn propose(
        &mut self,
        attempt: &AttemptId,
        owner: StableTaskId,
        name: &str,
        consumers: BTreeSet<StableTaskId>,
        base_version: u64,
        schema: BTreeMap<String, String>,
        key: &str,
    ) -> io::Result<u64> {
        self.authorize(attempt, &owner)?;
        validate_name(name)?;
        validate_schema(&schema)?;
        if consumers.is_empty() || consumers.len() > 16 || consumers.contains(&owner) {
            return Err(err(
                "consumers must contain 1 to 16 tasks and exclude owner",
            ));
        }
        for c in &consumers {
            self.require_task(c)?;
        }
        let old = self.agreements.get(name);
        if let Some(a) = old {
            if a.owner != owner {
                return Err(err("only the agreement owner can revise it"));
            }
            if a.consumers != consumers {
                return Err(err("revision must keep the original consumers"));
            }
            if a.agreed_version != base_version {
                return Err(err("base version is stale"));
            }
            if a.revisions
                .last()
                .is_some_and(|r| !r.agreed && r.rejections.is_empty())
            {
                return Err(err("a competing revision is already pending"));
            }
        } else if base_version != 0 {
            return Err(err("new agreement base version must be 0"));
        }
        let version = old.map_or(1, |a| {
            a.revisions.iter().map(|r| r.version).max().unwrap_or(0) + 1
        });
        let data = encode_proposal(&owner, &consumers, base_version, &schema);
        self.journal.borrow_mut().append(
            self.lineage.clone(),
            owner.clone(),
            attempt.clone(),
            None,
            RequestKey(key.into()),
            EventPayload::Agreement {
                name: name.into(),
                revision: version,
                accepted: false,
                action: "propose".into(),
                data,
            },
        )?;
        self.replay()?;
        Ok(version)
    }
    #[allow(clippy::too_many_arguments)]
    pub fn supersede(
        &mut self,
        attempt: &AttemptId,
        owner: StableTaskId,
        name: &str,
        consumers: BTreeSet<StableTaskId>,
        base_version: u64,
        schema: BTreeMap<String, String>,
        key: &str,
    ) -> io::Result<u64> {
        self.authorize(attempt, &owner)?;
        validate_name(name)?;
        validate_schema(&schema)?;
        let current = self
            .agreements
            .get(name)
            .ok_or_else(|| err("unknown agreement"))?;
        if current.owner != owner {
            return Err(err("only the agreement owner can revise it"));
        }
        if current.consumers != consumers {
            return Err(err("revision must keep the original consumers"));
        }
        if current.agreed_version != base_version {
            return Err(err("base version is stale"));
        }
        if !current
            .revisions
            .last()
            .is_some_and(|r| !r.agreed && r.rejections.is_empty())
        {
            return Err(err("no pending revision to supersede"));
        }
        if consumers.is_empty() || consumers.len() > 16 || consumers.contains(&owner) {
            return Err(err(
                "consumers must contain 1 to 16 tasks and exclude owner",
            ));
        }
        for c in &consumers {
            self.require_task(c)?;
        }
        let version = current
            .revisions
            .iter()
            .map(|r| r.version)
            .max()
            .unwrap_or(0)
            + 1;
        let data = encode_proposal(&owner, &consumers, base_version, &schema);
        self.journal.borrow_mut().append(
            self.lineage.clone(),
            owner.clone(),
            attempt.clone(),
            None,
            RequestKey(key.into()),
            EventPayload::Agreement {
                name: name.into(),
                revision: version,
                accepted: false,
                action: "supersede".into(),
                data,
            },
        )?;
        self.replay()?;
        Ok(version)
    }
    pub fn accept(
        &mut self,
        a: &AttemptId,
        t: StableTaskId,
        n: &str,
        v: u64,
        k: &str,
    ) -> io::Result<()> {
        self.decide(a, t, n, v, true, "", k)
    }
    pub fn reject(
        &mut self,
        a: &AttemptId,
        t: StableTaskId,
        n: &str,
        v: u64,
        reason: &str,
        k: &str,
    ) -> io::Result<()> {
        if reason.trim().is_empty() || reason.chars().count() > 2000 {
            return Err(err("rejection reason must contain 1 to 2000 characters"));
        }
        self.decide(a, t, n, v, false, reason, k)
    }
    #[allow(clippy::too_many_arguments)]
    fn decide(
        &mut self,
        attempt: &AttemptId,
        task: StableTaskId,
        name: &str,
        version: u64,
        accepted: bool,
        reason: &str,
        key: &str,
    ) -> io::Result<()> {
        self.authorize(attempt, &task)?;
        let a = self
            .agreements
            .get(name)
            .ok_or_else(|| err("unknown agreement"))?;
        let r = a.revisions.last().ok_or_else(|| err("unknown revision"))?;
        if r.version != version {
            return Err(err(&format!(
                "revision {version} is stale or unknown; current revision is {}",
                r.version
            )));
        }
        if !a.consumers.contains(&task) {
            return Err(err("task is not an affected consumer"));
        }
        if r.agreed || !r.rejections.is_empty() {
            return Err(err("revision is no longer pending"));
        }
        if r.acknowledgements.contains(&task) {
            return Err(err("consumer already accepted this revision"));
        }
        let data = format!("{}\n{}", task.0, reason);
        self.journal.borrow_mut().append(
            self.lineage.clone(),
            task.clone(),
            attempt.clone(),
            None,
            RequestKey(key.into()),
            EventPayload::Agreement {
                name: name.into(),
                revision: version,
                accepted,
                action: if accepted { "accept" } else { "reject" }.into(),
                data,
            },
        )?;
        self.replay()
    }
}

impl<J: Borrow<CommunicationJournal>> AgreementRegistry<J> {
    fn require_task(&self, t: &StableTaskId) -> io::Result<()> {
        if self.tasks.contains(t) {
            Ok(())
        } else {
            Err(err("unknown task"))
        }
    }
    fn authorize(&self, a: &AttemptId, t: &StableTaskId) -> io::Result<()> {
        self.require_task(t)?;
        if self.bindings.get(a) == Some(t) {
            Ok(())
        } else {
            Err(err("attempt is not authorized for task"))
        }
    }
    fn replay(&mut self) -> io::Result<()> {
        self.agreements.clear();
        for e in self.journal.borrow().events() {
            if let EventPayload::Agreement {
                name,
                revision,
                accepted,
                action,
                data,
            } = &e.payload
            {
                let invalid_record = |message| {
                    err(&format!(
                        "{}: {message}",
                        self.journal.borrow().event_path(e.id).display()
                    ))
                };
                if e.recipient.is_some() || e.run_lineage != self.lineage {
                    return Err(invalid_record("invalid agreement lineage or recipient"));
                }
                match action.as_str() {
                    "propose" | "supersede" => {
                        let (o, c, b, s) = decode_proposal(data)?;
                        if o != e.task || *accepted {
                            return Err(invalid_record("invalid agreement proposal identity"));
                        }
                        let a = self.agreements.entry(name.clone()).or_insert(Agreement {
                            name: name.clone(),
                            owner: o.clone(),
                            consumers: c.clone(),
                            agreed_version: 0,
                            revisions: Vec::new(),
                        });
                        if a.owner != o
                            || a.consumers != c
                            || *revision != a.revisions.last().map_or(1, |r| r.version + 1)
                        {
                            return Err(err("agreement journal has conflicting revision history"));
                        }
                        a.revisions.push(Revision {
                            version: *revision,
                            base_version: b,
                            schema: s,
                            acknowledgements: BTreeSet::new(),
                            rejections: BTreeMap::new(),
                            agreed: false,
                        });
                    }
                    "accept" | "reject" => {
                        let a = self
                            .agreements
                            .get_mut(name)
                            .ok_or_else(|| err("decision precedes proposal"))?;
                        let r = a
                            .revisions
                            .iter_mut()
                            .find(|r| r.version == *revision)
                            .ok_or_else(|| err("decision references unknown revision"))?;
                        let mut p = data.splitn(2, '\n');
                        let t = StableTaskId(p.next().unwrap_or("").into());
                        if t != e.task
                            || !a.consumers.contains(&t)
                            || *accepted != (action == "accept")
                        {
                            return Err(invalid_record(
                                "invalid agreement decision identity or action",
                            ));
                        }
                        if *accepted {
                            r.acknowledgements.insert(t);
                        } else {
                            r.rejections.insert(t, p.next().unwrap_or("").into());
                        }
                        if r.acknowledgements == a.consumers {
                            r.agreed = true;
                            a.agreed_version = *revision;
                        }
                    }
                    _ => return Err(err("unknown agreement journal action")),
                }
            }
        }
        Ok(())
    }
}
fn validate_name(n: &str) -> io::Result<()> {
    if n.trim().is_empty() || n.len() > 128 || n.chars().any(char::is_control) {
        Err(err("agreement name must be 1 to 128 printable characters"))
    } else {
        Ok(())
    }
}
fn validate_schema(s: &BTreeMap<String, String>) -> io::Result<()> {
    if s.is_empty() || s.len() > MAX_AGREEMENT_FIELDS {
        return Err(err("schema must contain 1 to 64 fields"));
    }
    for (k, v) in s {
        if k.is_empty() || k.len() > 128 || k.chars().any(char::is_control) {
            return Err(err("invalid schema field name"));
        }
        if !["string", "boolean", "integer", "number", "object", "array"].contains(&v.as_str()) {
            return Err(err("unsupported schema field type"));
        }
    }
    Ok(())
}
fn encode_proposal(
    o: &StableTaskId,
    c: &BTreeSet<StableTaskId>,
    b: u64,
    s: &BTreeMap<String, String>,
) -> String {
    let mut m = BTreeMap::new();
    m.insert("owner".into(), JsonVal::Str(o.0.clone()));
    m.insert("base".into(), JsonVal::Num(b as f64));
    m.insert(
        "consumers".into(),
        JsonVal::Arr(c.iter().map(|x| JsonVal::Str(x.0.clone())).collect()),
    );
    m.insert(
        "schema".into(),
        JsonVal::Obj(
            s.iter()
                .map(|(k, v)| (k.clone(), JsonVal::Str(v.clone())))
                .collect(),
        ),
    );
    JsonVal::Obj(m).to_json_string()
}
fn decode_proposal(d: &str) -> io::Result<DecodedProposal> {
    let v = parse_json(d).map_err(|_| err("malformed agreement proposal"))?;
    let o = StableTaskId(
        v.get("owner")
            .and_then(JsonVal::as_str)
            .ok_or_else(|| err("malformed proposal owner"))?
            .into(),
    );
    let b = v
        .get("base")
        .and_then(JsonVal::as_u64)
        .ok_or_else(|| err("malformed base version"))?;
    let c = v
        .get("consumers")
        .and_then(JsonVal::as_arr)
        .ok_or_else(|| err("malformed consumers"))?
        .iter()
        .map(|x| {
            x.as_str()
                .map(|s| StableTaskId(s.into()))
                .ok_or_else(|| err("malformed consumer"))
        })
        .collect::<io::Result<BTreeSet<_>>>()?;
    let s = v
        .get("schema")
        .and_then(JsonVal::as_obj)
        .ok_or_else(|| err("malformed schema"))?
        .iter()
        .map(|(k, v)| {
            v.as_str()
                .map(|v| (k.clone(), v.into()))
                .ok_or_else(|| err("malformed schema type"))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    validate_schema(&s)?;
    Ok((o, c, b, s))
}
fn err(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s)
}
