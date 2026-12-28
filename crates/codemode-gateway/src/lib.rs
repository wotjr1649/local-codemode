//! local-codemode Gateway: a stdio MCP server over a fixed synthetic MCP server (M2) and the `run_code` relay to the core.

pub mod broker;
pub mod budget;
pub mod claude;
pub mod codex;
pub mod doctor;
pub mod downstream;
pub mod exec;
pub mod guard;
pub mod job;
pub mod pool;
pub mod record;
pub mod remote;
pub mod result;
pub mod root;
pub mod run;
pub mod server;
pub mod settings;
pub mod setup;
pub mod spawn;
pub mod start;
pub mod tools;
pub mod ts;
