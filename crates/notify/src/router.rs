//! [`NotificationRouter`] — fans one [`Notification`] to the right
//! [`Notifier`]s based on severity thresholds, suppressing duplicates within
//! a configurable time window.

use std::collections::HashMap;
use std::sync::Mutex;

use bot_core::clock::{Clock, Timestamp};
use chrono::TimeDelta;

use crate::notifier::{Notification, Notifier, NotifyError, Severity};

/// A pairing of a [`Notifier`] with the minimum [`Severity`] it accepts.
/// Notifications below `min_severity` are silently dropped for this route.
pub struct Route {
    /// The notifier to deliver to if the severity threshold is met.
    pub notifier: Box<dyn Notifier>,
    /// Minimum severity required to deliver to `notifier`. Notifications with
    /// `severity >= min_severity` pass through; others are dropped for this
    /// route. Delivery order across matching routes follows `Vec` order —
    /// routes are sequence-ordered for delivery, not priority-ordered for
    /// short-circuiting.
    pub min_severity: Severity,
}

/// Fans a single [`Notification`] to multiple [`Notifier`]s based on per-route
/// severity thresholds, suppressing duplicate notifications within a
/// configurable time window.
///
/// **Severity routing:** each [`Route`] has a `min_severity` floor. A
/// notification only reaches a route if `notification.severity >= min_severity`.
///
/// **Deduplication:** within `dedup_window`, a notification with the same
/// [`dedup key`](Notification::dedup_key) is delivered at most once across all
/// routes — but *only* if at least one route actually delivered it successfully.
/// A failed send does not count as a delivery: the dedup state is committed
/// only on success so that a transport error never silently suppresses a
/// subsequent attempt. After the window elapses the notification is eligible
/// again. The dedup key includes severity, so an INFO and an ERROR with the
/// same message are considered distinct events.
///
/// **Clock injection:** the router uses a [`Clock`] (typically [`bot_core::clock::FakeClock`]
/// in tests, a real system clock in production) to evaluate the dedup window,
/// keeping it deterministically testable.
pub struct NotificationRouter<C: Clock> {
    routes: Vec<Route>,
    dedup_window: TimeDelta,
    clock: C,
    /// Maps each dedup key to the [`Timestamp`] it was last *successfully* delivered.
    /// A key is absent if the notification has never been delivered, or if all
    /// prior sends for it failed (so it remains eligible for the next attempt).
    recent: Mutex<HashMap<(Severity, String), Timestamp>>,
}

impl<C: Clock> NotificationRouter<C> {
    /// Creates a router.
    ///
    /// # Arguments
    /// * `routes` — ordered list of (notifier, min-severity) pairs. All
    ///   matching routes receive the notification; order is delivery sequence,
    ///   not priority.
    /// * `dedup_window` — how long after a *successful* delivery to suppress
    ///   identical re-deliveries. Must be non-negative; negative windows are
    ///   effectively zero (all notifications pass immediately).
    /// * `clock` — time source for dedup window evaluation; inject
    ///   [`bot_core::clock::FakeClock`] in tests.
    pub fn new(routes: Vec<Route>, dedup_window: TimeDelta, clock: C) -> Self {
        NotificationRouter {
            routes,
            dedup_window,
            clock,
            recent: Mutex::new(HashMap::new()),
        }
    }

    /// Returns a reference to the injected [`Clock`].
    ///
    /// # Returns
    /// A shared reference to the clock implementation `&C`.
    pub fn clock(&self) -> &C {
        &self.clock
    }

    /// Routes `notification` to all matching channels, applying severity
    /// filtering and deduplication.
    ///
    /// # Returns
    /// One `Result` per route that passed the severity threshold, in route
    /// order. Routes that were below the severity threshold contribute no
    /// entry. If the notification is suppressed by dedup, returns an empty
    /// `Vec` without contacting any notifier.
    ///
    /// # Errors
    /// Each element may be [`NotifyError::Send`] if the underlying transport
    /// failed. A notification whose every route fails is **not** recorded in
    /// the dedup state — the next identical call is still eligible, so a
    /// transport outage never silently black-holes future alerts.
    pub async fn route(&self, notification: &Notification) -> Vec<Result<(), NotifyError>> {
        let key = notification.dedup_key();
        let now = self.clock.now();

        // Atomically check and reserve the dedup slot under lock to prevent concurrent TOCTOU races.
        // Lock is released before any `.await`.
        let prev_sent = {
            let mut recent = self.recent.lock().unwrap();
            if let Some(&last_sent) = recent.get(&key) {
                let elapsed = now - last_sent;
                if elapsed < self.dedup_window {
                    return vec![];
                }
            }
            // Tentatively reserve the slot and capture prior timestamp (if any)
            recent.insert(key.clone(), now)
        }; // lock released here, before any .await

        let mut results = vec![];
        for route in &self.routes {
            if notification.severity >= route.min_severity {
                results.push(route.notifier.send(notification).await);
            }
        }

        // If every send failed (or there were no matching routes), restore the previous state
        // so a transport outage does not suppress future retry attempts, while preserving
        // historical timestamps if a prior notification had been successfully sent.
        if results.is_empty() || results.iter().all(|r| r.is_err()) {
            let mut recent = self.recent.lock().unwrap();
            match prev_sent {
                Some(prev) => {
                    recent.insert(key, prev);
                }
                None => {
                    recent.remove(&key);
                }
            }
        }

        results
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use async_trait::async_trait;
    use bot_core::clock::{Clock, FakeClock, Timestamp};
    use chrono::{TimeDelta, TimeZone, Utc};

    use crate::notifier::{
        Channel, Notification, NotificationKind, Notifier, NotifyError, Severity,
    };
    use crate::router::{NotificationRouter, Route};
    use crate::spy::SpyNotifier;

    /// A test clock with interior mutability so the test can advance or rewind
    /// it while the router holds a clone of the same clock. `FakeClock` owns
    /// its timestamp and cannot be advanced from outside once moved, so this
    /// wrapper fills the gap for tests that exercise the dedup window.
    #[derive(Clone)]
    struct TestClock(Arc<Mutex<Timestamp>>);

    impl TestClock {
        fn at(ts: Timestamp) -> Self {
            TestClock(Arc::new(Mutex::new(ts)))
        }
        fn set(&self, ts: Timestamp) {
            *self.0.lock().unwrap() = ts;
        }
    }

    impl Clock for TestClock {
        fn now(&self) -> Timestamp {
            *self.0.lock().unwrap()
        }
    }

    /// A notifier that always returns a send error, for testing that a failed
    /// delivery does not commit the dedup state.
    struct FailingNotifier;

    #[async_trait]
    impl Notifier for FailingNotifier {
        async fn send(&self, _: &Notification) -> Result<(), NotifyError> {
            Err(NotifyError::Send("simulated transport failure".to_string()))
        }
        fn channel(&self) -> Channel {
            Channel::Telegram
        }
    }

    fn ts(secs: i64) -> Timestamp {
        Timestamp::from_utc(
            Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0)
                .unwrap()
                .checked_add_signed(chrono::TimeDelta::seconds(secs))
                .unwrap(),
        )
    }

    fn start_clock() -> FakeClock {
        FakeClock::new(ts(0))
    }

    fn system(sev: Severity, msg: &str) -> Notification {
        Notification {
            severity: sev,
            kind: NotificationKind::System(msg.to_string()),
        }
    }

    /// Test 10a (blueprint §6): routing an ERROR sends to both Telegram (INFO+)
    /// and Email (ERROR+) spies — exactly one call each, no double-delivery.
    /// Also verifies the returned Vec has two Ok results (M2).
    #[tokio::test]
    async fn error_routes_to_both_channels() {
        let telegram = SpyNotifier::new(Channel::Telegram);
        let email = SpyNotifier::new(Channel::Email);
        let routes = vec![
            Route {
                notifier: Box::new(telegram.clone()),
                min_severity: Severity::Info,
            },
            Route {
                notifier: Box::new(email.clone()),
                min_severity: Severity::Error,
            },
        ];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), start_clock());

        let results = router.route(&system(Severity::Error, "disk full")).await;

        assert_eq!(results.len(), 2, "both routes should produce a result");
        assert!(results[0].is_ok(), "Telegram result should be Ok");
        assert!(results[1].is_ok(), "Email result should be Ok");
        assert_eq!(telegram.calls().len(), 1, "Telegram should receive ERROR");
        assert_eq!(email.calls().len(), 1, "Email should receive ERROR");
    }

    /// Test 10b (blueprint §6): routing an INFO sends only to Telegram (INFO+);
    /// Email (ERROR+) receives nothing. Verifies the returned Vec has one entry.
    #[tokio::test]
    async fn info_routes_to_telegram_only() {
        let telegram = SpyNotifier::new(Channel::Telegram);
        let email = SpyNotifier::new(Channel::Email);
        let routes = vec![
            Route {
                notifier: Box::new(telegram.clone()),
                min_severity: Severity::Info,
            },
            Route {
                notifier: Box::new(email.clone()),
                min_severity: Severity::Error,
            },
        ];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), start_clock());

        let results = router.route(&system(Severity::Info, "signal fired")).await;

        assert_eq!(results.len(), 1, "only Telegram should produce a result");
        assert!(results[0].is_ok());
        assert_eq!(telegram.calls().len(), 1, "Telegram should receive INFO");
        assert_eq!(email.calls().len(), 0, "Email must not receive INFO");
    }

    /// Routing a WARN to a Warn+ channel fires; routing below the threshold
    /// does not — confirms the >= boundary for non-boundary severity levels.
    #[tokio::test]
    async fn severity_boundary_warn_threshold() {
        let spy = SpyNotifier::new(Channel::Telegram);
        let routes = vec![Route {
            notifier: Box::new(spy.clone()),
            min_severity: Severity::Warn,
        }];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), start_clock());

        let below = router
            .route(&system(Severity::Info, "below threshold"))
            .await;
        assert!(
            below.is_empty(),
            "Info must not pass a Warn+ route (empty result)"
        );
        assert_eq!(spy.calls().len(), 0, "Info must not pass a Warn+ route");

        router.route(&system(Severity::Warn, "at threshold")).await;
        assert_eq!(spy.calls().len(), 1, "Warn must pass a Warn+ route");
    }

    /// Test 11 (blueprint §6): the same notification fired 5× within the
    /// dedup window reaches the spy exactly once. Verifies suppression returns
    /// an empty Vec (M2).
    #[tokio::test]
    async fn dedup_suppresses_repeated_alert_within_window() {
        let spy = SpyNotifier::new(Channel::Telegram);
        let routes = vec![Route {
            notifier: Box::new(spy.clone()),
            min_severity: Severity::Info,
        }];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), start_clock());

        let alert = system(Severity::Info, "the same alert");
        let first = router.route(&alert).await;
        assert_eq!(first.len(), 1, "first delivery should produce a result");

        for _ in 0..4 {
            let suppressed = router.route(&alert).await;
            assert!(
                suppressed.is_empty(),
                "duplicate within window must return empty Vec"
            );
        }
        assert_eq!(
            spy.calls().len(),
            1,
            "dedup must suppress 4 of 5 identical alerts within the window"
        );
    }

    /// Two different System messages are treated as distinct events and both
    /// reach the spy, even within the window — dedup is not "silence everything."
    #[tokio::test]
    async fn different_messages_are_not_deduped() {
        let spy = SpyNotifier::new(Channel::Telegram);
        let routes = vec![Route {
            notifier: Box::new(spy.clone()),
            min_severity: Severity::Info,
        }];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), start_clock());

        router.route(&system(Severity::Info, "alert A")).await;
        router.route(&system(Severity::Info, "alert B")).await;

        assert_eq!(
            spy.calls().len(),
            2,
            "distinct messages must both be delivered"
        );
    }

    /// An INFO and an ERROR with the same message are treated as distinct events
    /// because severity is part of the dedup key.
    #[tokio::test]
    async fn same_message_different_severity_not_deduped() {
        let spy = SpyNotifier::new(Channel::Telegram);
        let routes = vec![Route {
            notifier: Box::new(spy.clone()),
            min_severity: Severity::Debug,
        }];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), start_clock());

        router.route(&system(Severity::Info, "event")).await;
        router.route(&system(Severity::Error, "event")).await;

        assert_eq!(
            spy.calls().len(),
            2,
            "same message at different severities must both be delivered"
        );
    }

    /// Dedup is per-key, not a global suppression gate — a unique second key
    /// passes through even while the first key is still within its window.
    #[tokio::test]
    async fn dedup_is_per_key_not_global_suppression() {
        let spy = SpyNotifier::new(Channel::Telegram);
        let routes = vec![Route {
            notifier: Box::new(spy.clone()),
            min_severity: Severity::Info,
        }];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), start_clock());

        router.route(&system(Severity::Info, "repeated")).await;
        router.route(&system(Severity::Info, "repeated")).await; // suppressed
        router.route(&system(Severity::Info, "unique")).await; // different key, must pass

        assert_eq!(
            spy.calls().len(),
            2,
            "unique second key must bypass dedup for the repeated one"
        );
    }

    /// H1 fix: a failed send must not commit the dedup state. Without the fix,
    /// the second route attempt would be suppressed because the first (failed)
    /// delivery already wrote to the dedup map.
    #[tokio::test]
    async fn failed_send_does_not_commit_dedup_state() {
        let routes = vec![Route {
            notifier: Box::new(FailingNotifier),
            min_severity: Severity::Info,
        }];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), start_clock());

        let alert = system(Severity::Info, "urgent alert");

        let first = router.route(&alert).await;
        assert_eq!(first.len(), 1);
        assert!(first[0].is_err(), "first send should fail");

        let second = router.route(&alert).await;
        assert_eq!(
            second.len(),
            1,
            "second attempt must not be suppressed after a failed first delivery"
        );
        assert!(second[0].is_err());
    }

    /// H2: after the dedup window expires, the same alert fires again.
    /// Uses `TestClock` to control time from outside the router.
    #[tokio::test]
    async fn dedup_allows_redelivery_after_window_expires() {
        let spy = SpyNotifier::new(Channel::Telegram);
        let clock = TestClock::at(ts(0));
        let routes = vec![Route {
            notifier: Box::new(spy.clone()),
            min_severity: Severity::Info,
        }];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), clock.clone());

        let alert = system(Severity::Info, "recurring alert");

        router.route(&alert).await;
        assert_eq!(spy.calls().len(), 1, "first delivery must succeed");

        clock.set(ts(30)); // 30 s in — still within window
        router.route(&alert).await;
        assert_eq!(spy.calls().len(), 1, "still within window, suppressed");

        clock.set(ts(60)); // exactly at window edge — elapsed == dedup_window → not suppressed
        router.route(&alert).await;
        assert_eq!(
            spy.calls().len(),
            2,
            "at exactly window duration, must re-deliver"
        );

        clock.set(ts(61)); // 1 s after the re-delivery at t=60 → within new window
        router.route(&alert).await;
        assert_eq!(
            spy.calls().len(),
            2,
            "within new window (since re-delivery at t=60), suppressed again"
        );
    }

    /// M1: a backward clock step (NTP correction or a stale `TestClock` value)
    /// is treated as within-window — not a reason to re-deliver.
    #[tokio::test]
    async fn backward_clock_does_not_cause_redelivery() {
        let spy = SpyNotifier::new(Channel::Telegram);
        let clock = TestClock::at(ts(100));
        let routes = vec![Route {
            notifier: Box::new(spy.clone()),
            min_severity: Severity::Info,
        }];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), clock.clone());

        let alert = system(Severity::Info, "alert");

        router.route(&alert).await;
        assert_eq!(spy.calls().len(), 1, "first delivery at t=100 must succeed");

        clock.set(ts(50)); // clock stepped backward to t=50 (elapsed = -50s < 60s → suppressed)
        router.route(&alert).await;
        assert_eq!(
            spy.calls().len(),
            1,
            "backward clock must not cause re-delivery"
        );
    }

    #[tokio::test]
    async fn multi_pair_signals_do_not_suppress_each_other() {
        use bot_core::market::{Pair, TradeRecommendation};
        use rust_decimal::Decimal;
        use signal::engine::{Signal, SignalReason};

        let spy = SpyNotifier::new(Channel::Telegram);
        let clock = TestClock::at(ts(100));
        let routes = vec![Route {
            notifier: Box::new(spy.clone()),
            min_severity: Severity::Info,
        }];
        let router = NotificationRouter::new(routes, TimeDelta::seconds(60), clock.clone());

        let signal_eth = Notification {
            severity: Severity::Info,
            kind: NotificationKind::Signal(Signal {
                pair: Pair::new("WETH/USDC"),
                price: Decimal::new(2000, 0),
                recommendation: TradeRecommendation::Buy,
                reason: SignalReason::Model { prob_up: None },
            }),
        };

        let signal_btc = Notification {
            severity: Severity::Info,
            kind: NotificationKind::Signal(Signal {
                pair: Pair::new("WBTC/USDC"),
                price: Decimal::new(60000, 0),
                recommendation: TradeRecommendation::Buy,
                reason: SignalReason::Model { prob_up: None },
            }),
        };

        router.route(&signal_eth).await;
        assert_eq!(spy.calls().len(), 1, "ETH signal delivered");

        // Simultaneous BTC signal must NOT be suppressed by ETH signal
        router.route(&signal_btc).await;
        assert_eq!(
            spy.calls().len(),
            2,
            "BTC signal must not be suppressed by ETH signal"
        );
    }

    #[tokio::test]
    async fn test_failed_route_restores_previous_dedup_timestamp() {
        struct FailingNotifier;
        #[async_trait]
        impl Notifier for FailingNotifier {
            async fn send(&self, _msg: &Notification) -> Result<(), NotifyError> {
                Err(NotifyError::Send("transport down".to_string()))
            }

            fn channel(&self) -> Channel {
                Channel::Telegram
            }
        }

        let spy = SpyNotifier::new(Channel::Telegram);
        let clock = TestClock::at(ts(100));
        let routes = vec![Route {
            notifier: Box::new(spy.clone()),
            min_severity: Severity::Info,
        }];
        let mut router = NotificationRouter::new(routes, TimeDelta::seconds(60), clock.clone());

        let notif = Notification {
            severity: Severity::Info,
            kind: NotificationKind::System("test alert".to_string()),
        };

        // 1. Initial send succeeds at t = 100
        let res = router.route(&notif).await;
        assert_eq!(res.len(), 1);
        assert!(res[0].is_ok());

        // 2. Fast forward clock to t = 170 (> 60s dedup window)
        clock.set(ts(170));

        // Switch route to a failing notifier to simulate transport outage
        router.routes = vec![Route {
            notifier: Box::new(FailingNotifier),
            min_severity: Severity::Info,
        }];

        // 3. Send fails at t = 170
        let res2 = router.route(&notif).await;
        assert_eq!(res2.len(), 1);
        assert!(res2[0].is_err());

        // The router should restore previous timestamp (t = 100).
        // If we set clock to t = 130 (< 60s from t = 100), it should be suppressed
        // instead of having its entire history erased.
        clock.set(ts(130));
        let res3 = router.route(&notif).await;
        assert!(
            res3.is_empty(),
            "Notification must be deduped against historical t=100 timestamp"
        );
    }
}
