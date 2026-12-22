//! Sweep-clock direct usage reads for Antigravity (`usage --json`).
//! Reads without a run are throttled to at most once every five minutes per
//! enabled provider account, skipping providers without an enabled crew, and
//! leaving stored rows untouched when a read fails, times out or is unreadable.

#[cfg(unix)]
mod unix {
    use chrono::{DateTime, Duration, TimeZone, Utc};
    use orbit_common::OrbitError;
    use orbit_core::app::routine::{
        DiscoveredWorkspaces, RoutineMachineIdentity, RoutineWorkspaceProvider, SweepOptions,
    };
    use orbit_core::runtime::Run;
    use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
    use orbit_types::workspace::{Workspace, WorkspaceStatus};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use tempfile::TempDir;

    const ANTIGRAVITY_USAGE_FIXTURE: &str = include_str!(
        "../../../orbit-agent/tests/provider_invocation/fixtures/antigravity_usage.json"
    );

    const ANTIGRAVITY_EXECUTOR: &str = include_str!("../../assets/executors/antigravity.yaml");

    struct SingleWorkspace(Run);

    impl RoutineWorkspaceProvider for SingleWorkspace {
        fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
            let workspace = Workspace {
                id: self.0.base().workspace_id()?,
                name: "usage-sweep-workspace".into(),
                retired_names: Vec::new(),
                owner_machine_id: None,
                git_remote: None,
                ship_mode: None,
                base_branch: "main".into(),
                status: WorkspaceStatus::Active,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            };
            Ok(DiscoveredWorkspaces {
                entries: vec![(workspace, self.0.clone())],
                ..DiscoveredWorkspaces::default()
            })
        }
    }

    fn isolated_with_fake_bin(test: &str) -> bool {
        const MARKER: &str = "ORBIT_TEST_PROVIDER_USAGE_SWEEP_CHILD";
        if std::env::var(MARKER).as_deref() == Ok(test) {
            return true;
        }
        let home = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let fake_bin = home.path().join("fake-bin");
        fs::create_dir_all(&fake_bin).unwrap();
        let inherited_path = std::env::var("PATH").unwrap_or_default();
        let path = if inherited_path.is_empty() {
            fake_bin.display().to_string()
        } else {
            format!("{}:{inherited_path}", fake_bin.display())
        };
        let qualified = format!("provider_usage_sweep::unix::{test}");
        let mut command = Command::new(std::env::current_exe().unwrap());
        orbit_common::test_env::clear_inherited_authority(|key| {
            command.env_remove(key);
        });
        command
            .args(["--exact", &qualified, "--nocapture", "--test-threads=1"])
            .env(MARKER, test)
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env("PATH", path)
            .current_dir(home.path());
        let logs = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let output = orbit_common::test_env::run_child_test(&mut command, &qualified, logs.path());
        orbit_common::test_env::assert_child_test_passed(
            &qualified,
            output.status,
            &output.stdout,
            &output.stderr,
        );
        false
    }

    fn write_script(path: &Path, body: &str) {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn call_count(path: &Path) -> usize {
        fs::read_to_string(path)
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }

    fn open_workspace(global: &Path, repo: &Path, config: &str) -> Run {
        fs::create_dir_all(global.join("resources/executors")).unwrap();
        fs::create_dir_all(repo.join(".orbit")).unwrap();
        fs::write(
            global.join("resources/executors/antigravity.yaml"),
            ANTIGRAVITY_EXECUTOR,
        )
        .unwrap();
        fs::write(repo.join(".orbit/config.toml"), config).unwrap();
        orbit_core::composition::from_roots(global, &repo.join(".orbit")).unwrap()
    }

    fn tick(global: &Path, runtime: &Run, now: DateTime<Utc>) {
        orbit_core::test_support::run_sweep_at(
            global,
            SweepOptions::default(),
            RoutineMachineIdentity {
                machine_id: "usage-sweep-machine".into(),
                machine_name: "usage-sweep-host".into(),
            },
            &SingleWorkspace(runtime.clone()),
            now,
        )
        .expect("sweep tick succeeds");
    }

    fn home_dir() -> PathBuf {
        PathBuf::from(std::env::var_os("HOME").expect("isolated HOME"))
    }

    #[test]
    fn sweep_reads_only_enabled_antigravity_accounts_every_five_minutes() {
        if !isolated_with_fake_bin(
            "sweep_reads_only_enabled_antigravity_accounts_every_five_minutes",
        ) {
            return;
        }
        let home = home_dir();
        let fake_bin = home.join("fake-bin");
        let agy_calls = home.join("agy.calls");
        let agy_response = home.join("agy-usage.json");
        fs::write(&agy_response, ANTIGRAVITY_USAGE_FIXTURE).unwrap();
        write_script(
            &fake_bin.join("agy"),
            &format!(
                "#!/bin/sh\n[ \"$*\" = 'usage --json' ] || exit 9\nprintf 'call\\n' >> '{}'\ncat '{}'\n",
                agy_calls.display(),
                agy_response.display()
            ),
        );
        let global = home.join("global");
        let repo = home.join("repo");
        let both_enabled = r#"[workflow]
default_crew = "gemini-flash"

[crews.gemini-flash]
provider = "antigravity"
model = "gemini-3.8-flash-high"

[crews.grok-code]
provider = "grok"
model = "grok-code-fast-1"
"#;
        let runtime = open_workspace(&global, &repo, both_enabled);
        let t0 = Utc.with_ymd_and_hms(2026, 10, 24, 8, 0, 0).unwrap()
            + Duration::nanoseconds(123_456_789);

        // Only Antigravity is polled, even with a Grok crew enabled.
        tick(&global, &runtime, t0);
        assert_eq!(call_count(&agy_calls), 1);

        let limits = runtime.stored().provider_limits().unwrap();
        let flash = limits
            .iter()
            .find(|obs| {
                obs.provider == "antigravity"
                    && obs.model.as_deref() == Some("flash")
                    && obs.window.as_deref() == Some("gemini-5h")
            })
            .expect("antigravity gemini-5h stored");
        assert_eq!(flash.source, ProviderLimitSource::Event);
        assert_eq!(flash.used_percent, Some(9.81));
        assert_eq!(flash.observed_at.timestamp_micros(), t0.timestamp_micros());
        assert_eq!(flash.run_id, None);

        assert!(limits.iter().all(|row| row.provider != "grok"));
        let attempts: serde_json::Value = serde_json::from_slice(
            &fs::read(global.join("state/provider-usage-reads.json")).unwrap(),
        )
        .unwrap();
        assert!(attempts.get("antigravity").is_some());
        assert!(attempts.get("grok").is_none());

        tick(&global, &runtime, t0 + Duration::minutes(4));
        assert_eq!(call_count(&agy_calls), 1);
        tick(&global, &runtime, t0 + Duration::minutes(5));
        assert_eq!(call_count(&agy_calls), 2);

        // Disabling Antigravity stops the reads.
        let claude_only = r#"[workflow]
default_crew = "opus"

[crews.opus]
provider = "claude"
model = "opus-model"

[crews.gemini-flash]
provider = "antigravity"
model = "gemini-3.8-flash-high"
enabled = false
"#;
        let runtime = open_workspace(&global, &repo, claude_only);
        tick(&global, &runtime, t0 + Duration::minutes(20));
        assert_eq!(call_count(&agy_calls), 2);
    }

    #[test]
    fn sweep_ignores_failed_timed_out_and_unreadable_usage_reads() {
        if !isolated_with_fake_bin("sweep_ignores_failed_timed_out_and_unreadable_usage_reads") {
            return;
        }
        let home = home_dir();
        let fake_bin = home.join("fake-bin");
        let agy_calls = home.join("agy.calls");
        let mode_file = home.join("mode.txt");
        let agy_response = home.join("agy-usage.json");
        fs::write(&agy_response, ANTIGRAVITY_USAGE_FIXTURE).unwrap();

        // `fail` prints a readable body but exits non-zero, and `timeout`
        // prints one only after the five-second reader timeout.
        write_script(
            &fake_bin.join("agy"),
            &format!(
                "#!/bin/sh\n[ \"$*\" = 'usage --json' ] || exit 9\nprintf 'call\\n' >> '{}'\nmode=\"$(cat '{}')\"\ncase \"$mode\" in\n\
                 fail) cat '{response}'; exit 1 ;;\n\
                 unreadable) printf 'not json' ;;\n\
                 timeout) sleep 6; cat '{response}' ;;\n\
                 esac\n",
                agy_calls.display(),
                mode_file.display(),
                response = agy_response.display()
            ),
        );
        let global = home.join("global");
        let repo = home.join("repo");
        let config = r#"[workflow]
default_crew = "gemini-flash"

[crews.gemini-flash]
provider = "antigravity"
model = "gemini-3.8-flash-high"

[crews.grok-code]
provider = "grok"
model = "grok-code-fast-1"
"#;
        let runtime = open_workspace(&global, &repo, config);
        let t0 = Utc.with_ymd_and_hms(2026, 12, 10, 8, 0, 0).unwrap();

        let seeded_agy = ProviderLimitObservation {
            provider: "antigravity".into(),
            account: None,
            model: Some("gemini".into()),
            window: Some("gemini-weekly".into()),
            exhausted: false,
            source: ProviderLimitSource::Event,
            resets_at: Some(t0 + Duration::days(3)),
            observed_at: t0,
            run_id: Some("prior-run".into()),
            crew: Some("gemini-flash".into()),
            detail: "seeded".into(),
            used_percent: Some(40.0),
            window_minutes: Some(10080),
            gating: true,
            partial: false,
        };
        orbit_core::runtime::record_provider_limit(runtime.stored(), &seeded_agy).unwrap();
        let expected = runtime.stored().provider_limits().unwrap();

        for (index, mode) in ["fail", "unreadable", "timeout"].into_iter().enumerate() {
            fs::write(&mode_file, mode).unwrap();
            let at = t0 + Duration::minutes(5 * (index as i64 + 1));
            tick(&global, &runtime, at);
            assert_eq!(call_count(&agy_calls), index + 1, "agy invoked for {mode}");
            assert_eq!(
                runtime.stored().provider_limits().unwrap(),
                expected,
                "stored rows unchanged after {mode}"
            );
        }
    }
}
