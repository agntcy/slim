// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Events the data plane reports to the controller running in the same node.
//!
//! These events never leave the process. The controller receives them on the
//! channel returned by
//! [`MessageProcessor::register_controller_events`](crate::message_processing::MessageProcessor::register_controller_events)
//! and decides what to tell the control plane. New kinds of events are added as
//! new [`DataPlaneEvent`] variants.

use crate::api::ProtoName;

/// Capacity of the channel that carries [`DataPlaneEvent`]s to the controller.
pub(crate) const CONTROLLER_EVENTS_CHANNEL_CAPACITY: usize = 512;

/// Whether a subscription was added or removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionChange {
    Added,
    Removed,
}

impl SubscriptionChange {
    /// `Added` for a subscribe, `Removed` for an unsubscribe.
    pub fn from_add(add: bool) -> Self {
        if add { Self::Added } else { Self::Removed }
    }
}

/// An event sent by the data plane to the controller of the same node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataPlaneEvent {
    /// A subscribe or unsubscribe from a local application gave `name` its
    /// first subscriber or removed its last one.
    LocalSubscription {
        change: SubscriptionChange,
        name: ProtoName,
    },

    /// A subscribe or unsubscribe arrived on the Remote or Edge connection
    /// `conn_index`.
    RemoteSubscription {
        change: SubscriptionChange,
        conn_index: u64,
        source: ProtoName,
        name: ProtoName,
    },

    /// The non-local connection `conn_index` was removed, together with the
    /// subscriptions it held for `names`. Never sent with an empty `names`.
    SubscriptionsLost {
        conn_index: u64,
        names: Vec<ProtoName>,
    },

    /// Link negotiation completed for the incoming Remote connection
    /// `conn_index`.
    LinkNegotiated { conn_index: u64, link_id: String },
}
