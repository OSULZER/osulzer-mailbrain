//! Attachment handling: text extraction, the shared extraction runner, the file cache and
//! on-demand access (read text, save the original).

pub mod cache;
pub mod extract;
pub(crate) mod run;
pub mod service;
mod xlsx_guard;
