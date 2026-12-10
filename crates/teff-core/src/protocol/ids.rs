//! Identifier newtypes. Each serialises as its bare string.

use serde::{Deserialize, Serialize};

macro_rules! id {
    ($($(#[$doc:meta])* $name:ident),* $(,)?) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl From<String> for $name {
            fn from(s: String) -> Self {
                Self(s)
            }
        }

        impl From<&str> for $name {
            fn from(s: &str) -> Self {
                Self(s.to_owned())
            }
        }
    )*};
}

id! {
    /// One session, from start to end.
    SessionId,
    /// One user turn within a session.
    TurnId,
    /// One tool call.
    CallId,
    /// One planned task.
    TaskId,
    /// One subagent.
    AgentId,
    /// One approval request.
    RequestId,
}
