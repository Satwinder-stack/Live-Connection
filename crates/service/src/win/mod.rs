//! Windows implementation: SCM install/uninstall, the service runtime, agent launch, Ctrl+Alt+Del
//! and the pipe.

pub mod agent;
pub mod deploy;
pub mod desktop;
pub mod input_helper;
pub mod pipe;
pub mod sas;
pub mod scm;
pub mod secure_helper;
pub mod service;
mod util;

pub use util::is_elevated;
