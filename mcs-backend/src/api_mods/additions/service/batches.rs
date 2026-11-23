//! Metadata selection and acquisition sessions, separate from publication plans.
//! See doc/mod-install-selection.md for the public protocol.
pub mod types;
mod candidate;
mod planner;
mod runtime;
mod retention;
mod coordinator;
mod actions;
mod lifecycle;
mod execution_views;
mod workers;
mod transfer;
mod http;
mod unified;
mod cleanup;
pub(super) use runtime::Registry;
pub(in crate::api_mods::additions) use http::routes;
#[cfg(test)]
mod tests;
