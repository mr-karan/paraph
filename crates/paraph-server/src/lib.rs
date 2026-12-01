pub mod api;
pub mod auth;
pub mod cli;
pub mod config;
pub mod error;
mod export;
mod files;
pub mod rooms;
pub mod store;

pub use api::{build_app, build_app_with_hub};
pub use config::Config;
pub use error::ServerError;
pub use store::DbStore;
mod mcp;
mod metrics;
