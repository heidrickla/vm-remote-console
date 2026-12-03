//! Bounded, unauthenticated service-path probes for the selected console.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, task::JoinHandle};

const INTERVAL: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(3);
const STALE: Duration = Duration::from_secs(30);
const WINDOW: usize = 20;

#[derive(Clone)]
struct Target {
    host: String,
    port: u16,
    proxy: Option<mks::proxy::ProxyConfig>,
}
struct Sample {
    at: Instant,
    elapsed: Option<Duration>,
}
struct Pending {
    result: oneshot::Receiver<Option<Duration>>,
    task: JoinHandle<()>,
}
impl Drop for Pending {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Default)]
pub struct Monitor {
    target: Option<Target>,
    samples: VecDeque<Sample>,
    started: Option<Instant>,
    pending: Option<Pending>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rating {
    Measuring,
    Excellent,
    Good,
    Fair,
    Poor,
}
impl Rating {
    pub fn bars(self) -> usize {
        match self {
            Self::Measuring => 0,
            Self::Excellent => 4,
            Self::Good => 3,
            Self::Fair => 2,
            Self::Poor => 1,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Measuring => "Measuring",
            Self::Excellent => "Excellent",
            Self::Good => "Good",
            Self::Fair => "Fair",
            Self::Poor => "Poor",
        }
    }
}

pub struct Snapshot {
    pub rating: Rating,
    pub mean_ms: Option<f64>,
    pub variation_ms: f64,
    pub failed: usize,
    pub total: usize,
}

impl Monitor {
    pub fn set_target(&mut self, host: String, port: u16, proxy: Option<mks::proxy::ProxyConfig>) {
        *self = Self {
            target: Some(Target { host, port, proxy }),
            ..Default::default()
        };
    }
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn update(
        &mut self,
        runtime: &tokio::runtime::Handle,
        active: bool,
        connected: bool,
        now: Instant,
    ) {
        if !active || !connected {
            self.pending = None;
            if !connected {
                self.samples.clear();
                self.started = None;
            }
            return;
        }
        if let Some(pending) = &mut self.pending {
            match pending.result.try_recv() {
                Ok(elapsed) => {
                    self.record(now, elapsed);
                    self.pending = None;
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.record(now, None);
                    self.pending = None;
                }
                Err(oneshot::error::TryRecvError::Empty) => {}
            }
        }
        if self.pending.is_some()
            || self
                .started
                .is_some_and(|at| now.saturating_duration_since(at) < INTERVAL)
        {
            return;
        }
        let Some(target) = self.target.clone() else {
            return;
        };
        let (sender, result) = oneshot::channel();
        self.started = Some(now);
        let task = runtime.spawn(async move {
            let start = Instant::now();
            let elapsed = match tokio::time::timeout(
                TIMEOUT,
                mks::proxy::connect(target.proxy.as_ref(), &target.host, target.port),
            )
            .await
            {
                Ok(Ok(socket)) => {
                    drop(socket);
                    Some(start.elapsed())
                }
                _ => None,
            };
            let _ = sender.send(elapsed);
        });
        self.pending = Some(Pending { result, task });
    }
    fn record(&mut self, at: Instant, elapsed: Option<Duration>) {
        self.samples.push_back(Sample { at, elapsed });
        while self.samples.len() > WINDOW {
            self.samples.pop_front();
        }
    }
    pub fn snapshot(&self, now: Instant) -> Snapshot {
        let values: Vec<_> = self
            .samples
            .iter()
            .filter_map(|s| s.elapsed.map(|d| d.as_secs_f64() * 1000.0))
            .collect();
        let total = self.samples.len();
        let failed = total - values.len();
        let mean_ms =
            (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64);
        let variation_ms = if values.len() > 1 {
            values
                .windows(2)
                .map(|pair| (pair[1] - pair[0]).abs())
                .sum::<f64>()
                / (values.len() - 1) as f64
        } else {
            0.0
        };
        let rating = if self
            .samples
            .back()
            .is_none_or(|s| now.saturating_duration_since(s.at) > STALE)
        {
            Rating::Measuring
        } else if self.samples.back().is_some_and(|s| s.elapsed.is_none()) {
            Rating::Poor
        } else {
            rate(
                mean_ms.unwrap_or(f64::INFINITY),
                variation_ms,
                failed as f64 / total as f64,
            )
        };
        Snapshot {
            rating,
            mean_ms,
            variation_ms,
            failed,
            total,
        }
    }
}

fn rate(mean: f64, variation: f64, failure_fraction: f64) -> Rating {
    if mean <= 80.0 && variation <= 30.0 && failure_fraction == 0.0 {
        Rating::Excellent
    } else if mean <= 150.0 && variation <= 60.0 && failure_fraction <= 0.05 {
        Rating::Good
    } else if mean <= 300.0 && variation <= 100.0 && failure_fraction <= 0.10 {
        Rating::Fair
    } else {
        Rating::Poor
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quality_uses_the_worst_threshold_and_preserves_failure_history() {
        for (mean, variation, failed, expected) in [
            (80., 30., 0., Rating::Excellent),
            (81., 0., 0., Rating::Good),
            (1., 31., 0., Rating::Good),
            (150., 60., 0.05, Rating::Good),
            (151., 0., 0., Rating::Fair),
            (1., 61., 0., Rating::Fair),
            (1., 0., 0.051, Rating::Fair),
            (300., 100., 0.10, Rating::Fair),
            (301., 0., 0., Rating::Poor),
            (1., 101., 0., Rating::Poor),
            (1., 0., 0.101, Rating::Poor),
        ] {
            assert_eq!(rate(mean, variation, failed), expected);
        }
        let now = Instant::now();
        let mut monitor = Monitor::default();
        assert_eq!(monitor.snapshot(now).rating, Rating::Measuring);
        monitor.record(now, Some(Duration::from_millis(10)));
        monitor.record(now, None);
        assert_eq!(monitor.snapshot(now).rating, Rating::Poor);
        monitor.record(now, Some(Duration::from_millis(10)));
        assert_eq!(monitor.snapshot(now).rating, Rating::Poor);
        for _ in 0..20 {
            monitor.record(now, Some(Duration::from_millis(10)));
        }
        let result = monitor.snapshot(now);
        assert_eq!(
            (result.rating, result.total, result.failed),
            (Rating::Excellent, 20, 0)
        );
        assert_eq!(
            monitor
                .snapshot(now + STALE + Duration::from_secs(1))
                .rating,
            Rating::Measuring
        );
    }
    #[tokio::test]
    async fn probe_sends_no_guest_authentication_and_is_bounded_to_the_active_tab() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut monitor = Monitor::default();
        monitor.set_target(
            "127.0.0.1".into(),
            listener.local_addr().unwrap().port(),
            None,
        );
        let runtime = tokio::runtime::Handle::current();
        let now = Instant::now();
        monitor.update(&runtime, false, true, now);
        assert!(monitor.pending.is_none());
        monitor.update(&runtime, true, false, now);
        assert!(monitor.pending.is_none());
        monitor.update(&runtime, true, true, now);
        let mut socket = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap()
            .0;
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(2), socket.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert!(bytes.is_empty());
        tokio::time::timeout(Duration::from_secs(2), async {
            while monitor.samples.is_empty() {
                tokio::task::yield_now().await;
                monitor.update(&runtime, true, true, now);
            }
        })
        .await
        .unwrap();
        assert_eq!(
            (monitor.snapshot(now).total, monitor.snapshot(now).failed),
            (1, 0)
        );
        assert!(monitor.pending.is_none());
        monitor.update(&runtime, true, true, now + INTERVAL);
        let task = monitor.pending.as_ref().unwrap().task.abort_handle();
        monitor.update(&runtime, false, true, now + INTERVAL);
        tokio::task::yield_now().await;
        assert!(monitor.pending.is_none());
        assert!(task.is_finished());
        monitor.reset();
        assert_eq!(monitor.snapshot(now).rating, Rating::Measuring);
        assert!(monitor.target.is_none());
    }
}
