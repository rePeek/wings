mod endpoint;
mod plugin;
mod projection;
mod protocol;

pub use endpoint::Endpoint;
pub use plugin::GuiBridgePlugin;
pub use protocol::{
    AgentRow, Choice, Presentation, Question, QuestionId, Request, Row, RowKind, ToolCall,
};
