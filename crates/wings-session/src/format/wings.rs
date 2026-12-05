use crate::{Error, Session};
use serde::{Deserialize, Serialize};
use std::io::Read;

pub(crate) const SCHEMA_VERSION: u64 = 1;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u64,
    session: Session,
}

pub(crate) fn encode(session: &Session) -> Result<Vec<u8>, Error> {
    session.validate()?;
    Ok(serde_json::to_vec_pretty(&Document {
        schema_version: SCHEMA_VERSION,
        session: session.clone(),
    })?)
}

pub(super) fn decode(reader: impl Read) -> Result<Session, Error> {
    let value: serde_json::Value = serde_json::from_reader(reader)?;
    let version = value
        .get("schema_version")
        .and_then(serde_json::Value::as_u64)
        .ok_or(Error::Invalid("missing or invalid schema version"))?;
    if version != SCHEMA_VERSION {
        return Err(Error::UnsupportedSchema(version));
    }
    let document: Document = serde_json::from_value(value)?;
    Ok(document.session)
}
