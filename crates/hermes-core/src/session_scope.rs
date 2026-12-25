//! The chat session of the running tool call. A tool that keeps state per
//! session reads it here.

tokio::task_local! {
    /// Set by the agent loop around each tool call. Empty: no session.
    pub static SESSION: String;
}

/// The session of the running tool call, or `None` outside a session.
pub fn current_session() -> Option<String> {
    SESSION
        .try_with(Clone::clone)
        .ok()
        .filter(|session| !session.is_empty())
}
