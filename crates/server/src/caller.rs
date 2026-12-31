//! Who is asking: this machine or another one.
//!
//! Every route that answers differently for the two takes a [`Caller`] and
//! answers through it, so what other machines may see is decided in one
//! place per kind of answer (see docs/privacy.md for the rule).

use crate::AppState;
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use hashheater_core::config::{Config, RoomActivity};
use hashheater_core::smart::hue::{self, is_hue_device};
use hashheater_core::snapshot::Snapshot;
use hashheater_core::storage::Event;
use hashheater_core::workload::miner::{MiningConfig, MiningState};
use hashheater_core::workload::WorkloadStatus;
use serde::Serialize;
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

    /// `what`, as this caller may see it.
    pub(crate) fn sees<T: Shown>(self, what: T) -> T {
        match self {
            Caller::Here => what,
            Caller::Elsewhere => what.for_others(),
        }
    }

    /// The answer to this caller.
    pub(crate) fn json<T: Shown + Serialize>(self, what: T) -> Response {
        Json(self.sees(what)).into_response()
    }
}

/// Something a route answers with. It says itself what of it other
/// machines may see: hidden is only what is sensitive or can be abused.
pub(crate) trait Shown: Sized {
    fn for_others(self) -> Self;
}

impl Shown for Snapshot {
    /// Without who is in the room, what the room learned, and anything of a
    /// Philips Hue bridge: its thermometer, the lamps lit (their heat is
    /// folded out like people's) and whether there is one at all.
    fn for_others(mut self) -> Self {
        self.devices.retain(|d| !is_hue_device(&d.id));
        self.room.heat_sources.retain(|h| h.source != hue::LIGHTS);
        if self.room.sensor_estimate.as_ref().is_some_and(|e| is_hue_device(&e.sensor_id)) {
            self.room.sensor_estimate = None;
        }

        // Sums the heat sources again and takes the forecast built without them.
        self.redacted_for_network()
    }
}

impl Shown for Config {
    fn for_others(mut self) -> Self {
        // Wallets, pool passwords, miner and script paths and arguments.
        self.workload.mining = self.workload.mining.redacted();
        // The passkey is a credential; user and team may be seen.
        self.workload.folding.passkey.clear();
        // Who is home, and what the room learned (it carries their heat).
        self.room.presence = Default::default();
        self.room.learned = Default::default();
        // Where this machine is.
        self.weather = Default::default();
        // Approved networks name the home router's MAC, which can locate a home.
        self.fleet.networks.clear();
        // A Hue bridge: its key and certificate, where it is, which room,
        // and whether there is one. Its thermometer chosen for the room too.
        self.smart = Default::default();
        if self.room_sensor.sensor_id.as_deref().is_some_and(is_hue_device) {
            self.room_sensor = Default::default();
        }

        self
    }
}

impl Shown for RoomActivity {
    /// Without who is in the room.
    fn for_others(self) -> Self {
        Self { people: 0, cat: false, ..self }
    }
}

impl Shown for MiningConfig {
    fn for_others(self) -> Self {
        self.redacted()
    }
}

impl Shown for WorkloadStatus {
    fn for_others(mut self) -> Self {
        self.redact_for_network();

        self
    }
}

impl Shown for MiningState {
    /// What you play and your pool balance stay on this machine.
    fn for_others(mut self) -> Self {
        self.redact_for_network();

        self
    }
}

impl Shown for Vec<Event> {
    fn for_others(mut self) -> Self {
        // Who is in the room.
        self.retain(|e| !private_event(&e.kind));
        for e in self.iter_mut() {
            // Which game runs is this machine's business, and so is what a
            // program printed when it stopped or didn't start (it can name a path).
            let told = match e.kind.as_str() {
                "workload.mining.pause" => Some("Mining paused: a game is running"),
                "workload.mining.restart" => Some("The miner stopped; it is started again"),
                "workload.failed" => Some("The work failed to start"),
                _ => None,
            };
            if let Some(told) = told {
                e.message = told.into();
                e.data = None;
            }
            // The other room events carry who is home too.
            if let Some(d) = e.data.as_mut().and_then(|d| d.as_object_mut()) {
                d.remove("people");
                d.remove("cat");
            }
        }

        self
    }
}

/// Events other machines must not see: who is in the room.
pub(crate) fn private_event(kind: &str) -> bool {
    kind == "room.people" || kind.starts_with("room.cat")
}

/// History other machines must not see: what the room model went by (the
/// heat of people, entered or learned from corrections, which snapshots
/// leave out), and a Hue thermometer.
pub(crate) fn private_series(series: &str) -> bool {
    series.starts_with("room/") || is_hue_device(series)
}

impl Shown for crate::lan::Status {
    /// Which networks are approved (subnet + router MAC) is this machine's business.
    fn for_others(mut self) -> Self {
        self.approved_networks.clear();
        self.pending_networks.clear();
        self.candidates.clear();
        self.listening.clear();

        self
    }
}

impl Shown for Vec<crate::fleet::Member> {
    /// Other machines' snapshots are for this machine only: another caller
    /// can ask those machines itself, and must not get them relayed.
    fn for_others(mut self) -> Self {
        self.iter_mut().for_each(|m| m.snapshot = None);

        self
    }
}

impl<S: Sync> FromRequestParts<S> for Caller {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let from = parts.extensions.get::<ConnectInfo<SocketAddr>>();

        Ok(if from.is_some_and(|ConnectInfo(a)| a.ip().is_loopback()) { Caller::Here } else { Caller::Elsewhere })
    }
}

/// Taken by a route that is this machine's business only: any other caller
/// is refused before the handler runs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OnlyHere;

impl<S: Sync> FromRequestParts<S> for OnlyHere {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        match Caller::from_request_parts(parts, state).await {
            Ok(Caller::Here) => Ok(OnlyHere),
            _ => Err((StatusCode::FORBIDDEN, "this can only be done on that machine itself").into_response()),
        }
    }
}

/// Taken by a route that changes something or tells a secret: a request
/// without this machine's API token is refused before the handler runs.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Token;

impl FromRequestParts<AppState> for Token {
    type Rejection = (StatusCode, &'static str);

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        state.guard.check_token(&parts.headers).map(|()| Token)
    }
}
