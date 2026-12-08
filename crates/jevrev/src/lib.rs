pub mod agent;
pub mod cli;
pub mod decision;
pub mod diff;
pub mod disk;
pub mod files;
pub mod git_files;
pub mod github_fetch;
pub mod gitignore;
pub mod languages;
pub mod lines;
pub mod non_empty;
pub mod output;
pub mod retry;
pub mod rules;
pub mod scan;
pub mod session;
pub mod source_path;
pub mod state;
pub mod templates;

pub use anyhow::Error;

pub const APP_NAME: &str = env!("CARGO_CRATE_NAME");
pub const APP_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), env!("VERSION_SUFFIX"));
/// What every HTTP client names itself: `APP_NAME/APP_VERSION`.
pub const USER_AGENT: &str = concat!(
    env!("CARGO_CRATE_NAME"),
    "/",
    env!("CARGO_PKG_VERSION"),
    env!("VERSION_SUFFIX")
);
