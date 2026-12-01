//! The link between a worker and a hub: what both sides share. Each member's
//! worker opens WebSockets to the hub, signed in with a token: to lease and run
//! the tasks the hub holds for its account, and to say it is connected, with
//! its agents; and one without a token, to sign in
//! for one, with a password or a join code.
//!
//! What worker and hub say is in `protocol`, with bytes as text in `base64`;
//! `client` is the worker's side, which keeps its tokens in `tokens`. The
//! hub's side is `ensemble_hub`.

pub mod base64;
pub mod client;
pub mod loopback;
pub mod protocol;
pub mod relay;
pub mod tokens;

pub use client::{Link, Token};
