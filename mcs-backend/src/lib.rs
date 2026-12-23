// Installer/fetcher/VFS plumbing threads every trusted input (pinned directory
// fds, byte budgets, expected revisions, staging roots) through explicit
// parameters instead of a struct a caller could build inconsistently, so the
// deep signatures and the resulting closure/map types are deliberate. Both
// lints are stylistic; keep the explicit form.
#![allow(clippy::too_many_arguments, clippy::type_complexity)]

pub mod instance;
pub mod installer;
pub mod fetcher;
pub mod foundation_cache;
mod api_foundation_cache;
pub mod server_metadata;
pub mod server_versions;
pub mod api_server_metadata;
pub mod system_tasks;
pub mod config;
pub mod modmeta;
pub mod mod_operations;
mod operation_id;
pub(crate) use operation_id::operation_id;
pub mod mod_scanner;
pub mod mod_enrichment;
pub mod mod_platform;
pub mod relation_settings;
pub mod platform_dependencies;
pub mod jvm;
pub mod modpack;
pub mod secret;
#[cfg(unix)]
pub mod bridge;
pub mod application;
pub mod auth;
pub mod api;
mod api_avatar;
mod api_operations;
mod api_backups;
mod api_patches;
pub mod patch_fs;
pub mod backup_archive;
pub(crate) mod short_operation;
pub mod api_imports;
pub mod api_modpack;
pub mod catalog;
pub mod api_catalog;
pub mod api_ops;
pub mod api_bridge;
pub mod api_bridge_validation;
pub mod api_metrics;
pub mod metrics_history;
pub mod api_console;
pub mod api_events;
pub mod api_logs;
pub mod messages;
pub mod api_messages;
#[cfg(test)]
mod api_messages_tests;
pub mod api_data;
pub mod api_properties;
pub mod api_mods;
pub mod api_scan_logs;
pub mod properties_schema;
pub(crate) mod properties_validation;
pub(crate) mod world_occupancy;
pub(crate) mod instance_files;
pub mod api_instance_files;
