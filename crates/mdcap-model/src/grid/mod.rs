//! The library's grid, without a painter: how the days are called, where each tile lies and what
//! is selected. What is listed, and in which order, is [`crate::search`]'s.
//!
//! The application lists the library ([`crate::search::Index::list`]) and calls these in turn:
//! [`days::named`] names the days the captures fall in, [`rows::Rows::new`] places them, and
//! [`choice::Choice`] holds the selection. All of that runs when the list or the width changes;
//! a frame only asks [`rows::Rows::visible`] and draws what it names.
//!
//! Nothing here knows the time zone or the clock: a capture's day comes in as a local day, and so
//! does today.

pub mod choice;
pub mod days;
pub mod leaving;
pub mod rows;
