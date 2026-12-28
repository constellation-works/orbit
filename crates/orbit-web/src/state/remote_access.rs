//! Remote access through trusted hosts: the policy the Host gate applies, and
//! what it saw since this server started (Observe › Fleet › Remote access).
//!
//! Everything here is in memory and resets on restart. Only requests whose
//! Host is a trusted host are recorded; the loopback path never reaches the
//! tracker. Memory is bounded: at most [`MAX_DEVICES`] devices and
//! [`MAX_REFUSAL_KEYS`] refusal keys, each with a bounded number of time
//! buckets: one per second over the request window, one per minute over the
//! refusal window. A bucket stays counted until it has wholly left its
//! window, so an event is never dropped before the window it is reported for
//! has passed, and is kept at most one bucket width longer.

use axum::body::{Body, Bytes};
use axum::response::Response;
use chrono::{DateTime, Utc};
use hyper::body::Frame;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use super::TrustedHosts;

/// Devices kept in the connections table; the least recently seen goes first.
const MAX_DEVICES: usize = 64;

/// Distinct (reason, attempted login) refusal keys kept; further unlisted
/// logins are counted without the login.
pub(crate) const MAX_REFUSAL_KEYS: usize = 64;

/// How long a device stays listed after its last request.
const DEVICE_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// The "active" window: requests per device and active devices.
pub(crate) const ACTIVE_WINDOW_MINUTES: i64 = 15;

/// The refusal window.
pub(crate) const REFUSAL_WINDOW_HOURS: i64 = 24;

/// Request counts: one bucket per second, at most 901 per device.
const REQUEST_WINDOW: Window = Window {
    bucket_secs: 1,
    span_secs: ACTIVE_WINDOW_MINUTES * 60,
};

/// Refusal counts: one bucket per minute, at most 1,441 per refusal key.
const REFUSAL_WINDOW: Window = Window {
    bucket_secs: 60,
    span_secs: REFUSAL_WINDOW_HOURS * 3600,
};

/// Longest attempted login kept with an unlisted-login refusal.
const MAX_LOGIN_CHARS: usize = 128;

/// `tailscale whois` probes the server runs at once, across every request.
/// A device past the limit waits for a later poll.
const WHOIS_PROBES: usize = 8;

/// Why a request on the trusted-host path was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RefusalReason {
    /// No `Tailscale-User-Login`: Funnel, a tagged device, or not via Serve.
    NoIdentity,
    /// More than one `Tailscale-User-Login`, or one that is not text.
    InvalidIdentity,
    /// A login not in `machine.web.trusted_logins`.
    UnlistedLogin,
    /// `Origin` missing on an unsafe method, repeated, or not `https://<host>`.
    OriginMismatch,
    /// A browser `Sec-Fetch-Site` other than `same-origin` or `none`.
    SecFetchSite,
}

/// Marks a request the router dispatches to itself (the host forward's
/// local answer), so the gate does not record it a second time.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AlreadyRecorded;

/// The trusted-host policy and the remote-access activity seen under it.
#[derive(Debug, Default)]
pub(crate) struct RemoteAccess {
    policy: TrustedHosts,
    /// Whether the policy came from `machine.web.*` at serve start (false for
    /// the embedded entry point, which admits loopback only).
    from_config: bool,
    /// The bound listener address and when serving began, set once after the bind.
    bound: OnceLock<(SocketAddr, DateTime<Utc>)>,
    activity: Mutex<Activity>,
    tailscale: Mutex<TailscaleCache>,
}

impl RemoteAccess {
    /// `orbit web serve`'s policy, read from `machine.web.*` at start.
    pub(crate) fn from_config(policy: TrustedHosts) -> Self {
        Self {
            policy,
            from_config: true,
            ..Self::default()
        }
    }

    pub(crate) fn trusted_hosts(&self) -> &TrustedHosts {
        &self.policy
    }

    pub(crate) fn is_from_config(&self) -> bool {
        self.from_config
    }

    /// Record the address the server bound, once, after the bind; tracking
    /// counts from then.
    pub(crate) fn set_bound_addr(&self, addr: SocketAddr) {
        let _ = self.bound.set((addr, Utc::now()));
    }

    /// The listener address, so a Serve target can be matched by family as
    /// well as port.
    pub(crate) fn bound_addr(&self) -> Option<SocketAddr> {
        self.bound.get().map(|(addr, _)| *addr)
    }

    pub(crate) fn bound_port(&self) -> Option<u16> {
        self.bound_addr().map(|addr| addr.port())
    }

    /// When this server started tracking, if it has bound.
    pub(crate) fn tracking_since(&self) -> Option<DateTime<Utc>> {
        self.bound.get().map(|(_, at)| *at)
    }

    /// Count one admitted trusted-host request from `device` as `login`.
    pub(crate) fn record_admitted(&self, device: Option<IpAddr>, login: &str) {
        self.record_admitted_at(device, login, Utc::now());
    }

    /// [`Self::record_admitted`] as of `now`.
    pub(crate) fn record_admitted_at(
        &self,
        device: Option<IpAddr>,
        login: &str,
        now: DateTime<Utc>,
    ) {
        self.activity().admit(device_key(device), login, now);
    }

    /// Count one open live stream for `device` until the guard drops.
    /// Returns `None` when every [`MAX_DEVICES`] slot already holds an open
    /// stream and `device` is not among them.
    pub(crate) fn open_stream(
        self: &Arc<Self>,
        device: Option<IpAddr>,
        login: &str,
    ) -> Option<StreamGuard> {
        self.open_stream_at(device, login, Utc::now())
    }

    /// [`Self::open_stream`] as of `now`.
    pub(crate) fn open_stream_at(
        self: &Arc<Self>,
        device: Option<IpAddr>,
        login: &str,
        now: DateTime<Utc>,
    ) -> Option<StreamGuard> {
        let key = device_key(device);
        let generation = self.activity().open_stream(key.clone(), login, now)?;
        Some(StreamGuard {
            access: Arc::clone(self),
            device: key,
            generation,
        })
    }

    /// Count one refused trusted-host request. `login` is kept only for an
    /// unlisted login, truncated and stripped of control characters.
    pub(crate) fn record_refused(&self, reason: RefusalReason, login: Option<&str>) {
        self.record_refused_at(reason, login, Utc::now());
    }

    /// [`Self::record_refused`] as of `now`.
    pub(crate) fn record_refused_at(
        &self,
        reason: RefusalReason,
        login: Option<&str>,
        now: DateTime<Utc>,
    ) {
        let login = (reason == RefusalReason::UnlistedLogin)
            .then_some(login)
            .flatten()
            .map(|login| {
                login
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(MAX_LOGIN_CHARS)
                    .collect::<String>()
            });
        self.activity().refuse(reason, login, now);
    }

    /// The tracker's current view, pruned to its windows.
    pub(crate) fn snapshot(&self) -> ActivitySnapshot {
        self.snapshot_at(Utc::now())
    }

    /// [`Self::snapshot`] as of `now`.
    pub(crate) fn snapshot_at(&self, now: DateTime<Utc>) -> ActivitySnapshot {
        self.activity().snapshot(now)
    }

    /// The `tailscale serve status` reading: a cached one younger than `ttl`,
    /// else the result of one `probe` that overlapping callers share. The
    /// cache lock is not held while the probe runs.
    pub(crate) fn serve_status_or_probe(
        &self,
        ttl: Duration,
        probe: impl FnOnce() -> TailscaleReading,
    ) -> TailscaleReading {
        let flight = {
            let mut cache = self.tailscale_cache();
            if let Some((at, reading)) = &cache.serve_status
                && at.elapsed() < ttl
            {
                return reading.clone();
            }
            Arc::clone(cache.serve_probe.get_or_insert_with(Arc::default))
        };
        let (started, reading) = flight.get_or_init(|| (Instant::now(), probe()));
        let mut cache = self.tailscale_cache();
        if cache
            .serve_probe
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &flight))
        {
            cache.serve_probe = None;
        }
        // A probe that started before the published one never replaces it.
        if cache
            .serve_status
            .as_ref()
            .is_none_or(|(at, _)| at < started)
        {
            cache.serve_status = Some((*started, reading.clone()));
        }
        reading.clone()
    }

    /// The `tailscale whois` reading for `ip`: a cached one younger than
    /// `ttl`, else the result of one `probe` that overlapping callers share.
    /// Waiting for a probe spends one of the caller's `budget`, whether it
    /// starts the probe or joins one in flight. Starting also needs a free
    /// slot among the [`WHOIS_PROBES`] the server runs at once. Cached
    /// readings cost nothing. `None` means no reading is available yet.
    pub(crate) fn whois_or_probe(
        &self,
        ip: IpAddr,
        ttl: Duration,
        budget: &mut usize,
        probe: impl FnOnce() -> TailscaleReading,
    ) -> Option<TailscaleReading> {
        let flight = {
            let mut cache = self.tailscale_cache();
            if let Some((at, reading)) = cache.whois.get(&ip)
                && at.elapsed() < ttl
            {
                return Some(reading.clone());
            }
            if *budget == 0 {
                return None;
            }
            let flight = match cache.whois_probes.get(&ip).map(Arc::clone) {
                Some(flight) => flight,
                None => {
                    if cache.whois_probes.len() >= WHOIS_PROBES {
                        return None;
                    }
                    let flight = Probe::default();
                    cache.whois_probes.insert(ip, Arc::clone(&flight));
                    flight
                }
            };
            *budget -= 1;
            flight
        };
        let (started, reading) = flight.get_or_init(|| (Instant::now(), probe()));
        let mut cache = self.tailscale_cache();
        if cache
            .whois_probes
            .get(&ip)
            .is_some_and(|current| Arc::ptr_eq(current, &flight))
        {
            cache.whois_probes.remove(&ip);
        }
        if cache.whois.get(&ip).is_none_or(|(at, _)| at < started) {
            if cache.whois.len() >= MAX_DEVICES && !cache.whois.contains_key(&ip) {
                cache.whois.clear();
            }
            cache.whois.insert(ip, (*started, reading.clone()));
        }
        Some(reading.clone())
    }

    fn activity(&self) -> std::sync::MutexGuard<'_, Activity> {
        self.activity.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn tailscale_cache(&self) -> std::sync::MutexGuard<'_, TailscaleCache> {
        self.tailscale
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

/// One `tailscale` CLI reading: its JSON output, or why there is none.
#[derive(Debug, Clone)]
pub(crate) enum TailscaleReading {
    Json(serde_json::Value),
    /// The `tailscale` binary is not on `PATH`.
    Missing,
    /// It ran and failed, timed out or printed something unreadable.
    Error(String),
}

/// A `tailscale` probe in flight. `OnceLock` runs its initializer once, so the
/// first caller runs the probe and overlapping callers wait for its result. The
/// reading carries the instant its probe started, which orders publication.
type Probe = Arc<OnceLock<(Instant, TailscaleReading)>>;

/// Published readings, each with the instant its probe started, and the probes
/// in flight.
#[derive(Debug, Default)]
struct TailscaleCache {
    serve_status: Option<(Instant, TailscaleReading)>,
    serve_probe: Option<Probe>,
    whois: HashMap<IpAddr, (Instant, TailscaleReading)>,
    whois_probes: HashMap<IpAddr, Probe>,
}

/// Decrements a device's open live streams when the response body ends.
pub(crate) struct StreamGuard {
    access: Arc<RemoteAccess>,
    device: String,
    generation: u64,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if let Some(entry) = self.access.activity().devices.get_mut(&self.device)
            && entry.generation == self.generation
        {
            entry.open_streams = entry.open_streams.saturating_sub(1);
        }
    }
}

#[derive(Debug, Default)]
struct Activity {
    next_generation: u64,
    devices: HashMap<String, Device>,
    refusals: HashMap<(RefusalReason, Option<String>), Refusals>,
}

impl Activity {
    fn ensure_device(
        &mut self,
        key: String,
        login: &str,
        now: DateTime<Utc>,
    ) -> Option<&mut Device> {
        if !self.devices.contains_key(&key) && self.devices.len() >= MAX_DEVICES {
            // Never evict a device with an open stream: its guard still counts it.
            let oldest = self
                .devices
                .iter()
                .filter(|(_, device)| device.open_streams == 0)
                .min_by_key(|(_, device)| device.last_seen)
                .map(|(key, _)| key.clone())?;
            self.devices.remove(&oldest);
        }
        let next_generation = &mut self.next_generation;
        let device = self.devices.entry(key).or_insert_with(|| {
            *next_generation += 1;
            Device {
                generation: *next_generation,
                login: login.to_string(),
                login_at: None,
                open_streams: 0,
                requests: VecDeque::new(),
                last_seen: now,
            }
        });
        Some(device)
    }

    fn admit(&mut self, key: String, login: &str, now: DateTime<Utc>) {
        let Some(device) = self.ensure_device(key, login, now) else {
            return;
        };
        // A late older admission is counted, while login tracks the newest
        // admission even if a stream advanced last_seen first.
        if device.login_at.is_none_or(|at| now >= at) {
            login.clone_into(&mut device.login);
            device.login_at = Some(now);
        }
        device.last_seen = device.last_seen.max(now);
        bump(&mut device.requests, REQUEST_WINDOW, now.timestamp());
    }

    fn open_stream(&mut self, key: String, login: &str, now: DateTime<Utc>) -> Option<u64> {
        let device = self.ensure_device(key, login, now)?;
        device.open_streams = device.open_streams.checked_add(1)?;
        device.last_seen = device.last_seen.max(now);
        Some(device.generation)
    }

    fn refuse(&mut self, reason: RefusalReason, login: Option<String>, now: DateTime<Utc>) {
        let at = now.timestamp();
        let mut key = (reason, login);
        let mut folded_into_key: Option<Refusals> = None;
        if !self.refusals.contains_key(&key) && self.refusals.len() >= MAX_REFUSAL_KEYS {
            key.1 = None;
            if !self.refusals.contains_key(&key) && self.refusals.len() >= MAX_REFUSAL_KEYS {
                // Evict the oldest login-specific bucket before inserting an
                // aggregate key so the table never grows past MAX_REFUSAL_KEYS.
                let oldest = self
                    .refusals
                    .iter()
                    .filter(|((_, login), _)| login.is_some())
                    .min_by_key(|(_, entry)| entry.last_at)
                    .or_else(|| self.refusals.iter().min_by_key(|(_, entry)| entry.last_at))
                    .map(|(k, _)| k.clone());
                let Some(oldest) = oldest else {
                    return;
                };
                // If this reason has no aggregate yet, fold two login keys
                // into one: one slot for the aggregate and one for the new
                // reason. Only unlisted logins have login-specific keys.
                let aggregate = (oldest.0, None);
                if oldest.0 != key.0 && !self.refusals.contains_key(&aggregate) {
                    let second = self
                        .refusals
                        .iter()
                        .filter(|(candidate, _)| {
                            candidate.0 == oldest.0
                                && candidate.1.is_some()
                                && **candidate != oldest
                        })
                        .min_by_key(|(_, entry)| entry.last_at)
                        .map(|(candidate, _)| candidate.clone());
                    let Some(second) = second else {
                        return;
                    };
                    if let Some(mut folded) = self.refusals.remove(&second) {
                        if let Some(first) = self.refusals.remove(&oldest) {
                            merge_buckets(&mut folded.counts, &first.counts, REFUSAL_WINDOW, at);
                            folded.last_at = folded.last_at.max(first.last_at);
                        }
                        self.refusals.insert(aggregate, folded);
                    }
                } else if let Some(evicted) = self.refusals.remove(&oldest) {
                    if oldest.0 == key.0 {
                        folded_into_key = Some(evicted);
                    } else if let Some(overflow) = self.refusals.get_mut(&(oldest.0, None)) {
                        merge_buckets(&mut overflow.counts, &evicted.counts, REFUSAL_WINDOW, at);
                        overflow.last_at = overflow.last_at.max(evicted.last_at);
                    }
                }
            }
        }
        let entry = self.refusals.entry(key).or_insert_with(|| Refusals {
            counts: VecDeque::new(),
            last_at: now,
        });
        if let Some(evicted) = folded_into_key {
            merge_buckets(&mut entry.counts, &evicted.counts, REFUSAL_WINDOW, at);
            entry.last_at = entry.last_at.max(evicted.last_at);
        }
        entry.last_at = entry.last_at.max(now);
        bump(&mut entry.counts, REFUSAL_WINDOW, at);
    }

    fn snapshot(&mut self, now: DateTime<Utc>) -> ActivitySnapshot {
        let at = now.timestamp();
        let retention = chrono::Duration::from_std(DEVICE_RETENTION).unwrap_or_default();
        self.devices
            .retain(|_, device| device.open_streams > 0 || now - device.last_seen < retention);
        let mut devices: Vec<DeviceSnapshot> = self
            .devices
            .iter_mut()
            .map(|(key, device)| {
                prune(&mut device.requests, REQUEST_WINDOW, at);
                DeviceSnapshot {
                    ip: (key != "unknown").then(|| key.clone()),
                    login: device.login.clone(),
                    open_streams: device.open_streams,
                    requests_15m: total(&device.requests),
                    last_seen: device.last_seen,
                }
            })
            .collect();
        devices.sort_by_key(|device| std::cmp::Reverse(device.last_seen));
        for entry in self.refusals.values_mut() {
            prune(&mut entry.counts, REFUSAL_WINDOW, at);
        }
        self.refusals.retain(|_, entry| !entry.counts.is_empty());
        let mut refusals: Vec<RefusalSnapshot> = self
            .refusals
            .iter()
            .map(|((reason, login), entry)| RefusalSnapshot {
                reason: *reason,
                login: login.clone(),
                count_24h: total(&entry.counts),
                last_at: entry.last_at,
            })
            .collect();
        refusals.sort_by(|a, b| (a.reason, &a.login).cmp(&(b.reason, &b.login)));
        ActivitySnapshot { devices, refusals }
    }
}

#[derive(Debug)]
struct Device {
    generation: u64,
    login: String,
    /// Timestamp of the latest admitted request that set `login`, if any.
    login_at: Option<DateTime<Utc>>,
    open_streams: u32,
    /// (second since epoch, requests) over [`REQUEST_WINDOW`].
    requests: VecDeque<(i64, u64)>,
    last_seen: DateTime<Utc>,
}

/// Devices and refusals as the endpoint reports them.
#[derive(Debug, Serialize)]
pub(crate) struct ActivitySnapshot {
    pub(crate) devices: Vec<DeviceSnapshot>,
    pub(crate) refusals: Vec<RefusalSnapshot>,
}

impl ActivitySnapshot {
    /// Devices with a request in the request window or an open stream.
    pub(crate) fn active_devices(&self) -> usize {
        self.devices
            .iter()
            .filter(|device| device.requests_15m > 0 || device.open_streams > 0)
            .count()
    }
}

#[derive(Debug)]
struct Refusals {
    /// (minute since epoch, refusals) over [`REFUSAL_WINDOW`].
    counts: VecDeque<(i64, u64)>,
    last_at: DateTime<Utc>,
}

/// A rolling window counted in fixed-width buckets of unix time.
#[derive(Debug, Clone, Copy)]
struct Window {
    /// Seconds one bucket covers.
    bucket_secs: i64,
    /// Seconds the window reaches back from now.
    span_secs: i64,
}

impl Window {
    /// The bucket holding the unix time `at`.
    fn slot(self, at: i64) -> i64 {
        at.div_euclid(self.bucket_secs)
    }

    /// Whether any part of bucket `slot` is still inside the window ending at
    /// `now`. A bucket is dropped only once all of it is older than the
    /// window, so a count never drops early.
    fn is_live(self, slot: i64, now: i64) -> bool {
        slot.saturating_add(1).saturating_mul(self.bucket_secs) > now.saturating_sub(self.span_secs)
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct DeviceSnapshot {
    /// The tailnet IP Serve forwarded for, or null when it sent none.
    pub(crate) ip: Option<String>,
    pub(crate) login: String,
    pub(crate) open_streams: u32,
    pub(crate) requests_15m: u64,
    pub(crate) last_seen: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub(crate) struct RefusalSnapshot {
    pub(crate) reason: RefusalReason,
    /// The attempted login, for an unlisted login only.
    pub(crate) login: Option<String>,
    pub(crate) count_24h: u64,
    pub(crate) last_at: DateTime<Utc>,
}

/// A response body that holds a permit guard until the body ends.
///
/// The guard has no pin-sensitive operations and is never projected as
/// pinned; it is dropped when the stream completes, fails, or reports
/// end-of-stream. Generic over the guard, so it has no code specific to the
/// dashboard origin gate's remote-access streams.
struct AllowanceBody<G> {
    body: Body,
    guard: Option<G>,
}

// The guard has no pin-sensitive operations and is never projected as pinned.
impl<G> Unpin for AllowanceBody<G> {}

impl<G: Send + 'static> hyper::body::Body for AllowanceBody<G> {
    type Data = Bytes;

    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let this = self.get_mut();
        let frame = Pin::new(&mut this.body).poll_frame(cx);
        if matches!(&frame, Poll::Ready(None | Some(Err(_)))) || this.body.is_end_stream() {
            this.guard.take();
        }
        frame
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.body.size_hint()
    }
}

/// The connections table key: the device's tailnet IP, or `unknown` when
/// Serve's `X-Forwarded-For` is absent or unreadable.
fn device_key(device: Option<IpAddr>) -> String {
    device.map_or_else(|| "unknown".to_string(), |ip| ip.to_string())
}

/// Add one to the bucket holding `now` and drop buckets that left the window.
///
/// Timestamps are sampled before the activity lock is taken, so they can
/// arrive out of order. Buckets stay sorted by slot, so [`prune`] can stop at
/// its first live bucket. A late event is counted against the newest bucket's
/// window and dropped when it is already outside it.
fn bump(buckets: &mut VecDeque<(i64, u64)>, window: Window, now: i64) {
    let slot = window.slot(now);
    let newest = buckets.back().map_or(slot, |(last, _)| (*last).max(slot));
    let reference = now.max(newest.saturating_mul(window.bucket_secs));
    if window.is_live(slot, reference) {
        let after = buckets.partition_point(|(at, _)| *at < slot);
        match buckets.get_mut(after) {
            Some((at, count)) if *at == slot => *count += 1,
            _ => buckets.insert(after, (slot, 1)),
        }
    }
    prune(buckets, window, reference);
}

fn prune(buckets: &mut VecDeque<(i64, u64)>, window: Window, now: i64) {
    while buckets
        .front()
        .is_some_and(|(at, _)| !window.is_live(*at, now))
    {
        buckets.pop_front();
    }
}

fn merge_buckets(
    target: &mut VecDeque<(i64, u64)>,
    extra: &VecDeque<(i64, u64)>,
    window: Window,
    now: i64,
) {
    let merged = target
        .iter()
        .chain(extra.iter())
        .filter(|(at, _)| window.is_live(*at, now))
        .fold(BTreeMap::new(), |mut acc, (at, count)| {
            *acc.entry(*at).or_insert(0) += *count;
            acc
        });
    target.clear();
    target.extend(merged);
}

fn total(buckets: &VecDeque<(i64, u64)>) -> u64 {
    buckets.iter().map(|(_, count)| count).sum()
}

/// Hold `guard` until `response`'s body ends, then drop it.
pub(crate) fn retain_response_allowance<G: Send + 'static>(
    response: Response,
    guard: G,
) -> Response {
    response.map(|body| {
        Body::new(AllowanceBody {
            body,
            guard: Some(guard),
        })
    })
}
