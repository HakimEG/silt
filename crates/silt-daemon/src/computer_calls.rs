//! The computer tools' calls a run makes, through `silt mcp --computer`
//! (ADR 0161).

use tokio::sync::oneshot;

use crate::core::{Core, CoreError, to_response};
use crate::protocol::Response;

impl Core {
    /// Runs `tool`'s call on the run's desktop, in `profile`'s format.
    pub(crate) async fn computer_call(
        &mut self,
        token: &str,
        profile: &str,
        tool: &str,
        _arguments: serde_json::Value,
        reply: oneshot::Sender<Response>,
    ) {
        let answer = match self.run_thread(token).await {
            Ok(thread) => Err::<serde_json::Value, _>(CoreError::Invalid(format!(
                "thread {thread} has no desktop for {tool} ({profile}) to drive yet"
            ))),
            Err(error) => Err(error),
        };
        let _ = reply.send(to_response(answer));
    }
}
