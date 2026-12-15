//! Rex terminal-agent integration.
//!
//! The module keeps the pure CLI contract (argv builders, JSON parsers, title
//! and folder rules, self-modify state) separate from subprocess execution and
//! UI policy so fixtures can exercise every rule without a running Rex server.

pub mod argv;
pub mod cli;
pub mod claude;
pub mod model;
pub mod output;
pub mod parse;
pub mod runs;
pub mod title;

pub use model::{Agent, AgentLabel, Terminal, agent_dir, folder, is_working, rank, short_folder};
pub use parse::{AgentReport, agent, agent_report, app_client, created, sessions, terminals};
pub use runs::{Notice, Pending, PendingList, Run, SelfModifyRuns, notice, overlay_label};
