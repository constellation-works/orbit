//! Plugin pages served by the dashboard (docs/design/plugin-pages/2_design.md
//! §2–§3): one document under the frame policy, and the declared read-only
//! tool calls a page makes, behind the unchanged origin guard.

use base64::Engine as _;
use orbit_core::adapter::command::{PluginAddOptions, PluginEnableOptions};
use orbit_core::app::plugin;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use super::support::{Fixture, Server, error_code, isolated, json_ok};

const WS: &str = "workspace=ws_http_fixture";

/// Distinctive bytes per file, with characters an escaper would rewrite.
const MARKUP: &str = "<main id=\"page\">Tom &amp; \"Jerry\" <b>bold</b> &lt;raw&gt;</main>";

const APP_CSS: &str = "main > b { content: \"&<>\"; color: red; }";

const APP_JS: &str = "window.appRan = \"a & b < c > d\";";

const MOD_MJS: &str = "export const moduleRan = 'm & n';";

const PLAIN_JS: &str = "window.plainRan = 1;";

const CRLF_JS: &[u8] = b"window.crlfRan = true;\r\nwindow.crlfDone = true;\r\n";

const CRLF_JS_NORMALIZED: &[u8] = b"window.crlfRan = true;\nwindow.crlfDone = true;\n";

const LONE_CR_JS: &[u8] = b"window.loneCrRan = true;\rwindow.loneCrDone = true;\r";

const LONE_CR_JS_NORMALIZED: &[u8] = b"window.loneCrRan = true;\nwindow.loneCrDone = true;\n";

const INVALID_UTF8_JS: &[u8] = b"window.invalidUtf8 = '\xff';\r\n";

const INVALID_UTF8_JS_NORMALIZED: &[u8] = b"window.invalidUtf8 = '\xef\xbf\xbd';\n";

const KIT_STYLE_MARK: &str = "Orbit plugin-page kit stylesheet";

const KIT_SCRIPT_MARK: &str = "Orbit plugin-page kit, bridge version 1";

const PAGES: &str = concat!(
    "  web:\n",
    "    pages:\n",
    "      - id: overview\n",
    "        title: Overview\n",
    "        root: web/overview\n",
    "        scripts: [app.js, mod.mjs]\n",
    "        styles: [app.css]\n",
    "        kit: 1\n",
    "        tools: [status]\n",
    "      - id: plain\n",
    "        root: web/plain\n",
    "        scripts: [plain.js]\n",
    "        tools: [status]\n",
);

const TOGGLE_PAGE: &str = concat!(
    "  web:\n",
    "    pages:\n",
    "      - id: toggle\n",
    "        root: web/plain\n",
    "        scripts: [plain.js]\n",
    "        tools: [status]\n",
);

const TOGGLE_PAGE_KIT: &str = concat!(
    "  web:\n",
    "    pages:\n",
    "      - id: toggle\n",
    "        root: web/plain\n",
    "        scripts: [plain.js]\n",
    "        kit: 1\n",
    "        tools: [status]\n",
);

const PREPROCESSING_PAGE: &str = concat!(
    "  web:\n",
    "    pages:\n",
    "      - id: preprocessing\n",
    "        title: Preprocessing\n",
    "        root: web/preprocessing\n",
    "        scripts: [crlf.js, lone-cr.js, invalid.js]\n",
    "        kit: 1\n",
    "        tools: [status]\n",
);

/// How long [`release`] waits for a live backend to open its FIFO.
///
/// A backend that has already exited is reported on the first attempt. The
/// deadline applies only while that pid is still alive.
const RELEASE_DEADLINE: Duration = Duration::from_secs(5);

struct ServedPage {
    body: String,
    policy: String,
}

fn write_executable(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// A backend that records each run in `<control>/calls`, blocks on its own
/// FIFO under `<control>/hold`'s gate directory while held until [`release`],
/// and echoes its request; with `<control>/big` it returns more than a panel may.
///
/// The FIFO is named with the backend's pid. The shell finishes opening its
/// read side before it logs the run, so [`release`] arrives after that open
/// has completed. [`release`] uses the pid to tell a backend that has exited
/// from one that has not opened its reader yet.
fn backend(control: &Path) -> String {
    let control = control.display();
    format!(
        "#!/bin/sh\nrequest=$(cat)\ngate=$(cat '{control}/hold' 2>/dev/null || true)\nif [ -n \
         \"$gate\" ]; then\n  fifo=\"$gate/$$\"\n  mkfifo \"$fifo\"\n  read _ < \"$fifo\" &\n  \
         exec 4>\"$fifo\"\n  echo run >> '{control}/calls'\n  wait\n  exec 4>&-\n  rm -f \
         \"$fifo\"\nelse\n  echo run >> '{control}/calls'\nfi\nif [ -f '{control}/big' ]; then\n  \
         blob=$(head -c 300000 /dev/zero | tr '\\0' a)\n  printf \
         '{{\"ok\":true,\"output\":{{\"blob\":\"%s\"}}}}\\n' \"$blob\"\nelse\n  printf \
         '{{\"ok\":true,\"output\":{{\"request\":%s}}}}\\n' \"$request\"\nfi\n"
    )
}

fn install(fixture: &Fixture, namespace: &str, spec: &str) -> PathBuf {
    install_with_files(fixture, namespace, spec, &[], false)
}

/// Publish `spec` over an install that is already serving, keeping the page
/// files `install_with_files` writes. A kit-only manifest change leaves the
/// bundle digest where it was.
fn reinstall(fixture: &Fixture, namespace: &str, spec: &str) {
    install_with_files(fixture, namespace, spec, &[], true);
}

fn install_with_files(
    fixture: &Fixture,
    namespace: &str,
    spec: &str,
    files: &[(&str, &[u8])],
    force: bool,
) -> PathBuf {
    let control = fixture.path(&format!("control-{namespace}"));
    fs::create_dir_all(&control).unwrap();
    let source = fixture.path(&format!("source-{namespace}/.orbit-plugin"));
    write_executable(&source.join("bin/backend.sh"), &backend(&control));
    for (dir, file, body) in [
        ("web/overview", "index.html", MARKUP),
        ("web/overview", "app.css", APP_CSS),
        ("web/overview", "app.js", APP_JS),
        ("web/overview", "mod.mjs", MOD_MJS),
        ("web/overview", "unlisted.js", "window.unlisted = 1;"),
        ("web/plain", "index.html", MARKUP),
        ("web/plain", "plain.js", PLAIN_JS),
    ] {
        fs::create_dir_all(source.join(dir)).unwrap();
        fs::write(source.join(dir).join(file), body).unwrap();
    }
    for (relative_path, body) in files {
        let path = source.join(relative_path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    fs::write(
        source.join("plugin.yaml"),
        format!(
            "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: {namespace}\n  version: 0.1.0\n  \
             description: Page fixture.\nspec:\n  backend:\n    type: exec\n    command: \
             bin/backend.sh\n    sandbox: none\n  tools:\n    - name: status\n      description: \
             Read status.\n      execution_kind: read_only\n      mcp_scope: workspace\n      \
             input_schema:\n        type: object\n        properties:\n          limit:\n            \
             type: integer\n          filter:\n            type: object\n            properties:\n              alpha:\n                type: integer\n              beta:\n                type: integer\n            additionalProperties: false\n        additionalProperties: false\n    - name: other-read\n      \
             description: Read something else.\n      execution_kind: read_only\n      \
             mcp_scope: workspace\n    - name: mutate\n      description: Change something.\n      \
             execution_kind: mutating\n      mcp_scope: workspace\n{spec}"
        ),
    )
    .unwrap();
    plugin::add_plugin(
        fixture.runtime.host(),
        source.to_str().unwrap(),
        &PluginAddOptions {
            force,
            ..PluginAddOptions::default()
        },
    )
    .unwrap();
    plugin::enable_plugin(
        fixture.runtime.host(),
        namespace,
        &PluginEnableOptions {
            grants: vec!["unsandboxed".into()],
            ..Default::default()
        },
    )
    .unwrap();
    control
}

fn page_path(namespace: &str, page: &str) -> String {
    format!("/api/plugins/{namespace}/pages/{page}/?{WS}")
}

fn call_path(namespace: &str, page: &str) -> String {
    format!("/api/plugins/{namespace}/pages/{page}/call?{WS}")
}

fn position(body: &str, needle: &str) -> usize {
    body.find(needle)
        .unwrap_or_else(|| panic!("`{needle}` is not in the document:\n{body}"))
}

/// Every `script` element's content, in document order.
fn script_contents(body: &str) -> Vec<&str> {
    let mut contents = Vec::new();
    let mut rest = body;
    while let Some(start) = rest.find("<script") {
        let open_end = start + rest[start..].find('>').unwrap() + 1;
        let close = open_end + rest[open_end..].find("</script>").unwrap();
        contents.push(&rest[open_end..close]);
        rest = &rest[close + "</script>".len()..];
    }
    contents
}

fn expected_hash(script: &[u8]) -> String {
    format!(
        "'sha256-{}'",
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(script))
    )
}

fn expected_policy(scripts: &[&str]) -> String {
    let hashes: Vec<String> = scripts
        .iter()
        .map(|script| expected_hash(script.as_bytes()))
        .collect();
    format!(
        "sandbox allow-scripts; default-src 'none'; script-src {}; style-src 'unsafe-inline'; \
         img-src data: blob:; font-src data:; connect-src 'none'; frame-src 'none'; \
         object-src 'none'; form-action 'none'; base-uri 'none'; frame-ancestors 'self'",
        hashes.join(" ")
    )
}

fn get_page_frame(server: &Server, path: &str) -> reqwest::blocking::Response {
    server
        .request("GET", path)
        .header("sec-fetch-site", "same-origin")
        .header("sec-fetch-dest", "iframe")
        .header("sec-fetch-mode", "navigate")
        .send()
        .unwrap()
}

fn served_page(server: &Server, path: &str) -> ServedPage {
    let response = get_page_frame(server, path);
    let status = response.status().as_u16();
    let policy = header(&response, "content-security-policy").to_string();
    let body = response.text().unwrap();
    assert_eq!(status, 200, "{path}: {body}");
    ServedPage { body, policy }
}

/// `index.html` and `plain.js` as installed. A kit-only reinstall must leave
/// both bytes alone, so the bundle digest stays put.
fn installed_plain_files(fixture: &Fixture, namespace: &str) -> (Vec<u8>, Vec<u8>) {
    let installed = plugin::show_plugin(fixture.runtime.host(), namespace).unwrap();
    let root = Path::new(&installed.install_path).join("web/plain");
    (
        fs::read(root.join("index.html")).unwrap(),
        fs::read(root.join("plain.js")).unwrap(),
    )
}

fn header<'a>(response: &'a reqwest::blocking::Response, name: &str) -> &'a str {
    response
        .headers()
        .get(name)
        .unwrap_or_else(|| panic!("no {name} header"))
        .to_str()
        .unwrap()
}

fn not_found_naming(server: &Server, path: &str, reason: &str) {
    let response = get_page_frame(server, path);
    let status = response.status().as_u16();
    let body = response.text().unwrap();
    assert_eq!(status, 404, "{path}: {body}");
    assert!(body.contains(reason), "{path} names `{reason}`: {body}");
}

#[test]
fn script_hash_matches_html_preprocessing_while_response_preserves_script_bytes() {
    isolated(
        "plugin_page::script_hash_matches_html_preprocessing_while_response_preserves_script_bytes",
        || {
            let fixture = Fixture::new();
            install_with_files(
                &fixture,
                "preprocessing",
                PREPROCESSING_PAGE,
                &[
                    ("web/preprocessing/index.html", MARKUP.as_bytes()),
                    ("web/preprocessing/crlf.js", CRLF_JS),
                    ("web/preprocessing/lone-cr.js", LONE_CR_JS),
                    ("web/preprocessing/invalid.js", INVALID_UTF8_JS),
                ],
                false,
            );
            let server = fixture.server(false);

            let response = get_page_frame(&server, &page_path("preprocessing", "preprocessing"));
            assert_eq!(response.status().as_u16(), 200);
            let policy = header(&response, "content-security-policy").to_string();
            let body = response.bytes().unwrap();

            for script in [CRLF_JS, LONE_CR_JS, INVALID_UTF8_JS] {
                let mut element = b"<script>".to_vec();
                element.extend_from_slice(script);
                element.extend_from_slice(b"</script>");
                assert!(
                    body.windows(element.len())
                        .any(|window| window == element.as_slice()),
                    "script bytes changed in response: {script:?}"
                );
            }

            let script_sources = policy
                .split("script-src ")
                .nth(1)
                .expect("script-src directive")
                .split(';')
                .next()
                .unwrap();
            for script in [
                CRLF_JS_NORMALIZED,
                LONE_CR_JS_NORMALIZED,
                INVALID_UTF8_JS_NORMALIZED,
            ] {
                assert!(
                    script_sources.contains(expected_hash(script).as_str()),
                    "normalized CSP hash missing for {script:?}: {policy}"
                );
            }
        },
    );
}

#[test]
fn a_page_is_one_document_under_its_frame_policy_and_only_while_active() {
    isolated(
        "plugin_page::a_page_is_one_document_under_its_frame_policy_and_only_while_active",
        || {
            let fixture = Fixture::new();
            install(&fixture, "pages", PAGES);
            let server = fixture.server(false);

            // The trusted dashboard host policy establishes the external frame
            // navigation boundary for plugin iframes.
            let dashboard = server.get("/");
            assert_eq!(dashboard.status().as_u16(), 200);
            let dashboard_csp = header(&dashboard, "content-security-policy");
            assert!(
                dashboard_csp.contains("frame-src 'self'"),
                "dashboard CSP must constrain plugin frame navigations to 'self': {dashboard_csp}"
            );
            assert!(
                dashboard_csp.contains("child-src 'self'"),
                "dashboard CSP must keep child-src aligned with frame-src: {dashboard_csp}"
            );

            let response = get_page_frame(&server, &page_path("pages", "overview"));
            assert_eq!(response.status().as_u16(), 200);
            assert_eq!(
                header(&response, "content-type"),
                "text/html; charset=utf-8"
            );
            assert_eq!(header(&response, "x-content-type-options"), "nosniff");
            let policy = header(&response, "content-security-policy").to_string();
            let body = response.text().unwrap();

            // Kit stylesheet, listed style, markup, kit script, listed
            // scripts: each file's bytes unchanged and in that order.
            let order = [
                position(&body, KIT_STYLE_MARK),
                position(&body, &format!("<style>{APP_CSS}</style>")),
                position(&body, MARKUP),
                position(&body, KIT_SCRIPT_MARK),
                position(&body, &format!("<script>{APP_JS}</script>")),
                position(
                    &body,
                    &format!("<script type=\"module\">{MOD_MJS}</script>"),
                ),
            ];
            assert!(
                order.windows(2).all(|pair| pair[0] < pair[1]),
                "{order:?}\n{body}"
            );
            assert!(
                !body.contains("window.unlisted"),
                "an unlisted file is never written"
            );
            let scripts = script_contents(&body);
            assert_eq!(scripts.len(), 3, "kit, app.js and mod.mjs: {body}");
            assert!(scripts[0].contains(KIT_SCRIPT_MARK));
            assert_eq!(&scripts[1..], &[APP_JS, MOD_MJS]);
            // The kit passes the refusals a page script is held to.
            for refused in ["</script", "<!--"] {
                assert!(!scripts[0].to_ascii_lowercase().contains(refused));
            }
            assert_eq!(policy, expected_policy(&scripts));

            // A page without `kit` gets no kit and no hash for it.
            let response = get_page_frame(&server, &page_path("pages", "plain"));
            assert_eq!(response.status().as_u16(), 200);
            let policy = header(&response, "content-security-policy").to_string();
            let body = response.text().unwrap();
            assert!(!body.contains(KIT_STYLE_MARK) && !body.contains(KIT_SCRIPT_MARK));
            assert!(!body.contains("<style>"), "{body}");
            let scripts = script_contents(&body);
            assert_eq!(scripts, [PLAIN_JS]);
            assert_eq!(policy, expected_policy(&scripts));

            not_found_naming(
                &server,
                &page_path("pages", "missing"),
                "declares no page 'missing'",
            );
            // No route serves a page file or the kit.
            for path in [
                format!("/api/plugins/pages/pages/overview/app.js?{WS}"),
                format!("/api/plugins/pages/pages/overview/index.html?{WS}"),
                format!("/api/plugins/pages/pages/overview/assets/app.js?{WS}"),
                "/static/plugin-kit/v1/kit.js".to_string(),
                "/static/plugin-kit/v1/kit.css".to_string(),
            ] {
                let response = server.get(&path);
                let status = response.status().as_u16();
                assert_eq!(status, 404, "{path}: {}", response.text().unwrap());
            }

            // The origin guard and iframe-navigation boundary fail closed:
            // unsupported clients without Fetch Metadata, top-level browser
            // navigations, non-navigation fetches, and cross-site or
            // opaque-origin requests are refused; only a same-origin dashboard
            // iframe navigation is admitted.
            let path = page_path("pages", "overview");
            for (label, headers, expected_code) in [
                ("missing fetch metadata", vec![], Some("frame_required")),
                (
                    "top-level navigation (none/document)",
                    vec![
                        ("sec-fetch-site", "none"),
                        ("sec-fetch-dest", "document"),
                        ("sec-fetch-mode", "navigate"),
                    ],
                    Some("frame_required"),
                ),
                (
                    "same-origin top-level navigation",
                    vec![
                        ("sec-fetch-site", "same-origin"),
                        ("sec-fetch-dest", "document"),
                        ("sec-fetch-mode", "navigate"),
                    ],
                    Some("frame_required"),
                ),
                (
                    "same-origin fetch",
                    vec![
                        ("sec-fetch-site", "same-origin"),
                        ("sec-fetch-dest", "empty"),
                        ("sec-fetch-mode", "cors"),
                    ],
                    Some("frame_required"),
                ),
                (
                    "non-navigate iframe request",
                    vec![
                        ("sec-fetch-site", "same-origin"),
                        ("sec-fetch-dest", "iframe"),
                        ("sec-fetch-mode", "cors"),
                    ],
                    Some("frame_required"),
                ),
                (
                    "duplicate sec-fetch-dest",
                    vec![
                        ("sec-fetch-site", "same-origin"),
                        ("sec-fetch-dest", "iframe"),
                        ("sec-fetch-dest", "document"),
                        ("sec-fetch-mode", "navigate"),
                    ],
                    Some("frame_required"),
                ),
                (
                    "cross-site / opaque-origin iframe self-navigation",
                    vec![
                        ("sec-fetch-site", "cross-site"),
                        ("sec-fetch-dest", "iframe"),
                        ("sec-fetch-mode", "navigate"),
                    ],
                    None,
                ),
                (
                    "opaque origin header",
                    vec![
                        ("origin", "null"),
                        ("sec-fetch-site", "same-origin"),
                        ("sec-fetch-dest", "iframe"),
                        ("sec-fetch-mode", "navigate"),
                    ],
                    None,
                ),
            ] {
                let mut request = server.request("GET", &path);
                for (name, value) in headers {
                    request = request.header(name, value);
                }
                let response = request.send().unwrap();
                assert_eq!(response.status().as_u16(), 403, "{label}");
                assert_eq!(header(&response, "x-content-type-options"), "nosniff");
                if let Some(code) = expected_code {
                    assert_eq!(header(&response, "cache-control"), "no-store", "{label}");
                    assert_eq!(
                        header(&response, "content-security-policy"),
                        "sandbox; default-src 'none'",
                        "{label}"
                    );
                    let payload: Value = response.json().unwrap();
                    assert_eq!(payload["code"], code, "{label}: {payload}");
                }
            }
            let response = get_page_frame(&server, &path);
            assert_eq!(response.status().as_u16(), 200);
            drop(server);

            // The grant covers every file of the plugin, so one page file
            // edited after install stops each of its pages.
            let installed = plugin::show_plugin(fixture.runtime.host(), "pages").unwrap();
            let app = Path::new(&installed.install_path).join("web/overview/app.js");
            fs::write(&app, "window.tampered = 1;").unwrap();
            let server = fixture.server(false);
            for page in ["overview", "plain"] {
                not_found_naming(
                    &server,
                    &page_path("pages", page),
                    "is not active on this host",
                );
            }
            drop(server);
            fs::write(&app, APP_JS).unwrap();

            // A plugin disabled for the workspace serves no page.
            plugin::disable_plugin_in_workspace(fixture.runtime.stored(), "pages").unwrap();
            let server = fixture.server(false);
            not_found_naming(
                &server,
                &page_path("pages", "plain"),
                "disabled in this workspace",
            );
        },
    );
}

#[test]
fn a_running_server_rebuilds_the_document_when_only_kit_changes() {
    isolated(
        "plugin_page::a_running_server_rebuilds_the_document_when_only_kit_changes",
        || {
            let fixture = Fixture::new();
            install(&fixture, "pages", TOGGLE_PAGE);
            let files = installed_plain_files(&fixture, "pages");
            let server = fixture.server(false);
            let path = page_path("pages", "toggle");

            let without = served_page(&server, &path);
            assert!(
                !without.body.contains(KIT_STYLE_MARK),
                "a page without kit has no kit stylesheet: {}",
                without.body
            );
            assert!(
                !without.body.contains(KIT_SCRIPT_MARK),
                "a page without kit has no kit script: {}",
                without.body
            );
            assert!(without.body.contains(PLAIN_JS), "{}", without.body);
            assert_eq!(without.policy, expected_policy(&[PLAIN_JS]));

            reinstall(&fixture, "pages", TOGGLE_PAGE_KIT);
            assert_eq!(
                installed_plain_files(&fixture, "pages"),
                files,
                "adding kit rewrote the page files"
            );

            let with_kit = served_page(&server, &path);
            assert!(
                with_kit.body.contains(KIT_STYLE_MARK),
                "kit stylesheet missing after a kit-only reinstall: {}",
                with_kit.body
            );
            let scripts = script_contents(&with_kit.body);
            assert_eq!(scripts.len(), 2, "kit and plain.js: {}", with_kit.body);
            assert!(
                scripts[0].contains(KIT_SCRIPT_MARK),
                "kit script missing after a kit-only reinstall: {}",
                with_kit.body
            );
            assert_eq!(&scripts[1..], &[PLAIN_JS]);
            let order = [
                position(&with_kit.body, KIT_STYLE_MARK),
                position(&with_kit.body, MARKUP),
                position(&with_kit.body, KIT_SCRIPT_MARK),
                position(&with_kit.body, &format!("<script>{PLAIN_JS}</script>")),
            ];
            assert!(
                order.windows(2).all(|pair| pair[0] < pair[1]),
                "{order:?}\n{}",
                with_kit.body
            );
            assert_eq!(with_kit.policy, expected_policy(&scripts));
            assert_ne!(with_kit.policy, without.policy);
            let kit_hash = expected_hash(scripts[0].as_bytes());
            assert!(
                with_kit.policy.contains(&kit_hash),
                "updated policy omits the kit script hash: {}",
                with_kit.policy
            );
            assert!(
                !without.policy.contains(&kit_hash),
                "the no-kit policy already contained the kit hash: {}",
                without.policy
            );

            reinstall(&fixture, "pages", TOGGLE_PAGE);
            assert_eq!(
                installed_plain_files(&fixture, "pages"),
                files,
                "removing kit rewrote the page files"
            );

            let removed = served_page(&server, &path);
            assert!(
                !removed.body.contains(KIT_STYLE_MARK),
                "kit stylesheet remains after kit was removed: {}",
                removed.body
            );
            assert!(
                !removed.body.contains(KIT_SCRIPT_MARK),
                "kit script remains after kit was removed: {}",
                removed.body
            );
            assert_eq!(script_contents(&removed.body), vec![PLAIN_JS]);
            assert_eq!(removed.policy, without.policy);
            assert_ne!(removed.policy, with_kit.policy);
        },
    );
}

fn call(server: &Server, page: &str, body: Value) -> reqwest::blocking::Response {
    server.send("POST", &call_path("pages", page), body)
}

fn run_count(control: &Path) -> usize {
    fs::read_to_string(control.join("calls"))
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

/// Make every backend that runs from now on wait for [`release`].
fn hold(control: &Path) {
    static NEXT_GATE: AtomicUsize = AtomicUsize::new(1);
    let gate = control.join(format!(
        "gate-{}",
        NEXT_GATE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&gate).unwrap();
    let staging = control.join("hold.tmp");
    fs::write(&staging, gate.to_str().unwrap()).unwrap();
    fs::rename(&staging, control.join("hold")).unwrap();
}

/// Let every held backend finish.
///
/// Each waiting backend creates `<gate>/<pid>` and finishes opening its read
/// side before it logs the run. Opening that FIFO for writing pairs 1:1 with
/// its reader.
/// A backend that exits first leaves the FIFO with no reader. A blocking open
/// would wait there forever and never reach a later live reader (STD-03 §R17,
/// §R22). Each open is nonblocking. A pid that is still alive is retried until
/// [`RELEASE_DEADLINE`]; a pid that is gone is recorded immediately. Live
/// readers are released before the departed backends are reported.
fn release(control: &Path) -> Result<(), String> {
    let deadline = Instant::now() + RELEASE_DEADLINE;
    let hold_path = control.join("hold");
    let gate = PathBuf::from(fs::read_to_string(&hold_path).unwrap());
    fs::remove_file(&hold_path).unwrap();
    let mut fifos = Vec::new();
    let mut departed = Vec::new();
    for entry in fs::read_dir(&gate).unwrap() {
        let path = entry.unwrap().path();
        match fs::metadata(&path) {
            Ok(meta) if meta.file_type().is_fifo() => fifos.push(path),
            Ok(_) => departed.push(format!("{}: not a fifo", path.display())),
            Err(error) => departed.push(format!("{}: {error}", path.display())),
        }
    }
    fifos.sort();
    for fifo in fifos {
        if let Err(reason) = release_one(&fifo, deadline) {
            departed.push(format!("{}: {reason}", fifo.display()));
        }
    }
    if departed.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "held backend failed before release: {}",
            departed.join("; ")
        ))
    }
}

/// Wake one held backend, or report why it can no longer be woken.
fn release_one(fifo: &Path, deadline: Instant) -> Result<(), String> {
    loop {
        match fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(fifo)
        {
            Ok(mut writer) => {
                return writer
                    .write_all(b"\n")
                    .map_err(|error| format!("backend exited during release: {error}"));
            }
            Err(error) if error.raw_os_error() == Some(libc::ENXIO) => {
                if !held_backend_alive(fifo) {
                    return Err("backend exited".to_string());
                }
                if Instant::now() >= deadline {
                    return Err("backend was still unread at the release deadline".to_string());
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(format!("could not open the gate: {error}")),
        }
    }
}

/// Whether the backend that created `fifo` is still running.
///
/// The file name is the backend's pid (`$$` in the fixture shell). `kill(0)`
/// does not deliver a signal. Pid 0 is not a backend: that call would check
/// this process group instead of a child.
fn held_backend_alive(fifo: &Path) -> bool {
    let Some(pid) = fifo
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.parse::<libc::pid_t>().ok())
        .filter(|pid| *pid > 0)
    else {
        return false;
    };
    // SAFETY: signal 0 only checks that `pid` exists. It does not deliver a signal.
    let running = unsafe { libc::kill(pid, 0) };
    running == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// How many page calls the server shared with one already in flight.
fn shared_calls(trace: &Path) -> usize {
    fs::read_to_string(trace)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event["span"]["name"] == "page_call_shared")
        .count()
}

#[test]
fn a_page_runs_only_its_declared_read_only_tools_within_its_bounds() {
    isolated(
        "plugin_page::a_page_runs_only_its_declared_read_only_tools_within_its_bounds",
        || {
            let fixture = Fixture::new();
            let control = install(&fixture, "pages", PAGES);
            install(&fixture, "other", "");
            let trace = fixture.path("page-call-trace.jsonl");
            let server = fixture
                .server_with_envs(false, &[("ORBIT_HTTP_PAGE_CALL_TRACE", trace.as_os_str())]);

            // A declared read-only tool runs with its input, through the
            // audited dispatch.
            let output = json_ok(call(
                &server,
                "overview",
                json!({"tool": "status", "input": {"limit": 5}}),
            ));
            assert!(
                output["output"]["request"]
                    .to_string()
                    .contains("\"limit\":5"),
                "{output}"
            );
            assert_eq!(run_count(&control), 1);
            let events = json_ok(server.get(&format!("/api/audit?{WS}&since=24h&limit=500")));
            assert!(
                events
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|event| event["tool_name"] == "pages.status"
                        && event["status"] == "success"),
                "the call is audited as a call to pages.status: {events:#}"
            );

            // Each refusal runs nothing.
            for (body, status, code) in [
                (
                    json!({"tool": "other-read", "input": {}}),
                    403,
                    "tool_refused",
                ),
                (
                    json!({"tool": "other.status", "input": {}}),
                    403,
                    "tool_refused",
                ),
                (json!({"tool": "mutate", "input": {}}), 403, "tool_refused"),
                (
                    json!({"tool": "status", "input": {"limit": "five"}}),
                    400,
                    "input_invalid",
                ),
                (
                    json!({"tool": "status", "input": {"extra": 1}}),
                    400,
                    "input_invalid",
                ),
            ] {
                error_code(call(&server, "overview", body.clone()), status, code);
                assert_eq!(run_count(&control), 1, "{body} ran nothing");
            }
            assert_eq!(run_count(&fixture.path("control-other")), 0);
            // The call route sits behind the same guard as the document.
            for (name, value) in [("sec-fetch-site", "cross-site"), ("origin", "null")] {
                let response = server
                    .request("POST", &call_path("pages", "overview"))
                    .header("origin", &server.origin)
                    .header(name, value)
                    .json(&json!({"tool": "status", "input": {}}))
                    .send()
                    .unwrap();
                assert_eq!(response.status().as_u16(), 403, "{name}: {value}");
            }
            assert_eq!(run_count(&control), 1);

            // Two identical calls in flight share one execution.
            hold(&control);
            std::thread::scope(|scope| {
                let first = scope.spawn(|| {
                    json_ok(call(
                        &server,
                        "overview",
                        json!({"tool": "status", "input": {"limit": 9}}),
                    ))
                });
                wait_until("the first call to run", || run_count(&control) == 2);
                let second = scope.spawn(|| {
                    json_ok(call(
                        &server,
                        "overview",
                        json!({"tool": "status", "input": {"limit": 9}}),
                    ))
                });
                wait_until("the second call to share the first", || {
                    shared_calls(&trace) == 1
                });
                release(&control).expect("held backends finished");
                assert_eq!(first.join().unwrap(), second.join().unwrap());
            });
            assert_eq!(run_count(&control), 2, "the shared call ran once");

            // A page has at most four executions at once.
            hold(&control);
            std::thread::scope(|scope| {
                let running: Vec<_> = (1..=4)
                    .map(|limit| {
                        let server = &server;
                        scope.spawn(move || {
                            json_ok(call(
                                server,
                                "overview",
                                json!({"tool": "status", "input": {"limit": limit}}),
                            ))
                        })
                    })
                    .collect();
                wait_until("four executions", || run_count(&control) == 6);
                let busy = error_code(
                    call(
                        &server,
                        "overview",
                        json!({"tool": "status", "input": {"limit": 5}}),
                    ),
                    429,
                    "busy",
                );
                assert!(
                    busy["error"].as_str().unwrap().contains("4 calls"),
                    "{busy}"
                );
                release(&control).expect("held backends finished");
                for handle in running {
                    handle.join().unwrap();
                }
            });
            assert_eq!(run_count(&control), 6, "the refused call ran nothing");

            // Output over the panel cap is truncated as a panel's is.
            fs::write(control.join("big"), "").unwrap();
            let output = json_ok(call(&server, "overview", json!({"tool": "status"})));
            assert_eq!(output["truncated"], true, "{}", output["diagnostic"]);
            assert!(output["output"].as_str().unwrap().len() <= 128 * 1024);
        },
    );
}

fn parts_path(namespace: &str, page: &str) -> String {
    format!("/api/plugins/{namespace}/pages/{page}/parts?{WS}")
}

fn parts_not_found(server: &Server, path: &str, reason: &str) {
    let response = server.get(path);
    let status = response.status().as_u16();
    let body = response.text().unwrap();
    assert_eq!(status, 404, "{path}: {body}");
    assert!(body.contains(reason), "{path} names `{reason}`: {body}");
}

/// The parts route another host's dashboard writes a page from
/// (plugin-pages design §5): an active page's bytes in manifest order and
/// its kit version, and the document route's 404s for an unknown, inactive
/// or disabled page. Coverage admitted by the owner's exception in
/// `docs/design/plugin-pages/4_decisions.md`.
#[test]
fn the_parts_route_returns_an_active_pages_parts_in_manifest_order() {
    isolated(
        "plugin_page::the_parts_route_returns_an_active_pages_parts_in_manifest_order",
        || {
            let fixture = Fixture::new();
            install(&fixture, "pages", PAGES);
            let server = fixture.server(false);
            let decode = |value: &Value| {
                String::from_utf8(
                    base64::engine::general_purpose::STANDARD
                        .decode(value.as_str().unwrap())
                        .unwrap(),
                )
                .unwrap()
            };

            let response = server.get(&parts_path("pages", "overview"));
            assert_eq!(response.status().as_u16(), 200);
            assert!(header(&response, "content-type").starts_with("application/json"));
            assert_eq!(header(&response, "cache-control"), "no-store");
            let parts: Value = response.json().unwrap();
            assert_eq!(parts["encoding"], "base64");
            assert_eq!(parts["kit"], 1);
            assert_eq!(decode(&parts["markup"]), MARKUP);
            let files = |key: &str| -> Vec<(String, String)> {
                parts[key]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|file| {
                        (
                            file["name"].as_str().unwrap().to_string(),
                            decode(&file["content"]),
                        )
                    })
                    .collect()
            };
            assert_eq!(
                files("scripts"),
                [
                    ("app.js".to_string(), APP_JS.to_string()),
                    ("mod.mjs".to_string(), MOD_MJS.to_string())
                ]
            );
            assert_eq!(
                files("styles"),
                [("app.css".to_string(), APP_CSS.to_string())]
            );
            assert!(
                !parts.to_string().contains(KIT_SCRIPT_MARK),
                "the kit is the writer's"
            );

            let plain: Value = json_ok(server.get(&parts_path("pages", "plain")));
            assert_eq!(plain["kit"], Value::Null);
            assert_eq!(plain["styles"], json!([]));

            parts_not_found(
                &server,
                &parts_path("pages", "missing"),
                "declares no page 'missing'",
            );
            parts_not_found(
                &server,
                &parts_path("absent", "overview"),
                "is not active on this host",
            );
            drop(server);

            // Inactive: the grant covers every file of the plugin, so one page
            // file edited after install stops each of its pages.
            let installed = plugin::show_plugin(fixture.runtime.host(), "pages").unwrap();
            let app = Path::new(&installed.install_path).join("web/overview/app.js");
            fs::write(&app, "window.tampered = 1;").unwrap();
            let server = fixture.server(false);
            for page in ["overview", "plain"] {
                parts_not_found(
                    &server,
                    &parts_path("pages", page),
                    "is not active on this host",
                );
            }
            drop(server);
            fs::write(&app, APP_JS).unwrap();

            // Disabled for the workspace.
            plugin::disable_plugin_in_workspace(fixture.runtime.stored(), "pages").unwrap();
            let server = fixture.server(false);
            parts_not_found(
                &server,
                &parts_path("pages", "plain"),
                "disabled in this workspace",
            );
        },
    );
}

#[test]
fn page_calls_share_json_with_reordered_object_keys() {
    isolated(
        "plugin_page::page_calls_share_json_with_reordered_object_keys",
        || {
            let fixture = Fixture::new();
            let control = install(&fixture, "pages", PAGES);
            let trace = fixture.path("page-call-trace.jsonl");
            let server = fixture
                .server_with_envs(false, &[("ORBIT_HTTP_PAGE_CALL_TRACE", trace.as_os_str())]);

            hold(&control);
            std::thread::scope(|scope| {
                let first = scope.spawn(|| {
                    json_ok(call(
                        &server,
                        "overview",
                        json!({
                            "tool": "status",
                            "input": {"limit": 9, "filter": {"alpha": 1, "beta": 2}}
                        }),
                    ))
                });
                wait_until("the first call to run", || run_count(&control) == 1);
                let second = scope.spawn(|| {
                    json_ok(call(
                        &server,
                        "overview",
                        json!({
                            "tool": "status",
                            "input": {"filter": {"beta": 2, "alpha": 1}, "limit": 9}
                        }),
                    ))
                });
                wait_until("the reordered call to share the first", || {
                    shared_calls(&trace) == 1
                });
                release(&control).expect("held backends finished");

                let first_result = first.join().unwrap();
                assert_eq!(first_result, second.join().unwrap());
                let backend_request = first_result["output"]["request"].to_string();
                assert!(
                    backend_request
                        .contains(r#""input":{"limit":9,"filter":{"alpha":1,"beta":2}}"#),
                    "canonicalization changed the backend input order: {backend_request}"
                );
            });
            assert_eq!(
                run_count(&control),
                1,
                "reordered calls shared one execution"
            );
        },
    );
}

/// Open the read side without waiting for a writer, then return the byte
/// [`release`] writes. Poll bounds the wait so a missed release fails the
/// caller instead of leaving this thread blocked.
fn read_release_byte(mut reader: File) -> io::Result<Vec<u8>> {
    let mut poll_fd = libc::pollfd {
        fd: reader.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: `poll_fd.fd` belongs to `reader` for this call. `poll` does not retain it.
    let ready = unsafe { libc::poll(&mut poll_fd, 1, 2_000) };
    let revents = poll_fd.revents;
    if ready != 1 || (revents & libc::POLLIN) == 0 {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("live reader was not released (poll={ready}, revents={revents})"),
        ));
    }
    let mut buf = [0u8; 8];
    let count = reader.read(&mut buf)?;
    Ok(buf[..count].to_vec())
}

/// A readerless FIFO sorts ahead of a live reader. Release returns inside its
/// deadline, names the exited backend, and still wakes the live reader.
#[test]
fn release_reports_an_exited_backend_and_wakes_the_remaining_reader() {
    let root = tempfile::tempdir().expect("control directory");
    let control = root.path();
    hold(control);
    let gate = PathBuf::from(fs::read_to_string(control.join("hold")).expect("hold gate"));

    // Zero-padded names sort numerically, so the readerless FIFO is first on
    // every host. Pid 0 is rejected before `kill` (that call would check this
    // process group). `pid_t::MAX` is never allocated, so `kill` reports it gone
    // without reaping a child or depending on which low pids are alive.
    let names = [
        format!("{:010}", 0),
        format!("{:010}", std::process::id()),
        format!("{:010}", libc::pid_t::MAX),
    ];
    assert!(names[0] < names[1] && names[1] < names[2]);
    for name in &names {
        orbit_common::test_env::create_fixture_fifo(&gate.join(name)).expect("fifo");
    }

    let live_fifo = gate.join(&names[1]);
    let (ready_tx, ready_rx) = mpsc::channel();
    let (read_tx, read_rx) = mpsc::channel();
    thread::spawn(move || {
        let reader = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&live_fifo);
        let opened = reader.is_ok();
        let _ = ready_tx.send(opened);
        let Ok(reader) = reader else {
            return;
        };
        let _ = read_tx.send(read_release_byte(reader));
    });
    assert!(
        ready_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("reader thread started"),
        "live reader did not open"
    );

    let release_control = control.to_path_buf();
    let (result_tx, result_rx) = mpsc::channel();
    thread::spawn(move || {
        let started = Instant::now();
        let outcome = release(&release_control);
        let _ = result_tx.send((outcome, started.elapsed()));
    });
    let (outcome, elapsed) = result_rx
        .recv_timeout(RELEASE_DEADLINE + Duration::from_secs(1))
        .expect("release returned within its deadline");
    assert!(
        elapsed < Duration::from_secs(2),
        "an exited backend must not consume the release deadline, took {elapsed:?}"
    );
    let error = outcome.expect_err("an exited backend is reported");
    assert!(
        error.contains("backend exited"),
        "release did not report the exited backend: {error}"
    );
    assert!(
        !error.contains("deadline"),
        "release waited out its deadline: {error}"
    );
    assert!(
        error.contains(&names[0]) && error.contains(&names[2]),
        "release did not name both readerless FIFOs: {error}"
    );
    assert!(
        !error.contains(&names[1]),
        "release reported the live reader as exited: {error}"
    );
    let received = read_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("live reader finished")
        .expect("live reader read the release byte");
    assert_eq!(received, b"\n", "release did not wake the remaining reader");
}
