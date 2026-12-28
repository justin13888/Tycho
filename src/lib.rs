//! Tycho records GitHub star history. See docs/FORMAT.md for the data format.

pub mod collect;
pub mod config;
pub mod date;
pub mod github;
pub mod metrics;
pub mod oidc;
pub mod series;
pub mod store;
pub mod web;
