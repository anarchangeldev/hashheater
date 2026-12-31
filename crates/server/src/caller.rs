//! Who is asking: this machine or another one.
//!
//! Every route that answers differently for the two takes a [`Caller`] and
//! answers through it, so what other machines may see is decided in one
//! place per kind of answer (see docs/privacy.md for the rule).

use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use std::convert::Infallible;
use std::net::SocketAddr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Caller {
    /// A request from this machine itself (loopback).
    Here,
    /// Any other machine. Also when the address is not known.
    Elsewhere,
}

impl Caller {
    pub(crate) fn is_here(self) -> bool {
        self == Caller::Here
    }
}

impl<S: Sync> FromRequestParts<S> for Caller {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let from = parts.extensions.get::<ConnectInfo<SocketAddr>>();

        Ok(if from.is_some_and(|ConnectInfo(a)| a.ip().is_loopback()) { Caller::Here } else { Caller::Elsewhere })
    }
}
