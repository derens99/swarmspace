//! Durable, ordered communication events owned by the coordinator.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::json::{parse_json, JsonVal};

pub const SCHEMA_VERSION: u64 = 1;
pub const MAX_RECORD_BYTES: usize = 64 * 1024;
pub const MAX_RUN_BYTES: usize = 8 * 1024 * 1024;
// Even the shortest valid encoded record takes more than 128 bytes.
const MAX_RECORDS: usize = MAX_RUN_BYTES / 128;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StableTaskId(pub String);
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AttemptId(pub String);
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RequestKey(pub String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventPayload {
    Question {
        body: String,
        thread: Option<String>,
    },
    Reply {
        body: String,
        thread: String,
    },
    Acknowledgement {
        event_id: u64,
    },
    Decision {
        accepted: bool,
        reason: String,
    },
    PlanDecision {
        action: String,
        revision: u64,
        reason: String,
        required: bool,
    },
    Agreement {
        name: String,
        revision: u64,
        accepted: bool,
        action: String,
        data: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommunicationEvent {
    pub version: u64,
    pub id: u64,
    pub timestamp_ms: u128,
    pub run_lineage: String,
    pub task: StableTaskId,
    pub attempt: AttemptId,
    pub recipient: Option<StableTaskId>,
    pub request_key: RequestKey,
    pub payload: EventPayload,
}

#[derive(Debug)]
pub struct CommunicationJournal {
    dir: PathBuf,
    events: Vec<CommunicationEvent>,
    keys: BTreeMap<RequestKey, (String, usize)>,
}

impl CommunicationJournal {
    pub fn open(run_dir: impl AsRef<Path>) -> io::Result<Self> {
        let root = run_dir.as_ref().join("communication");
        let dir = root.join("journal");
        if let Ok(meta) = fs::symlink_metadata(&root) {
            if !meta.is_dir() {
                return Err(invalid(
                    &root,
                    "communication directory is not a real directory",
                ));
            }
        }
        fs::create_dir_all(&dir).map_err(|e| at(&dir, e))?;
        Self::read(dir)
    }

    pub(crate) fn read(dir: PathBuf) -> io::Result<Self> {
        let meta = fs::symlink_metadata(&dir).map_err(|e| at(&dir, e))?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(invalid(&dir, "journal directory is not a real directory"));
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(&dir).map_err(|e| at(&dir, e))? {
            let entry = entry.map_err(|e| at(&dir, e))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(".tmp-") {
                continue;
            }
            if name.ends_with(".json") {
                let id = name
                    .strip_suffix(".json")
                    .and_then(|s| s.parse::<u64>().ok())
                    .ok_or_else(|| invalid(&entry.path(), "invalid journal filename"))?;
                files.push((id, entry.path()));
                if files.len() > MAX_RECORDS {
                    return Err(invalid(&dir, "journal exceeds the run record limit"));
                }
            }
        }
        files.sort_by_key(|x| x.0);
        let mut events = Vec::new();
        let mut keys = BTreeMap::new();
        let mut total = 0usize;
        for (i, (id, path)) in files.iter().enumerate() {
            if *id != i as u64 + 1 {
                return Err(invalid(path, "journal sequence has a gap or duplicate ID"));
            }
            let meta = fs::symlink_metadata(path).map_err(|e| at(path, e))?;
            if !meta.is_file() || meta.file_type().is_symlink() {
                return Err(invalid(path, "record is not a regular file"));
            }
            if meta.len() as usize > MAX_RECORD_BYTES {
                return Err(invalid(path, "record exceeds 65536 byte limit"));
            }
            let bytes = swarm_workspace::nofollow::read_no_follow(path, MAX_RECORD_BYTES as u64)
                .map_err(|e| at(path, e))?;
            total += bytes.len();
            if total > MAX_RUN_BYTES {
                return Err(invalid(path, "journal exceeds 8388608 byte run limit"));
            }
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| invalid(path, "record is not valid UTF-8"))?;
            let value =
                parse_json(text).map_err(|e| invalid(path, &format!("malformed JSON: {e}")))?;
            let event = decode(&value).map_err(|e| invalid(path, &e))?;
            if event.id != *id || event.version != SCHEMA_VERSION {
                return Err(invalid(path, "record ID or schema version is invalid"));
            }
            if keys
                .insert(
                    event.request_key.clone(),
                    (fingerprint(&event), events.len()),
                )
                .is_some()
            {
                return Err(invalid(path, "duplicate request key"));
            }
            events.push(event);
        }
        Ok(Self { dir, events, keys })
    }

    pub fn events(&self) -> &[CommunicationEvent] {
        &self.events
    }
    pub(crate) fn by_key(&self, key: &RequestKey) -> Option<&CommunicationEvent> {
        self.keys.get(key).map(|(_, index)| &self.events[*index])
    }
    pub(crate) fn event_path(&self, id: u64) -> PathBuf {
        self.dir.join(format!("{id:020}.json"))
    }

    pub(crate) fn copy_to(mut self, run_dir: &Path) -> io::Result<Self> {
        let root = run_dir.join("communication");
        fs::create_dir(&root).map_err(|e| at(&root, e))?;
        let staging = root.join(".journal-copy");
        fs::create_dir(&staging).map_err(|e| at(&staging, e))?;
        for event in &self.events {
            let path = staging.join(format!("{:020}.json", event.id));
            swarm_workspace::write_atomic(&path, encode(event).to_json_string().as_bytes())
                .map_err(|e| at(&path, e))?;
        }
        let dir = root.join("journal");
        fs::rename(&staging, &dir).map_err(|e| at(&dir, e))?;
        self.dir = dir;
        Ok(self)
    }
    pub fn next_id(&self) -> u64 {
        self.events.len() as u64 + 1
    }
    pub fn recorded_decisions(&self) -> Vec<&CommunicationEvent> {
        self.events
            .iter()
            .filter(|e| matches!(e.payload, EventPayload::Decision { .. }))
            .collect()
    }

    pub fn append(
        &mut self,
        run_lineage: impl Into<String>,
        task: StableTaskId,
        attempt: AttemptId,
        recipient: Option<StableTaskId>,
        key: RequestKey,
        payload: EventPayload,
    ) -> io::Result<CommunicationEvent> {
        let candidate = CommunicationEvent {
            version: SCHEMA_VERSION,
            id: self.next_id(),
            timestamp_ms: now_ms(),
            run_lineage: run_lineage.into(),
            task,
            attempt,
            recipient,
            request_key: key.clone(),
            payload,
        };
        let digest = fingerprint(&candidate);
        if let Some((old, index)) = self.keys.get(&key) {
            if *old == digest {
                return Ok(self.events[*index].clone());
            }
            return Err(invalid(
                &self.dir,
                "request key was retried with changed content",
            ));
        }
        let data = encode(&candidate).to_json_string();
        if data.len() > MAX_RECORD_BYTES {
            return Err(invalid(&self.dir, "record exceeds 65536 byte limit"));
        }
        let current: usize = self
            .events
            .iter()
            .map(|e| encode(e).to_json_string().len())
            .sum();
        if current + data.len() > MAX_RUN_BYTES {
            return Err(invalid(&self.dir, "journal exceeds 8388608 byte run limit"));
        }
        let path = self.dir.join(format!("{:020}.json", candidate.id));
        let tmp = self
            .dir
            .join(format!(".tmp-{}-{}", std::process::id(), candidate.id));
        {
            use std::io::Write;
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
                .map_err(|e| at(&tmp, e))?;
            f.write_all(data.as_bytes()).map_err(|e| at(&tmp, e))?;
            f.sync_all().map_err(|e| at(&tmp, e))?;
        }
        fs::rename(&tmp, &path).map_err(|e| at(&path, e))?;
        self.keys.insert(key, (digest, self.events.len()));
        self.events.push(candidate.clone());
        Ok(candidate)
    }
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
fn at(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}
fn invalid(path: &Path, msg: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {msg}", path.display()),
    )
}
fn s(v: &str) -> JsonVal {
    JsonVal::Str(v.to_owned())
}
fn n(v: u64) -> JsonVal {
    JsonVal::Num(v as f64)
}
fn encode(e: &CommunicationEvent) -> JsonVal {
    let mut m = BTreeMap::new();
    m.insert("version".into(), n(e.version));
    m.insert("id".into(), n(e.id));
    m.insert("timestamp_ms".into(), s(&e.timestamp_ms.to_string()));
    m.insert("run_lineage".into(), s(&e.run_lineage));
    m.insert("task".into(), s(&e.task.0));
    m.insert("attempt".into(), s(&e.attempt.0));
    m.insert(
        "recipient".into(),
        e.recipient
            .as_ref()
            .map(|x| s(&x.0))
            .unwrap_or(JsonVal::Null),
    );
    m.insert("request_key".into(), s(&e.request_key.0));
    let (kind, fields) = match &e.payload {
        EventPayload::Question { body, thread } => (
            "question",
            vec![
                ("body", s(body)),
                (
                    "thread",
                    thread.as_ref().map(|x| s(x)).unwrap_or(JsonVal::Null),
                ),
            ],
        ),
        EventPayload::Reply { body, thread } => {
            ("reply", vec![("body", s(body)), ("thread", s(thread))])
        }
        EventPayload::Acknowledgement { event_id } => {
            ("acknowledgement", vec![("event_id", n(*event_id))])
        }
        EventPayload::Decision { accepted, reason } => (
            "decision",
            vec![
                ("accepted", JsonVal::Bool(*accepted)),
                ("reason", s(reason)),
            ],
        ),
        EventPayload::PlanDecision {
            action,
            revision,
            reason,
            required,
        } => (
            "plan_decision",
            vec![
                ("action", s(action)),
                ("revision", n(*revision)),
                ("reason", s(reason)),
                ("required", JsonVal::Bool(*required)),
            ],
        ),
        EventPayload::Agreement {
            name,
            revision,
            accepted,
            action,
            data,
        } => (
            "agreement",
            vec![
                ("name", s(name)),
                ("revision", n(*revision)),
                ("accepted", JsonVal::Bool(*accepted)),
                ("action", s(action)),
                ("data", s(data)),
            ],
        ),
    };
    let mut p = BTreeMap::new();
    p.insert("kind".into(), s(kind));
    for (k, v) in fields {
        p.insert(k.into(), v);
    }
    m.insert("payload".into(), JsonVal::Obj(p));
    JsonVal::Obj(m)
}
fn fingerprint(e: &CommunicationEvent) -> String {
    let mut e = e.clone();
    e.id = 0;
    e.timestamp_ms = 0;
    encode(&e).to_json_string()
}
fn field<'a>(v: &'a JsonVal, k: &str) -> Result<&'a JsonVal, String> {
    v.get(k).ok_or_else(|| format!("missing {k}"))
}
fn string(v: &JsonVal, k: &str) -> Result<String, String> {
    field(v, k)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{k} must be a string"))
}
fn integer(v: &JsonVal, k: &str) -> Result<u64, String> {
    field(v, k)?
        .as_u64()
        .ok_or_else(|| format!("{k} must be an unsigned integer"))
}
fn boolean(v: &JsonVal, k: &str) -> Result<bool, String> {
    field(v, k)?
        .as_bool()
        .ok_or_else(|| format!("{k} must be a boolean"))
}
fn decode(v: &JsonVal) -> Result<CommunicationEvent, String> {
    let p = field(v, "payload")?;
    let kind = string(p, "kind")?;
    let payload = match kind.as_str() {
        "question" => EventPayload::Question {
            body: string(p, "body")?,
            thread: match field(p, "thread")? {
                JsonVal::Null => None,
                JsonVal::Str(s) => Some(s.clone()),
                _ => return Err("thread must be a string or null".into()),
            },
        },
        "reply" => EventPayload::Reply {
            body: string(p, "body")?,
            thread: string(p, "thread")?,
        },
        "acknowledgement" => EventPayload::Acknowledgement {
            event_id: integer(p, "event_id")?,
        },
        "decision" => EventPayload::Decision {
            accepted: boolean(p, "accepted")?,
            reason: string(p, "reason")?,
        },
        "plan_decision" => EventPayload::PlanDecision {
            action: string(p, "action")?,
            revision: integer(p, "revision")?,
            reason: string(p, "reason")?,
            required: boolean(p, "required")?,
        },
        "agreement" => EventPayload::Agreement {
            name: string(p, "name")?,
            revision: integer(p, "revision")?,
            accepted: boolean(p, "accepted")?,
            action: string(p, "action")?,
            data: string(p, "data")?,
        },
        _ => return Err("unknown payload kind".into()),
    };
    let timestamp_ms = string(v, "timestamp_ms")?
        .parse()
        .map_err(|_| "timestamp_ms is invalid")?;
    let recipient = match field(v, "recipient")? {
        JsonVal::Null => None,
        JsonVal::Str(s) => Some(StableTaskId(s.clone())),
        _ => return Err("recipient must be a string or null".into()),
    };
    Ok(CommunicationEvent {
        version: integer(v, "version")?,
        id: integer(v, "id")?,
        timestamp_ms,
        run_lineage: string(v, "run_lineage")?,
        task: StableTaskId(string(v, "task")?),
        attempt: AttemptId(string(v, "attempt")?),
        recipient,
        request_key: RequestKey(string(v, "request_key")?),
        payload,
    })
}
