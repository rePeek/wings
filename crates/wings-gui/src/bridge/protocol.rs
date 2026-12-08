#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Send(String),
    Stop,
    Pick(QuestionId, Option<Choice>),
    Show(String),
    Switch(String),
    New,
    Quit,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QuestionId(pub u64);
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub items: Vec<usize>,
    pub text: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct AgentRow {
    pub id: String,
    pub name: String,
    pub status: String,
    pub busy: bool,
    pub depth: usize,
    pub model: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub kind: RowKind,
    pub text: String,
}
#[derive(Clone, Debug, PartialEq)]
pub enum RowKind {
    User,
    From(String),
    Answer,
    Reasoning,
    Tool(ToolCall),
    Data,
    Stopped { replied: bool },
}
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub name: String,
    pub arguments: String,
    pub result: Option<String>,
    pub failed: bool,
}
impl RowKind {
    pub fn label(&self) -> String {
        match self {
            Self::User => "You".into(),
            Self::From(from) => from.clone(),
            Self::Answer => "Assistant".into(),
            Self::Reasoning => "Thinking".into(),
            Self::Tool(tool) if tool.failed => format!("Tool · {} · failed", tool.name),
            Self::Tool(tool) => format!("Tool · {}", tool.name),
            Self::Data => "Content".into(),
            Self::Stopped { replied: true } => "Stopped".into(),
            Self::Stopped { replied: false } => "Stopped before replying".into(),
        }
    }
    pub fn is_foldable(&self) -> bool {
        matches!(self, Self::Reasoning | Self::Tool(_))
    }
    pub fn starts_open(&self) -> bool {
        match self {
            Self::Tool(tool) => tool.result.is_some() && !tool.is_long(),
            _ => false,
        }
    }
}
impl ToolCall {
    pub fn is_long(&self) -> bool {
        let lines = self.arguments.lines().count()
            + self
                .result
                .as_deref()
                .map_or(0, |text| text.lines().count());
        lines > LONG_LINES
    }
}
pub const LONG_LINES: usize = 8;
#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub id: QuestionId,
    pub title: String,
    pub body: String,
    pub choices: Vec<String>,
    pub free_text: bool,
    pub multiple: bool,
    pub secret: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Presentation {
    pub agents: Vec<AgentRow>,
    pub shown: Option<String>,
    pub rows: Vec<Row>,
    pub busy: bool,
    pub model: Option<String>,
    pub activity: String,
    pub ready: bool,
    pub session: String,
    pub notices: Vec<String>,
    pub question: Option<Question>,
}
