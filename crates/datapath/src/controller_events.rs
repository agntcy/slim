// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! Events the data plane reports to the controller running in the same node.
//!
//! These events never leave the process. The controller receives them, and the
//! acks of the subscriptions it sends, on the single channel returned by
//! [`MessageProcessor::register_controller`](crate::message_processing::MessageProcessor::register_controller)
//! and decides what to tell the control plane. New kinds of events are added as
//! new [`DataPlaneEvent`] variants.

use crate::api::ProtoName;
use crate::api::ProtoSubscribeType as SubscribeType;
use crate::api::ProtoSubscriptionAck;
use crate::api::ProtoUnsubscribeType as UnsubscribeType;
use crate::api::proto::dataplane::v1::Message;

/// Capacity of the channel that carries [`DataPlaneEvent`]s to the controller.
pub(crate) const CONTROLLER_EVENTS_CHANNEL_CAPACITY: usize = 512;

/// Whether a subscription was added or removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionChange {
    Added,
    Removed,
}

impl From<bool> for SubscriptionChange {
    /// `Added` for `true` (a subscribe), `Removed` for `false` (an unsubscribe).
    fn from(add: bool) -> Self {
        if add { Self::Added } else { Self::Removed }
    }
}

impl TryFrom<&Message> for SubscriptionChange {
    /// The message is neither a subscribe nor an unsubscribe.
    type Error = ();

    fn try_from(msg: &Message) -> Result<Self, Self::Error> {
        match msg.get_type() {
            SubscribeType(_) => Ok(Self::Added),
            UnsubscribeType(_) => Ok(Self::Removed),
            _ => Err(()),
        }
    }
}

/// An event sent by the data plane to the controller of the same node.
#[derive(Debug, Clone, PartialEq)]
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
    /// `conn_index`. `link_epoch` is the epoch the connecting node set on the
    /// negotiation (it increases every time that node re-creates a connection
    /// for the link); 0 if the peer did not send one.
    LinkNegotiated {
        conn_index: u64,
        link_id: String,
        link_epoch: u64,
    },

    /// The outgoing Remote connection `conn_index`, created for the link
    /// `link_id`, was removed together with its routes because its stream
    /// ended or failed. The data plane does not reconnect Remote connections,
    /// so the link stays down until the controller re-creates it.
    ///
    /// Sent for every outgoing Remote connection, whoever created it: also
    /// for one created from the static `dataplane.clients` with a Remote
    /// connection type, which the controller ignores as it is not a link of
    /// the desired state of the control plane.
    ///
    /// Also sent when the remote rejects the connection (`PermissionDenied`
    /// on the stream). The controller then keeps re-creating a desired link
    /// with backoff, at most every 30 s, and logs each failed attempt at
    /// warn with its error, until the remote accepts it or the control plane
    /// removes the link.
    ///
    /// Not sent when the node closes the connection itself (a
    /// [`disconnect`](crate::message_processing::MessageProcessor::disconnect)
    /// or a drain), nor for incoming Remote connections or connections of any
    /// other type. Sent after the
    /// [`SubscriptionsLost`](DataPlaneEvent::SubscriptionsLost) of the same
    /// connection, if any.
    LinkDown { conn_index: u64, link_id: String },

    /// The data plane acknowledged a subscribe or unsubscribe the controller
    /// sent with an ack id.
    SubscriptionAck(ProtoSubscriptionAck),
}
