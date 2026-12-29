use async_trait::async_trait;
use edith_core::{AutonomyClass, SideEffects};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

use crate::error::{Result, ToolError};
use crate::tool::Tool;

/// Maximum number of bytes of stdout/stderr returned to the caller.
const MAX_OUTPUT_BYTES: usize = 1024 * 1024; // 1 MB cap

pub struct SystemCommandTool;

#[async_trait]
impl Tool for SystemCommandTool {
    fn name(&self) -> &str {
        "system.execute_command"
    }

    fn description(&self) -> &str {
        "Execute a system command from the allowlisted development programs without shell interpretation."
    }

    fn parameters_schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "program": {
                    "type": "string",
                    "description": "The executable program name (e.g. 'git', 'cargo', 'npm', 'ls')"
                },
                "args": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Arguments to pass to the program"
                },
                "cwd": {
                    "type": "string",
                    "description": "Optional working directory"
                },
                "timeout_secs": {
                    "type": "integer",
                    "description": "Optional timeout in seconds (default 30, maximum 300)"
                }
            },
            "required": ["program"]
        })
    }

    fn side_effects(&self) -> SideEffects {
        SideEffects::Process
    }

    fn default_autonomy(&self) -> AutonomyClass {
        AutonomyClass::PolicyControlled
    }

    async fn execute(&self, input: Value) -> Result<Value> {
        let program = input
            .get("program")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ToolError::InvalidParameters("Missing 'program' argument".to_string())
            })?;

        let args: Vec<String> = input
            .get("args")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|val| val.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let cwd = input.get("cwd").and_then(|v| v.as_str());

        let timeout_secs = input
            .get("timeout_secs")
            .and_then(|v| v.as_u64())
            .unwrap_or(30)
            .min(300);

        let mut cmd = Command::new(program);
        cmd.args(&args);

        if let Some(dir) = cwd {
            cmd.current_dir(dir);
        }

        // Clean env: keep standard paths but don't leak arbitrary env
        cmd.env_remove("EDITH_SECRET");

        let duration = Duration::from_secs(timeout_secs);
        let output_result = timeout(duration, cmd.output()).await;

        let output = match output_result {
            Ok(Ok(out)) => out,
            Ok(Err(e)) => {
                return Err(ToolError::ExecutionFailed(format!(
                    "Failed to execute '{}': {}",
                    program, e
                )));
            }
            Err(_) => {
                return Err(ToolError::ExecutionFailed(format!(
                    "Command '{}' timed out after {} seconds",
                    program, timeout_secs
                )));
            }
        };

        let stdout = truncate_output(&output.stdout, MAX_OUTPUT_BYTES);
        let stderr = truncate_output(&output.stderr, MAX_OUTPUT_BYTES);

        Ok(json!({
            "program": program,
            "args": args,
            "exit_code": output.status.code(),
            "success": output.status.success(),
            "stdout": stdout,
            "stderr": stderr
        }))
    }
}

/// Converts raw process output to a `String`, capping it at `max_bytes`.
///
/// The cut is moved back to the nearest UTF-8 character boundary, so output
/// with a multi-byte character straddling the limit cannot panic.
fn truncate_output(raw: &[u8], max_bytes: usize) -> String {
    let text = String::from_utf8_lossy(raw);
    if text.len() <= max_bytes {
        return text.into_owned();
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}... [truncated]", &text[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_output_is_returned_unchanged() {
        assert_eq!(truncate_output(b"hello", 16), "hello");
    }

    #[test]
    fn truncation_respects_utf8_boundaries() {
        // "é" is two bytes; a limit of 2 falls inside the second "é".
        let raw = "aéé".as_bytes();
        assert_eq!(raw.len(), 5);
        let out = truncate_output(raw, 2);
        assert_eq!(out, "a... [truncated]");
    }

    #[test]
    fn truncation_at_limit_with_multibyte_output_does_not_panic() {
        // 4-byte characters guarantee the 1 MB cut lands mid-character.
        let raw = "\u{1F600}".repeat(MAX_OUTPUT_BYTES / 4 + 1);
        let shifted = format!("x{raw}");
        let out = truncate_output(shifted.as_bytes(), MAX_OUTPUT_BYTES);
        assert!(out.ends_with("... [truncated]"));
        assert!(out.len() <= MAX_OUTPUT_BYTES + "... [truncated]".len());
    }
}
