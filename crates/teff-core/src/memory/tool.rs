//! The one `memory` tool the model sees: ask, open and note (47-06a).

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::tools::MemoryTools;
use crate::tool::{Action, ActionError, Tool, ToolCx, ToolDef, ToolOutput};

// [SOT:mem:memory-tool] One tool with the operations ask, open and note.
#[allow(dead_code)]
pub struct MemoryTool {
    def: ToolDef,
    memory: MemoryTools,
}

impl Tool for MemoryTool {
    fn def(&self) -> &ToolDef {
        unimplemented!("47-06a: MemoryTool::def")
    }

    fn target(&self, _input: &Value) -> String {
        unimplemented!("47-06a: MemoryTool::target")
    }

    fn actions(&self, _input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        unimplemented!("47-06a: MemoryTool::actions")
    }

    fn call<'a>(&'a self, _input: Value, _cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        unimplemented!("47-06a: MemoryTool::call")
    }
}
