//! A small application that hosts the admin and its email screens: users, a session guard, a page
//! that sends mail for whoever fills it in, a mailer of its own that writes to a file, and an email
//! service of its own beside the package's.

mod app;
mod console;
pub mod models;
pub mod outbox;
pub mod postbox;

pub use app::configure;
