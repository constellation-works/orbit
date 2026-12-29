use orbit_core::adapter::command::{
    PluginAddOptions, PluginEnableOptions, PluginSecretValue, PluginSummaryJsonProfile,
    plugin_summary_json,
};
use orbit_core::app::plugin;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::fs::symlink;

use super::support::{Fixture, error_code, isolated, json_ok, write_json};

fn install(fixture: &Fixture, extra: &str) {
    let source = fixture.path("source/.orbit-plugin");
    fs::create_dir_all(source.join("bin")).unwrap();
    let backend = source.join("bin/backend.sh");
    fs::write(
        &backend,
        "#!/bin/sh\ncat >/dev/null\nprintf '{\"ok\":true,\"output\":{}}\\n'\n",
    )
    .unwrap();
    fs::set_permissions(&backend, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(source.join("plugin.yaml"), format!(
        "schemaVersion: 2\nkind: Plugin\nmetadata:\n  name: http-fixture\n  version: 0.1.0\n  description: HTTP security fixture.\nspec:\n  backend:\n    type: exec\n    command: bin/backend.sh\n  tools:\n    - name: status\n      description: Read status.\n      execution_kind: read_only\n      mcp_scope: workspace\n{extra}"
    )).unwrap();
    plugin::add_plugin(
        fixture.runtime.host(),
        source.to_str().unwrap(),
        &PluginAddOptions::default(),
    )
    .unwrap();
}

#[test]
fn dashboard_enable_requires_file_consent() {
    isolated("plugins::dashboard_enable_requires_file_consent", || {
        let fixture = Fixture::new();
        install(&fixture, "");
        let witness = fixture.global.join("plugins/.grants/http-fixture.json");
        let before: Value = serde_json::from_slice(&fs::read(&witness).unwrap()).unwrap();
        assert_eq!(before["files"]["granted"], false);
        let server = fixture.server(true);
        let enable = || {
            server.send(
                "POST",
                "/api/plugins/http-fixture/enable?workspace=ws_http_fixture",
                json!({"scope":"host"}),
            )
        };
        let error = error_code(enable(), 409, "plugin_refused");
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains("orbit plugin enable http-fixture")
        );
        assert_eq!(
            json_ok(server.get("/api/plugins?workspace=ws_http_fixture"))[0]["host_enabled"],
            false
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&witness).unwrap()).unwrap(),
            before
        );

        plugin::enable_plugin(
            fixture.runtime.host(),
            "http-fixture",
            &PluginEnableOptions::default(),
        )
        .unwrap();
        plugin::disable_plugin(fixture.runtime.host(), "http-fixture").unwrap();
        let consent: Value = serde_json::from_slice(&fs::read(&witness).unwrap()).unwrap();
        assert_eq!(consent["files"]["granted"], true);
        assert_eq!(json_ok(enable())["plugin"]["host_enabled"], true);
        let after: Value = serde_json::from_slice(&fs::read(&witness).unwrap()).unwrap();
        assert_eq!(after["files"], consent["files"]);
        assert_eq!(after["program_digests"], consent["program_digests"]);
    });
}

#[test]
fn plugin_enable_requires_matching_recorded_grants_and_program_paths() {
    isolated(
        "plugins::plugin_enable_requires_matching_recorded_grants_and_program_paths",
        || {
            let fixture = Fixture::new();
            install(
                &fixture,
                "  permissions:\n    network: loopback\n  requires:\n    programs: [sh]\n",
            );
            let server = fixture.server(true);
            let enable = || {
                server.send(
                    "POST",
                    "/api/plugins/http-fixture/enable?workspace=ws_http_fixture",
                    json!({"scope":"host"}),
                )
            };
            error_code(enable(), 409, "plugin_refused");
            plugin::enable_plugin(
                fixture.runtime.host(),
                "http-fixture",
                &PluginEnableOptions::default(),
            )
            .unwrap();
            plugin::disable_plugin(fixture.runtime.host(), "http-fixture").unwrap();
            error_code(enable(), 409, "plugin_refused");
            let listed = json_ok(server.get("/api/plugins?workspace=ws_http_fixture"));
            assert_eq!(
                listed[0]["host_orbit_version"],
                env!("CARGO_PKG_VERSION"),
                "plugin certification is compared with the serving host version"
            );
            assert_eq!(
                listed[0]["host_enabled"], false,
                "HTTP cannot mint consent on behalf of an operator"
            );

            plugin::enable_plugin(
                fixture.runtime.host(),
                "http-fixture",
                &PluginEnableOptions {
                    grants: vec!["network".into()],
                    ..Default::default()
                },
            )
            .unwrap();
            plugin::disable_plugin(fixture.runtime.host(), "http-fixture").unwrap();
            let witness = fixture.global.join("plugins/.grants/http-fixture.json");
            let mut recorded: Value = serde_json::from_slice(&fs::read(&witness).unwrap()).unwrap();
            recorded["programs"]["sh"] = json!("/changed/sh");
            write_json(&witness, recorded);
            error_code(enable(), 409, "plugin_refused");
            assert_eq!(
                json_ok(server.get("/api/plugins?workspace=ws_http_fixture"))[0]["host_enabled"],
                false
            );

            plugin::enable_plugin(
                fixture.runtime.host(),
                "http-fixture",
                &PluginEnableOptions::default(),
            )
            .unwrap();
            plugin::disable_plugin(fixture.runtime.host(), "http-fixture").unwrap();
            let enabled = json_ok(enable());
            assert_eq!(
                enabled["plugin"]["host_enabled"], true,
                "matching reviewed consent permits HTTP re-enable"
            );
        },
    );
}

#[test]
fn plugin_program_paths_abbreviate_home_on_http_only() {
    isolated(
        "plugins::plugin_program_paths_abbreviate_home_on_http_only",
        || {
            let fixture = Fixture::new();
            let home = fixture.path("real-home");
            let home_link = fixture.path("home-link");
            let sibling = fixture.path("real-home-sibling");
            let bin = home.join(".local/bin");
            fs::create_dir_all(&bin).unwrap();
            let sibling_bin = sibling.join("bin");
            fs::create_dir_all(&sibling_bin).unwrap();
            symlink(&home, &home_link).unwrap();
            let uv = bin.join("uv-fixture");
            let shadow_sh = bin.join("sh");
            let outside = sibling_bin.join("outside-fixture");
            for file in [&uv, &shadow_sh, &outside] {
                fs::write(file, "#!/bin/sh\nexit 0\n").unwrap();
                fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
            }
            // `uv-fixture` is declared by absolute path, so its recorded path is
            // the home-directory file. `sh` is a bare name: enable records the
            // system shell, and the server's PATH resolves it to the shadowing
            // executable under the home directory.
            install(
                &fixture,
                &format!(
                    "  requires:\n    programs: [\"{}\", \"{}\", sh]\n",
                    uv.display(),
                    outside.display()
                ),
            );
            plugin::enable_plugin(
                fixture.runtime.host(),
                "http-fixture",
                &PluginEnableOptions::default(),
            )
            .unwrap();

            // Operator mode, so the enable call below is authorized.
            let home_env = home_link.as_os_str();
            let server = fixture.server_with_path_envs(true, &bin, &[("HOME", home_env)]);
            let listed = json_ok(server.get("/api/plugins?workspace=ws_http_fixture"));
            let http = &listed[0]["programs"];
            assert_eq!(http[0]["name"], uv.display().to_string());
            assert_eq!(
                http[0]["path"], "~/.local/bin/uv-fixture",
                "HTTP program paths abbreviate the home directory like source and install_path"
            );
            assert_eq!(
                http[1]["path"],
                fs::canonicalize(&outside).unwrap().to_str().unwrap(),
                "a sibling path that shares the home's text prefix stays unchanged"
            );
            assert_eq!(
                http[2]["resolves_to"], "~/.local/bin/sh",
                "HTTP resolves_to abbreviates the home directory like source and install_path"
            );

            // Enable answers with the same projection: disable in process, then
            // re-enable over HTTP with the consent already recorded. A re-enable
            // re-resolves bare names on the server's PATH, so this server keeps
            // the PATH the consent was recorded under; the shadowing server would
            // correctly refuse it as changed consent.
            plugin::disable_plugin(fixture.runtime.host(), "http-fixture").unwrap();
            let plain = fixture.server_with_envs(true, &[("HOME", home_env)]);
            let enabled = json_ok(plain.send(
                "POST",
                "/api/plugins/http-fixture/enable?workspace=ws_http_fixture",
                json!({"scope": "host"}),
            ));
            assert_eq!(
                enabled["plugin"]["programs"][0]["path"], "~/.local/bin/uv-fixture",
                "the enable response abbreviates the home directory like the listing"
            );

            // Reopen so the in-process runtime loads the plugin installed above;
            // an empty append leaves `config.toml` as it was.
            let fixture = fixture.with_workspace_config("");
            let summaries = plugin::list_plugins(fixture.runtime.host()).unwrap();
            let cli = plugin_summary_json(&summaries[0], PluginSummaryJsonProfile::Cli);
            assert_eq!(
                cli["programs"][0]["path"],
                fs::canonicalize(&uv).unwrap().to_str().unwrap(),
                "CLI plugin JSON keeps the literal filesystem path"
            );
            assert_eq!(
                http[2]["path"], cli["programs"][2]["path"],
                "a program outside the home directory reads the same on both surfaces"
            );
        },
    );
}

#[test]
fn plugin_listings_never_expose_stored_secret_values() {
    isolated(
        "plugins::plugin_listings_never_expose_stored_secret_values",
        || {
            const SECRET: &str = "http-secret-marker-687cb9";
            let fixture = Fixture::new();
            install(
                &fixture,
                "  secrets:\n    - name: token\n      description: API token.\n",
            );
            plugin::enable_plugin(
                fixture.runtime.host(),
                "http-fixture",
                &PluginEnableOptions::default(),
            )
            .unwrap();
            plugin::set_plugin_secret(
                fixture.runtime.stored(),
                "http-fixture",
                "token",
                &PluginSecretValue::new(SECRET.into()).unwrap(),
            )
            .unwrap();
            for operator in [false, true] {
                let server = fixture.server(operator);
                for enabled in [true, false] {
                    if !enabled {
                        plugin::disable_plugin(fixture.runtime.host(), "http-fixture").unwrap();
                    }
                    let response = server.get("/api/plugins?workspace=ws_http_fixture");
                    assert_eq!(response.status().as_u16(), 200);
                    let text = response.text().unwrap();
                    assert!(
                        !text.contains(SECRET),
                        "plugin HTTP listings must never expose a persisted secret"
                    );
                    let listed: Value = serde_json::from_str(&text).unwrap();
                    assert_eq!(listed[0]["name"], "http-fixture");
                    assert_eq!(listed[0]["host_enabled"], enabled);
                }
                plugin::enable_plugin(
                    fixture.runtime.host(),
                    "http-fixture",
                    &PluginEnableOptions::default(),
                )
                .unwrap();
            }
        },
    );
}
