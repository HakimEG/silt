//! Silt's own agent, `local` (ADR 0092): an ACP agent on a model this
//! machine runs, reached through the daemon's model gateway.

mod agent;
mod computer;
mod conversation;
mod model;
mod stream;
mod tools;

pub use agent::{CHAT, FIRST_MODE, MODES, serve};
pub use computer::{Choice, Computer, LAUNCH, Run};
pub use conversation::{Call, Conversation, Entry, Image, Message, Offered, Role, is_session_id};
