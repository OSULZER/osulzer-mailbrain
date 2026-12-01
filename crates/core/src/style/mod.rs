//! Writing-style support: deterministic classification of mails.

pub mod classify;
pub mod generate;
pub mod prompt;
pub mod samples;

pub use classify::{classify_register, is_auto_reply, is_english, Register};
