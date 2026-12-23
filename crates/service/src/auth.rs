//! Who may ask for what (pure).
//!
//! Both pipes admit the console user's SID, so *any* process of that user can connect. Requests
//! that raise access, i.e. starting the secure-desktop helper (a remote-session lease),
//! Ctrl+Alt+Del, turning unattended access on, and sending input to the secure desktop, are
//! therefore accepted only from the **agent**: the Connected app the service itself launched,
//! identified by its process ID (`GetNamedPipeClientProcessId`). The service keeps the agent's
//! process handle open, so that PID cannot be reused while it is trusted. Requests that only
//! read state or reduce access stay open to the console user.
//!
//! Out of scope, as for any user-mode remote tool: code running as the same user that injects
//! itself *into* the agent process.

use crate::protocol::Request;

/// Who is on the other end of a pipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// The agent the service launched.
    Agent,
    /// Any other process allowed by the DACL (the console user, or SYSTEM).
    Other,
}

/// Classifies a client. Without a running agent, or without the client's PID, nobody is the
/// agent.
pub fn caller(client_pid: Option<u32>, agent_pid: Option<u32>) -> Caller {
    match (client_pid, agent_pid) {
        (Some(c), Some(a)) if c == a && c != 0 => Caller::Agent,
        _ => Caller::Other,
    }
}

/// True if `caller` may make `request` on the service pipe.
pub fn request_allowed(request: &Request, caller: Caller) -> bool {
    match request {
        // Read-only, or reduces access.
        Request::Status
        | Request::RemoteSession { active: false }
        | Request::EnableUnattended { enabled: false } => true,
        // Raises access.
        Request::RemoteSession { active: true }
        | Request::SendSas
        | Request::EnableUnattended { enabled: true } => caller == Caller::Agent,
        // Not tied to the agent (it also serves attended sessions): the service checks the
        // caller's image and session itself, see `input_helper::start_check`.
        Request::StartInputHelper => true,
    }
}

/// True if a client of the secure-desktop helper's pipe may connect: only the agent whose PID
/// the service passed to the helper.
pub fn helper_client_allowed(client_pid: Option<u32>, agent_pid: u32) -> bool {
    caller(client_pid, Some(agent_pid)) == Caller::Agent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_agent_pid_is_the_agent() {
        assert_eq!(caller(Some(42), Some(42)), Caller::Agent);
        assert_eq!(caller(Some(43), Some(42)), Caller::Other);
        assert_eq!(caller(None, Some(42)), Caller::Other);
        assert_eq!(caller(Some(42), None), Caller::Other);
        assert_eq!(caller(Some(0), Some(0)), Caller::Other);
    }

    #[test]
    fn raising_access_needs_the_agent() {
        for req in [
            Request::RemoteSession { active: true },
            Request::SendSas,
            Request::EnableUnattended { enabled: true },
        ] {
            assert!(request_allowed(&req, Caller::Agent), "{req:?}");
            assert!(!request_allowed(&req, Caller::Other), "{req:?}");
        }
    }

    #[test]
    fn reading_or_reducing_access_is_open() {
        for req in [
            Request::Status,
            Request::RemoteSession { active: false },
            Request::EnableUnattended { enabled: false },
        ] {
            assert!(request_allowed(&req, Caller::Agent), "{req:?}");
            assert!(request_allowed(&req, Caller::Other), "{req:?}");
        }
    }

    #[test]
    fn helper_pipe_admits_only_the_agent() {
        assert!(helper_client_allowed(Some(7), 7));
        assert!(!helper_client_allowed(Some(8), 7));
        assert!(!helper_client_allowed(None, 7));
        assert!(!helper_client_allowed(Some(0), 0));
    }
}
