// Copyright AGNTCY Contributors (https://github.com/agntcy)
// SPDX-License-Identifier: Apache-2.0

//! When a member of an MLS group renews the credential in its leaf.
//!
//! A leaf holds the token its member joined with. A verifier that checks expiry stops
//! accepting that token once it lapses, and every member that validates the tree with it.
//! A member whose provider reports when its tokens expire
//! ([`TokenProvider::credential_expires_at`](slim_auth::traits::TokenProvider::credential_expires_at))
//! renews before that: a participant asks the moderator to rejoin it with a key package
//! carrying a fresh token, and the moderator commits a fresh token in its own leaf.
//!
//! This module only decides when to try. A try is a [`SessionMessage::RenewCredential`] sent to
//! the session itself, and the session decides whether there is something newer to install.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

use crate::common::SessionMessage;

/// The least time left before expiry at which a renewal is due, for tokens that live long
/// enough to have it.
const MIN_MARGIN: Duration = Duration::from_secs(15);

/// The least wait between two attempts.
const MIN_RETRY: Duration = Duration::from_secs(1);

/// The wait before trying again when the lifetime of the credential in the leaf is not known.
const UNKNOWN_RETRY: Duration = Duration::from_secs(10);

/// The least time between two rejoins the moderator accepts from one member.
pub(crate) const MIN_REJOIN_INTERVAL: Duration = Duration::from_secs(5);

/// Source of the current time, replaceable in tests.
pub(crate) type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

pub(crate) fn system_clock() -> Clock {
    Arc::new(|| {
        let since_epoch = web_time::SystemTime::now()
            .duration_since(web_time::UNIX_EPOCH)
            .unwrap_or_default();
        SystemTime::UNIX_EPOCH + since_epoch
    })
}

/// How long before expiry a renewal is due: a quarter of the lifetime, at least
/// [`MIN_MARGIN`] and at most half the lifetime.
fn margin(lifetime: Duration) -> Duration {
    (lifetime / 4).max(MIN_MARGIN).min(lifetime / 2)
}

/// The delay from installing a credential that lives for `lifetime` to the first attempt at
/// renewing it. `spread` is in `[0, 1)` and moves the attempt within the second half of the
/// margin, so members that joined together do not all ask at once.
fn first_attempt(lifetime: Duration, spread: f64) -> Duration {
    let margin = margin(lifetime);
    lifetime - margin + margin.mul_f64(spread / 2.0)
}

/// The wait before trying again after an attempt that did not renew the credential.
fn retry_after(lifetime: Duration) -> Duration {
    (margin(lifetime) / 8).max(MIN_RETRY)
}

pub(crate) struct CredentialRenewal {
    tx: Sender<SessionMessage>,
    clock: Clock,
    /// When the token in the member's leaf expires; `None` if that is not known.
    installed: Option<SystemTime>,
    /// The lifetime that credential had when it was installed.
    lifetime: Duration,
    /// Whether the provider's tokens expire, so there is something to renew.
    renewing: bool,
    pending: Option<CancellationToken>,
}

impl CredentialRenewal {
    pub(crate) fn new(tx: Sender<SessionMessage>) -> Self {
        Self {
            tx,
            clock: system_clock(),
            installed: None,
            lifetime: Duration::ZERO,
            renewing: false,
            pending: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub(crate) fn now(&self) -> SystemTime {
        (self.clock)()
    }

    /// A credential that expires at `expiry` was just installed in the member's leaf; renew it
    /// before that. `None` means the provider's tokens do not lapse, so nothing is scheduled.
    pub(crate) fn installed(&mut self, expiry: Option<SystemTime>) {
        self.cancel();
        self.installed = expiry;
        self.renewing = expiry.is_some();
        let Some(expiry) = expiry else {
            return;
        };
        let lifetime = expiry.duration_since(self.now()).unwrap_or_default();
        if lifetime.is_zero() {
            tracing::warn!("the credential in the leaf has already expired, not renewing it");
            return;
        }
        self.lifetime = lifetime;
        self.schedule(first_attempt(lifetime, rand::random::<f64>()));
    }

    /// The leaf holds a credential of unknown expiry, as after a restart: try soon.
    pub(crate) fn unknown(&mut self, provider_expiry: Option<SystemTime>) {
        self.cancel();
        self.installed = None;
        self.renewing = provider_expiry.is_some();
        if !self.renewing {
            return;
        }
        self.lifetime = Duration::ZERO;
        let spread = Duration::from_secs_f64(rand::random::<f64>() * 10.0);
        self.schedule(Duration::from_secs(5) + spread);
    }

    /// Try again later: the attempt that just ran did not install a newer credential.
    pub(crate) fn retry(&mut self) {
        self.cancel();
        if !self.renewing {
            return;
        }
        let delay = if self.lifetime.is_zero() {
            UNKNOWN_RETRY
        } else {
            retry_after(self.lifetime)
        };
        self.schedule(delay);
    }

    /// Whether `fresh`, the expiry of the token the provider would mint now, is later than
    /// that of the credential in the leaf. A provider that has not renewed its own token yet,
    /// or that mints expired ones, has nothing to install.
    pub(crate) fn is_newer(&self, fresh: Option<SystemTime>) -> bool {
        let Some(fresh) = fresh else {
            return false;
        };
        fresh > self.now() && self.installed.is_none_or(|installed| fresh > installed)
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(pending) = self.pending.take() {
            pending.cancel();
        }
    }

    fn schedule(&mut self, delay: Duration) {
        let token = CancellationToken::new();
        let cancelled = token.clone();
        let tx = self.tx.clone();
        self.pending = Some(token);
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(delay) => {
                    let _ = tx.send(SessionMessage::RenewCredential).await;
                }
                _ = cancelled.cancelled() => {}
            }
        });
    }
}

impl Drop for CredentialRenewal {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl std::fmt::Debug for CredentialRenewal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialRenewal")
            .field("installed", &self.installed)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    #[test]
    fn the_margin_is_a_quarter_of_the_lifetime_within_bounds() {
        assert_eq!(margin(secs(3600)), secs(900));
        assert_eq!(margin(secs(120)), secs(30));
        // A short lifetime still gets the floor ...
        assert_eq!(margin(secs(40)), secs(15));
        // ... but never more than half of it.
        assert_eq!(margin(secs(12)), secs(6));
        assert_eq!(margin(Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn the_first_attempt_falls_in_the_second_half_of_the_margin() {
        let lifetime = secs(3600);
        assert_eq!(first_attempt(lifetime, 0.0), secs(2700));
        assert!(first_attempt(lifetime, 0.999) < secs(3150));
        assert!(first_attempt(lifetime, 0.5) > secs(2700));
        // Always before the expiry.
        for lifetime in [1, 3, 12, 40, 3600] {
            assert!(first_attempt(secs(lifetime), 0.999) < secs(lifetime));
        }
    }

    #[test]
    fn retries_are_spaced_by_an_eighth_of_the_margin_at_least_a_second_apart() {
        assert_eq!(retry_after(secs(3600)), Duration::from_millis(112_500));
        assert_eq!(retry_after(secs(12)), MIN_RETRY);
    }

    fn renewal_at(
        now: Arc<Mutex<SystemTime>>,
    ) -> (
        CredentialRenewal,
        tokio::sync::mpsc::Receiver<SessionMessage>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let clock: Clock = Arc::new(move || *now.lock());
        (CredentialRenewal::new(tx).with_clock(clock), rx)
    }

    #[tokio::test]
    async fn a_token_that_does_not_expire_schedules_nothing() {
        let now = Arc::new(Mutex::new(SystemTime::UNIX_EPOCH + secs(1_000)));
        let (mut renewal, mut rx) = renewal_at(now);
        renewal.installed(None);
        assert!(renewal.pending.is_none());
        assert!(!renewal.is_newer(None));
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn an_attempt_is_made_before_the_credential_expires() {
        let start = SystemTime::UNIX_EPOCH + secs(1_000);
        let now = Arc::new(Mutex::new(start));
        let (mut renewal, mut rx) = renewal_at(now);
        renewal.installed(Some(start + secs(60)));

        tokio::time::sleep(secs(44)).await;
        assert!(rx.try_recv().is_err(), "too early");
        // The margin of 15 s ends at 45 s, and the attempt is within the second half of it.
        tokio::time::sleep(secs(10)).await;
        assert!(matches!(rx.try_recv(), Ok(SessionMessage::RenewCredential)));
    }

    #[tokio::test(start_paused = true)]
    async fn installing_a_credential_replaces_the_pending_attempt() {
        let start = SystemTime::UNIX_EPOCH + secs(1_000);
        let now = Arc::new(Mutex::new(start));
        let (mut renewal, mut rx) = renewal_at(now);
        renewal.installed(Some(start + secs(60)));
        renewal.installed(Some(start + secs(600)));

        tokio::time::sleep(secs(100)).await;
        assert!(rx.try_recv().is_err(), "the first attempt was cancelled");
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_attempt_is_retried() {
        let start = SystemTime::UNIX_EPOCH + secs(1_000);
        let now = Arc::new(Mutex::new(start));
        let (mut renewal, mut rx) = renewal_at(now);
        renewal.installed(Some(start + secs(60)));
        tokio::time::sleep(secs(55)).await;
        assert!(rx.try_recv().is_ok());

        renewal.retry();
        tokio::time::sleep(retry_after(secs(60)) + secs(1)).await;
        assert!(rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn only_a_later_token_is_worth_installing() {
        let start = SystemTime::UNIX_EPOCH + secs(1_000);
        let now = Arc::new(Mutex::new(start));
        let (mut renewal, _rx) = renewal_at(now.clone());
        renewal.installed(Some(start + secs(60)));

        // Same token, a later one, one that is already over.
        assert!(!renewal.is_newer(Some(start + secs(60))));
        assert!(renewal.is_newer(Some(start + secs(90))));
        *now.lock() = start + secs(100);
        assert!(!renewal.is_newer(Some(start + secs(90))));

        // With the installed expiry unknown, any live token is newer.
        renewal.unknown(Some(start + secs(500)));
        assert!(renewal.is_newer(Some(start + secs(500))));
        assert!(!renewal.is_newer(None));
    }

    #[tokio::test]
    async fn an_expired_credential_is_not_renewed_in_a_loop() {
        let start = SystemTime::UNIX_EPOCH + secs(1_000);
        let now = Arc::new(Mutex::new(start));
        let (mut renewal, _rx) = renewal_at(now);
        renewal.installed(Some(start - secs(1)));
        assert!(renewal.pending.is_none());
    }
}
