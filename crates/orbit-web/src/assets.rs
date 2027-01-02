//! Embedded dashboard HTML, CSS, JS, and font asset routes with gzip compression; imports `state` and `orbit-core`.

use axum::Router;
use axum::body::Bytes;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use flate2::Compression;
use flate2::write::GzEncoder;
use orbit_common::OrbitError;
use std::io::Write;
use std::sync::Arc;

use crate::state;

const HTML: &str = "text/html; charset=utf-8";

const CSS: &str = "text/css; charset=utf-8";

const JS: &str = "application/javascript; charset=utf-8";

const WOFF2: &str = "font/woff2";

/// The dashboard stylesheet, served as one file from per-screen sources.
/// Order is cascade order: at equal specificity a later file wins, so shared
/// layers come first and a file that refines another comes after it.
pub(crate) const DASHBOARD_CSS: &str = concat!(
    include_str!("../assets/dashboard/css/base.css"),
    include_str!("../assets/dashboard/css/shell.css"),
    include_str!("../assets/dashboard/css/components.css"),
    include_str!("../assets/dashboard/css/tasks.css"),
    include_str!("../assets/dashboard/css/task-detail.css"),
    include_str!("../assets/dashboard/css/markdown.css"),
    include_str!("../assets/dashboard/css/runs.css"),
    include_str!("../assets/dashboard/css/run-detail.css"),
    include_str!("../assets/dashboard/css/delivery.css"),
    include_str!("../assets/dashboard/css/dock.css"),
    include_str!("../assets/dashboard/css/log-tail.css"),
    include_str!("../assets/dashboard/css/audit.css"),
    include_str!("../assets/dashboard/css/health.css"),
    include_str!("../assets/dashboard/css/for-you.css"),
    include_str!("../assets/dashboard/css/forecast.css"),
    include_str!("../assets/dashboard/css/experiments.css"),
    include_str!("../assets/dashboard/css/scoreboard.css"),
    include_str!("../assets/dashboard/css/agents.css"),
    include_str!("../assets/dashboard/css/knowledge.css"),
    include_str!("../assets/dashboard/css/automation.css"),
    include_str!("../assets/dashboard/css/drain.css"),
    include_str!("../assets/dashboard/css/settings.css"),
    include_str!("../assets/dashboard/css/fleet.css"),
    include_str!("../assets/dashboard/css/plugins.css"),
    include_str!("../assets/dashboard/css/notices.css"),
    include_str!("../assets/dashboard/css/touch.css"),
);

/// Every embedded dashboard file as `(route, content type, body)`.
// L-0021: Keep embedded dashboard modules in sync with the files they import.
pub(super) const DASHBOARD_FILES: &[(&str, &str, &[u8])] = &[
    ("/", HTML, include_bytes!("../assets/dashboard/index.html")),
    ("/static/dashboard.css", CSS, DASHBOARD_CSS.as_bytes()),
    (
        "/static/js/theme.js",
        JS,
        include_bytes!("../assets/dashboard/js/theme.js"),
    ),
    (
        "/static/fonts/geist-latin.woff2",
        WOFF2,
        include_bytes!("../assets/dashboard/fonts/geist-latin.woff2"),
    ),
    (
        "/static/fonts/geist-mono-latin.woff2",
        WOFF2,
        include_bytes!("../assets/dashboard/fonts/geist-mono-latin.woff2"),
    ),
    (
        "/static/vendor/marked.umd.js",
        JS,
        include_bytes!("../assets/dashboard/vendor/marked.umd.js"),
    ),
    (
        "/static/vendor/purify.min.js",
        JS,
        include_bytes!("../assets/dashboard/vendor/purify.min.js"),
    ),
    (
        "/static/js/change-stream.js",
        JS,
        include_bytes!("../assets/dashboard/js/change-stream.js"),
    ),
    (
        "/static/js/fleet-drains.js",
        JS,
        include_bytes!("../assets/dashboard/js/fleet-drains.js"),
    ),
    (
        "/static/js/host-resources.js",
        JS,
        include_bytes!("../assets/dashboard/js/host-resources.js"),
    ),
    (
        "/static/js/provider-usage.js",
        JS,
        include_bytes!("../assets/dashboard/js/provider-usage.js"),
    ),
    (
        "/static/js/global-search.js",
        JS,
        include_bytes!("../assets/dashboard/js/global-search.js"),
    ),
    (
        "/static/app.js",
        JS,
        include_bytes!("../assets/dashboard/app.js"),
    ),
    (
        "/static/js/common.js",
        JS,
        include_bytes!("../assets/dashboard/js/common.js"),
    ),
    (
        "/static/js/shared/fetch.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/fetch.js"),
    ),
    (
        "/static/js/shared/press.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/press.js"),
    ),
    (
        "/static/js/shared/scope.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/scope.js"),
    ),
    (
        "/static/js/shared/window.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/window.js"),
    ),
    (
        "/static/js/shared/panel-state.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/panel-state.js"),
    ),
    (
        "/static/js/shared/links.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/links.js"),
    ),
    (
        "/static/js/shared/dom.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/dom.js"),
    ),
    (
        "/static/js/shared/http.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/http.js"),
    ),
    (
        "/static/js/shared/dialogs-sync.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/dialogs-sync.js"),
    ),
    (
        "/static/js/shared/time.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/time.js"),
    ),
    (
        "/static/js/shared/trace-id.js",
        JS,
        include_bytes!("../assets/dashboard/js/shared/trace-id.js"),
    ),
    (
        "/static/js/record-actor.js",
        JS,
        include_bytes!("../assets/dashboard/js/record-actor.js"),
    ),
    (
        "/static/js/progress-strip.js",
        JS,
        include_bytes!("../assets/dashboard/js/progress-strip.js"),
    ),
    (
        "/static/js/config.js",
        JS,
        include_bytes!("../assets/dashboard/js/config.js"),
    ),
    (
        "/static/js/config-topics.js",
        JS,
        include_bytes!("../assets/dashboard/js/config-topics.js"),
    ),
    (
        "/static/js/settings-ui.js",
        JS,
        include_bytes!("../assets/dashboard/js/settings-ui.js"),
    ),
    (
        "/static/js/fleet-view.js",
        JS,
        include_bytes!("../assets/dashboard/js/fleet-view.js"),
    ),
    (
        "/static/js/fleet-membership.js",
        JS,
        include_bytes!("../assets/dashboard/js/fleet-membership.js"),
    ),
    (
        "/static/js/fleet-replica.js",
        JS,
        include_bytes!("../assets/dashboard/js/fleet-replica.js"),
    ),
    (
        "/static/js/fleet-health.js",
        JS,
        include_bytes!("../assets/dashboard/js/fleet-health.js"),
    ),
    (
        "/static/js/hosts.js",
        JS,
        include_bytes!("../assets/dashboard/js/hosts.js"),
    ),
    (
        "/static/js/host-switch.js",
        JS,
        include_bytes!("../assets/dashboard/js/host-switch.js"),
    ),
    (
        "/static/js/markdown.js",
        JS,
        include_bytes!("../assets/dashboard/js/markdown.js"),
    ),
    (
        "/static/js/task-create.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-create.js"),
    ),
    (
        "/static/js/tasks.js",
        JS,
        include_bytes!("../assets/dashboard/js/tasks.js"),
    ),
    (
        "/static/js/task-lifecycle.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-lifecycle.js"),
    ),
    (
        "/static/js/task-detail.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-detail.js"),
    ),
    (
        "/static/js/task-pane.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-pane.js"),
    ),
    (
        "/static/js/task-quick-filter.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-quick-filter.js"),
    ),
    (
        "/static/js/task-shared.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-shared.js"),
    ),
    (
        "/static/js/task-crew.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-crew.js"),
    ),
    (
        "/static/js/task-data.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-data.js"),
    ),
    (
        "/static/js/task-history.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-history.js"),
    ),
    (
        "/static/js/task-readiness.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-readiness.js"),
    ),
    (
        "/static/js/task-evidence.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-evidence.js"),
    ),
    (
        "/static/js/decision-act.js",
        JS,
        include_bytes!("../assets/dashboard/js/decision-act.js"),
    ),
    (
        "/static/js/act-press.js",
        JS,
        include_bytes!("../assets/dashboard/js/act-press.js"),
    ),
    (
        "/static/js/task-decision.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-decision.js"),
    ),
    (
        "/static/js/task-decision-section.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-decision-section.js"),
    ),
    (
        "/static/js/task-fields.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-fields.js"),
    ),
    (
        "/static/js/task-comments.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-comments.js"),
    ),
    (
        "/static/js/task-why-stuck.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-why-stuck.js"),
    ),
    (
        "/static/js/task-nav.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-nav.js"),
    ),
    (
        "/static/js/task-relations.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-relations.js"),
    ),
    (
        "/static/js/task-quick-actions.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-quick-actions.js"),
    ),
    (
        "/static/js/task-agent-actions.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-agent-actions.js"),
    ),
    (
        "/static/js/task-status-controls.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-status-controls.js"),
    ),
    (
        "/static/js/task-actions.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-actions.js"),
    ),
    (
        "/static/js/field-editor.js",
        JS,
        include_bytes!("../assets/dashboard/js/field-editor.js"),
    ),
    (
        "/static/js/friction-detail.js",
        JS,
        include_bytes!("../assets/dashboard/js/friction-detail.js"),
    ),
    (
        "/static/js/frictions.js",
        JS,
        include_bytes!("../assets/dashboard/js/frictions.js"),
    ),
    (
        "/static/js/decision-history.js",
        JS,
        include_bytes!("../assets/dashboard/js/decision-history.js"),
    ),
    (
        "/static/js/audit.js",
        JS,
        include_bytes!("../assets/dashboard/js/audit.js"),
    ),
    (
        "/static/js/filter-fold.js",
        JS,
        include_bytes!("../assets/dashboard/js/filter-fold.js"),
    ),
    (
        "/static/js/list-row.js",
        JS,
        include_bytes!("../assets/dashboard/js/list-row.js"),
    ),
    (
        "/static/js/codebase.js",
        JS,
        include_bytes!("../assets/dashboard/js/codebase.js"),
    ),
    (
        "/static/js/agents.js",
        JS,
        include_bytes!("../assets/dashboard/js/agents.js"),
    ),
    (
        "/static/js/agents-reviewers.js",
        JS,
        include_bytes!("../assets/dashboard/js/agents-reviewers.js"),
    ),
    (
        "/static/js/agents-pilots.js",
        JS,
        include_bytes!("../assets/dashboard/js/agents-pilots.js"),
    ),
    (
        "/static/js/agents-implementers.js",
        JS,
        include_bytes!("../assets/dashboard/js/agents-implementers.js"),
    ),
    (
        "/static/js/agents-rank.js",
        JS,
        include_bytes!("../assets/dashboard/js/agents-rank.js"),
    ),
    (
        "/static/js/agents-rank-frontier.js",
        JS,
        include_bytes!("../assets/dashboard/js/agents-rank-frontier.js"),
    ),
    (
        "/static/js/agents-rank-format.js",
        JS,
        include_bytes!("../assets/dashboard/js/agents-rank-format.js"),
    ),
    (
        "/static/js/scoreboard.js",
        JS,
        include_bytes!("../assets/dashboard/js/scoreboard.js"),
    ),
    (
        "/static/js/reliability.js",
        JS,
        include_bytes!("../assets/dashboard/js/reliability.js"),
    ),
    (
        "/static/js/sparkline.js",
        JS,
        include_bytes!("../assets/dashboard/js/sparkline.js"),
    ),
    (
        "/static/js/metrics.js",
        JS,
        include_bytes!("../assets/dashboard/js/metrics.js"),
    ),
    (
        "/static/js/metrics-panels.js",
        JS,
        include_bytes!("../assets/dashboard/js/metrics-panels.js"),
    ),
    (
        "/static/js/metrics-tokens.js",
        JS,
        include_bytes!("../assets/dashboard/js/metrics-tokens.js"),
    ),
    (
        "/static/js/metrics-turns.js",
        JS,
        include_bytes!("../assets/dashboard/js/metrics-turns.js"),
    ),
    (
        "/static/js/metrics-diff.js",
        JS,
        include_bytes!("../assets/dashboard/js/metrics-diff.js"),
    ),
    (
        "/static/js/metrics-running.js",
        JS,
        include_bytes!("../assets/dashboard/js/metrics-running.js"),
    ),
    (
        "/static/js/metrics-friction.js",
        JS,
        include_bytes!("../assets/dashboard/js/metrics-friction.js"),
    ),
    (
        "/static/js/resources.js",
        JS,
        include_bytes!("../assets/dashboard/js/resources.js"),
    ),
    (
        "/static/js/forecast.js",
        JS,
        include_bytes!("../assets/dashboard/js/forecast.js"),
    ),
    (
        "/static/js/forecast-shared.js",
        JS,
        include_bytes!("../assets/dashboard/js/forecast-shared.js"),
    ),
    (
        "/static/js/forecast-summary.js",
        JS,
        include_bytes!("../assets/dashboard/js/forecast-summary.js"),
    ),
    (
        "/static/js/forecast-accuracy.js",
        JS,
        include_bytes!("../assets/dashboard/js/forecast-accuracy.js"),
    ),
    (
        "/static/js/forecast-gaps.js",
        JS,
        include_bytes!("../assets/dashboard/js/forecast-gaps.js"),
    ),
    (
        "/static/js/resource-forecast.js",
        JS,
        include_bytes!("../assets/dashboard/js/resource-forecast.js"),
    ),
    (
        "/static/js/experiments.js",
        JS,
        include_bytes!("../assets/dashboard/js/experiments.js"),
    ),
    (
        "/static/js/experiment-form.js",
        JS,
        include_bytes!("../assets/dashboard/js/experiment-form.js"),
    ),
    (
        "/static/js/experiment-lifecycle.js",
        JS,
        include_bytes!("../assets/dashboard/js/experiment-lifecycle.js"),
    ),
    (
        "/static/js/experiment-readout.js",
        JS,
        include_bytes!("../assets/dashboard/js/experiment-readout.js"),
    ),
    (
        "/static/js/doctor.js",
        JS,
        include_bytes!("../assets/dashboard/js/doctor.js"),
    ),
    (
        "/static/js/attention.js",
        JS,
        include_bytes!("../assets/dashboard/js/attention.js"),
    ),
    (
        "/static/js/attention-actions.js",
        JS,
        include_bytes!("../assets/dashboard/js/attention-actions.js"),
    ),
    (
        "/static/js/attention-words.js",
        JS,
        include_bytes!("../assets/dashboard/js/attention-words.js"),
    ),
    (
        "/static/js/for-you.js",
        JS,
        include_bytes!("../assets/dashboard/js/for-you.js"),
    ),
    (
        "/static/js/for-you-closing.js",
        JS,
        include_bytes!("../assets/dashboard/js/for-you-closing.js"),
    ),
    (
        "/static/js/for-you-cards.js",
        JS,
        include_bytes!("../assets/dashboard/js/for-you-cards.js"),
    ),
    (
        "/static/js/for-you-delivery.js",
        JS,
        include_bytes!("../assets/dashboard/js/for-you-delivery.js"),
    ),
    (
        "/static/js/for-you-group.js",
        JS,
        include_bytes!("../assets/dashboard/js/for-you-group.js"),
    ),
    (
        "/static/js/for-you-layout.js",
        JS,
        include_bytes!("../assets/dashboard/js/for-you-layout.js"),
    ),
    (
        "/static/js/for-you-words.js",
        JS,
        include_bytes!("../assets/dashboard/js/for-you-words.js"),
    ),
    (
        "/static/js/log-tail.js",
        JS,
        include_bytes!("../assets/dashboard/js/log-tail.js"),
    ),
    (
        "/static/js/dock-toggle.js",
        JS,
        include_bytes!("../assets/dashboard/js/dock-toggle.js"),
    ),
    (
        "/static/js/rail-toggle.js",
        JS,
        include_bytes!("../assets/dashboard/js/rail-toggle.js"),
    ),
    (
        "/static/js/diagnostics.js",
        JS,
        include_bytes!("../assets/dashboard/js/diagnostics.js"),
    ),
    (
        "/static/js/incidents.js",
        JS,
        include_bytes!("../assets/dashboard/js/incidents.js"),
    ),
    (
        "/static/js/router.js",
        JS,
        include_bytes!("../assets/dashboard/js/router.js"),
    ),
    (
        "/static/js/polling.js",
        JS,
        include_bytes!("../assets/dashboard/js/polling.js"),
    ),
    (
        "/static/js/runs.js",
        JS,
        include_bytes!("../assets/dashboard/js/runs.js"),
    ),
    (
        "/static/js/run-outcome.js",
        JS,
        include_bytes!("../assets/dashboard/js/run-outcome.js"),
    ),
    (
        "/static/js/run-detail.js",
        JS,
        include_bytes!("../assets/dashboard/js/run-detail.js"),
    ),
    (
        "/static/js/delivery-panel.js",
        JS,
        include_bytes!("../assets/dashboard/js/delivery-panel.js"),
    ),
    (
        "/static/js/delivery-section.js",
        JS,
        include_bytes!("../assets/dashboard/js/delivery-section.js"),
    ),
    (
        "/static/js/delivery-state.js",
        JS,
        include_bytes!("../assets/dashboard/js/delivery-state.js"),
    ),
    (
        "/static/js/distributed.js",
        JS,
        include_bytes!("../assets/dashboard/js/distributed.js"),
    ),
    (
        "/static/js/drain-waits.js",
        JS,
        include_bytes!("../assets/dashboard/js/drain-waits.js"),
    ),
    (
        "/static/js/drain-start.js",
        JS,
        include_bytes!("../assets/dashboard/js/drain-start.js"),
    ),
    (
        "/static/js/task-runtime.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-runtime.js"),
    ),
    (
        "/static/js/task-riskiness.js",
        JS,
        include_bytes!("../assets/dashboard/js/task-riskiness.js"),
    ),
    (
        "/static/js/operations.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations.js"),
    ),
    (
        "/static/js/operations-drain.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-drain.js"),
    ),
    (
        "/static/js/operations-drain-controls.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-drain-controls.js"),
    ),
    (
        "/static/js/operations-drain-capacity.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-drain-capacity.js"),
    ),
    (
        "/static/js/operations-drain-phone.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-drain-phone.js"),
    ),
    (
        "/static/js/operations-shared.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-shared.js"),
    ),
    (
        "/static/js/operations-forecast.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-forecast.js"),
    ),
    (
        "/static/js/operations-fleet.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-fleet.js"),
    ),
    (
        "/static/js/operations-routines.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-routines.js"),
    ),
    (
        "/static/js/operations-routines-catalogue.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-routines-catalogue.js"),
    ),
    (
        "/static/js/operations-routines-editor.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-routines-editor.js"),
    ),
    (
        "/static/js/operations-auto-tasks.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-auto-tasks.js"),
    ),
    (
        "/static/js/auto-task-create.js",
        JS,
        include_bytes!("../assets/dashboard/js/auto-task-create.js"),
    ),
    (
        "/static/js/operations-scripts.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-scripts.js"),
    ),
    (
        "/static/js/operations-residents.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-residents.js"),
    ),
    (
        "/static/js/operations-jobs.js",
        JS,
        include_bytes!("../assets/dashboard/js/operations-jobs.js"),
    ),
    (
        "/static/js/schedule-editor.js",
        JS,
        include_bytes!("../assets/dashboard/js/schedule-editor.js"),
    ),
    (
        "/static/js/automation.js",
        JS,
        include_bytes!("../assets/dashboard/js/automation.js"),
    ),
    (
        "/static/js/plugins.js",
        JS,
        include_bytes!("../assets/dashboard/js/plugins.js"),
    ),
    (
        "/static/js/plugin-page.js",
        JS,
        include_bytes!("../assets/dashboard/js/plugin-page.js"),
    ),
    (
        "/static/js/notices.js",
        JS,
        include_bytes!("../assets/dashboard/js/notices.js"),
    ),
];

pub(crate) const DASHBOARD_CSP: &str = concat!(
    "default-src 'self'; ",
    "script-src 'self'; ",
    "style-src 'self' 'unsafe-inline'; ",
    "font-src 'self'; ",
    "img-src 'self' data: blob:; ",
    "connect-src 'self'; ",
    "frame-src 'self'; ",
    "child-src 'self'; ",
    "object-src 'none'; ",
    "base-uri 'none'; ",
    "frame-ancestors 'none'"
);

const DASHBOARD_CACHE_CONTROL: &str = "no-cache";

struct DashboardAsset {
    content_type: &'static str,
    body: &'static [u8],
    gzip_body: Bytes,
    etag: HeaderValue,
}

impl DashboardAsset {
    fn new(content_type: &'static str, body: &'static [u8]) -> Result<Self, OrbitError> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder
            .write_all(body)
            .map_err(|error| OrbitError::Execution(format!("gzip dashboard asset: {error}")))?;
        let gzip_body = encoder.finish().map_err(|error| {
            OrbitError::Execution(format!("finish gzip dashboard asset: {error}"))
        })?;
        let digest = blake3::hash(body);
        let etag = HeaderValue::from_str(&format!(r#""{}""#, digest.to_hex()))
            .map_err(|error| OrbitError::Execution(format!("dashboard asset ETag: {error}")))?;

        Ok(Self {
            content_type,
            body,
            gzip_body: Bytes::from(gzip_body),
            etag,
        })
    }
}

/// One route per embedded dashboard file, each serving its precompressed,
/// ETag-validated asset.
pub(super) fn dashboard_file_router() -> Result<Router<state::DashboardState>, OrbitError> {
    DASHBOARD_FILES
        .iter()
        .try_fold(Router::new(), |router, &(route, content_type, body)| {
            let asset = Arc::new(DashboardAsset::new(content_type, body)?);
            Ok(router.route(
                route,
                get(move |headers: HeaderMap| {
                    let asset = Arc::clone(&asset);
                    async move { dashboard_asset_response(&asset, &headers) }
                }),
            ))
        })
}

fn dashboard_asset_response(asset: &DashboardAsset, request_headers: &HeaderMap) -> Response {
    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(asset.content_type),
    );
    response_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(DASHBOARD_CACHE_CONTROL),
    );
    response_headers.insert(header::ETAG, asset.etag.clone());
    response_headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(DASHBOARD_CSP),
    );
    response_headers.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));

    if if_none_match_matches(request_headers.get(header::IF_NONE_MATCH), &asset.etag) {
        return (StatusCode::NOT_MODIFIED, response_headers).into_response();
    }

    if accepts_gzip(request_headers.get(header::ACCEPT_ENCODING)) {
        response_headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        return (response_headers, asset.gzip_body.clone()).into_response();
    }

    (response_headers, asset.body).into_response()
}

fn if_none_match_matches(value: Option<&HeaderValue>, etag: &HeaderValue) -> bool {
    let Some(value) = value.and_then(|value| value.to_str().ok()) else {
        return false;
    };
    let Some(etag) = etag.to_str().ok() else {
        return false;
    };

    value.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*"
            || candidate == etag
            || candidate
                .strip_prefix("W/")
                .is_some_and(|weak_etag| weak_etag.trim() == etag)
    })
}

fn accepts_gzip(value: Option<&HeaderValue>) -> bool {
    let Some(value) = value.and_then(|value| value.to_str().ok()) else {
        return false;
    };

    let mut gzip_quality = None;
    let mut wildcard_quality = None;
    for encoding in value.split(',') {
        let mut parts = encoding.split(';');
        let coding = parts.next().unwrap_or("").trim();
        let quality = parts
            .filter_map(|parameter| parameter.trim().split_once('='))
            .find_map(|(name, value)| {
                name.trim()
                    .eq_ignore_ascii_case("q")
                    .then(|| value.trim().parse::<f32>().unwrap_or(0.0))
            })
            .unwrap_or(1.0);

        if coding.eq_ignore_ascii_case("gzip") {
            gzip_quality = Some(quality);
        } else if coding == "*" {
            wildcard_quality = Some(quality);
        }
    }

    gzip_quality.or(wildcard_quality).unwrap_or(0.0) > 0.0
}
