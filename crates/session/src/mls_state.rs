// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

// Standard library imports
use std::collections::{BTreeMap, HashMap, VecDeque, btree_map::Entry};
use std::num::NonZeroUsize;
use std::time::SystemTime;

// Third-party crates
use lru::LruCache;
use tracing::{debug, error, trace, warn};

use slim_auth::identity_binding::IdentityBinding;
use slim_auth::traits::{TokenProvider, Verifier};
use slim_datapath::api::{
    ApplicationPayload, HeaderIntegrityAad, MlsPayload, ProtoMessage as Message,
    ProtoSessionMessageType,
};

use crate::identity_check::binding_mismatch;
use crate::name_id;
use crate::peer_identity::PEER_SUBJECT_KEY;
use crate::{
    SessionError, common::MessageDirection, common::OutboundMessage, common::SessionOutput,
    runtime::maybe_await,
};
use prost::Message as _;
use slim_datapath::api::{EncodedName, ProtoName};
use slim_mls::{
    errors::MlsError,
    mls::{CommitMsg, KeyPackageMsg, Mls, MlsIdentity, ProposalMsg, WelcomeMsg},
};
use slim_persistence::SlimGroupStateStorage;

/// Build an [`Mls`] instance for a session over the given group-state store.
///
/// When `group_storage` is `Some` (persistence enabled) the MLS group is backed
/// by that shared, encrypted store so it survives a restart and can be restored
/// without repeating the invite/welcome handshake. When `None`, the group lives
/// in memory only. The returned `Mls` is not yet initialized — the caller passes
/// it to [`MlsState::new`], which runs `initialize`.
pub(crate) fn build_mls<P, V>(
    identity_provider: P,
    identity_verifier: V,
    group_storage: Option<SlimGroupStateStorage>,
) -> Mls<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    let mut mls = Mls::new(identity_provider, identity_verifier);
    if let Some(storage) = group_storage {
        mls = mls.with_group_state_storage(storage);
    }
    mls
}

#[derive(Debug)]
pub struct MlsState<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    /// mls state for the channel of this endpoint
    /// the mls state should be created and initiated in the app
    /// so that it can be shared with the channel and the interceptors
    pub(crate) mls: Mls<P, V>,

    /// used only if Some(mls)
    pub(crate) group: Vec<u8>,

    /// last mls message id
    pub(crate) last_mls_msg_id: u32,

    /// map of stored commits and proposals
    pub(crate) stored_commits_proposals: BTreeMap<u32, Message>,

    /// percent of messages to verify after decrypt
    pub(crate) header_integrity_validation_percent: u32,

    /// how a data message's source is held to its MLS sender's identity
    pub(crate) identity_binding: IdentityBinding,

    /// which undecryptable messages the application has been told about
    pub(crate) decryption_reports: DecryptionReports,
}

impl<P, V> MlsState<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    pub async fn new(
        mut mls: Mls<P, V>,
        header_integrity_validation_percent: u32,
    ) -> Result<Self, SessionError> {
        mls.initialize().await?;

        Ok(MlsState {
            mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent,
            identity_binding: IdentityBinding::from_env(),
            decryption_reports: Default::default(),
        })
    }

    /// Rebuild an `MlsState` from a persisted MLS group, restoring the group
    /// (including its signer/epoch secrets) via `Mls::load` and the
    /// last-applied control-message id. Skips the invite/welcome handshake.
    pub(crate) async fn restore(
        mut mls: Mls<P, V>,
        group_id: &[u8],
        last_mls_msg_id: u32,
        header_integrity_validation_percent: u32,
    ) -> Result<Self, SessionError> {
        mls.load(group_id).await?;

        Ok(MlsState {
            mls,
            group: group_id.to_vec(),
            last_mls_msg_id,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent,
            identity_binding: IdentityBinding::from_env(),
            decryption_reports: Default::default(),
        })
    }
}

#[maybe_async::maybe_async]
impl<P, V> MlsState<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    pub(crate) async fn generate_key_package(&mut self) -> Result<KeyPackageMsg, SessionError> {
        let ret = self.mls.generate_key_package().await?;
        Ok(ret)
    }

    pub(crate) async fn process_welcome_message(
        &mut self,
        msg: &Message,
    ) -> Result<(), SessionError> {
        if self.last_mls_msg_id != 0 {
            debug!("Welcome message already received, drop");
            // we already got a welcome message, ignore this one
            return Ok(());
        }

        let payload = msg.extract_group_welcome()?;
        let mls_payload = payload
            .mls
            .as_ref()
            .ok_or(SessionError::WelcomeMessageMissingMlsPayload)?;
        self.last_mls_msg_id = mls_payload.commit_id;
        let welcome = &mls_payload.mls_content;

        self.group = self.mls.process_welcome(welcome).await?;
        self.decryption_reports.new_epoch();

        Ok(())
    }

    pub(crate) async fn process_control_message(
        &mut self,
        msg: Message,
        local_name: &ProtoName,
    ) -> Result<bool, SessionError> {
        if !self.is_valid_msg_id(msg)? {
            // message already processed, drop it
            return Ok(false);
        }

        // process all messages in map until the numbering is not continuous
        while let Some(msg) = self
            .stored_commits_proposals
            .remove(&(self.last_mls_msg_id + 1))
        {
            trace!(id = %msg.get_id(), "processing stored message");

            // increment the last mls message id
            self.last_mls_msg_id += 1;

            // base on the message type, process it
            match msg.get_session_header().session_message_type() {
                ProtoSessionMessageType::GroupProposal => {
                    self.process_proposal_message(msg, local_name).await?;
                }
                ProtoSessionMessageType::GroupUpdate => {
                    let payload = msg.extract_group_update()?;
                    let mls_payload = payload.mls.as_ref().ok_or(MlsError::NoGroupUpdatePayload)?;
                    self.process_commit_message(mls_payload).await?;
                }
                _type => {
                    error!(?_type, "unknown control message type, drop it");
                    return Err(SessionError::SessionMessageTypeUnknown(
                        msg.get_session_header().session_message_type(),
                    ));
                }
            }
        }

        Ok(true)
    }

    async fn process_commit_message(
        &mut self,
        mls_payload: &MlsPayload,
    ) -> Result<(), SessionError> {
        trace!(id = %mls_payload.commit_id,  "processing stored commit",);

        // process the commit message
        self.mls.process_commit(&mls_payload.mls_content).await?;
        self.decryption_reports.new_epoch();

        Ok(())
    }

    async fn process_proposal_message(
        &mut self,
        proposal: Message,
        local_name: &ProtoName,
    ) -> Result<(), SessionError> {
        trace!(id = proposal.get_id(), "processing stored proposal");

        let payload = proposal.extract_group_proposal()?;

        let original_source = payload
            .source
            .as_ref()
            .ok_or(SessionError::MissingPayload {
                context: "proposal source",
            })?
            .clone();
        if original_source == *local_name {
            // drop the message as we are the original source
            debug!("Known proposal, drop the message");
            return Ok(());
        }

        self.mls
            .process_proposal(&payload.mls_proposal, false)
            .await?;

        Ok(())
    }
}

impl<P, V> MlsState<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    fn is_valid_msg_id(&mut self, msg: Message) -> Result<bool, SessionError> {
        // the first message to be received should be a welcome message
        // this message will init the last_mls_msg_id. so if last_mls_msg_id = 0
        // drop the commits
        if self.last_mls_msg_id == 0 {
            debug!("welcome message not received yet, drop mls message");
            return Ok(false);
        }

        let command_payload = msg.extract_command_payload()?;

        let commit_id = match msg.get_session_header().session_message_type() {
            ProtoSessionMessageType::GroupUpdate => {
                command_payload
                    .as_group_update_payload()?
                    .mls
                    .as_ref()
                    .ok_or(MlsError::NoGroupUpdatePayload)?
                    .commit_id
            }
            _ => {
                return Err(MlsError::UnknownPayloadType.into());
            }
        };

        if commit_id <= self.last_mls_msg_id {
            debug!(
                %commit_id, last_message_id = self.last_mls_msg_id,
                "Message already processed, drop it.",
            );
            return Ok(false);
        }

        // store commit in hash map
        match self.stored_commits_proposals.entry(commit_id) {
            Entry::Occupied(_) => {
                debug!(%commit_id, "Message already exists, drop it");
                Ok(false)
            }
            Entry::Vacant(entry) => {
                entry.insert(msg);
                Ok(true)
            }
        }
    }

    /// Checks if a message should be processed by MLS encryption/decryption
    fn should_process_message(msg: &Message) -> bool {
        // Only process Publish message types
        if !msg.is_publish() {
            debug!("Skipping non-Publish message type");
            return false;
        }

        // Only process actual application data messages (Msg type)
        // Skip all control/session management messages
        match msg.get_session_header().session_message_type() {
            ProtoSessionMessageType::Msg | ProtoSessionMessageType::RtxReply => {
                // This is an application data message, process it
                true
            }
            _ => {
                // Skip all other message types (control messages, ACKs, etc.)
                debug!(
                    "Skipping non-data message type: {:?}",
                    msg.get_session_header().session_message_type()
                );
                false
            }
        }
    }
}

/// Builds the Authenticated Data (AAD) for header integrity checks
pub(crate) fn build_aad(msg: &Message) -> Vec<u8> {
    let slim_header = msg.get_slim_header();
    let session_header = msg.get_session_header();

    let payload_type = if let Some(payload) = msg.get_payload() {
        if let Ok(app_payload) = payload.as_application_payload() {
            app_payload.payload_type.clone()
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let aad = HeaderIntegrityAad {
        version: 1,
        source: Some(slim_header.get_source().clone()),
        destination: Some(slim_header.get_dst().clone()),
        identity: slim_header.get_identity().to_string(),
        session_type: session_header.session_type() as i32,
        session_message_type: session_header.session_message_type() as i32,
        session_id: session_header.get_session_id(),
        message_id: session_header.get_message_id(),
        payload_type,
    };

    aad.encode_to_vec()
}

/// How many senders keep a failure schedule of their own.
const TRACKED_SENDERS: NonZeroUsize = match NonZeroUsize::new(64) {
    Some(n) => n,
    None => unreachable!(),
};

/// How many reported message ids are remembered per sender.
const REPORTED_PER_SENDER: usize = 32;

/// How much of a sender's name goes into a log line.
const LOGGED_NAME_CHARS: usize = 96;

/// A sender's name, escaped and cut short for a log line: it comes from a message
/// that failed authentication, so it can hold anything.
struct LoggedName<'a>(&'a ProtoName);

impl std::fmt::Display for LoggedName<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use std::fmt::Write as _;
        let name = self.0.to_string();
        for c in name
            .chars()
            .take(LOGGED_NAME_CHARS)
            .flat_map(char::escape_debug)
        {
            f.write_char(c)?;
        }
        if name.chars().nth(LOGGED_NAME_CHARS).is_some() {
            f.write_str("...")?;
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
struct SenderReports {
    reported: VecDeque<u32>,
    failures: u64,
    suppressed: u32,
}

/// Decides which undecryptable messages the application hears of.
///
/// Each sender has a schedule of its own, so one sender's garbage never uses up
/// another's reports. A message is reported once, however often it arrives: a
/// retransmission fails again. A sender's failures with no message of its own
/// decrypted in between are reported on a doubling schedule (the 1st, 2nd, 4th,
/// 8th, ...), so a peer sending garbage costs the application and the log a few
/// events, not one per message. A decrypted message starts the schedule again but
/// keeps the count of what was left out, reported with the next failure. Nothing
/// here keeps a clock, which the wasm build does not have.
///
/// The sender is whatever the failed message claims: nothing authenticates it.
#[derive(Debug)]
pub(crate) struct DecryptionReports {
    senders: LruCache<EncodedName, SenderReports>,
}

impl Default for DecryptionReports {
    fn default() -> Self {
        Self {
            senders: LruCache::new(TRACKED_SENDERS),
        }
    }
}

impl DecryptionReports {
    /// `Some(n)` if this failure is to be reported, `n` being how many were left out
    /// since the previous report from this sender.
    fn admit(&mut self, sender: EncodedName, message_id: u32) -> Option<u32> {
        let state = self
            .senders
            .get_or_insert_mut(sender, SenderReports::default);
        if state.reported.contains(&message_id) {
            return None;
        }
        state.failures = state.failures.saturating_add(1);
        if !state.failures.is_power_of_two() {
            state.suppressed = state.suppressed.saturating_add(1);
            return None;
        }
        if state.reported.len() == REPORTED_PER_SENDER {
            state.reported.pop_front();
        }
        state.reported.push_back(message_id);
        Some(std::mem::take(&mut state.suppressed))
    }

    fn decrypted(&mut self, sender: EncodedName) {
        if let Some(state) = self.senders.peek_mut(&sender) {
            state.failures = 0;
        }
    }

    /// The group changed, so a member may have left and come back with message ids
    /// starting over: a reported id no longer stands for the message seen before.
    fn new_epoch(&mut self) {
        for (_, state) in self.senders.iter_mut() {
            state.reported.clear();
        }
    }
}

fn error_chain(err: &SessionError) -> String {
    let mut chain = err.to_string();
    let mut cause = std::error::Error::source(err);
    while let Some(c) = cause {
        chain.push_str(": ");
        chain.push_str(&c.to_string());
        cause = c.source();
    }
    chain
}

/// Async MLS state operations (sync on native via `is_sync`, async on wasm32).
#[maybe_async::maybe_async]
impl<P, V> MlsState<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    /// Processes a message based on direction (encrypt for South, decrypt for North)
    ///
    /// # Arguments
    /// * `msg` - Mutable reference to the message to process
    /// * `direction` - Direction of the message (North from SLIM, South to SLIM)
    ///
    /// # Returns
    /// * `Ok(())` if processing succeeds
    /// * `Err(SessionError)` if processing fails or message format is invalid
    pub async fn process_message(
        &mut self,
        msg: &mut Message,
        direction: MessageDirection,
    ) -> Result<(), SessionError> {
        match direction {
            MessageDirection::South => {
                // Encrypting message going to SLIM
                self.encrypt_message(msg).await
            }
            MessageDirection::North => {
                // Decrypting message coming from SLIM
                self.decrypt_message(msg).await
            }
        }
    }

    /// The output for a data message that could not be decrypted or authenticated.
    /// The message is dropped, so the peer gets no ack. The application is told of it
    /// unless [`DecryptionReports`] holds it back.
    pub(crate) fn decryption_failure(&mut self, msg: &Message, err: SessionError) -> SessionOutput {
        let Some(source) = msg.get_slim_header().source.as_ref() else {
            return SessionOutput::new();
        };
        let Some(key) = source.name else {
            return SessionOutput::new();
        };
        let message_id = msg.get_session_header().get_message_id();
        let Some(suppressed) = self.decryption_reports.admit(key, message_id) else {
            debug!(sender = %LoggedName(source), message_id, error = %error_chain(&err), "dropping a message that could not be decrypted");
            return SessionOutput::new();
        };
        warn!(sender = %LoggedName(source), message_id, suppressed, error = %error_chain(&err), "dropping a message that could not be decrypted");
        SessionOutput::to_app(Err(SessionError::DecryptionFailed {
            sender: Box::new(source.clone()),
            message_id,
            suppressed,
            cause: Box::new(err),
        }))
    }

    /// Apply MLS encryption to all outbound ToSlim messages in the output.
    pub async fn encrypt_output(&mut self, output: &mut SessionOutput) -> Result<(), SessionError> {
        for msg in &mut output.messages {
            if let OutboundMessage::ToSlim(m) = msg {
                self.process_message(m, MessageDirection::South).await?;
            }
        }
        Ok(())
    }

    /// Encrypts a message payload using MLS
    ///
    /// # Arguments
    /// * `msg` - Mutable reference to the message to encrypt
    ///
    /// # Returns
    /// * `Ok(())` if encryption succeeds
    /// * `Err(SessionError)` if encryption fails or message format is invalid
    async fn encrypt_message(&mut self, msg: &mut Message) -> Result<(), SessionError> {
        if !Self::should_process_message(msg) {
            return Ok(());
        }

        let payload = msg
            .get_payload()
            .ok_or(SessionError::MissingPayload {
                context: "encrypt_message",
            })?
            .as_application_payload()?;

        debug!("Encrypting message for group member");
        let aad = build_aad(msg);
        let encrypted_payload = self.mls.encrypt_message(&payload.blob, aad).await?;

        msg.set_payload(
            ApplicationPayload::new(&payload.payload_type, encrypted_payload.to_vec()).as_content(),
        );

        Ok(())
    }

    /// Decrypts a message payload using MLS
    ///
    /// # Arguments
    /// * `msg` - Mutable reference to the message to decrypt
    ///
    /// # Returns
    /// * `Ok(())` if decryption succeeds
    /// * `Err(SessionError)` if decryption fails or message format is invalid
    async fn decrypt_message(&mut self, msg: &mut Message) -> Result<(), SessionError> {
        if !Self::should_process_message(msg) {
            return Ok(());
        }

        let payload = msg
            .get_payload()
            .ok_or(SessionError::MissingPayload {
                context: "decrypt_message",
            })?
            .as_application_payload()?;

        debug!("Decrypting message for group member");
        let (decrypted_payload, auth_data, sender) =
            self.mls.decrypt_message_from_sender(&payload.blob).await?;

        // Validate header integrity if enabled
        if self.header_integrity_validation_percent > 0 {
            let should_validate = if self.header_integrity_validation_percent >= 100 {
                true
            } else {
                (rand::random::<u32>() % 100) < self.header_integrity_validation_percent
            };

            if should_validate {
                let expected_aad = build_aad(msg);
                if expected_aad != auth_data {
                    let expected_decoded = HeaderIntegrityAad::decode(&expected_aad[..]);
                    let got_decoded = HeaderIntegrityAad::decode(&auth_data[..]);
                    error!(
                        "Header integrity validation failed! Expected AAD: {:?}, Got AAD: {:?}",
                        expected_decoded, got_decoded
                    );
                    return Err(MlsError::verification_failed("Header integrity mismatch").into());
                }
            }
        }

        // The source's name id must be the one its MLS sender's identity derives,
        // so a member can't send under another member's name.
        let sub = String::from_utf8_lossy(&sender).into_owned();
        if msg.get_source().id() != name_id::app_id(&sub)
            && binding_mismatch(
                self.identity_binding,
                "data message from a name id its MLS sender's identity doesn't derive",
                msg,
                Some(&sub),
            )
        {
            return Err(MlsError::verification_failed(
                "sender name doesn't match its MLS identity",
            )
            .into());
        }
        msg.set_payload(
            ApplicationPayload::new(&payload.payload_type, decrypted_payload.to_vec()).as_content(),
        );
        msg.insert_metadata(PEER_SUBJECT_KEY.to_string(), sub);
        self.decryption_reports.decrypted(msg.get_encoded_source());
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct MlsModeratorState<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    /// mls state in common between moderator and participants
    pub(crate) common: MlsState<P, V>,

    /// map of the participants (with real ids) with package keys
    /// used to remove participants from the channel
    pub(crate) participants: HashMap<ProtoName, MlsIdentity>,

    /// message id of the next msl message to send
    pub(crate) next_msg_id: u32,
}

impl<P, V> MlsModeratorState<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    pub(crate) fn new(mls: MlsState<P, V>) -> Self {
        MlsModeratorState {
            common: mls,
            participants: HashMap::new(),
            next_msg_id: 0,
        }
    }

    /// Rebuild a moderator MLS state from a restored `MlsState` plus the
    /// persisted participant→identity map and commit counter.
    pub(crate) fn restore(
        mls: MlsState<P, V>,
        participants: HashMap<ProtoName, MlsIdentity>,
        next_msg_id: u32,
    ) -> Self {
        MlsModeratorState {
            common: mls,
            participants,
            next_msg_id,
        }
    }

    pub(crate) async fn init_moderator(&mut self) -> Result<(), SessionError> {
        maybe_await!(self.common.mls.create_group())?;
        Ok(())
    }

    pub(crate) fn get_next_mls_mgs_id(&mut self) -> u32 {
        self.next_msg_id += 1;
        self.next_msg_id
    }

    /// When the credential in a key package stops being accepted, if the verifier knows.
    pub(crate) fn credential_expires_at(&self, key_package: &[u8]) -> Option<SystemTime> {
        self.common
            .mls
            .key_package_credential_expires_at(key_package)
            .ok()
            .flatten()
    }
}

#[maybe_async::maybe_async]
impl<P, V> MlsModeratorState<P, V>
where
    P: TokenProvider + Send + Sync + Clone + 'static,
    V: Verifier + Send + Sync + Clone + 'static,
{
    /// The verified identity in a join reply's key package, read before the
    /// joiner is added.
    pub(crate) async fn joiner_identity(&self, msg: &Message) -> Result<Vec<u8>, SessionError> {
        let payload = msg.extract_join_reply()?;
        self.key_package_identity(payload.key_package()).await
    }

    /// The verified identity in a key package, read without adding it to the group.
    pub(crate) async fn key_package_identity(
        &self,
        key_package: &[u8],
    ) -> Result<Vec<u8>, SessionError> {
        Ok(self.common.mls.key_package_identity(key_package).await?)
    }

    pub(crate) async fn add_participant(
        &mut self,
        msg: &Message,
    ) -> Result<(CommitMsg, WelcomeMsg), SessionError> {
        let payload = msg.extract_join_reply()?;

        // Propagate MlsError directly (will become SessionError::MlsOp via #[from])
        let ret = self.common.mls.add_member(payload.key_package()).await?;
        self.common.decryption_reports.new_epoch();

        // add participant to the list
        self.participants
            .insert(msg.get_source(), ret.member_identity);

        Ok((ret.commit_message, ret.welcome_message))
    }

    pub(crate) async fn remove_participant(
        &mut self,
        msg: &Message,
    ) -> Result<CommitMsg, SessionError> {
        debug!("Remove participant from the MLS group");
        let name = msg.get_dst();
        let id = match self.participants.get(&name) {
            Some(id) => id,
            None => {
                error!("the name does not exists in the group");
                return Err(SessionError::ParticipantNotFound(Box::new(name)));
            }
        };

        let ret = self.common.mls.remove_member(id).await?;
        self.common.decryption_reports.new_epoch();

        // remove the participant from the list
        self.participants.remove(&name);

        Ok(ret)
    }

    /// Rejoin a participant: remove them from the MLS group and re-add with a fresh key package.
    /// Returns the commit message (to broadcast to all) and the welcome message (for the rejoining participant).
    pub(crate) async fn rejoin_participant(
        &mut self,
        name: &ProtoName,
        key_package: &[u8],
    ) -> Result<(CommitMsg, WelcomeMsg), SessionError> {
        debug!("Rejoin participant in the MLS group (remove + re-add)");
        let id = match self.participants.get(name) {
            Some(id) => id,
            None => {
                error!("the name does not exist in the group");
                return Err(SessionError::ParticipantNotFound(Box::new(name.clone())));
            }
        };

        let ret = self.common.mls.rejoin_member(id, key_package).await?;
        self.common.decryption_reports.new_epoch();

        // Update the participant's identity (may have changed with new key package)
        self.participants.insert(name.clone(), ret.member_identity);

        Ok((ret.commit_message, ret.welcome_message))
    }

    /// When the credential of each member stops being accepted, by name, as far as the
    /// verifier knows.
    pub(crate) async fn member_credential_expiries(&self) -> Vec<(ProtoName, SystemTime)> {
        let expiries = self.common.mls.member_credential_expiries().await;
        self.participants
            .iter()
            .filter_map(|(name, identity)| {
                let (_, at) = expiries.iter().find(|(id, _)| id == identity)?;
                Some((name.clone(), *at))
            })
            .collect()
    }

    /// Commit a fresh credential in the moderator's own leaf, with no other change to the group.
    pub(crate) async fn renew_credential(&mut self) -> Result<CommitMsg, SessionError> {
        Ok(self.common.mls.renew_credential().await?)
    }

    #[allow(dead_code)]
    pub(crate) async fn process_proposal_message(
        &mut self,
        proposal: &ProposalMsg,
    ) -> Result<CommitMsg, SessionError> {
        let commit = self.common.mls.process_proposal(proposal, true).await?;

        Ok(commit)
    }

    #[allow(dead_code)]
    pub(crate) async fn process_local_pending_proposal(
        &mut self,
    ) -> Result<CommitMsg, SessionError> {
        let commit = self.common.mls.process_local_pending_proposal().await?;

        Ok(commit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use slim_auth::shared_secret::SharedSecret;
    use slim_datapath::api::GroupUpdateOp;
    use slim_testing::utils::TEST_VALID_SECRET;

    #[tokio::test]
    async fn test_encrypt_without_group() {
        let mut mls = Mls::new(
            SharedSecret::new("test", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("test", TEST_VALID_SECRET).unwrap(),
        );
        mls.initialize().await.unwrap();

        let mut mls_state = MlsState {
            mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 100,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let mut msg = Message::builder()
            .source(
                slim_datapath::api::ProtoName::from_strings(["org", "default", "test"]).with_id(0),
            )
            .destination(slim_datapath::api::ProtoName::from_strings([
                "org", "default", "target",
            ]))
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::Msg)
            .application_payload("text", b"test message".to_vec())
            .build_publish()
            .unwrap();

        let result = mls_state.encrypt_message(&mut msg);
        assert!(result.is_err_and(|e| matches!(e, SessionError::MlsOp(_))));
    }

    #[tokio::test]
    async fn a_decrypted_message_names_its_mls_sender() {
        let alice = SharedSecret::new("alice", TEST_VALID_SECRET).unwrap();
        let alice_sub = alice.get_id().unwrap();
        let mut alice_mls = Mls::new(alice.clone(), alice);
        let mut bob_mls = Mls::new(
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
        );
        alice_mls.initialize().await.unwrap();
        bob_mls.initialize().await.unwrap();
        alice_mls.create_group().unwrap();
        let key_package = bob_mls.generate_key_package().unwrap();
        let added = alice_mls.add_member(&key_package).unwrap();
        bob_mls.process_welcome(&added.welcome_message).unwrap();

        let state = |mls| MlsState {
            mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 0,
            identity_binding: IdentityBinding::Enforce,
            decryption_reports: Default::default(),
        };
        let mut alice_state = state(alice_mls);
        let mut bob_state = state(bob_mls);
        // A message from alice, encrypted, under the name id `id`.
        let mut sent_as = |id: u128| {
            let mut msg = Message::builder()
                .source(ProtoName::from_strings(["org", "default", "alice"]).with_id(id))
                .destination(ProtoName::from_strings(["org", "default", "bob"]))
                .session_id(1)
                .message_id(1)
                .session_type(slim_datapath::api::ProtoSessionType::Multicast)
                .session_message_type(slim_datapath::api::ProtoSessionMessageType::Msg)
                .application_payload("text", b"hi".to_vec())
                .build_publish()
                .unwrap();
            alice_state.encrypt_message(&mut msg).unwrap();
            msg
        };

        // Under alice's own name id: delivered, naming alice as its sender.
        let mut own = sent_as(name_id::app_id(&alice_sub));
        bob_state.decrypt_message(&mut own).unwrap();
        assert_eq!(own.get_metadata(PEER_SUBJECT_KEY), Some(&alice_sub));

        // Under another name id: dropped under enforce, only logged under warn.
        let mut other = sent_as(7);
        assert!(bob_state.decrypt_message(&mut other).is_err());
        bob_state.identity_binding = IdentityBinding::Warn;
        let mut other = sent_as(7);
        bob_state.decrypt_message(&mut other).unwrap();
        assert_eq!(other.get_metadata(PEER_SUBJECT_KEY), Some(&alice_sub));
    }

    #[tokio::test]
    async fn test_encrypt_decrypt_with_group() {
        let mut alice_mls = Mls::new(
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
        );
        let mut bob_mls = Mls::new(
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
        );

        alice_mls.initialize().await.unwrap();
        bob_mls.initialize().await.unwrap();

        let _group_id = alice_mls.create_group().unwrap();
        let bob_key_package = bob_mls.generate_key_package().unwrap();
        let ret = alice_mls.add_member(&bob_key_package).unwrap();
        bob_mls.process_welcome(&ret.welcome_message).unwrap();

        let mut alice_state = MlsState {
            mls: alice_mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 100,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let mut bob_state = MlsState {
            mls: bob_mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 100,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let original_payload = b"Hello from Alice!";

        let mut alice_msg = Message::builder()
            .source(
                slim_datapath::api::ProtoName::from_strings(["org", "default", "alice"]).with_id(0),
            )
            .destination(slim_datapath::api::ProtoName::from_strings([
                "org", "default", "bob",
            ]))
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::Msg)
            .application_payload("text", original_payload.to_vec())
            .build_publish()
            .unwrap();

        alice_state.encrypt_message(&mut alice_msg).unwrap();

        assert_ne!(
            alice_msg
                .get_payload()
                .unwrap()
                .as_application_payload()
                .unwrap()
                .blob,
            original_payload
        );

        let mut bob_msg = alice_msg.clone();
        bob_state.decrypt_message(&mut bob_msg).unwrap();

        assert_eq!(
            bob_msg
                .get_payload()
                .unwrap()
                .as_application_payload()
                .unwrap()
                .blob,
            original_payload
        );
    }

    #[tokio::test]
    async fn test_skip_non_publish_messages() {
        let mut mls = Mls::new(
            SharedSecret::new("test", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("test", TEST_VALID_SECRET).unwrap(),
        );
        mls.initialize().await.unwrap();
        let _group_id = mls.create_group().unwrap();

        let mut mls_state = MlsState {
            mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 100,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        // Create a message with a control message type (not Msg)
        let mut msg = Message::builder()
            .source(
                slim_datapath::api::ProtoName::from_strings(["org", "default", "test"]).with_id(0),
            )
            .destination(slim_datapath::api::ProtoName::from_strings([
                "org", "default", "target",
            ]))
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::JoinRequest)
            .application_payload("text", b"test message".to_vec())
            .build_publish()
            .unwrap();

        let original_payload = msg
            .get_payload()
            .unwrap()
            .as_application_payload()
            .unwrap()
            .blob
            .clone();

        // Should not encrypt
        mls_state.encrypt_message(&mut msg).unwrap();

        // Payload should remain unchanged
        assert_eq!(
            msg.get_payload()
                .unwrap()
                .as_application_payload()
                .unwrap()
                .blob,
            original_payload
        );
    }

    #[tokio::test]
    async fn test_header_integrity_0_percent_skips_validation() {
        let mut alice_mls = Mls::new(
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
        );
        let mut bob_mls = Mls::new(
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
        );

        alice_mls.initialize().await.unwrap();
        bob_mls.initialize().await.unwrap();

        let _group_id = alice_mls.create_group().unwrap();
        let bob_key_package = bob_mls.generate_key_package().unwrap();
        let ret = alice_mls.add_member(&bob_key_package).unwrap();
        bob_mls.process_welcome(&ret.welcome_message).unwrap();

        let mut alice_state = MlsState {
            mls: alice_mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 0,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let mut bob_state = MlsState {
            mls: bob_mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 0,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let original_payload = b"Hello from Alice!";

        let mut alice_msg = Message::builder()
            .source(
                slim_datapath::api::ProtoName::from_strings(["org", "default", "alice"]).with_id(0),
            )
            .destination(slim_datapath::api::ProtoName::from_strings([
                "org", "default", "bob",
            ]))
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::Msg)
            .application_payload("text", original_payload.to_vec())
            .build_publish()
            .unwrap();

        alice_state.encrypt_message(&mut alice_msg).unwrap();

        let mut tampered_msg = alice_msg.clone();
        tampered_msg.get_session_header_mut().message_id += 1;

        // Decryption should succeed because 0% means validation is skipped entirely.
        bob_state.decrypt_message(&mut tampered_msg).unwrap();

        assert_eq!(
            tampered_msg
                .get_payload()
                .unwrap()
                .as_application_payload()
                .unwrap()
                .blob,
            original_payload
        );
    }

    #[tokio::test]
    async fn test_header_integrity_100_percent_always_fails_on_tampered() {
        let mut alice_mls = Mls::new(
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
        );
        let mut bob_mls = Mls::new(
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
        );

        alice_mls.initialize().await.unwrap();
        bob_mls.initialize().await.unwrap();

        let _group_id = alice_mls.create_group().unwrap();
        let bob_key_package = bob_mls.generate_key_package().unwrap();
        let ret = alice_mls.add_member(&bob_key_package).unwrap();
        bob_mls.process_welcome(&ret.welcome_message).unwrap();

        let mut alice_state = MlsState {
            mls: alice_mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 100,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let mut bob_state = MlsState {
            mls: bob_mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 100,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let original_payload = b"Hello from Alice!";

        let mut alice_msg = Message::builder()
            .source(
                slim_datapath::api::ProtoName::from_strings(["org", "default", "alice"]).with_id(0),
            )
            .destination(slim_datapath::api::ProtoName::from_strings([
                "org", "default", "bob",
            ]))
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::Msg)
            .application_payload("text", original_payload.to_vec())
            .build_publish()
            .unwrap();

        alice_state.encrypt_message(&mut alice_msg).unwrap();

        let mut tampered_msg = alice_msg.clone();
        tampered_msg.get_session_header_mut().message_id += 1;

        // Decryption should fail because validation runs and detects tampered header.
        let decrypt_result = bob_state.decrypt_message(&mut tampered_msg);
        assert!(decrypt_result.is_err());
    }

    #[tokio::test]
    async fn test_header_integrity_50_percent_stochastic_validation() {
        let mut alice_mls = Mls::new(
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
        );
        let mut bob_mls = Mls::new(
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
        );

        alice_mls.initialize().await.unwrap();
        bob_mls.initialize().await.unwrap();

        let _group_id = alice_mls.create_group().unwrap();
        let bob_key_package = bob_mls.generate_key_package().unwrap();
        let ret = alice_mls.add_member(&bob_key_package).unwrap();
        bob_mls.process_welcome(&ret.welcome_message).unwrap();

        let mut alice_state = MlsState {
            mls: alice_mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 50,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let mut bob_state = MlsState {
            mls: bob_mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 50,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let original_payload = b"Hello from Alice!";

        let mut failure_count = 0;
        let trials = 1000;

        for i in 0..trials {
            let mut alice_msg = Message::builder()
                .source(
                    slim_datapath::api::ProtoName::from_strings(["org", "default", "alice"])
                        .with_id(0),
                )
                .destination(slim_datapath::api::ProtoName::from_strings([
                    "org", "default", "bob",
                ]))
                .session_id(1)
                .message_id(i as u32 + 1)
                .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
                .session_message_type(slim_datapath::api::ProtoSessionMessageType::Msg)
                .application_payload("text", original_payload.to_vec())
                .build_publish()
                .unwrap();

            alice_state.encrypt_message(&mut alice_msg).unwrap();

            let mut tampered_msg = alice_msg.clone();
            tampered_msg.get_session_header_mut().message_id += 1;

            if bob_state.decrypt_message(&mut tampered_msg).is_err() {
                failure_count += 1;
            }
        }

        // 50% rate over 1000 trials means we expect ~500 failures.
        // Assert we are within a very safe margin (e.g. 400 to 600) to prevent any test flakiness.
        assert!(
            (400..=600).contains(&failure_count),
            "Failure count {} was not within expected stochastic range [400, 600]",
            failure_count
        );
    }

    #[tokio::test]
    async fn test_header_integrity_always_passes_for_valid_messages() {
        for percent in [0, 50, 100, 150] {
            let mut alice_mls = Mls::new(
                SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
                SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
            );
            let mut bob_mls = Mls::new(
                SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
                SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
            );

            alice_mls.initialize().await.unwrap();
            bob_mls.initialize().await.unwrap();

            let _group_id = alice_mls.create_group().unwrap();
            let bob_key_package = bob_mls.generate_key_package().unwrap();
            let ret = alice_mls.add_member(&bob_key_package).unwrap();
            bob_mls.process_welcome(&ret.welcome_message).unwrap();

            let mut alice_state = MlsState {
                mls: alice_mls,
                group: vec![],
                last_mls_msg_id: 0,
                stored_commits_proposals: BTreeMap::new(),
                header_integrity_validation_percent: percent,
                identity_binding: IdentityBinding::Warn,
                decryption_reports: Default::default(),
            };

            let mut bob_state = MlsState {
                mls: bob_mls,
                group: vec![],
                last_mls_msg_id: 0,
                stored_commits_proposals: BTreeMap::new(),
                header_integrity_validation_percent: percent,
                identity_binding: IdentityBinding::Warn,
                decryption_reports: Default::default(),
            };

            let original_payload = b"Valid Message";

            let mut alice_msg = Message::builder()
                .source(
                    slim_datapath::api::ProtoName::from_strings(["org", "default", "alice"])
                        .with_id(0),
                )
                .destination(slim_datapath::api::ProtoName::from_strings([
                    "org", "default", "bob",
                ]))
                .session_id(1)
                .message_id(1)
                .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
                .session_message_type(slim_datapath::api::ProtoSessionMessageType::Msg)
                .application_payload("text", original_payload.to_vec())
                .build_publish()
                .unwrap();

            alice_state.encrypt_message(&mut alice_msg).unwrap();

            let mut bob_msg = alice_msg.clone();
            // Decryption should always succeed for non-tampered messages, regardless of percent setting
            bob_state.decrypt_message(&mut bob_msg).unwrap();

            assert_eq!(
                bob_msg
                    .get_payload()
                    .unwrap()
                    .as_application_payload()
                    .unwrap()
                    .blob,
                original_payload
            );
        }
    }

    #[tokio::test]
    async fn test_header_integrity_clamped_above_100() {
        let mut alice_mls = Mls::new(
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
        );
        let mut bob_mls = Mls::new(
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
        );

        alice_mls.initialize().await.unwrap();
        bob_mls.initialize().await.unwrap();

        let _group_id = alice_mls.create_group().unwrap();
        let bob_key_package = bob_mls.generate_key_package().unwrap();
        let ret = alice_mls.add_member(&bob_key_package).unwrap();
        bob_mls.process_welcome(&ret.welcome_message).unwrap();

        let mut alice_state = MlsState {
            mls: alice_mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 150, // above 100
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let mut bob_state = MlsState {
            mls: bob_mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 150, // above 100
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };

        let original_payload = b"Hello from Alice!";

        let mut alice_msg = Message::builder()
            .source(
                slim_datapath::api::ProtoName::from_strings(["org", "default", "alice"]).with_id(0),
            )
            .destination(slim_datapath::api::ProtoName::from_strings([
                "org", "default", "bob",
            ]))
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(slim_datapath::api::ProtoSessionMessageType::Msg)
            .application_payload("text", original_payload.to_vec())
            .build_publish()
            .unwrap();

        alice_state.encrypt_message(&mut alice_msg).unwrap();

        let mut tampered_msg = alice_msg.clone();
        tampered_msg.get_session_header_mut().message_id += 1;

        // Decryption should fail because percent is clamped to behaves like 100%
        let decrypt_result = bob_state.decrypt_message(&mut tampered_msg);
        assert!(decrypt_result.is_err());
    }

    // ---- Control-message handling (no MLS crypto required) ----------------
    //
    // These exercise the participant-side ordering/dedup logic and the
    // moderator error path that surround the maybe_async MLS seam, without
    // needing a live MLS group.

    async fn new_test_mls_state() -> MlsState<SharedSecret, SharedSecret> {
        let mut mls = Mls::new(
            SharedSecret::new("test", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("test", TEST_VALID_SECRET).unwrap(),
        );
        mls.initialize().await.unwrap();
        MlsState {
            mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 100,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        }
    }

    fn test_name(leaf: &str) -> ProtoName {
        slim_datapath::api::ProtoName::from_strings(["org", "default", leaf])
    }

    /// Build a GroupUpdate control message carrying an MLS payload
    /// with the given `commit_id` (the MLS content itself is empty, which is
    /// fine because the ordering checks never inspect it).
    fn control_msg(commit_id: u32, op: GroupUpdateOp) -> Message {
        use slim_datapath::api::{CommandPayload, Participant, ParticipantSettings};

        let mls = Some(MlsPayload {
            commit_id,
            mls_content: vec![],
        });
        let participant = Participant::new(
            test_name("new").with_id(9),
            ParticipantSettings::bidirectional(),
        );
        let payload = CommandPayload::builder()
            .group_update(op, participant, vec![], mls)
            .as_content();

        Message::builder()
            .source(test_name("mod").with_id(1))
            .destination(test_name("grp"))
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::Multicast)
            .session_message_type(ProtoSessionMessageType::GroupUpdate)
            .payload(payload)
            .build_publish()
            .unwrap()
    }

    #[tokio::test]
    async fn test_process_control_message_drops_before_welcome() {
        // last_mls_msg_id == 0 means no welcome processed yet, so any commit
        // must be dropped (it cannot be applied without the group state).
        let mut state = new_test_mls_state().await;
        let local = test_name("bob");
        let msg = control_msg(5, GroupUpdateOp::Add);

        let processed = state.process_control_message(msg, &local).unwrap();

        assert!(!processed);
        assert_eq!(state.last_mls_msg_id, 0);
        assert!(state.stored_commits_proposals.is_empty());
    }

    #[tokio::test]
    async fn test_process_control_message_drops_already_processed_commit() {
        // commit_id (5) <= last_mls_msg_id (10): a stale/replayed commit.
        let mut state = new_test_mls_state().await;
        state.last_mls_msg_id = 10;
        let local = test_name("bob");
        let msg = control_msg(5, GroupUpdateOp::Remove);

        let processed = state.process_control_message(msg, &local).unwrap();

        assert!(!processed);
        assert!(state.stored_commits_proposals.is_empty());
    }

    #[tokio::test]
    async fn test_process_control_message_buffers_out_of_order_and_dedups() {
        // Expected next id is 2 but we receive 3: it must be buffered (not
        // applied) and a duplicate of it must be ignored.
        let mut state = new_test_mls_state().await;
        state.last_mls_msg_id = 1;
        let local = test_name("bob");
        let msg = control_msg(3, GroupUpdateOp::Add);

        let processed = state.process_control_message(msg.clone(), &local).unwrap();
        assert!(processed);
        assert!(state.stored_commits_proposals.contains_key(&3));
        assert_eq!(state.last_mls_msg_id, 1, "gap means nothing is applied yet");

        let processed_again = state.process_control_message(msg, &local).unwrap();
        assert!(!processed_again, "duplicate commit_id is ignored");
        assert_eq!(state.stored_commits_proposals.len(), 1);
    }

    #[tokio::test]
    async fn test_process_welcome_message_ignored_when_already_joined() {
        use slim_datapath::api::CommandPayload;

        let mut state = new_test_mls_state().await;
        state.last_mls_msg_id = 7;
        let welcome = Message::builder()
            .source(test_name("mod").with_id(1))
            .destination(test_name("bob"))
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::Multicast)
            .session_message_type(ProtoSessionMessageType::GroupWelcome)
            .payload(
                CommandPayload::builder()
                    .group_welcome(vec![], None)
                    .as_content(),
            )
            .build_publish()
            .unwrap();

        state.process_welcome_message(&welcome).unwrap();

        // A second welcome must not reset the already-established state.
        assert_eq!(state.last_mls_msg_id, 7);
    }

    #[tokio::test]
    async fn test_process_proposal_message_drops_local_origin() {
        use slim_datapath::api::CommandPayload;

        let mut state = new_test_mls_state().await;
        let local = test_name("self").with_id(2);
        let proposal = Message::builder()
            .source(local.clone())
            .destination(test_name("grp"))
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::Multicast)
            .session_message_type(ProtoSessionMessageType::GroupProposal)
            .payload(
                CommandPayload::builder()
                    .group_proposal(Some(local.clone()), vec![])
                    .as_content(),
            )
            .build_publish()
            .unwrap();

        // Proposal originated locally: it is dropped without touching MLS.
        state.process_proposal_message(proposal, &local).unwrap();
    }

    #[tokio::test]
    async fn test_moderator_remove_participant_not_found() {
        use slim_datapath::api::{CommandPayload, Participant, ParticipantSettings};

        let mut moderator = MlsModeratorState::new(new_test_mls_state().await);
        let ghost = test_name("ghost");
        let ghost_participant =
            Participant::new(ghost.clone(), ParticipantSettings::bidirectional());
        let msg = Message::builder()
            .source(test_name("mod").with_id(1))
            .destination(ghost.clone())
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::Multicast)
            .session_message_type(ProtoSessionMessageType::GroupUpdate)
            .payload(
                CommandPayload::builder()
                    .group_update(GroupUpdateOp::Remove, ghost_participant, vec![], None)
                    .as_content(),
            )
            .build_publish()
            .unwrap();

        let err = moderator.remove_participant(&msg).unwrap_err();
        assert!(matches!(err, SessionError::ParticipantNotFound(_)));
    }

    #[tokio::test]
    async fn test_build_aad_falls_back_to_empty_payload_type() {
        // A control message has no application payload, so build_aad must use
        // an empty payload_type rather than panicking.
        let msg = control_msg(1, GroupUpdateOp::Add);

        let aad = build_aad(&msg);

        assert!(!aad.is_empty());
    }

    fn data_msg(sender: &ProtoName, message_id: u32) -> Message {
        Message::builder()
            .source(sender.clone())
            .destination(test_name("target"))
            .session_id(1)
            .message_id(message_id)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(ProtoSessionMessageType::Msg)
            .application_payload("text", b"x".to_vec())
            .build_publish()
            .unwrap()
    }

    fn undecryptable() -> SessionError {
        SessionError::MissingPayload { context: "test" }
    }

    fn key(name: &ProtoName) -> EncodedName {
        name.name.unwrap()
    }

    #[test]
    fn a_failure_is_reported_once_however_often_it_arrives() {
        let mut reports = DecryptionReports::default();
        let alice = key(&test_name("alice").with_id(1));

        assert_eq!(reports.admit(alice, 7), Some(0));
        assert_eq!(reports.admit(alice, 7), None);
        assert_eq!(reports.admit(alice, 7), None);
        // the same id from another sender is another message
        assert_eq!(
            reports.admit(key(&test_name("alice").with_id(2)), 7),
            Some(0)
        );
    }

    #[test]
    fn failures_without_a_decrypted_message_are_reported_on_a_doubling_schedule() {
        let mut reports = DecryptionReports::default();
        let alice = key(&test_name("alice").with_id(1));

        let reported: Vec<(u32, u32)> = (1..=9)
            .filter_map(|id| reports.admit(alice, id).map(|suppressed| (id, suppressed)))
            .collect();

        assert_eq!(reported, vec![(1, 0), (2, 0), (4, 1), (8, 3)]);
    }

    #[test]
    fn a_decrypted_message_starts_the_schedule_again_and_keeps_the_count() {
        let mut reports = DecryptionReports::default();
        let alice = key(&test_name("alice").with_id(1));
        for id in 1..=3 {
            reports.admit(alice, id);
        }

        reports.decrypted(alice);

        // the failure left out before is counted with the next one reported
        assert_eq!(reports.admit(alice, 5), Some(1));
        assert_eq!(reports.admit(alice, 6), Some(0));
    }

    #[test]
    fn one_senders_failures_do_not_use_up_another_senders_reports() {
        let mut reports = DecryptionReports::default();
        let mallory = key(&test_name("mallory").with_id(1));
        let alice = key(&test_name("alice").with_id(2));

        for id in 1..=1000 {
            reports.admit(mallory, id);
        }
        assert_eq!(reports.admit(alice, 1), Some(0));
        assert_eq!(reports.admit(alice, 2), Some(0));

        // a message decrypted from alice leaves mallory's schedule where it was
        reports.decrypted(alice);
        assert_eq!(reports.admit(mallory, 1001), None);
    }

    #[test]
    fn a_message_left_out_is_not_remembered_as_reported() {
        let mut reports = DecryptionReports::default();
        let alice = key(&test_name("alice").with_id(1));
        assert_eq!(reports.admit(alice, 1), Some(0));
        assert_eq!(reports.admit(alice, 2), Some(0));
        // an id claimed while the schedule holds failures back ...
        assert_eq!(reports.admit(alice, 3), None);

        // ... is still reported when its turn comes
        assert_eq!(reports.admit(alice, 3), Some(1));
    }

    #[test]
    fn a_member_coming_back_is_not_taken_for_its_earlier_self() {
        let mut reports = DecryptionReports::default();
        let alice = key(&test_name("alice").with_id(1));
        assert_eq!(reports.admit(alice, 7), Some(0));
        assert_eq!(reports.admit(alice, 7), None);

        reports.new_epoch();

        assert_eq!(reports.admit(alice, 7), Some(0));
    }

    #[test]
    fn what_is_remembered_is_bounded() {
        let mut reports = DecryptionReports::default();
        let alice = key(&test_name("alice").with_id(1));
        for id in 0..(REPORTED_PER_SENDER as u32 + 10) {
            reports.admit(alice, id);
            reports.decrypted(alice);
        }
        assert_eq!(
            reports.senders.peek(&alice).unwrap().reported.len(),
            REPORTED_PER_SENDER
        );

        for n in 0..(TRACKED_SENDERS.get() as u128 + 10) {
            reports.admit(key(&test_name("peer").with_id(n + 10)), 1);
        }
        assert_eq!(reports.senders.len(), TRACKED_SENDERS.get());
    }

    #[test]
    fn a_name_in_a_log_line_is_escaped_and_cut_short() {
        let name = ProtoName::from_strings(["org\nforged line", &"x".repeat(5000), "c"]);

        let logged = LoggedName(&name).to_string();

        assert!(!logged.contains('\n'));
        assert!(logged.contains("org\\nforged line"));
        assert!(logged.ends_with("..."));
        assert!(logged.len() < LOGGED_NAME_CHARS * 2 + 3);
    }

    #[tokio::test]
    async fn a_failure_reaches_the_application_once_and_a_repeat_does_not() {
        let mut state = new_test_mls_state().await;
        let msg = data_msg(&test_name("alice").with_id(1), 42);

        let first = state.decryption_failure(&msg, undecryptable());
        let again = state.decryption_failure(&msg, undecryptable());

        assert_eq!(first.messages.len(), 1);
        assert!(matches!(
            &first.messages[0],
            OutboundMessage::ToApp(Err(SessionError::DecryptionFailed {
                message_id: 42,
                suppressed: 0,
                ..
            }))
        ));
        assert!(again.messages.is_empty());
    }

    #[tokio::test]
    async fn a_flood_of_bad_messages_reaches_the_application_as_a_few_events() {
        let mut state = new_test_mls_state().await;
        let alice = test_name("alice").with_id(1);

        let reported = (1..=1000)
            .filter(|id| {
                !state
                    .decryption_failure(&data_msg(&alice, *id), undecryptable())
                    .messages
                    .is_empty()
            })
            .count();

        assert_eq!(reported, 10);
    }

    #[tokio::test]
    async fn a_flood_from_one_sender_does_not_hide_another_senders_failure() {
        let mut state = new_test_mls_state().await;
        let mallory = test_name("mallory").with_id(1);
        for id in 1..=1000 {
            state.decryption_failure(&data_msg(&mallory, id), undecryptable());
        }

        let alice = state.decryption_failure(
            &data_msg(&test_name("alice").with_id(2), 1),
            undecryptable(),
        );

        assert!(matches!(
            &alice.messages[..],
            [OutboundMessage::ToApp(Err(
                SessionError::DecryptionFailed {
                    message_id: 1,
                    suppressed: 0,
                    ..
                }
            ))]
        ));
    }

    #[tokio::test]
    async fn a_data_message_without_a_payload_is_an_error_not_a_panic() {
        let mut state = new_test_mls_state().await;
        let mut msg = Message::builder()
            .source(test_name("alice").with_id(1))
            .destination(test_name("target"))
            .session_id(1)
            .message_id(1)
            .session_type(slim_datapath::api::ProtoSessionType::PointToPoint)
            .session_message_type(ProtoSessionMessageType::Msg)
            .build_publish()
            .unwrap();
        assert!(msg.get_payload().is_none());

        assert!(matches!(
            state.decrypt_message(&mut msg),
            Err(SessionError::MissingPayload { .. })
        ));
        assert!(matches!(
            state.encrypt_message(&mut msg),
            Err(SessionError::MissingPayload { .. })
        ));
    }

    #[tokio::test]
    async fn decrypting_a_message_starts_the_failure_schedule_again() {
        let mut alice_mls = Mls::new(
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
        );
        let mut bob_mls = Mls::new(
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
        );
        alice_mls.initialize().await.unwrap();
        bob_mls.initialize().await.unwrap();
        alice_mls.create_group().unwrap();
        let added = alice_mls
            .add_member(&bob_mls.generate_key_package().unwrap())
            .unwrap();
        bob_mls.process_welcome(&added.welcome_message).unwrap();
        let state = |mls| MlsState {
            mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 100,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };
        let (mut alice, mut bob) = (state(alice_mls), state(bob_mls));

        let sender = test_name("alice").with_id(name_id::app_id(&alice_sub()));
        for id in 1..=3 {
            bob.decryption_reports.admit(key(&sender), id);
        }
        let failures = |bob: &MlsState<SharedSecret, SharedSecret>| {
            bob.decryption_reports
                .senders
                .peek(&key(&sender))
                .unwrap()
                .failures
        };
        assert_eq!(failures(&bob), 3);

        let mut msg = data_msg(&sender, 10);
        alice.encrypt_message(&mut msg).unwrap();
        bob.decrypt_message(&mut msg).unwrap();

        assert_eq!(failures(&bob), 0);
    }

    #[tokio::test]
    async fn each_way_a_message_can_fail_in_a_group_is_reported_with_its_cause() {
        let mut alice_mls = Mls::new(
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("alice", TEST_VALID_SECRET).unwrap(),
        );
        let mut bob_mls = Mls::new(
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
            SharedSecret::new("bob", TEST_VALID_SECRET).unwrap(),
        );
        alice_mls.initialize().await.unwrap();
        bob_mls.initialize().await.unwrap();
        alice_mls.create_group().unwrap();
        let added = alice_mls
            .add_member(&bob_mls.generate_key_package().unwrap())
            .unwrap();
        bob_mls.process_welcome(&added.welcome_message).unwrap();
        let state = |mls| MlsState {
            mls,
            group: vec![],
            last_mls_msg_id: 0,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 100,
            identity_binding: IdentityBinding::Enforce,
            decryption_reports: Default::default(),
        };
        let (mut alice, mut bob) = (state(alice_mls), state(bob_mls));
        let own_id = name_id::app_id(&alice_sub());

        // Bytes that are not an MLS message.
        let mut garbage = data_msg(&test_name("alice").with_id(own_id), 1);
        garbage.set_payload(
            ApplicationPayload::new("text", vec![0xde, 0xad, 0xbe, 0xef]).as_content(),
        );

        // A message whose header changed after it was encrypted.
        let mut tampered = data_msg(&test_name("alice").with_id(own_id + 1), 2);
        alice.encrypt_message(&mut tampered).unwrap();
        tampered.get_session_header_mut().set_message_id(3);

        // A message sent under a name id its MLS sender's identity does not derive.
        let mut borrowed_name = data_msg(&test_name("alice").with_id(own_id + 2), 4);
        alice.encrypt_message(&mut borrowed_name).unwrap();

        for (mut msg, expected_id) in [(garbage, 1), (tampered, 3), (borrowed_name, 4)] {
            let err = bob.decrypt_message(&mut msg).unwrap_err();
            let output = bob.decryption_failure(&msg, err);

            let [
                OutboundMessage::ToApp(Err(SessionError::DecryptionFailed {
                    message_id,
                    cause,
                    ..
                })),
            ] = &output.messages[..]
            else {
                panic!(
                    "expected one DecryptionFailed, got {} messages",
                    output.messages.len()
                );
            };
            assert_eq!(*message_id, expected_id);
            assert!(matches!(**cause, SessionError::MlsOp(_)), "{cause:?}");
        }
    }

    #[tokio::test]
    async fn a_commit_makes_the_reported_ids_forgotten() {
        let new_mls = |leaf: &str| {
            Mls::new(
                SharedSecret::new(leaf, TEST_VALID_SECRET).unwrap(),
                SharedSecret::new(leaf, TEST_VALID_SECRET).unwrap(),
            )
        };
        let (mut alice, mut bob, mut carol) = (new_mls("alice"), new_mls("bob"), new_mls("carol"));
        alice.initialize().await.unwrap();
        bob.initialize().await.unwrap();
        carol.initialize().await.unwrap();
        alice.create_group().unwrap();
        let added = alice
            .add_member(&bob.generate_key_package().unwrap())
            .unwrap();
        bob.process_welcome(&added.welcome_message).unwrap();
        let mut bob = MlsState {
            mls: bob,
            group: vec![],
            last_mls_msg_id: 1,
            stored_commits_proposals: BTreeMap::new(),
            header_integrity_validation_percent: 100,
            identity_binding: IdentityBinding::Warn,
            decryption_reports: Default::default(),
        };
        let sender = key(&test_name("alice").with_id(1));
        assert_eq!(bob.decryption_reports.admit(sender, 7), Some(0));
        assert_eq!(bob.decryption_reports.admit(sender, 7), None);

        let added = alice
            .add_member(&carol.generate_key_package().unwrap())
            .unwrap();
        bob.process_commit_message(&MlsPayload {
            commit_id: 2,
            mls_content: added.commit_message,
        })
        .unwrap();

        assert_eq!(bob.decryption_reports.admit(sender, 7), Some(0));
    }

    fn alice_sub() -> String {
        SharedSecret::new("alice", TEST_VALID_SECRET)
            .unwrap()
            .get_id()
            .unwrap()
    }
}
