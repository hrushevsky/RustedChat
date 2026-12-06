//! Running one tool call: approval first, then the tool itself.

use super::*;

/// Message the model gets when the user declines.
pub(super) const REJECTED: &str = "Rejected by the user. Nothing was changed. Do not repeat this; ask what they would like instead.";

pub(super) async fn run_tool(
    tools: Option<&Arc<ToolContext>>,
    approver: &dyn Approver,
    call: &ToolCall,
    cancel: &CancellationToken,
) -> ToolOutput {
    let Some(tools) = tools else {
        return ToolOutput {
            content: "Error: tools are not available (no valid project folder is selected)".into(),
            is_error: true,
        };
    };
    let crashed = |e: tokio::task::JoinError| ToolOutput {
        content: format!("Error: the tool crashed: {e}"),
        is_error: true,
    };

    // File access is blocking; keep it off the async workers.
    let first = Arc::clone(tools);
    let (name, arguments) = (call.name.clone(), call.arguments.clone());
    let step = match tokio::task::spawn_blocking(move || first.begin(&name, &arguments)).await {
        Ok(step) => step,
        Err(e) => return crashed(e),
    };
    let pending = match step {
        Step::Done(output) => return output,
        Step::Approval(pending) => pending,
    };

    let decision = tokio::select! {
        _ = cancel.cancelled() => Decision::Reject,
        decision = approver.approve(&pending.request) => decision,
    };
    if decision == Decision::Reject {
        return ToolOutput {
            content: REJECTED.into(),
            is_error: true,
        };
    }
    let tools = Arc::clone(tools);
    tokio::task::spawn_blocking(move || tools.apply(pending))
        .await
        .unwrap_or_else(crashed)
}
