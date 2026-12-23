//! Client logic of the Ottili Files desktop app. Nothing in here decides what a person may do: the server does.
pub mod api;
pub mod backup;
pub mod choose;
pub mod config;
pub mod daemon;
pub mod engine;
pub mod error;
pub mod fmt;
pub mod i18n;
pub mod ignore;
pub mod logging;
pub mod marks;
#[cfg(unix)]
pub mod mirror;
pub mod model;
pub mod pairing;
pub mod plan;
pub mod remote;
pub mod scan;
pub mod secrets;
pub mod service;
pub mod status;
#[cfg(unix)]
pub mod status_socket;
pub mod store;
