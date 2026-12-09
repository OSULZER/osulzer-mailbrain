//! Write-side actions: message composition and the IMAP write client; the only place that
//! changes anything on the mail server.

pub(crate) mod allowed;
pub mod compose;
pub mod imap_actions;
pub(crate) mod lookup;
pub(crate) mod markup;
pub(crate) mod prepare;
mod quote;
pub mod refusal;
pub mod results;
pub mod service;
pub mod smtp;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
