use crate::Error;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Opaque structured payload: role is not restricted to a fixed provider vocabulary.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    role: String,
    #[serde(flatten)]
    data: Map<String, Value>,
}

impl Message {
    pub fn new(role: impl Into<String>, data: Map<String, Value>) -> Result<Self, Error> {
        let role = role.into();
        if role.is_empty() || data.contains_key("role") {
            return Err(Error::Invalid(
                "message requires a nonempty role and payload without a role key",
            ));
        }
        Ok(Self { role, data })
    }

    pub fn role(&self) -> &str {
        &self.role
    }
    pub fn data(&self) -> &Map<String, Value> {
        &self.data
    }
}
