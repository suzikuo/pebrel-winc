//! Plugin payload data must respect depth, node, and text limits.

use serde_json::Value;

use super::{Error, MAX_JSON_BYTES, MAX_JSON_DEPTH, MAX_JSON_NODES, Result};

#[derive(Default)]
struct Budget {
    nodes: usize,
    bytes: usize,
}

impl Budget {
    fn visit(&mut self, depth: usize, bytes: usize) -> Result<()> {
        self.nodes += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        if depth > MAX_JSON_DEPTH || self.nodes > MAX_JSON_NODES || self.bytes > MAX_JSON_BYTES {
            return Err(Error::new(
                "payload_limit",
                "payload exceeds its depth, node, or text budget",
            ));
        }
        Ok(())
    }
}

pub(super) fn validate(value: &Value) -> Result<()> {
    fn walk(value: &Value, depth: usize, budget: &mut Budget) -> Result<()> {
        budget.visit(depth, 0)?;
        match value {
            Value::String(value) => budget.visit(depth, value.len())?,
            Value::Array(values) => {
                for value in values {
                    walk(value, depth + 1, budget)?;
                }
            },
            Value::Object(values) => {
                for (key, value) in values {
                    budget.visit(depth, key.len())?;
                    walk(value, depth + 1, budget)?;
                }
            },
            _ => {},
        }
        Ok(())
    }
    walk(value, 0, &mut Budget::default())
}
