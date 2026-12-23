use std::fs;
use std::io::{Error, Result};
use std::path::Path;
use swarm_queue::json::{parse_json, JsonVal as J};
pub(super) fn require(ok: bool, why: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::other(why.to_owned()))
    }
}
pub(super) fn array(value: &J) -> Result<&[J]> {
    value
        .as_arr()
        .ok_or_else(|| Error::other("expected a JSON array"))
}
pub(super) fn list<'a>(value: &'a J, key: &str) -> Result<Vec<&'a str>> {
    value
        .get(key)
        .and_then(J::as_arr)
        .ok_or_else(|| Error::other(format!("expected {key} array")))?
        .iter()
        .map(|v| {
            v.as_str()
                .ok_or_else(|| Error::other(format!("invalid string in {key}")))
        })
        .collect()
}
pub(super) fn keys(value: &J, allowed: &[&str]) -> Result<()> {
    require(
        value
            .as_obj()
            .is_some_and(|m| m.keys().all(|k| allowed.contains(&k.as_str()))),
        "unknown JSON field or invalid record",
    )
}
pub(super) fn read(path: &Path) -> Result<J> {
    parse_json(&fs::read_to_string(path)?).map_err(Error::other)
}
