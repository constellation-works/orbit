//! Lane L4: the `github.*` tools' `gh` children run under the cleared `gh`
//! environment. They inherited the whole parent environment, provider keys
//! included, before every `gh` request went through one builder.

#[cfg(unix)]
mod app_deadline_bound {
    use orbit_common::OrbitError;
    use orbit_common::env::GithubApp;
    use orbit_common::fs::io::{FileLockOptions, hold_exclusive_file_lock_options};
    use orbit_tools::github_auth::app::{
        seed_installation_cache, with_api_base, with_clock_advance_after_identity,
    };
    use orbit_tools::github_cli::{LogReadBounds, RunLogRequests, read_run_log_guarded};
    use orbit_tools::github_quota::GithubCaller::Delivery;
    use orbit_tools::github_quota::{self, FixtureGh};
    use serde_json::json;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    use super::app_env;

    const TEST_RSA_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MIIEugIBADANBgkqhkiG9w0BAQEFAASCBKQwggSgAgEAAoIBAQCm2u0dz1peTq24\n\
hrMtjjX3pNRgq6HkFYgmXQeCM6v4I0saUprgYl+/nCzhjMYmDCmAMsSd05H/WQF3\n\
7S1s/zxip4T8n/ZK2F4d/eDbWww5zWbYNJctLvjJqbJtv5WuOzhbvoQ2Y/kVxZQn\n\
IOMKyjXD9hVj/1JMoPhDYMj0WDe3eBo6A7A2zGmAbDgZ1//AVNQlo42YBvMdlkoJ\n\
wD6y1d0cQb7gLoVNF8DHpGr39gpRqWEreO80+onas4cPFLy1a8LCq68GXNJWP4kM\n\
CEnLp69wOjafsToTEVw9CtYVHpLZq0fvG52nwQrlAxtisnMz4mVXuwlELiHBsNUf\n\
2i1EYab5AgMBAAECggEACpAvlMSMzw2iF92HOGoZZo0r2Nbkz+DBFtSq5gZJa9Mo\n\
LQlvvqbbsvC7MqhL3xrEAda09dzwED9dRW9hgdYCx6gdVjT2TbS2+KUa+CgidQJY\n\
8XUa4QRpQbMZlbMcUcR0A/LiweLAYS15/KQrW4KDtt08a3E9j5ZdQT6+WiG/nUDG\n\
AnMLUHwZcuXD1CV8c7xnp/r1BI1NGDZHkkzhaiKD7O8YF9Dm2aER6/RVjV1FBWbg\n\
jSB0tFYnjWEF6MtlaoJKqeGJuJc8mOXdcjw4IjrJw2dXfY9JFJ5b5jFMNsyJ8Uoi\n\
Vz1nYb2l7xOgxktLTnYmV5Z7N/6Xg9AXd5ESh2mHhQKBgQDerHHohl+BMs7AjQeG\n\
JZVcu5/7NYghWyfBqqGvdjaeai8m779g3ZASTfIimCERCLMRG984pqcrXYB3aem4\n\
Y5+t/JYLqp643QIoH/LvBOPkfo+eJTJSQA5Oa8Ov2V+vO21ITOXulaoI3DqR2+Pm\n\
L5sRdUPY1ho8zPb91OMUZOLVfwKBgQC/09gia2rgGNjXQTXgI4yZon6qqe0aGpSN\n\
45CaCJymU5szADrm0x8QNY/iNw7jRx4NLRfnQFfxHvIST0KyglAM3YTJizGX5FNC\n\
7dTqVBD7XjFrkNh08Rhe68wnJycOskpcmEqfwn4xcCkcAtKl1flpIE0urEjdV3kJ\n\
ejIELE9vhwKBgBNPGtWSCWgXsswJrrRYP/p5nqbW/oX99JWbqUeg1Z2pEYur0Imi\n\
zOJ5ddzAGmXyvixmoVW1RdvB0OkJ+yVtJiSdOZmrYvYe3BgEpTlK0EQ5IVUSXqm5\n\
OkRcnex6ygxU9+YEHRAyVDtOdZm+WqXUTPsXkxmTf1T0ZRqfwk07blwbAoGAN2xG\n\
mxM8CslDBVZC8aJzwgPP4xE7fvpFB4XDRq3MTMYFJkQfwIcpB27iRnKv63ylsxrf\n\
OCJABltxh1a9J4Q9CqqJ7g04Y/FFGSZMCPQHAAlj7/cmgwsRhoNMNde7EiTzFTOv\n\
A9+WxEPqrLwoDl/3MqdxhVWjq8fVIabbgpcm0EsCfwR4UYOfsGFcIJl9CAIiVRka\n\
u44WfM0XDgDiTU0/jwShujodtpLxSItBlePia5LVhCnUzAOwWNyqQ8N18Q0FP0ZQ\n\
FjOSep46iySeOWMhVNShL0N8ASafJp8HiCZe+o4C6b4dRRVHTqWC4smRLAfFfMEa\n\
BCHfmiJz+zMwgBzvMH4=\n\
-----END PRIVATE KEY-----\n";

    #[derive(Clone, Copy)]
    enum RouteBehavior {
        Ok,
        Delay(Duration),
        Hold,
    }

    struct FakeAppApi {
        base_url: String,
        requests: Arc<Mutex<Vec<String>>>,
        release: Option<mpsc::Sender<()>>,
        worker: Option<std::thread::JoinHandle<()>>,
    }

    impl FakeAppApi {
        fn start(identity: RouteBehavior, access_tokens: RouteBehavior, token: &str) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let addr = listener.local_addr().unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let recorded = Arc::clone(&requests);
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let token = token.to_string();
            let worker = std::thread::spawn(move || {
                loop {
                    if !matches!(release_rx.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                        break;
                    }
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(_) => break,
                    };
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0_u8; 4096];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]);
                    let request_line = head.lines().next().unwrap_or_default();
                    let route = request_line
                        .split_whitespace()
                        .take(2)
                        .collect::<Vec<_>>()
                        .join(" ");
                    recorded.lock().unwrap().push(route.clone());

                    let (behavior, status, body) = if route == "GET /app" {
                        (identity, "200 OK", r#"{"slug":"orbit-test"}"#.to_string())
                    } else if route.starts_with("POST /app/installations/")
                        && route.ends_with("/access_tokens")
                    {
                        (
                            access_tokens,
                            "201 Created",
                            json!({
                                "token": token,
                                "expires_at": "2099-01-01T00:00:00Z",
                                "permissions": {},
                                "repository_selection": "all",
                            })
                            .to_string(),
                        )
                    } else {
                        (
                            RouteBehavior::Ok,
                            "404 Not Found",
                            r#"{"message":"unexpected"}"#.to_string(),
                        )
                    };

                    match behavior {
                        RouteBehavior::Ok => {}
                        RouteBehavior::Delay(delay) => {
                            let _ = release_rx.recv_timeout(delay);
                        }
                        RouteBehavior::Hold => {
                            let _ = release_rx.recv_timeout(Duration::from_secs(10));
                            continue;
                        }
                    }

                    let date = chrono::Utc::now().to_rfc2822();
                    let response = format!(
                        "HTTP/1.1 {status}\r\nDate: {date}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
            });
            Self {
                base_url: format!("http://{addr}"),
                requests,
                release: Some(release_tx),
                worker: Some(worker),
            }
        }

        fn url(&self) -> &str {
            &self.base_url
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for FakeAppApi {
        fn drop(&mut self) {
            if let Some(tx) = self.release.take() {
                let _ = tx.send(());
            }
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    struct HeldLock {
        release: Option<mpsc::Sender<()>>,
        worker: Option<std::thread::JoinHandle<()>>,
    }

    impl HeldLock {
        fn hold(path: std::path::PathBuf) -> Self {
            let (ready_tx, ready_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel::<()>();
            let worker = std::thread::spawn(move || {
                let _guard = hold_exclusive_file_lock_options(
                    &path,
                    "test app lock holder",
                    FileLockOptions::default(),
                )
                .unwrap();
                ready_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(30));
            });
            ready_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("holder took lock");
            Self {
                release: Some(release_tx),
                worker: Some(worker),
            }
        }
    }

    impl Drop for HeldLock {
        fn drop(&mut self) {
            if let Some(tx) = self.release.take() {
                let _ = tx.send(());
            }
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    fn write_app_env(fixture: &TempDir) -> (orbit_common::Env, GithubApp) {
        let key_path = fixture.path().join("app.pem");
        std::fs::write(&key_path, TEST_RSA_PRIVATE_KEY_PEM).unwrap();
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        app_env(fixture, "app.pem")
    }

    fn app_cache_path(app: &GithubApp) -> std::path::PathBuf {
        let dir = app.global_dir.join("state/github-app");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        dir.join(format!("installation-{}.json", app.installation_id))
    }

    fn write_script_gh(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
        let gh = dir.join("gh");
        std::fs::write(&gh, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o700)).unwrap();
        gh
    }

    #[test]
    fn app_token_lock_contention_is_bounded_by_caller_gh_budget() {
        let fixture = TempDir::new().unwrap();
        let gh = FixtureGh::create(fixture.path(), false).unwrap();
        let (env, app) = write_app_env(&fixture);
        let api = FakeAppApi::start(RouteBehavior::Ok, RouteBehavior::Ok, "fresh-token");
        let _lock = HeldLock::hold(app_cache_path(&app));

        let req = orbit_tools::github_cli::gh_exec_request(
            vec!["api".into(), "repos/acme/orbit".into()],
            None,
            80,
        );
        let started = Instant::now();
        let run_res = with_api_base(api.url(), || {
            github_quota::run_gh_request(&env, Delivery, &req)
        })
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "contended App lock must stay inside 80 ms budget, took {:?}",
            started.elapsed()
        );
        assert!(run_res.timed_out && !run_res.success, "{run_res:?}");

        let started = Instant::now();
        let admit_err = with_api_base(api.url(), || {
            github_quota::admit_gh_request_within_budget(&env, Delivery, &req)
        })
        .expect_err("exhausted budget must return ProcessTimeout");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            matches!(admit_err, OrbitError::ProcessTimeout { timeout_ms: 80, .. }),
            "{admit_err:?}"
        );

        let mut requests =
            RunLogRequests::from_input(&json!({"run": "123", "repo": "acme/orbit"})).unwrap();
        requests.run_log.timeout_ms = Some(80);
        let started = Instant::now();
        let log_err = with_api_base(api.url(), || {
            read_run_log_guarded(
                &env,
                &requests,
                LogReadBounds::new(4096),
                None,
                &|request| github_quota::admit_gh_request_within_budget(&env, Delivery, request),
            )
        })
        .err()
        .expect("guarded log read must time out on contended App lock");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            matches!(log_err, OrbitError::ProcessTimeout { timeout_ms: 80, .. }),
            "{log_err:?}"
        );

        assert!(
            api.requests().is_empty(),
            "lock expiry must not start HTTP mint requests: {:?}",
            api.requests()
        );
        assert!(
            gh.calls().is_empty(),
            "lock expiry must not spawn gh: {:?}",
            gh.calls()
        );
    }

    #[test]
    fn app_token_mint_requests_are_bounded_and_skip_next_request_or_child_on_expiry() {
        // 1) Hanging first mint request (GET /app) times out within budget without
        //    starting POST /access_tokens or spawning gh.
        let fixture = TempDir::new().unwrap();
        let gh = FixtureGh::create(fixture.path(), false).unwrap();
        let (env, _app) = write_app_env(&fixture);
        let api = FakeAppApi::start(RouteBehavior::Hold, RouteBehavior::Ok, "fresh-token");
        let req = orbit_tools::github_cli::gh_exec_request(
            vec!["api".into(), "repos/acme/orbit".into()],
            None,
            80,
        );
        let started = Instant::now();
        let res = github_quota::with_fixed_clock(|| {
            with_api_base(api.url(), || {
                github_quota::run_gh_request(&env, Delivery, &req)
            })
        })
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "first mint request exceeded 80 ms budget: {:?}",
            started.elapsed()
        );
        assert!(res.timed_out && !res.success, "{res:?}");
        assert_eq!(
            api.requests(),
            vec!["GET /app".to_string()],
            "expired GET /app must not start POST /access_tokens"
        );
        assert!(gh.calls().is_empty(), "{:?}", gh.calls());

        // 2a) Budget exhausted between GET /app and POST /access_tokens skips the
        //     second mint request and gh even when POST would succeed immediately.
        let fixture = TempDir::new().unwrap();
        let gh = FixtureGh::create(fixture.path(), false).unwrap();
        let (env, _app) = write_app_env(&fixture);
        let api = FakeAppApi::start(RouteBehavior::Ok, RouteBehavior::Ok, "fresh-token");
        let req = orbit_tools::github_cli::gh_exec_request(
            vec!["api".into(), "repos/acme/orbit".into()],
            None,
            120,
        );
        let err = github_quota::with_fixed_clock(|| {
            with_clock_advance_after_identity(Duration::from_millis(120), || {
                with_api_base(api.url(), || {
                    github_quota::admit_gh_request_within_budget(&env, Delivery, &req)
                })
            })
        })
        .expect_err("budget exhausted after GET /app must expire before POST /access_tokens");
        assert!(
            matches!(
                err,
                OrbitError::ProcessTimeout {
                    timeout_ms: 120,
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(
            api.requests(),
            vec!["GET /app".to_string()],
            "exhausted budget after GET /app must skip POST /access_tokens"
        );
        assert!(gh.calls().is_empty(), "{:?}", gh.calls());

        // 2b) Partial budget consumed by GET /app (40 ms of 120 ms) + hanging
        //     POST /access_tokens times out within the remaining 80 ms without
        //     spawning gh, driven by the fixed clock rather than wall-clock sleep.
        let fixture = TempDir::new().unwrap();
        let gh = FixtureGh::create(fixture.path(), false).unwrap();
        let (env, _app) = write_app_env(&fixture);
        let api = FakeAppApi::start(RouteBehavior::Ok, RouteBehavior::Hold, "fresh-token");
        let req = orbit_tools::github_cli::gh_exec_request(
            vec!["api".into(), "repos/acme/orbit".into()],
            None,
            120,
        );
        let started = Instant::now();
        let err = github_quota::with_fixed_clock(|| {
            with_clock_advance_after_identity(Duration::from_millis(40), || {
                with_api_base(api.url(), || {
                    github_quota::admit_gh_request_within_budget(&env, Delivery, &req)
                })
            })
        })
        .expect_err("hanging POST /access_tokens must expire caller budget");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "second mint request exceeded remaining budget: {:?}",
            started.elapsed()
        );
        assert!(
            matches!(
                err,
                OrbitError::ProcessTimeout {
                    timeout_ms: 120,
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(
            api.requests(),
            vec![
                "GET /app".to_string(),
                "POST /app/installations/99/access_tokens".to_string(),
            ]
        );
        assert!(gh.calls().is_empty(), "{:?}", gh.calls());

        // 3) Successful mint subtracts both mint requests from the child's remaining budget.
        let fixture = TempDir::new().unwrap();
        let _gh = FixtureGh::create(fixture.path(), false).unwrap();
        let (env, _app) = write_app_env(&fixture);
        let api = FakeAppApi::start(
            RouteBehavior::Delay(Duration::from_millis(120)),
            RouteBehavior::Delay(Duration::from_millis(120)),
            "fresh-token",
        );
        let req = orbit_tools::github_cli::gh_exec_request(
            vec!["api".into(), "repos/acme/orbit".into()],
            None,
            1_000,
        );
        let admitted = with_api_base(api.url(), || {
            github_quota::admit_gh_request_within_budget(&env, Delivery, &req)
        })
        .unwrap();
        let left = admitted.timeout_ms.expect("finite budget stays finite");
        assert!(
            (1..=800).contains(&left),
            "240 ms of mint requests must come off 1000 ms budget, left {left} ms"
        );
    }

    #[test]
    fn app_401_refresh_is_bounded_and_uses_only_remaining_time() {
        // 1) run_gh_request: 401 refresh bounded by remaining budget returns timed_out
        //    without starting POST /access_tokens or a second gh child.
        let fixture = TempDir::new().unwrap();
        let calls = fixture.path().join("calls");
        write_script_gh(
            fixture.path(),
            &format!(
                "printf '%s\\n' \"$GH_TOKEN\" >> '{}'\n\
                 if [ \"$GH_TOKEN\" = stale-token ]; then\n\
                   echo 'gh: Bad credentials (HTTP 401)' >&2\n\
                   exit 1\n\
                 fi\n\
                 echo 'ok'",
                calls.display()
            ),
        );
        let (env, app) = write_app_env(&fixture);
        seed_installation_cache(&app, "stale-token").unwrap();
        let api = FakeAppApi::start(RouteBehavior::Hold, RouteBehavior::Ok, "fresh-token");
        let req = orbit_tools::github_cli::gh_exec_request(
            vec!["api".into(), "repos/acme/orbit".into()],
            None,
            1_000,
        );
        let started = Instant::now();
        let res = github_quota::with_fixed_clock(|| {
            with_api_base(api.url(), || {
                github_quota::run_gh_request(&env, Delivery, &req)
            })
        })
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "401 refresh exceeded its transport timeout: {:?}",
            started.elapsed()
        );
        assert!(res.timed_out && !res.success, "{res:?}");
        assert_eq!(api.requests(), vec!["GET /app".to_string()]);
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap(),
            "stale-token\n",
            "exhausted 401 refresh must not spawn a retry child"
        );

        // 2) run_gh_request: a successful 401 refresh leaves only the remaining
        //    budget for retry. The fixed clock advances exactly 120 ms after
        //    identity. Those handed values are also the children's real
        //    wall-clock kill deadlines, so pre-write sleeps spend them.
        //    The normal run below uses a 1,000 ms budget with no pre-write
        //    sleeps in either child: the initial child receives 1,000 ms and
        //    the retry exactly 880 ms, leaving the full deadlines for shell
        //    start-up and the token writes. A separate controlled run sleeps
        //    400 ms (stale child) and 300 ms (retry child) before writing,
        //    but under a larger 2,000 ms budget: it receives 2,000 ms /
        //    1,880 ms, leaving 1,600 ms / 1,580 ms of start-up margin after
        //    those delays, so it does not shrink the normal run's margins.
        //    Case 3's successful refresh differs: it uses the real clock
        //    across a 200 ms identity delay, so `guarded_log_read` clamps
        //    its retry to only the remaining time (asserted `<= 850 ms`),
        //    not an exact remaining value like the normal run's 880 ms.
        let run_retry_case =
            |budget_ms: u64, stale_delay: Option<&str>, retry_delay: Option<&str>| {
                let fixture = TempDir::new().unwrap();
                let calls = fixture.path().join("calls");
                let mut script = String::from("if [ \"$GH_TOKEN\" = stale-token ]; then\n");
                if let Some(delay) = stale_delay {
                    script.push_str(&format!("sleep {delay}\n"));
                }
                script.push_str(&format!(
                    "printf '%s\\n' \"$GH_TOKEN\" >> '{}'\n",
                    calls.display()
                ));
                script.push_str("echo 'gh: Bad credentials (HTTP 401)' >&2\nexit 1\nfi\n");
                if let Some(delay) = retry_delay {
                    script.push_str(&format!("sleep {delay}\n"));
                }
                script.push_str(&format!(
                    "printf '%s\\n' \"$GH_TOKEN\" >> '{}'\nexec sleep 30\n",
                    calls.display()
                ));
                write_script_gh(fixture.path(), &script);
                let (env, app) = write_app_env(&fixture);
                seed_installation_cache(&app, "stale-token").unwrap();
                let api = FakeAppApi::start(RouteBehavior::Ok, RouteBehavior::Ok, "fresh-token");
                let req = orbit_tools::github_cli::gh_exec_request(
                    vec!["api".into(), "repos/acme/orbit".into()],
                    None,
                    budget_ms,
                );
                let started = Instant::now();
                let (res, observed_timeouts) = github_quota::with_observed_process_timeouts(|| {
                    github_quota::with_fixed_clock(|| {
                        with_clock_advance_after_identity(Duration::from_millis(120), || {
                            with_api_base(api.url(), || {
                                github_quota::run_gh_request(&env, Delivery, &req)
                            })
                        })
                    })
                });
                (
                    res.unwrap(),
                    observed_timeouts,
                    started.elapsed(),
                    std::fs::read_to_string(&calls).unwrap(),
                    api.requests(),
                )
            };

        let assert_retry_case = |label: &str,
                                 budget_ms: u64,
                                 stale_delay: Option<&str>,
                                 retry_delay: Option<&str>| {
            let (res, observed_timeouts, elapsed, calls, requests) =
                run_retry_case(budget_ms, stale_delay, retry_delay);
            let retry_budget_ms = budget_ms - 120;
            assert_eq!(
                observed_timeouts,
                vec![Some(budget_ms), Some(retry_budget_ms)],
                "{label}: retry child must receive only the remaining {retry_budget_ms} ms budget, not the original {budget_ms} ms budget"
            );
            assert!(
                elapsed < Duration::from_secs(4),
                "{label}: retry child must be killed at remaining budget, took {elapsed:?}"
            );
            assert!(res.timed_out && !res.success, "{label}: {res:?}");
            assert_eq!(calls, "stale-token\nfresh-token\n", "{label}");
            assert_eq!(
                requests,
                vec![
                    "GET /app".to_string(),
                    "POST /app/installations/99/access_tokens".to_string(),
                ],
                "{label}: the successful refresh must complete both mint requests"
            );
        };

        assert_retry_case("normal run without pre-write sleeps", 1_000, None, None);
        assert_retry_case(
            "controlled child startup delays",
            2_000,
            Some("0.4"),
            Some("0.3"),
        );

        // 3) guarded_log_read: exhausted 401 refresh returns ProcessTimeout without retry child;
        //    successful 401 refresh passes only the remaining budget to the retry guard & child.
        let fixture = TempDir::new().unwrap();
        let calls = fixture.path().join("calls");
        write_script_gh(
            fixture.path(),
            &format!(
                "printf '%s\\n' \"$GH_TOKEN\" >> '{}'\n\
                 if [ \"$GH_TOKEN\" = stale-token ]; then\n\
                   echo 'gh: Bad credentials (HTTP 401)' >&2\n\
                   exit 1\n\
                 fi\n\
                 echo 'refreshed log line'",
                calls.display()
            ),
        );
        let (env, app) = write_app_env(&fixture);
        seed_installation_cache(&app, "stale-token").unwrap();
        let api = FakeAppApi::start(RouteBehavior::Hold, RouteBehavior::Ok, "fresh-token");
        let mut requests =
            RunLogRequests::from_input(&json!({"run": "123", "repo": "acme/orbit"})).unwrap();
        // Reproduce the empty exchange: admission alone uses the old budget.
        requests.run_log.timeout_ms = Some(140);
        let err = with_api_base(api.url(), || {
            read_run_log_guarded(
                &env,
                &requests,
                LogReadBounds::new(4096),
                None,
                &|request| {
                    std::thread::sleep(Duration::from_millis(200));
                    github_quota::admit_gh_request_within_budget(&env, Delivery, request)
                },
            )
        })
        .err()
        .expect("admission delay must exhaust the original budget");
        assert!(
            matches!(
                err,
                OrbitError::ProcessTimeout {
                    timeout_ms: 140,
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(api.requests().is_empty());
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap_or_default(),
            "",
            "expired admission must not start even the stale-token child"
        );

        std::fs::write(&calls, "").unwrap();
        seed_installation_cache(&app, "stale-token").unwrap();
        requests.run_log.timeout_ms = Some(1_000);
        let started = Instant::now();
        // Model scheduling before admission independently of the deadline clock.
        // The delay alone exceeds the old 140 ms budget: on a real clock it
        // would expire before the child could report 401 or GET /app start.
        // The held HTTP request still uses its real, bounded transport timeout.
        let err = github_quota::with_fixed_clock(|| {
            with_api_base(api.url(), || {
                read_run_log_guarded(
                    &env,
                    &requests,
                    LogReadBounds::new(4096),
                    None,
                    &|request| {
                        std::thread::sleep(Duration::from_millis(200));
                        github_quota::admit_gh_request_within_budget(&env, Delivery, request)
                    },
                )
            })
        })
        .err()
        .expect("exhausted 401 refresh in guarded log read must time out");
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(
            matches!(
                err,
                OrbitError::ProcessTimeout {
                    timeout_ms: 1_000,
                    ..
                }
            ),
            "{err:?}"
        );
        assert_eq!(api.requests(), vec!["GET /app".to_string()]);
        assert_eq!(std::fs::read_to_string(&calls).unwrap(), "stale-token\n");

        // Now allow the 401 refresh to succeed after 200 ms inside a 1000 ms budget.
        std::fs::write(&calls, "").unwrap();
        seed_installation_cache(&app, "stale-token").unwrap();
        let api = FakeAppApi::start(
            RouteBehavior::Delay(Duration::from_millis(200)),
            RouteBehavior::Ok,
            "fresh-token",
        );
        requests.run_log.timeout_ms = Some(1_000);
        let observed_timeouts = Mutex::new(Vec::new());
        let read = with_api_base(api.url(), || {
            read_run_log_guarded(
                &env,
                &requests,
                LogReadBounds::new(4096),
                None,
                &|request| {
                    let admitted =
                        github_quota::admit_gh_request_within_budget(&env, Delivery, request)?;
                    observed_timeouts
                        .lock()
                        .unwrap()
                        .push(admitted.timeout_ms.expect("finite"));
                    Ok(admitted)
                },
            )
        })
        .expect("successful 401 refresh must complete guarded log read");
        assert!(
            read.log.text.contains("refreshed log line"),
            "{:?}",
            read.log.text
        );
        let timeouts = observed_timeouts.into_inner().unwrap();
        assert_eq!(timeouts.len(), 2, "initial + retry admission: {timeouts:?}");
        assert!(
            timeouts[1] <= 850,
            "retry attempt must use only time left after first call + 200 ms refresh: {timeouts:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap(),
            "stale-token\nfresh-token\n"
        );
        assert_eq!(
            api.requests(),
            vec![
                "GET /app".to_string(),
                "POST /app/installations/99/access_tokens".to_string()
            ]
        );
    }

    #[test]
    fn guarded_log_read_evicts_rejected_replacement_without_removing_other_credential() {
        let cases = [
            (
                "second 401 evicts replacement token B",
                "gh: Bad credentials (HTTP 401)",
                None,
                None,
            ),
            (
                "second 401 preserves concurrent credential C",
                "gh: Bad credentials (HTTP 401)",
                Some("token-c"),
                Some("token-c"),
            ),
            (
                "second 403 preserves replacement token B",
                "gh: Resource not accessible by integration (HTTP 403)",
                None,
                Some("token-b"),
            ),
            (
                "second 502 preserves replacement token B",
                "HTTP 502: Bad Gateway",
                None,
                Some("token-b"),
            ),
        ];

        for (label, second_diagnostic, swap_to_c, expected_cached) in cases {
            let fixture = TempDir::new().unwrap();
            let (env, app) = app_env(&fixture, "unused.pem");
            let cache_path = app_cache_path(&app);
            let calls = fixture.path().join("calls");
            let record_b = fixture.path().join("record-b");
            let record_c = fixture.path().join("record-c");

            seed_installation_cache(&app, "token-b").unwrap();
            std::fs::copy(&cache_path, &record_b).unwrap();
            if let Some(token_c) = swap_to_c {
                seed_installation_cache(&app, token_c).unwrap();
                std::fs::copy(&cache_path, &record_c).unwrap();
            }
            seed_installation_cache(&app, "token-a").unwrap();

            let swap_c_cmd = if swap_to_c.is_some() {
                format!("cp '{}' '{}'\n", record_c.display(), cache_path.display())
            } else {
                String::new()
            };
            write_script_gh(
                fixture.path(),
                &format!(
                    "printf '%s\\n' \"$GH_TOKEN\" >> '{}'\n\
                     if [ \"$GH_TOKEN\" = token-a ]; then\n\
                       cp '{}' '{}'\n\
                       echo 'gh: Bad credentials (HTTP 401)' >&2\n\
                       exit 1\n\
                     fi\n\
                     {swap_c_cmd}\
                     echo '{second_diagnostic}' >&2\n\
                     exit 1",
                    calls.display(),
                    record_b.display(),
                    cache_path.display(),
                ),
            );

            let mut requests =
                RunLogRequests::from_input(&json!({"run": "123", "repo": "acme/orbit"})).unwrap();
            requests.run_log.timeout_ms = Some(10_000);
            let error = read_run_log_guarded(
                &env,
                &requests,
                LogReadBounds::new(4096),
                None,
                &|request| github_quota::admit_gh_request_within_budget(&env, Delivery, request),
            )
            .err()
            .expect(label);
            assert!(
                error.to_string().contains(second_diagnostic),
                "{label}: expected `{second_diagnostic}`, got {error}"
            );
            assert_eq!(
                std::fs::read_to_string(&calls).unwrap(),
                "token-a\ntoken-b\n",
                "{label}: must stop after two spawns"
            );
            let cached = std::fs::read_to_string(&cache_path).unwrap();
            match expected_cached {
                None => assert_eq!(cached, "{}", "{label}"),
                Some(token) => assert!(
                    cached.contains(token),
                    "{label}: expected `{token}` to survive, got {cached}"
                ),
            }
        }
    }

    #[test]
    fn app_preflight_timeout_reports_unusable_through_auth_status() {
        let fixture = TempDir::new().unwrap();
        let gh = FixtureGh::create(fixture.path(), false).unwrap();
        let (env, app) = write_app_env(&fixture);
        let api = FakeAppApi::start(RouteBehavior::Ok, RouteBehavior::Ok, "fresh-token");
        let _lock = HeldLock::hold(app_cache_path(&app));

        let started = Instant::now();
        let answer = with_api_base(api.url(), || {
            let mut registry = orbit_tools::ToolRegistry::new();
            registry.register_builtins();
            let context = orbit_tools::ToolContext {
                env,
                ..orbit_tools::ToolContext::default()
            };
            registry
                .execute("github.auth.status", &context, json!({}))
                .unwrap()
        });
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "contended App lock must stay inside the 15 s auth probe budget, took {:?}",
            started.elapsed()
        );
        assert_eq!(answer["available"], true, "{answer}");
        assert_eq!(answer["authenticated"], false, "{answer}");
        assert_eq!(answer["reason"], "unusable", "{answer}");
        let detail = answer["detail"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert!(
            detail.contains("timed out") || detail.contains("timeout"),
            "a spent preflight budget keeps its timeout detail: {answer}"
        );
        assert!(
            api.requests().is_empty(),
            "preflight timeout must not start HTTP mint requests: {:?}",
            api.requests()
        );
        assert!(
            gh.calls().is_empty(),
            "preflight timeout must not spawn gh: {:?}",
            gh.calls()
        );
    }
}

use orbit_common::env::GithubApp;
use orbit_tools::github_quota::{
    self, FixtureGh, GithubQuotaPolicy, GithubQuotaStore, ObservedQuota, RateLimitAnswer,
};
use orbit_tools::{ToolContext, ToolRegistry};
use serde_json::json;
use tempfile::TempDir;

fn host_env(fixture: &TempDir) -> orbit_common::Env {
    orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", fixture.path().display()),
        ),
        ("HOME".to_string(), fixture.path().display().to_string()),
        ("GH_TOKEN".to_string(), "operator-token".to_string()),
        ("ANTHROPIC_API_KEY".to_string(), "provider-key".to_string()),
        ("OPENAI_API_KEY".to_string(), "provider-key".to_string()),
        ("ORBIT_TASK_ID".to_string(), "ORB-1".to_string()),
        (
            "HTTPS_PROXY".to_string(),
            "http://proxy.invalid".to_string(),
        ),
    ])
}

#[test]
fn github_tools_run_gh_without_the_parent_environment() {
    let fixture = TempDir::new().unwrap();
    let gh = FixtureGh::create(fixture.path(), false).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let context = ToolContext {
        env: host_env(&fixture),
        ..ToolContext::default()
    };
    for (tool, input) in [
        ("github.auth.status", json!({})),
        ("github.pr.list", json!({"repo": "acme/orbit"})),
        (
            "github.pr.state",
            json!({"repo": "acme/orbit", "number": 7}),
        ),
        (
            "github.pr.delivery",
            json!({"repo": "acme/orbit", "number": 7}),
        ),
        (
            "github.tag.list",
            json!({"repo": "acme/orbit", "name": "v1.0.0"}),
        ),
        (
            "github.ref.checks",
            json!({"repo": "acme/orbit", "branch": "main"}),
        ),
    ] {
        let _answer = registry.execute(tool, &context, input);
        let names = gh.last_environment_names();
        assert!(
            names.iter().any(|name| name == "GH_TOKEN"),
            "{tool}: the allowlisted credential reaches gh: {names:?}"
        );
        assert_eq!(
            gh.last_environment_outside_gh_allowlist(),
            Vec::<String>::new(),
            "{tool}: only the baseline and the gh allowlist reach gh"
        );
    }
    // `github.ref.checks` reads the rollup and the rulesets: two calls.
    // `github.pr.delivery` reads a head push only for an open pull request.
    assert_eq!(
        gh.calls().len(),
        7,
        "each tool ran gh once, the required-check read twice: {:?}",
        gh.calls()
    );
}

#[cfg(unix)]
#[test]
fn review_delivery_shares_deadline_between_provider_reads() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    let fixture = TempDir::new().unwrap();
    let gh = fixture.path().join("gh");
    let calls = fixture.path().join("calls");
    std::fs::write(
        &gh,
        format!(
            concat!(
                "#!/bin/sh\nprintf '%s\\n' \"$2\" >> '{}'\n",
                "if [ \"$2\" = graphql ]; then\n  sleep 2\n",
                "  printf '%s' '{{\"data\":{{\"repository\":{{\"pullRequest\":",
                "{{\"state\":\"OPEN\",\"headRefName\":\"branch\",",
                "\"headRepository\":{{\"nameWithOwner\":\"acme/orbit\"}}}}}}}}}}'\n",
                "else\n  exec sleep 30\nfi\n"
            ),
            calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let context = ToolContext {
        env: host_env(&fixture),
        ..ToolContext::default()
    };
    let deadline = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        + 3000;
    let started = Instant::now();
    let answer = registry
        .execute(
            "github.pr.delivery",
            &context,
            json!({"repo": "acme/orbit", "number": 7, "deadline_ms": deadline as u64}),
        )
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(answer["head_push"].is_null(), "{answer}");
    let log = std::fs::read_to_string(calls).unwrap();
    assert!(log.contains("graphql") && log.contains("activity"), "{log}");
}

/// An App-mode lane whose key file is `key` (absent unless the test writes it).
fn app_env(fixture: &TempDir, key: &str) -> (orbit_common::Env, GithubApp) {
    let app = GithubApp {
        client_id: "Iv1.test".to_string(),
        installation_id: 99,
        private_key: fixture.path().join(key),
        global_dir: fixture.path().join("global"),
    };
    std::fs::create_dir_all(&app.global_dir).unwrap();
    (
        host_env(fixture).with_github(Some(app.clone()), Some("test")),
        app,
    )
}

fn auth_status(env: orbit_common::Env) -> serde_json::Value {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let context = ToolContext {
        env,
        ..ToolContext::default()
    };
    registry
        .execute("github.auth.status", &context, json!({}))
        .unwrap()
}

#[test]
fn a_missing_app_key_is_not_an_absent_gh() {
    let fixture = TempDir::new().unwrap();
    let gh = FixtureGh::create(fixture.path(), false).unwrap();
    let (env, _app) = app_env(&fixture, "missing.pem");
    let answer = auth_status(env);
    assert_eq!(answer["available"], true, "{answer}");
    assert_eq!(answer["authenticated"], false, "{answer}");
    assert_eq!(answer["reason"], "credential_refused", "{answer}");
    assert!(
        answer["detail"]
            .as_str()
            .unwrap()
            .contains("GitHub App credential was refused"),
        "{answer}"
    );
    // The refused key neither runs gh nor falls back to a personal login.
    assert!(gh.calls().is_empty(), "{:?}", gh.calls());
}

#[test]
fn a_completed_gh_probe_without_credentials_reports_no_credentials() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = TempDir::new().unwrap();
    let calls = fixture.path().join("calls");
    let gh_path = fixture.path().join("gh");
    std::fs::write(
        &gh_path,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\necho 'gh: Not authenticated (HTTP 401)' >&2\nexit 1\n",
            calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh_path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let answer = auth_status(host_env(&fixture));
    assert_eq!(answer["available"], true, "{answer}");
    assert_eq!(answer["authenticated"], false, "{answer}");
    assert_eq!(answer["reason"], "no_credentials", "{answer}");
    assert!(
        answer["detail"]
            .as_str()
            .unwrap()
            .contains("holds no usable credentials"),
        "{answer}"
    );
    assert!(
        !std::fs::read_to_string(&calls)
            .unwrap_or_default()
            .trim()
            .is_empty(),
        "a completed probe ran gh: {answer}"
    );
}

#[test]
fn a_gh_that_cannot_start_is_absent() {
    let empty = TempDir::new().unwrap();
    let env =
        orbit_common::Env::from_vars([("PATH".to_string(), empty.path().display().to_string())]);
    let answer = auth_status(env);
    assert_eq!(answer["available"], false, "{answer}");
    assert_eq!(answer["authenticated"], false, "{answer}");
    assert_eq!(answer["reason"], "cli_absent", "{answer}");
}

#[test]
fn a_local_quota_hold_keeps_its_reason_and_runs_nothing() {
    let fixture = TempDir::new().unwrap();
    let records = TempDir::new().unwrap();
    let gh = FixtureGh::create(fixture.path(), false).unwrap();
    let (env, app) = app_env(&fixture, "missing.pem");
    orbit_tools::github_auth::app::seed_installation_cache(&app, "installation-token").unwrap();
    let store = GithubQuotaStore::new(records.path().to_path_buf());
    let policy = GithubQuotaPolicy::default();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let account = format!("github.com-installation-{}", app.installation_id);
    store.refresh_if_due(&policy, &account, now, &|| {
        RateLimitAnswer::Known(std::collections::BTreeMap::from([(
            github_quota::RESOURCE_CORE.to_string(),
            ObservedQuota {
                limit: 5000,
                remaining: 0,
                reset_epoch_seconds: now + 1200,
            },
        )]))
    });
    let answer = github_quota::with_scoped_guard(store, policy, || auth_status(env));
    assert_eq!(answer["available"], true, "{answer}");
    assert_eq!(answer["authenticated"], false, "{answer}");
    assert_eq!(answer["reason"], "quota_hold", "{answer}");
    assert!(
        answer["detail"].as_str().unwrap().contains("exhausted"),
        "the hold's own reason survives: {answer}"
    );
    assert!(
        gh.calls().is_empty(),
        "the held read must not run: {:?}",
        gh.calls()
    );
}

#[cfg(unix)]
#[test]
fn registered_auth_status_uses_only_installation_credentials() {
    let fixture = TempDir::new().unwrap();
    let gh = FixtureGh::create(fixture.path(), false).unwrap();
    let app = GithubApp {
        client_id: "Iv1.test".to_string(),
        installation_id: 99,
        private_key: fixture.path().join("unused-key"),
        global_dir: fixture.path().join("global"),
    };
    std::fs::create_dir_all(&app.global_dir).unwrap();
    orbit_tools::github_auth::app::seed_installation_cache(&app, "fixture-installation-token")
        .unwrap();
    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", fixture.path().display()),
        ),
        ("HOME".to_string(), fixture.path().display().to_string()),
        ("GH_TOKEN".to_string(), "operator-token".to_string()),
        (
            "GITHUB_TOKEN".to_string(),
            "personal-github-token".to_string(),
        ),
        (
            "GH_ENTERPRISE_TOKEN".to_string(),
            "enterprise-token".to_string(),
        ),
        (
            "GITHUB_ENTERPRISE_TOKEN".to_string(),
            "github-enterprise-token".to_string(),
        ),
        ("GH_HOST".to_string(), "ghe.example.invalid".to_string()),
        (
            "GH_CONFIG_DIR".to_string(),
            fixture.path().join("personal-gh").display().to_string(),
        ),
        (
            "XDG_CONFIG_HOME".to_string(),
            fixture.path().join("personal-xdg").display().to_string(),
        ),
        (
            "XDG_RUNTIME_DIR".to_string(),
            fixture.path().join("personal-run").display().to_string(),
        ),
        (
            "DBUS_SESSION_BUS_ADDRESS".to_string(),
            "unix:path=/tmp/personal-dbus".to_string(),
        ),
        ("ANTHROPIC_API_KEY".to_string(), "provider-key".to_string()),
        ("OPENAI_API_KEY".to_string(), "provider-key".to_string()),
        ("ORBIT_TASK_ID".to_string(), "ORB-1".to_string()),
        (
            "HTTPS_PROXY".to_string(),
            "http://proxy.invalid".to_string(),
        ),
    ])
    .with_github(Some(app), Some("test"));

    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    let context = ToolContext {
        env,
        ..ToolContext::default()
    };
    let answer = registry
        .execute("github.auth.status", &context, json!({}))
        .unwrap();
    assert_eq!(answer["available"], true, "{answer}");
    assert_eq!(answer["authenticated"], true, "{answer}");
    assert_eq!(
        gh.calls(),
        vec!["api installation/repositories --silent".to_string()]
    );

    let assert_isolated = |label: &str| {
        let captured = std::fs::read_to_string(fixture.path().join("environment")).unwrap();
        let vars: std::collections::HashMap<_, _> =
            captured.lines().filter_map(|l| l.split_once('=')).collect();
        assert_eq!(
            vars.get("GH_TOKEN"),
            Some(&"fixture-installation-token"),
            "{label}: {vars:?}"
        );
        assert_eq!(
            vars.get("GH_HOST"),
            Some(&"github.com"),
            "{label}: {vars:?}"
        );
        for name in [
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
            "GH_CONFIG_DIR",
            "XDG_CONFIG_HOME",
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "ORBIT_TASK_ID",
            "HTTPS_PROXY",
        ] {
            assert!(!vars.contains_key(name), "{label}: unexpected {name}");
        }
        assert_eq!(
            gh.last_environment_outside_gh_allowlist(),
            Vec::<String>::new(),
            "{label}"
        );
    };
    assert_isolated("github.auth.status");

    let _ = registry.execute(
        "github.tag.list",
        &context,
        json!({"repo": "acme/orbit", "name": "v1.0.0"}),
    );
    assert_eq!(gh.calls().len(), 2, "{:?}", gh.calls());
    assert_isolated("github.tag.list");
}
