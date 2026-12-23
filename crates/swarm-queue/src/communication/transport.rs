//! Bounded, attempt-bound request transport for worker checkouts.
//!
//! A request is written under `.swarm/messages/<attempt>/` and becomes
//! visible only when its small `.ready` marker is created last. All checkout
//! access goes through the no-follow worker Git helpers.

use std::{collections::BTreeSet, io, path::Path};

use crate::worker_git;

pub const MAX_REQUEST_BYTES: usize = 16 * 1024;
pub const MAX_REQUESTS_PER_POLL: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkerRequest {
    pub task: String,
    pub attempt: String,
    pub key: String,
    pub body: String,
}

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 96
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn encode(r: &WorkerRequest) -> Vec<u8> {
    // Length-prefixed UTF-8 fields avoid interpreting peer text as syntax.
    let mut out = Vec::new();
    for field in [&r.task, &r.attempt, &r.key, &r.body] {
        out.extend_from_slice(&(field.len() as u32).to_be_bytes());
        out.extend_from_slice(field.as_bytes());
    }
    out
}

fn decode(bytes: &[u8]) -> io::Result<WorkerRequest> {
    let mut fields = Vec::new();
    let mut pos = 0;
    for _ in 0..4 {
        if bytes.len().saturating_sub(pos) < 4 {
            return Err(invalid("truncated request encoding"));
        }
        let n = u32::from_be_bytes(bytes[pos..pos + 4].try_into().unwrap()) as usize;
        pos += 4;
        let end = pos
            .checked_add(n)
            .filter(|e| *e <= bytes.len())
            .ok_or_else(|| invalid("truncated request field"))?;
        fields.push(
            std::str::from_utf8(&bytes[pos..end])
                .map_err(|_| invalid("request is not valid UTF-8"))?
                .to_owned(),
        );
        pos = end;
    }
    if pos != bytes.len() {
        return Err(invalid("trailing request bytes"));
    }
    let r = WorkerRequest {
        task: fields.remove(0),
        attempt: fields.remove(0),
        key: fields.remove(0),
        body: fields.remove(0),
    };
    if !valid_id(&r.task) || !valid_id(&r.attempt) || !valid_id(&r.key) {
        return Err(invalid("request identity contains invalid characters"));
    }
    Ok(r)
}

/// Publish a request from a worker. The caller supplies identity from the
/// coordinator's current assignment; the worker cannot select its own slot.
pub fn submit_request(
    tree: &Path,
    task: &str,
    attempt: &str,
    key: &str,
    body: &str,
) -> io::Result<()> {
    if !valid_id(task) || !valid_id(attempt) || !valid_id(key) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid task, attempt, or request key",
        ));
    }
    let request = WorkerRequest {
        task: task.into(),
        attempt: attempt.into(),
        key: key.into(),
        body: body.into(),
    };
    let data = encode(&request);
    if data.len() > MAX_REQUEST_BYTES {
        return Err(invalid("request exceeds 16384 byte limit"));
    }
    let root = worker_git::open_tree(tree)?;
    let base = format!(".swarm/messages/{attempt}");
    root.ensure_dir(&base)?;
    let data_path = format!("{base}/{key}.request");
    root.write(&data_path, &data, false)?;
    // Marker is the commit point. Readers ignore unmarked request data.
    root.create_new(format!("{base}/{key}.ready"))?.sync_all()?;
    Ok(())
}

/// Read a bounded batch of requests for one coordinator-authenticated worker.
/// Duplicate keys are ignored for the lifetime of `seen`; stale attempts are
/// cleaned when a slot is reused via `reset_attempt`.
pub fn poll_requests(
    tree: &Path,
    task: &str,
    attempt: &str,
    seen: &mut BTreeSet<String>,
) -> io::Result<Vec<WorkerRequest>> {
    if !valid_id(task) || !valid_id(attempt) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid coordinator worker identity",
        ));
    }
    let root = worker_git::open_tree(tree)?;
    let base = format!(".swarm/messages/{attempt}");
    if !root.is_dir(&base) {
        return Ok(Vec::new());
    }
    let mut names = root.list_dir(&base)?;
    names.sort();
    let mut result = Vec::new();
    let mut identity_error = None;
    let mut inspected = 0;
    for name in names {
        let Some(name) = name.to_str() else { continue };
        let Some(key) = name.strip_suffix(".ready") else {
            continue;
        };
        if !valid_id(key) || seen.contains(key) {
            continue;
        }
        if inspected == MAX_REQUESTS_PER_POLL {
            break;
        }
        inspected += 1;
        // A ready key is committed, even if its payload is unreadable. Charge
        // it once so a full batch of bad keys cannot starve later requests.
        seen.insert(key.to_owned());
        let path = format!("{base}/{key}.request");
        let error = match root
            .read(&path, MAX_REQUEST_BYTES as u64)
            .and_then(|bytes| decode(&bytes))
        {
            Ok(request)
                if request.task == task && request.attempt == attempt && request.key == key =>
            {
                result.push(request);
                continue;
            }
            Ok(_) => {
                let message = format!(
                    "request {key} does not match assigned task {task} and attempt {attempt}"
                );
                identity_error = Some(invalid(&message));
                invalid(&message)
            }
            Err(error) => invalid(&format!("invalid request {path}: {error}")),
        };
        // Never use the untrusted payload identity for the error response.
        let _ = respond_at(tree, attempt, key, Err(error));
    }
    if result.is_empty() {
        if let Some(error) = identity_error {
            return Err(error);
        }
    }
    Ok(result)
}

/// Remove prior-attempt transport state from a reused worker checkout.
pub fn reset_attempt(tree: &Path, attempt: &str) -> io::Result<()> {
    if !valid_id(attempt) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid attempt identity",
        ));
    }
    let root = worker_git::open_tree(tree)?;
    let base = format!(".swarm/messages/{attempt}");
    if root.is_dir(&base) {
        root.remove(&base)?;
    }
    Ok(())
}

const MAX_RESPONSE_BYTES: u64 = 128 * 1024;

/// Send the result back to the same checkout and attempt that made the request.
pub(crate) fn respond(
    tree: &Path,
    request: &WorkerRequest,
    result: io::Result<String>,
) -> io::Result<()> {
    respond_at(tree, &request.attempt, &request.key, result)
}

fn respond_at(tree: &Path, attempt: &str, key: &str, result: io::Result<String>) -> io::Result<()> {
    let root = worker_git::open_tree(tree)?;
    let base = format!(".swarm/messages/{attempt}/{key}");
    let response = match result {
        Ok(text) => format!("ok\n{text}"),
        Err(error) => format!("error\n{error}"),
    };
    root.write(format!("{base}.response"), response.as_bytes(), false)?;
    root.create_new(format!("{base}.answered"))?;
    Ok(())
}

/// Entry point used by the shell helpers. Wait only for the coordinator.
pub fn worker_command(args: &[&str]) -> io::Result<String> {
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    let [task, attempt, command, words @ ..] = args else {
        return Err(invalid("missing worker message command or assignment"));
    };
    let usage = match *command {
        "agents" | "inbox" | "checkpoint" | "notes" if words.is_empty() => None,
        "reply" if words.len() == 2 => {
            // The coordinator parses the ID before it consults the mailbox.
            let target = words[0];
            if !matches!(target.parse::<u64>(), Ok(1..)) {
                return Err(invalid(&format!(
                    "invalid message ID {target:?}. A task name or agent ID can refer to multiple questions. Run sh .swarm/inbox and use the positive number beside the specific question you want to answer. Copy its command: sh .swarm/reply <message-id> \"<answer>\""
                )));
            }
            None
        }
        "ask" if words.len() == 2 => None,
        "ack" | "note" | "broadcast" if words.len() == 1 => None,
        "contract"
            if matches!(
                words,
                ["propose", _, _] | ["show", _] | ["accept", _, _] | ["reject", _, _, _]
            ) => None,
        "contract" => Some("sh .swarm/contract propose <name> <schema.json> | show <name> | accept <name> <revision> | reject <name> <revision> <reason>"),
        "broadcast" => Some("sh .swarm/broadcast <question>"),
        "ask" => Some("sh .swarm/ask <task-name-or-id> <question>"),
        "reply" => Some("sh .swarm/reply <message-id> <answer>"),
        "ack" => Some("sh .swarm/ack <message-id>"),
        "note" => Some("sh .swarm/note <one-line fact>"),
        "agents" => Some("sh .swarm/agents"),
        "inbox" => Some("sh .swarm/inbox"),
        "notes" => Some("sh .swarm/notes"),
        _ => return Err(invalid("unknown worker message command")),
    };
    if let Some(usage) = usage {
        return Err(invalid(&format!("usage: {usage}")));
    }
    let tree = std::env::current_dir()?;
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let key = format!("{}-{}", std::process::id(), time.as_nanos());
    let body = std::iter::once(*command)
        .chain(words.iter().copied())
        .collect::<Vec<_>>()
        .join("\0");
    submit_request(&tree, task, attempt, &key, &body)?;
    let root = worker_git::open_tree(&tree)?;
    let base = format!(".swarm/messages/{attempt}/{key}");
    let marker = format!("{base}.answered");
    let response = format!("{base}.response");
    let timeout = if *command == "checkpoint" { 500 } else { 3000 };
    let deadline = Instant::now() + Duration::from_millis(timeout);
    while Instant::now() < deadline {
        if root.is_file(&marker) {
            let bytes = root.read(&response, MAX_RESPONSE_BYTES)?;
            for suffix in ["ready", "request", "answered", "response"] {
                let _ = root.remove(format!("{base}.{suffix}"));
            }
            let text =
                String::from_utf8(bytes).map_err(|_| invalid("invalid message response text"))?;
            if let Some(text) = text.strip_prefix("ok\n") {
                return Ok(text.to_owned());
            }
            return Err(invalid(
                text.strip_prefix("error\n")
                    .unwrap_or("invalid message response status"),
            ));
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!("coordinator did not answer .swarm/{command} within {timeout} ms"),
    ))
}
