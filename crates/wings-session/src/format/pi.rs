use crate::{Entry, Error, Session, SessionConfig, Timestamp};
use serde_json::Value;
use std::io::BufRead;

fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str, Error> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or(Error::Invalid("missing or invalid Pi string field"))
}

fn header(value: Value) -> Result<Session, Error> {
    if string(&value, "type")? != "session" {
        return Err(Error::Invalid("first Pi record must be session header"));
    }
    let version = value
        .get("version")
        .and_then(Value::as_u64)
        .ok_or(Error::Invalid("missing Pi version"))?;
    if version != 3 {
        return Err(Error::UnsupportedPiVersion(version));
    }
    let id = string(&value, "id")?;
    let timestamp = Timestamp::Iso8601(string(&value, "timestamp")?.to_owned());
    let mut session = Session::new(id, SessionConfig::new(string(&value, "cwd")?));
    session.set_import_source(value, timestamp);
    Ok(session)
}

fn entry(value: Value) -> Result<Entry, Error> {
    let type_name = string(&value, "type")?;
    if type_name == "session" {
        return Err(Error::Invalid("duplicate Pi header"));
    }
    // Pi timestamps are strings; preserve the exact value, without normalization.
    string(&value, "timestamp")?;
    Ok(serde_json::from_value(value)?)
}

pub(super) fn decode(reader: impl BufRead) -> Result<Session, Error> {
    let mut session = None;
    for (index, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let result = (|| {
            let value: Value = serde_json::from_str(&line)?;
            if let Some(session) = session.as_mut() {
                Session::append_entry(session, entry(value)?)?;
            } else {
                session = Some(header(value)?);
            }
            Ok::<_, Error>(())
        })();
        if let Err(error) = result {
            // Keep the unsupported-version error directly matchable by callers.
            if matches!(error, Error::UnsupportedPiVersion(_)) {
                return Err(error);
            }
            return Err(Error::PiLine {
                line: index + 1,
                message: error.to_string(),
            });
        }
    }
    session.ok_or(Error::Invalid("empty Pi session file"))
}
