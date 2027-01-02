//! Process-local single-flight TTL cache keyed by runtime identity or host inputs.
//!
//! Every visible dashboard tab polls the same endpoints. Keying by the live
//! runtime plus a request key collapses overlapping polls into one compute,
//! and a runtime rebuild naturally starts a fresh cache namespace. Dashboard
//! memos use it: `/api/audit/summary` (keyed by the raw `since` window, so relative
//! cutoffs such as `24h` still hit, with at most 128 retained keys), audited plugin panel reads,
//! `/api/diagnostics/errors` (keyed by its time range and row limit), and
//! `/api/diagnostics/friction` (keyed by month and row limit), and
//! `/api/cost` (keyed by the canonical window), the workspace friction rates
//! the Frictions list and stats endpoints share within one poll (dropped by a
//! dashboard friction write), the awaited-approval read behind an open For you
//! card (keyed by task, with at most 128 retained keys), the Analytics Metrics trend
//! endpoints under `/api/diagnostics/` (`implement_one`, `completions`,
//! `defects`, `task_tokens`, `turns_to_edit`, `diff_stats` and
//! `delivery_friction`), and the codebase analytics scan behind
//! `/api/codebase/analytics` and the agent scorecard
//! scan behind `/api/agents/*` and the task riskiness model behind the task list
//! and detail, which cache typed facts rather than a response body. The agent
//! and codebase analytics scans and the riskiness model are served stale while
//! one background refresh replaces them. `/api/routines` uses a host namespace keyed
//! by definition and config stamps plus a token over the routine fire, cursor,
//! pause and automation rows instead of a selected runtime; a hit near expiry
//! starts one background recompute. It also carries a churn stamp (job runs,
//! task store) that never invalidates: a fresh entry whose stamp moved is still
//! served while one background recompute replaces it. Every
//! payload served from a memo reports its age in an `Age` header.

use axum::http::{HeaderName, header};
use orbit_common::OrbitError;
use orbit_common::observability::trace::carry_future;
use orbit_core::Core;
use serde_json::Value;
use std::collections::HashMap;
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

/// Freshness bound for the dashboard memos the 30 s poll reads: audit summary,
/// cost, diagnostics errors and diagnostics friction. A viewer's polls
/// land about 31 s apart (the interval plus the refresh's own duration), so
/// three poll intervals keep the second and third poll on the entry the first
/// one computed. A miss scans up to 50k audit rows plus stderr blobs, so a new
/// failure can stay hidden for up to this long; the `Age` header shows how old
/// the served payload is. The Analytics Metrics trend endpoints share this bound.
pub(crate) const DASHBOARD_POLL_MEMO_TTL: Duration = Duration::from_secs(90);

/// Freshness bound for the codebase analytics scan. A scan rereads the
/// bundles of tasks that changed since the last one (the rest come from the
/// store's derived task facts), and the rankings it feeds move over days, so
/// the 30 s dashboard poll must not repeat it.
pub(crate) const CODEBASE_ANALYTICS_TTL: Duration = Duration::from_secs(300);

/// How long past [`CODEBASE_ANALYTICS_TTL`] the analytics scan is still
/// served while one background refresh replaces it. A day covers a dashboard
/// left idle overnight; past it, a request waits for a scan rather than read
/// rankings that old.
pub(crate) const CODEBASE_ANALYTICS_STALE_LIMIT: Duration = Duration::from_secs(24 * 3600);

/// Freshness bound for the task riskiness model. A miss reads every task's
/// envelope and the history of tasks done in the regression window; the
/// regression rates it holds move over days, so the 30 s task poll reuses it.
pub(crate) const TASK_RISKINESS_TTL: Duration = Duration::from_secs(300);

/// How long past [`TASK_RISKINESS_TTL`] the riskiness model is still served
/// while one background refresh replaces it.
pub(crate) const TASK_RISKINESS_STALE_LIMIT: Duration = Duration::from_secs(24 * 3600);

/// Freshness bound for the agent scorecard scan. A miss reads the history
/// and comments of every task active in the last 90 days, and the rankings
/// move over days, so no role, window or detail change repeats it.
pub(crate) const AGENT_SCAN_TTL: Duration = Duration::from_secs(300);

/// How long past [`AGENT_SCAN_TTL`] a stale agent scan is still served while
/// one background refresh runs. Older than this, a request waits for a fresh
/// scan instead of reading hours-old rankings.
pub(crate) const AGENT_SCAN_STALE_LIMIT: Duration = Duration::from_secs(3600);

/// Freshness bound for a workspace's friction rates. The Frictions poll reads
/// the Open list, the Triaged list and Stats together, and each carries the
/// same workspace-wide rates; this is long enough for that cohort to share one
/// computation and far shorter than the 30 s poll, so the next ordinary
/// refresh recomputes. A dashboard friction write drops the entry at once.
pub(crate) const FRICTION_STATS_TTL: Duration = Duration::from_secs(2);

/// Freshness bound for what an open card says was checked about a held pull
/// request. A miss asks the forge for its required checks; the body carries the
/// time of that read, so a page opened again soon after states the same time.
pub(crate) const AWAITED_APPROVAL_TTL: Duration = Duration::from_secs(30);

/// A memoized body and how long ago it was computed.
pub(crate) struct Served<V> {
    pub(crate) body: Arc<V>,
    /// Time since `body` was computed, read when it was served. Zero on a miss.
    pub(crate) age: Duration,
}

impl<V> Served<V> {
    /// `Age` header (RFC 9111 section 5.1) in whole seconds. A header rather
    /// than a body field because the friction payload is a bare JSON array.
    pub(crate) fn age_header(&self) -> [(HeaderName, String); 1] {
        [(header::AGE, self.age.as_secs().to_string())]
    }
}

/// Host-wide cache key: selection does not restrict the host's routine list.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct RoutineMemoKey {
    inputs: Vec<(PathBuf, Option<(SystemTime, u64)>)>,
    /// Routine fire, cursor, pause and automation rows in the shared audit
    /// database. Not the database's file stamp, which every unrelated audit
    /// write moves.
    routine_store: Option<String>,
    include_inactive_plugins: bool,
    operator: bool,
}

impl RoutineMemoKey {
    /// Key from stamped definition inputs, the routine-store token and the request flags.
    pub(crate) fn from_stamped_inputs(
        inputs: Vec<(PathBuf, Option<(SystemTime, u64)>)>,
        routine_store: Option<String>,
        include_inactive_plugins: bool,
        operator: bool,
    ) -> Self {
        Self {
            inputs,
            routine_store,
            include_inactive_plugins,
            operator,
        }
    }
}

/// In-process TTL cache and single-flight gate for one dashboard server.
pub(crate) struct RuntimeMemo<K, V = Value> {
    /// Names the computation in a panic report and trace events.
    label: &'static str,
    max_slots: Option<usize>,
    slots: Mutex<Slots<K, V>>,
}

impl<K: Eq + Hash, V: Send + Sync + 'static> RuntimeMemo<K, V> {
    pub(crate) fn new(label: &'static str) -> Self {
        Self {
            label,
            max_slots: None,
            slots: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn bounded(label: &'static str, max_slots: usize) -> Self {
        Self {
            label,
            max_slots: Some(max_slots),
            slots: Mutex::new(HashMap::new()),
        }
    }

    /// Return a payload computed for the same runtime and key within `ttl`, or
    /// run `compute` once while concurrent callers for that key wait. A failed
    /// compute is not stored, so the next waiter retries.
    pub(crate) async fn get_or_compute<F>(
        &self,
        runtime: &Arc<Core>,
        key: K,
        ttl: Duration,
        compute: F,
    ) -> Result<Served<V>, OrbitError>
    where
        F: FnOnce() -> Result<V, OrbitError> + Send + 'static,
    {
        self.compute(Some(runtime), key, ttl, compute).await
    }

    /// Host-wide projection, independent of the workspace selected by a tab.
    /// Returns a payload computed for the same key within `ttl`, or runs
    /// `compute` once while concurrent callers wait. A still-fresh hit aged
    /// at least `refresh_after` also starts one background recompute; a
    /// client polling steadily whose refresh completes before `ttl` ends
    /// then meets a replacement instead of waiting out the compute.
    /// Refresh-ahead is best-effort: a request past `ttl` runs `compute`
    /// synchronously and waits, as does one whose refresh failed or had not
    /// landed before the entry expired. The hit is still served within
    /// `ttl`: the freshness bound does not move, and a failed refresh keeps
    /// the entry until it expires.
    ///
    /// `churn` stamps inputs that change too often to key on: a fresh entry
    /// computed under a different `churn` is served as it stands while one
    /// background recompute replaces it, however young it is, so a request
    /// never waits for a compute because that input moved. The entry is served
    /// no longer than `ttl`, the same bound as any hit.
    pub(crate) async fn get_or_compute_for_host_ahead<F>(
        &self,
        key: K,
        churn: &impl Hash,
        ttl: Duration,
        refresh_after: Duration,
        compute: F,
    ) -> Result<Served<V>, OrbitError>
    where
        F: FnOnce() -> Result<V, OrbitError> + Send + 'static,
    {
        let churn = Some(churn_stamp(churn));
        let slot = self.slot((0, key));
        if let Some((hit, stamped)) = slot.hit_stamped() {
            tracing::debug!(memo = self.label, "cache hit");
            let churned = stamped != churn;
            if (churned || hit.age >= refresh_after)
                && !slot.refreshing.swap(true, Ordering::AcqRel)
            {
                tracing::debug!(
                    memo = self.label,
                    churned,
                    "hit needs a replacement; refreshing in background"
                );
                let refresh = Arc::clone(&slot);
                let label = self.label;
                tokio::spawn(carry_future(async move {
                    let _gate = refresh.gate.lock().await;
                    match crate::request_load::spawn_unlimited(compute).await {
                        Ok(Ok(value)) => {
                            refresh.store(None, ttl, Duration::ZERO, churn, Arc::new(value));
                        }
                        Ok(Err(error)) => {
                            tracing::warn!(memo = label, %error, "background refresh failed");
                        }
                        Err(join_err) => {
                            tracing::warn!(memo = label, %join_err, "background refresh panicked");
                        }
                    }
                    refresh.refreshing.store(false, Ordering::Release);
                }));
            }
            return Ok(hit);
        }
        self.compute_in(&slot, None, ttl, Duration::ZERO, churn, compute)
            .await
    }

    /// Like [`Self::get_or_compute`], but an entry past `ttl` and within
    /// `stale_for` beyond it is served at once while one background refresh
    /// replaces it. A failed refresh keeps the stale entry, and the next stale
    /// read retries.
    pub(crate) async fn get_or_refresh<F>(
        &self,
        runtime: &Arc<Core>,
        key: K,
        ttl: Duration,
        stale_for: Duration,
        compute: F,
    ) -> Result<Served<V>, OrbitError>
    where
        F: FnOnce() -> Result<V, OrbitError> + Send + 'static,
    {
        let slot = self.slot((Arc::as_ptr(runtime) as usize, key));
        if let Some(hit) = slot.hit(Some(runtime)) {
            tracing::debug!(memo = self.label, "cache hit");
            return Ok(hit);
        }
        if let Some(stale) = slot.stale(runtime) {
            if !slot.refreshing.swap(true, Ordering::AcqRel) {
                tracing::debug!(memo = self.label, "stale hit; refreshing in background");
                let refresh = Arc::clone(&slot);
                let owner = Arc::downgrade(runtime);
                let label = self.label;
                tokio::spawn(carry_future(async move {
                    let _gate = refresh.gate.lock().await;
                    match crate::request_load::spawn_unlimited(compute).await {
                        Ok(Ok(value)) => {
                            refresh.store(Some(owner), ttl, stale_for, None, Arc::new(value));
                        }
                        Ok(Err(error)) => {
                            tracing::warn!(memo = label, %error, "background refresh failed");
                        }
                        Err(join_err) => {
                            tracing::warn!(memo = label, %join_err, "background refresh panicked");
                        }
                    }
                    refresh.refreshing.store(false, Ordering::Release);
                }));
            }
            return Ok(stale);
        }
        self.compute_in(&slot, Some(runtime), ttl, stale_for, None, compute)
            .await
    }

    /// Drop every entry, for a write that can reach more than one runtime's
    /// data. A compute already running finishes into a slot no later read
    /// finds.
    pub(crate) fn clear(&self) {
        self.slots
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    async fn compute<F>(
        &self,
        runtime: Option<&Arc<Core>>,
        key: K,
        ttl: Duration,
        compute: F,
    ) -> Result<Served<V>, OrbitError>
    where
        F: FnOnce() -> Result<V, OrbitError> + Send + 'static,
    {
        let slot = self.slot((
            runtime.map_or(0, |runtime| Arc::as_ptr(runtime) as usize),
            key,
        ));
        if let Some(hit) = slot.hit(runtime) {
            tracing::debug!(memo = self.label, "cache hit");
            return Ok(hit);
        }
        self.compute_in(&slot, runtime, ttl, Duration::ZERO, None, compute)
            .await
    }

    /// Compute into `slot` once while concurrent callers wait on its gate.
    async fn compute_in<F>(
        &self,
        slot: &Slot<V>,
        runtime: Option<&Arc<Core>>,
        ttl: Duration,
        stale_for: Duration,
        churn: Option<u64>,
        compute: F,
    ) -> Result<Served<V>, OrbitError>
    where
        F: FnOnce() -> Result<V, OrbitError> + Send + 'static,
    {
        let _gate = slot.gate.lock().await;
        if let Some(hit) = slot.hit(runtime) {
            tracing::debug!(memo = self.label, "cache hit");
            return Ok(hit);
        }

        tracing::debug!(memo = self.label, "cache miss");
        // The requester's own work: when its client leaves, this future and
        // the gate go with it, and the next waiter computes afresh.
        let computed = match crate::request_load::spawn_blocking(compute).await {
            Ok(Ok(value)) => Arc::new(value),
            Ok(Err(error)) => return Err(error),
            Err(join_err) => {
                return Err(OrbitError::Execution(format!(
                    "{} panicked: {join_err}",
                    self.label
                )));
            }
        };
        slot.store(
            runtime.map(Arc::downgrade),
            ttl,
            stale_for,
            churn,
            Arc::clone(&computed),
        );
        Ok(Served {
            body: computed,
            age: Duration::ZERO,
        })
    }

    fn slot(&self, key: (usize, K)) -> Arc<Slot<V>> {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        // Callers own a clone before acquiring the gate and through compute.
        // Keep their slots so pruning cannot create a second gate for a key.
        slots.retain(|_, slot| Arc::strong_count(slot) > 1 || slot.keep());
        if let Some(slot) = slots.get(&key) {
            return Arc::clone(slot);
        }
        let slot = Arc::new(Slot {
            gate: tokio::sync::Mutex::new(()),
            value: Mutex::new(None),
            refreshing: AtomicBool::new(false),
        });
        if self.max_slots.is_none_or(|max| slots.len() < max) {
            slots.insert(key, Arc::clone(&slot));
        }
        slot
    }
}

/// One slot per (runtime identity, key); zero names the host namespace.
type Slots<K, V> = HashMap<(usize, K), Arc<Slot<V>>>;

struct Slot<V> {
    /// Per-key gate so concurrent misses share one compute. Never held while
    /// the map lock is held, and never held across a different key's work.
    gate: tokio::sync::Mutex<()>,
    value: Mutex<Option<Cached<V>>>,
    /// Set while a background refresh of a stale entry runs, so stale reads
    /// start only one.
    refreshing: AtomicBool,
}

impl<V> Slot<V> {
    fn hit(&self, runtime: Option<&Arc<Core>>) -> Option<Served<V>> {
        self.served(runtime, Cached::is_fresh)
    }

    /// A fresh host entry and the churn stamp it was computed under.
    fn hit_stamped(&self) -> Option<(Served<V>, Option<u64>)> {
        let guard = self.value.lock().unwrap_or_else(PoisonError::into_inner);
        let cached = guard
            .as_ref()
            .filter(|cached| cached.is_fresh() && cached.runtime.is_none())?;
        Some((
            Served {
                body: Arc::clone(&cached.body),
                age: cached.computed_at.elapsed(),
            },
            cached.churn,
        ))
    }

    /// An entry past its freshness bound that may still be served stale.
    fn stale(&self, runtime: &Arc<Core>) -> Option<Served<V>> {
        self.served(Some(runtime), Cached::is_servable)
    }

    fn served(
        &self,
        runtime: Option<&Arc<Core>>,
        usable: fn(&Cached<V>) -> bool,
    ) -> Option<Served<V>> {
        let guard = self.value.lock().unwrap_or_else(PoisonError::into_inner);
        let cached = guard.as_ref().filter(|cached| usable(cached))?;
        let same_runtime = match (&cached.runtime, runtime) {
            (None, None) => true,
            (Some(cached), Some(runtime)) => cached
                .upgrade()
                .is_some_and(|live| Arc::ptr_eq(&live, runtime)),
            _ => false,
        };
        same_runtime.then(|| Served {
            body: Arc::clone(&cached.body),
            age: cached.computed_at.elapsed(),
        })
    }

    fn store(
        &self,
        runtime: Option<Weak<Core>>,
        ttl: Duration,
        stale_for: Duration,
        churn: Option<u64>,
        body: Arc<V>,
    ) {
        *self.value.lock().unwrap_or_else(PoisonError::into_inner) = Some(Cached {
            runtime,
            computed_at: Instant::now(),
            ttl,
            stale_for,
            churn,
            body,
        });
    }

    /// Drop empty, expired or orphaned entries once no caller owns the slot.
    /// An empty slot left by a failed compute is dropped too: host input keys
    /// change with every stamped write, so retaining them would grow the map
    /// without bound while a compute keeps failing.
    fn keep(&self) -> bool {
        let guard = self.value.lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_ref().is_some_and(|cached| {
            cached.is_servable()
                && cached
                    .runtime
                    .as_ref()
                    .is_none_or(|runtime| runtime.strong_count() > 0)
        })
    }
}

struct Cached<V> {
    runtime: Option<Weak<Core>>,
    computed_at: Instant,
    ttl: Duration,
    /// How long past `ttl` the entry may still be served stale.
    stale_for: Duration,
    /// Hash of the churn input the body was computed under, for host entries
    /// that serve through its changes.
    churn: Option<u64>,
    body: Arc<V>,
}

impl<V> Cached<V> {
    fn is_fresh(&self) -> bool {
        self.computed_at.elapsed() < self.ttl
    }

    /// Fresh, or stale within the period it may still be served.
    fn is_servable(&self) -> bool {
        self.computed_at.elapsed() < self.ttl + self.stale_for
    }
}

fn churn_stamp(churn: &impl Hash) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    churn.hash(&mut hasher);
    hasher.finish()
}
