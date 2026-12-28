//  Embedded model pricing through the public lookup boundary. This module of the
//  common area binary exercises the shipped table without process or state fixtures.

use chrono::DateTime;
use chrono::Utc;
use orbit_common::derive_cost_usd;
use orbit_types::telemetry::TokenUsage;

#[test]
fn sonnet_5_5_prices_exclusive_token_buckets_from_launch_onward() {
    let launch: DateTime<Utc> = "2026-09-28T00:00:00Z".parse().unwrap();
    let cache_read_change: DateTime<Utc> = "2026-10-07T00:00:00Z".parse().unwrap();
    let unchanged_rate_cases = [
        (
            TokenUsage {
                input: 1_000_000,
                ..Default::default()
            },
            2.0,
        ),
        (
            TokenUsage {
                cache_create: 1_000_000,
                ..Default::default()
            },
            2.5,
        ),
        (
            TokenUsage {
                cache_create_1h: 1_000_000,
                ..Default::default()
            },
            4.0,
        ),
        (
            TokenUsage {
                output: 1_000_000,
                ..Default::default()
            },
            10.0,
        ),
    ];
    let cache_read_only = TokenUsage {
        cache_read: 1_000_000,
        ..Default::default()
    };
    let historical_cases = [
        (cache_read_only.clone(), 0.2),
        // Input excludes cache buckets; subtracting them would underprice this.
        (
            TokenUsage {
                input: 10_000,
                cache_read: 20_000,
                cache_create: 30_000,
                cache_create_1h: 40_000,
                output: 5_000,
            },
            0.309,
        ),
    ];
    let current_cases = [
        (cache_read_only, 0.1),
        (
            TokenUsage {
                input: 10_000,
                cache_read: 20_000,
                cache_create: 30_000,
                cache_create_1h: 40_000,
                output: 5_000,
            },
            0.307,
        ),
    ];

    assert_eq!(
        derive_cost_usd(
            "claude-sonnet-5-5",
            launch - chrono::Duration::seconds(1),
            &unchanged_rate_cases[0].0,
            None
        ),
        None,
        "launch pricing must not backdate costs"
    );
    let assert_costs = |at, cases: &[(TokenUsage, f64)]| {
        for (usage, expected) in cases {
            let actual = derive_cost_usd("claude-sonnet-5-5", at, usage, None)
                .expect("missing Sonnet 5.5 pricing previously left fleet invocations unpriced");
            assert!(
                (actual - expected).abs() < 1e-12,
                "Sonnet 5.5 fleet-cost regression: {usage:?} at {at}: expected {expected}, got {actual}"
            );
        }
    };

    assert_costs(launch, &unchanged_rate_cases);
    assert_costs(
        cache_read_change - chrono::Duration::seconds(1),
        &unchanged_rate_cases,
    );
    assert_costs(cache_read_change, &unchanged_rate_cases);
    assert_costs(
        cache_read_change - chrono::Duration::seconds(1),
        &historical_cases,
    );
    assert_costs(cache_read_change, &current_cases);
    assert_costs(
        "2027-01-01T00:00:00Z".parse().unwrap(),
        &unchanged_rate_cases,
    );
}

#[test]
fn haiku_5_5_prices_short_prompt_rates_from_launch_onward() {
    let launch: DateTime<Utc> = "2026-10-07T00:00:00Z".parse().unwrap();
    // A real `claude -p --model claude-haiku-5-5` invocation on 2026-10-08
    // reported total_cost_usd 0.00268461 for these splits.
    let observed = TokenUsage {
        input: 2,
        cache_read: 10_481,
        cache_create: 0,
        cache_create_1h: 12_873,
        output: 10,
    };
    assert_eq!(
        derive_cost_usd(
            "claude-haiku-5-5",
            launch - chrono::Duration::seconds(1),
            &observed,
            None
        ),
        None,
        "launch pricing must not backdate costs"
    );
    let at: DateTime<Utc> = "2026-10-08T02:15:00Z".parse().unwrap();
    let after_tier: DateTime<Utc> = "2026-10-30T00:00:00Z".parse().unwrap();
    for at in [at, after_tier] {
        let actual = derive_cost_usd("claude-haiku-5-5", at, &observed, None)
            .expect("Haiku 5.5 runs the system crew and task pilot, so it must be priced");
        assert!(
            (actual - 0.002_684_61).abs() < 1e-12,
            "Haiku 5.5 cost must match the provider-reported total at {at}: got {actual}"
        );
    }
}

fn assert_cost(actual: Option<f64>, expected: f64, case: &str) {
    let actual = actual.unwrap_or_else(|| panic!("{case}: expected {expected}, got no cost"));
    assert!(
        (actual - expected).abs() < 1e-12,
        "{case}: expected {expected}, got {actual}"
    );
}

// [ORB-19680] Haiku 5.5 bills a request whose own prompt (input plus cache
// reads and writes) is over 100,000 tokens at its higher rates for the whole
// request. Pricing invocation totals at short-context rates derived about a
// third of the provider-reported Haiku spend.
#[test]
fn haiku_5_5_prices_each_request_over_100k_prompt_tokens_at_the_tier() {
    let at: DateTime<Utc> = "2026-10-30T00:00:00Z".parse().unwrap();
    // A run of several requests; the trace keeps the three at or over the
    // 100,000-token capture floor.
    let totals = TokenUsage {
        input: 30,
        cache_read: 450_000,
        cache_create: 60_000,
        cache_create_1h: 0,
        output: 4_000,
    };
    let long_requests = [
        // Prompt 105,005: over the threshold.
        TokenUsage {
            input: 5,
            cache_read: 95_000,
            cache_create: 10_000,
            cache_create_1h: 0,
            output: 800,
        },
        // Prompt 107,005: over the threshold, mostly cache hits.
        TokenUsage {
            input: 5,
            cache_read: 105_000,
            cache_create: 2_000,
            cache_create_1h: 0,
            output: 700,
        },
        // Prompt exactly 100,000: not over it, so standard rates.
        TokenUsage {
            input: 10,
            cache_read: 99_990,
            cache_create: 0,
            cache_create_1h: 0,
            output: 100,
        },
    ];
    // Totals at standard rates (0.014003) plus each tiered request's tier
    // minus standard cost (0.010402 and 0.006602).
    assert_cost(
        derive_cost_usd("claude-haiku-5-5", at, &totals, Some(&long_requests)),
        0.031_007,
        "tiered Haiku 5.5 run",
    );
    assert_cost(
        derive_cost_usd("claude-haiku-5-5", at, &totals, Some(&[])),
        0.014_003,
        "Haiku 5.5 run whose requests all stayed at or under 100,000 tokens",
    );
    assert_eq!(
        derive_cost_usd("claude-haiku-5-5", at, &totals, None),
        None,
        "totals over the threshold without per-request usage must stay unpriced, never estimated"
    );
    assert_cost(
        derive_cost_usd(
            "claude-haiku-5-5",
            "2026-10-28T00:00:00Z".parse().unwrap(),
            &totals,
            None,
        ),
        0.014_003,
        "an invocation before the tier's observation boundary keeps its shipped pricing",
    );
}

// [ORB-19680] OpenAI bills a request with more than 272K input tokens at 2x
// input and cache rates and 1.5x output for the whole request. Its input
// total is gross: cached reads are part of the prompt.
#[test]
fn openai_prices_a_request_over_272k_input_tokens_at_the_long_context_tier() {
    let at: DateTime<Utc> = "2026-10-30T00:00:00Z".parse().unwrap();
    // Two requests: a 300K-input one the trace kept, and a 50K-input one
    // under the capture floor.
    let long_request = TokenUsage {
        input: 300_000,
        cache_read: 250_000,
        output: 2_000,
        ..TokenUsage::default()
    };
    let totals = TokenUsage {
        input: 350_000,
        cache_read: 290_000,
        output: 3_000,
        ..TokenUsage::default()
    };
    // Totals at short-context rates (0.179) plus the long request's
    // long-context (0.28) minus short-context (0.145) cost.
    assert_cost(
        derive_cost_usd(
            "gpt-6.1-sol",
            at,
            &totals,
            Some(std::slice::from_ref(&long_request)),
        ),
        0.314,
        "gpt-6.1-sol request over 272K input tokens",
    );
    let at_threshold = TokenUsage {
        input: 272_000,
        ..long_request.clone()
    };
    assert_cost(
        derive_cost_usd(
            "gpt-6.1-sol",
            at,
            &TokenUsage {
                input: 322_000,
                ..totals.clone()
            },
            Some(std::slice::from_ref(&at_threshold)),
        ),
        0.123,
        "a 272,000-input-token request is short context",
    );
    assert_eq!(
        derive_cost_usd("gpt-6.1-sol", at, &totals, None),
        None,
        "totals over 272K without per-request usage must stay unpriced, never estimated"
    );
}

// Reviewer decision (2026-11-01): OpenAI's 2026-08-21 changelog cut prices
// gpt-5.6-sol at 4/20 with cache 0.4/5.0 from 2026-08-21T00:00:00Z. Before the
// cut the July 30 row keeps its shipped rates, the open row takes over at its
// observation boundary, and no invocation in between may be unpriced.
#[test]
fn gpt_5_6_sol_prices_the_august_21_cut_without_an_unpriced_gap() {
    let cut: DateTime<Utc> = "2026-08-21T00:00:00Z".parse().unwrap();
    let before_cut = cut - chrono::Duration::seconds(1);
    // Gross input: cache reads and both cache writes are inside `input`, so
    // the exclusive input is 10,000 tokens.
    let mixed = TokenUsage {
        input: 100_000,
        cache_read: 20_000,
        cache_create: 30_000,
        cache_create_1h: 40_000,
        output: 5_000,
    };
    // (usage, shipped July 30 rates, August 21 cut rates)
    let cases = [
        (
            TokenUsage {
                input: 1_000_000,
                ..Default::default()
            },
            5.0,
            4.0,
        ),
        (
            TokenUsage {
                input: 1_000_000,
                cache_read: 1_000_000,
                ..Default::default()
            },
            0.5,
            0.4,
        ),
        (
            TokenUsage {
                input: 1_000_000,
                cache_create: 1_000_000,
                ..Default::default()
            },
            6.25,
            5.0,
        ),
        (
            TokenUsage {
                output: 1_000_000,
                ..Default::default()
            },
            30.0,
            20.0,
        ),
        (mixed.clone(), 0.6475, 0.498),
    ];
    for (usage, shipped, cut_rate) in &cases {
        assert_cost(
            derive_cost_usd("gpt-5.6-sol", before_cut, usage, None),
            *shipped,
            &format!("gpt-5.6-sol on 2026-08-20 for {usage:?}"),
        );
        assert_cost(
            derive_cost_usd("gpt-5.6-sol", cut, usage, None),
            *cut_rate,
            &format!("gpt-5.6-sol from 2026-08-21 for {usage:?}"),
        );
    }
    // Every instant from the cut to the open row's boundary prices at the cut
    // rates, including 2026-09-22T00:00:00Z, which the shipped table left
    // unpriced, and the last microsecond before the open row.
    for at in [
        "2026-09-01T12:00:00Z",
        "2026-09-21T23:59:59Z",
        "2026-09-22T00:00:00Z",
        "2026-10-22T12:00:00Z",
        "2026-10-23T03:09:14.111506Z",
        "2026-10-23T03:09:14.111507Z",
    ] {
        let at: DateTime<Utc> = at.parse().unwrap();
        assert_cost(
            derive_cost_usd("gpt-5.6-sol", at, &mixed, None),
            0.498,
            &format!("gpt-5.6-sol at {at} must not be unpriced"),
        );
    }
}

// Reviewer decision (2026-12-08) [ORB-33998]: the $4/$20 promotion is available
// at least through 2026-11-21, so its open period ends at 2026-11-22T00:00:00Z.
// From that instant the standard $5/$30 rates apply, and the 272,001-token
// prompt tier moves to $10/$45 at the same boundary.
#[test]
fn gpt_5_6_sol_moves_to_standard_rates_at_the_november_22_cutoff() {
    let cutoff: DateTime<Utc> = "2026-11-22T00:00:00Z".parse().unwrap();
    let before_cutoff = cutoff - chrono::Duration::seconds(1);
    let after_cutoff: DateTime<Utc> = "2026-12-07T12:00:00Z".parse().unwrap();
    let mixed = TokenUsage {
        input: 100_000,
        cache_read: 20_000,
        cache_create: 30_000,
        cache_create_1h: 40_000,
        output: 5_000,
    };
    // (usage, promotional rates before the cutoff, standard rates from it)
    let cases = [
        (
            TokenUsage {
                input: 1_000_000,
                ..Default::default()
            },
            4.0,
            5.0,
        ),
        (
            TokenUsage {
                input: 1_000_000,
                cache_read: 1_000_000,
                ..Default::default()
            },
            0.4,
            0.5,
        ),
        (
            TokenUsage {
                input: 1_000_000,
                cache_create: 1_000_000,
                ..Default::default()
            },
            5.0,
            6.25,
        ),
        (
            TokenUsage {
                output: 1_000_000,
                ..Default::default()
            },
            20.0,
            30.0,
        ),
        (mixed.clone(), 0.498, 0.6475),
    ];
    // Each case is a complete stream in which no request reached the 272,001
    // tier, so the tier cannot apply to its million-token totals.
    for (usage, promotional, standard) in &cases {
        assert_cost(
            derive_cost_usd("gpt-5.6-sol", before_cutoff, usage, Some(&[])),
            *promotional,
            &format!("gpt-5.6-sol one second before the cutoff for {usage:?}"),
        );
        for at in [cutoff, after_cutoff] {
            assert_cost(
                derive_cost_usd("gpt-5.6-sol", at, usage, Some(&[])),
                *standard,
                &format!("gpt-5.6-sol at {at} for {usage:?}"),
            );
        }
    }
    // The 272,001-token tier keeps its boundary: a one-request run of exactly
    // 272,001 prompt tokens prices at the October tier before the cutoff and at
    // the standard long-context tier from it, while 272,000 stays short context.
    let long = TokenUsage {
        input: 272_001,
        output: 1_000,
        ..Default::default()
    };
    let short = TokenUsage {
        input: 272_000,
        output: 1_000,
        ..Default::default()
    };
    assert_cost(
        derive_cost_usd(
            "gpt-5.6-sol",
            before_cutoff,
            &long,
            Some(std::slice::from_ref(&long)),
        ),
        2.206_008,
        "a 272,001-token gpt-5.6-sol request before the cutoff prices at the October tier",
    );
    assert_cost(
        derive_cost_usd(
            "gpt-5.6-sol",
            cutoff,
            &long,
            Some(std::slice::from_ref(&long)),
        ),
        2.765_01,
        "a 272,001-token gpt-5.6-sol request at the cutoff prices at the $10/$45 tier",
    );
    assert_cost(
        derive_cost_usd(
            "gpt-5.6-sol",
            cutoff,
            &short,
            Some(std::slice::from_ref(&short)),
        ),
        1.39,
        "a 272,000-token gpt-5.6-sol request at the cutoff stays at standard short-context rates",
    );
}

// [ORB-25508] GPT-6.2 Astra launched 2026-11-17 at the published Standard
// rates ($8 input / $0.40 cached / $10 cache writes / $40 output per million;
// long-context $16 / $0.80 / $20 / $60 over 272K). The previous gpt-6-astra
// row stays open for historical invocations.
#[test]
fn gpt_6_2_astra_prices_published_rates_from_launch_onward() {
    let launch: DateTime<Utc> = "2026-11-17T00:00:00Z".parse().unwrap();
    let mixed = TokenUsage {
        input: 100_000,
        cache_read: 20_000,
        cache_create: 30_000,
        cache_create_1h: 40_000,
        output: 5_000,
    };
    assert_eq!(
        derive_cost_usd(
            "gpt-6.2-astra",
            launch - chrono::Duration::seconds(1),
            &mixed,
            None
        ),
        None,
        "launch pricing must not backdate costs"
    );
    // Gross input: the cache buckets sit inside `input`, so 10K tokens bill
    // at the full input rate and each cache bucket at its own rate.
    assert_cost(
        derive_cost_usd("gpt-6.2-astra", launch, &mixed, None),
        0.988,
        "gpt-6.2-astra short-context rates",
    );
    assert_cost(
        derive_cost_usd(
            "gpt-6.2-astra",
            launch,
            &TokenUsage {
                output: 1_000_000,
                ..Default::default()
            },
            Some(&[]),
        ),
        40.0,
        "gpt-6.2-astra output rate",
    );
    // A 300K-input request in a 350K-input run bills at the long-context tier.
    let long_request = TokenUsage {
        input: 300_000,
        cache_read: 250_000,
        output: 2_000,
        ..TokenUsage::default()
    };
    let totals = TokenUsage {
        input: 350_000,
        cache_read: 290_000,
        output: 3_000,
        ..TokenUsage::default()
    };
    assert_cost(
        derive_cost_usd(
            "gpt-6.2-astra",
            "2026-11-18T00:00:00Z".parse().unwrap(),
            &totals,
            Some(std::slice::from_ref(&long_request)),
        ),
        1.256,
        "gpt-6.2-astra request over 272K input tokens",
    );
    assert!(
        derive_cost_usd("gpt-6-astra", launch, &mixed, None).is_some(),
        "historical gpt-6-astra invocations keep their price row"
    );
}

// [ORB-35975] GPT-6.3 Astra launched 2026-12-11 at the published Standard
// rates ($8 input / $0.40 cached / $10 cache writes / $40 output per million;
// long-context $16 / $0.80 / $20 / $60 over 272K). The previous gpt-6.2-astra
// and gpt-6-astra rows stay open for historical invocations.
#[test]
fn gpt_6_3_astra_prices_published_rates_from_launch_onward() {
    let launch: DateTime<Utc> = "2026-12-11T00:00:00Z".parse().unwrap();
    let mixed = TokenUsage {
        input: 100_000,
        cache_read: 20_000,
        cache_create: 30_000,
        cache_create_1h: 40_000,
        output: 5_000,
    };
    assert_eq!(
        derive_cost_usd(
            "gpt-6.3-astra",
            launch - chrono::Duration::seconds(1),
            &mixed,
            None
        ),
        None,
        "launch pricing must not backdate costs"
    );
    // Gross input: the cache buckets sit inside `input`, so 10K tokens bill
    // at the full input rate and each cache bucket at its own rate.
    // 10K×$8 + 20K×$0.40 + 30K×$10 + 40K×$10 + 5K×$40, per million.
    assert_cost(
        derive_cost_usd("gpt-6.3-astra", launch, &mixed, None),
        0.988,
        "gpt-6.3-astra short-context rates",
    );
    assert_cost(
        derive_cost_usd(
            "gpt-6.3-astra",
            launch,
            &TokenUsage {
                output: 1_000_000,
                ..Default::default()
            },
            Some(&[]),
        ),
        40.0,
        "gpt-6.3-astra output rate",
    );
    // A 300K-input request in a 350K-input run bills at the long-context tier.
    let long_request = TokenUsage {
        input: 300_000,
        cache_read: 250_000,
        output: 2_000,
        ..TokenUsage::default()
    };
    let totals = TokenUsage {
        input: 350_000,
        cache_read: 290_000,
        output: 3_000,
        ..TokenUsage::default()
    };
    assert_cost(
        derive_cost_usd(
            "gpt-6.3-astra",
            "2026-12-12T00:00:00Z".parse().unwrap(),
            &totals,
            Some(std::slice::from_ref(&long_request)),
        ),
        1.256,
        "gpt-6.3-astra request over 272K input tokens",
    );
    assert!(
        derive_cost_usd("gpt-6.2-astra", launch, &mixed, None).is_some(),
        "historical gpt-6.2-astra invocations keep their price row"
    );
    assert!(
        derive_cost_usd("gpt-6-astra", launch, &mixed, None).is_some(),
        "historical gpt-6-astra invocations keep their price row"
    );
}

// [ORB-25509] GPT-6.2 Sol launched 2026-11-17 at the published Standard
// rates ($2 input / $0.10 cached / $2.50 cache writes / $10 output per
// million; long-context $4 / $0.20 / $5 / $15 over 272K). The previous
// gpt-6.1-sol rows stay open for historical invocations.
#[test]
fn gpt_6_2_sol_prices_published_rates_from_launch_onward() {
    let launch: DateTime<Utc> = "2026-11-17T00:00:00Z".parse().unwrap();
    let mixed = TokenUsage {
        input: 100_000,
        cache_read: 20_000,
        cache_create: 30_000,
        cache_create_1h: 40_000,
        output: 5_000,
    };
    assert_eq!(
        derive_cost_usd(
            "gpt-6.2-sol",
            launch - chrono::Duration::seconds(1),
            &mixed,
            None
        ),
        None,
        "launch pricing must not backdate costs"
    );
    // Gross input: the cache buckets sit inside `input`, so 10K tokens bill
    // at the full input rate and each cache bucket at its own rate.
    assert_cost(
        derive_cost_usd("gpt-6.2-sol", launch, &mixed, None),
        0.247,
        "gpt-6.2-sol short-context rates",
    );
    assert_cost(
        derive_cost_usd(
            "gpt-6.2-sol",
            launch,
            &TokenUsage {
                output: 1_000_000,
                ..Default::default()
            },
            Some(&[]),
        ),
        10.0,
        "gpt-6.2-sol output rate",
    );
    // A 300K-input request in a 350K-input run bills at the long-context tier.
    let long_request = TokenUsage {
        input: 300_000,
        cache_read: 250_000,
        output: 2_000,
        ..TokenUsage::default()
    };
    let totals = TokenUsage {
        input: 350_000,
        cache_read: 290_000,
        output: 3_000,
        ..TokenUsage::default()
    };
    assert_cost(
        derive_cost_usd(
            "gpt-6.2-sol",
            "2026-11-18T00:00:00Z".parse().unwrap(),
            &totals,
            Some(std::slice::from_ref(&long_request)),
        ),
        0.314,
        "gpt-6.2-sol request over 272K input tokens",
    );
    assert!(
        derive_cost_usd("gpt-6.1-sol", launch, &mixed, None).is_some(),
        "historical gpt-6.1-sol invocations keep their price row"
    );
}

#[test]
fn antigravity_basis_is_exclusive_independent_of_model_price() {
    use orbit_common::model::pricing::normalize_provider_token_usage;
    let at: DateTime<Utc> = "2026-12-13T00:00:00Z".parse().unwrap();
    let usage = TokenUsage {
        input: 10,
        cache_read: 100,
        output: 5,
        ..Default::default()
    };
    for model in [
        "gemini-4-neon-high",
        "gemini-helium-high",
        "gemini-4-hydrogen-high",
        "gemini-3.8-flash-high",
        "gemini-4-carbon-high",
        "gemini-4-argon-high",
        "claude-opus-5-5-high",
    ] {
        assert_eq!(
            normalize_provider_token_usage(Some("antigravity"), model, at, &usage),
            Some(usage.clone())
        );
    }
    assert_eq!(
        normalize_provider_token_usage(Some("antigravity"), "gemini-3.8-flash", at, &usage),
        Some(usage.clone())
    );
    assert_eq!(
        normalize_provider_token_usage(Some("google"), "gemini-3.8-flash", at, &usage),
        None
    );
    let gross = TokenUsage {
        input: 110,
        ..usage.clone()
    };
    assert_eq!(
        normalize_provider_token_usage(Some("google"), "gemini-3.8-flash", at, &gross),
        Some(usage)
    );
}

#[test]
fn claude_basis_is_exclusive_without_a_price_row() {
    use orbit_common::model::pricing::{derive_provider_cost_usd, normalize_provider_token_usage};
    let at: DateTime<Utc> = "2026-12-25T00:00:00Z".parse().unwrap();
    let model = "claude-unpriced";
    // Cache buckets exceed input, so only an exclusive basis can count them.
    let usage = TokenUsage {
        input: 262,
        cache_read: 23_477_431,
        cache_create: 1_000,
        cache_create_1h: 280_779,
        output: 72_633,
    };

    let normalized = normalize_provider_token_usage(Some("claude"), model, at, &usage)
        .expect("claude needs no price row to count tokens");

    assert_eq!(normalized, usage);
    assert_eq!(
        derive_provider_cost_usd(Some("claude"), model, at, &usage, None),
        None
    );
    for provider in [None, Some("codex"), Some("grok")] {
        assert_eq!(
            normalize_provider_token_usage(provider, model, at, &usage),
            None,
            "{provider:?}"
        );
    }
}

#[test]
fn claude_5_6_rows_reproduce_cli_reported_costs_from_launch() {
    let launch: DateTime<Utc> = "2026-12-21T00:00:00Z".parse().unwrap();
    // Token splits and `total_cost_usd` of one recorded invocation per model.
    for (model, input, cache_read, cache_create_1h, output, reported) in [
        (
            "claude-opus-5-6",
            34,
            1_187_792,
            96_364,
            17_215,
            1.352_906_4,
        ),
        (
            "claude-sonnet-5-6",
            52,
            3_139_801,
            146_022,
            24_228,
            1.140_452_1,
        ),
    ] {
        let usage = TokenUsage {
            input,
            cache_read,
            cache_create: 0,
            cache_create_1h,
            output,
        };
        assert_cost(
            derive_cost_usd(model, launch, &usage, None),
            reported,
            model,
        );
        let five_minute_write = TokenUsage {
            cache_create: 1_000_000,
            ..Default::default()
        };
        assert_cost(
            derive_cost_usd(model, launch, &five_minute_write, None),
            if model == "claude-opus-5-6" { 5.0 } else { 2.5 },
            model,
        );
        let before = launch - chrono::Duration::nanoseconds(1);
        assert_eq!(
            derive_cost_usd(model, before, &usage, None),
            None,
            "{model}"
        );
    }
}

#[test]
fn audit_price_rows_cover_boundaries_and_rates() {
    let cases = [
        (
            "gemini-helium-high",
            "2026-12-18T00:00:00Z",
            1.5,
            0.075,
            1.5,
            1.5,
            7.5,
            true,
        ),
        (
            "gemini-4-hydrogen-high",
            "2026-11-20T01:59:23.481858017Z",
            1.5,
            0.075,
            1.5,
            1.5,
            7.5,
            true,
        ),
        (
            "gemini-4-neon-high",
            "2026-11-20T01:59:29.866342188Z",
            3.0,
            0.15,
            3.0,
            3.0,
            15.0,
            true,
        ),
        (
            "gemini-4-carbon-high",
            "2026-11-22T23:21:19.266132551Z",
            4.0,
            0.2,
            4.0,
            4.0,
            20.0,
            true,
        ),
        (
            "gemini-4-argon-high",
            "2026-10-25T01:27:37.267872559Z",
            4.0,
            0.2,
            4.0,
            4.0,
            20.0,
            true,
        ),
        (
            "gemini-3.8-flash-high",
            "2026-09-03T00:00:00Z",
            0.75,
            0.075,
            0.75,
            0.75,
            3.75,
            true,
        ),
        (
            "gemini-3.8-flash-high",
            "2027-01-01T00:00:00Z",
            1.5,
            0.15,
            1.5,
            1.5,
            7.5,
            true,
        ),
        (
            "claude-opus-5-5-high",
            "2026-09-22T00:00:00Z",
            4.0,
            0.2,
            5.0,
            8.0,
            20.0,
            false,
        ),
        (
            "gpt-5.6-luna",
            "2026-09-22T00:00:00Z",
            0.2,
            0.02,
            0.25,
            0.25,
            1.2,
            true,
        ),
    ];
    for (model, start, input, read, write, write_1h, output, gross) in cases {
        let at: DateTime<Utc> = start.parse().unwrap();
        let usage = TokenUsage {
            input: if gross { 100_000 } else { 10_000 },
            cache_read: 20_000,
            cache_create: 30_000,
            cache_create_1h: 40_000,
            output: 5_000,
        };
        let expected = (10_000.0 * input
            + 20_000.0 * read
            + 30_000.0 * write
            + 40_000.0 * write_1h
            + 5_000.0 * output)
            / 1_000_000.0;
        assert_cost(derive_cost_usd(model, at, &usage, None), expected, model);
        if model.starts_with("gemini-") {
            let exclusive = TokenUsage {
                input: 10_000,
                ..usage.clone()
            };
            assert_cost(
                orbit_common::model::pricing::derive_provider_cost_usd(
                    Some("antigravity"),
                    model,
                    at,
                    &exclusive,
                    None,
                ),
                expected,
                model,
            );
            assert_cost(
                orbit_common::model::pricing::derive_provider_cost_usd(
                    Some("google"),
                    model,
                    at,
                    &usage,
                    None,
                ),
                expected,
                model,
            );
        }

        let before = at - chrono::Duration::nanoseconds(1);
        if model == "gpt-5.6-luna" {
            assert_cost(
                derive_cost_usd(model, before, &usage, None),
                expected,
                model,
            );
        } else if model == "gemini-3.8-flash-high" && start.starts_with("2027") {
            assert_cost(derive_cost_usd(model, before, &usage, None), 0.08025, model);
        } else {
            assert_eq!(
                derive_cost_usd(model, before, &usage, None),
                None,
                "{model} before first row"
            );
        }
    }
    let usage = TokenUsage {
        output: 1_000_000,
        ..Default::default()
    };
    for (time, expected) in [
        ("2026-09-21T23:59:59Z", Some(1.2)),
        ("2026-09-22T00:00:00Z", Some(1.2)),
        ("2026-09-22T20:39:00Z", None),
    ] {
        assert_eq!(
            derive_cost_usd("gpt-5.6-luna", time.parse().unwrap(), &usage, None),
            expected
        );
    }
}

// Curated versioned fleet keys; aliases and retired models are checked separately.
#[test]
fn every_fleet_model_string_is_priced() {
    let usage = TokenUsage {
        input: 1_000,
        output: 1_000,
        ..Default::default()
    };
    let at: DateTime<Utc> = "2026-12-19T00:00:00Z".parse().unwrap();
    for model in [
        "claude-opus-5-5",
        "claude-opus-5",
        "claude-opus-4-8",
        "claude-opus-4-8[1m]",
        "claude-opus-4-7",
        "claude-sonnet-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-haiku-4-5-20251001",
        "claude-fable-5",
        "claude-fable-5-1",
        "claude-fable-5-2",
        "gpt-5.6-terra",
        "gpt-6-sol",
        "gpt-6.1-sol",
        "gpt-6.2-sol",
        "gpt-6-luna",
        "gpt-6-astra",
        "gpt-6.2-astra",
        "gpt-6.3-astra",
        "gpt-6.1-terra",
        "gemini-3.5-flash",
        "gemini-3.8-flash",
        "grok-build",
        "grok-4.5",
        "grok-4.6",
        "grok-4.7",
        "gemini-helium-high",
        "gemini-4-hydrogen-high",
        "gemini-4-neon-high",
        "gemini-4-carbon-high",
        "gemini-4-argon-high",
        "gemini-3.8-flash-high",
        "claude-opus-5-5-high",
        "muse-ember-1.1",
    ] {
        assert!(
            derive_cost_usd(model, at, &usage, None).is_some(),
            "fleet model {model} is unpriced"
        );
    }
    let historical = "2026-09-21T23:59:59Z".parse().unwrap();
    for model in ["gpt-5.6-sol", "gpt-5.6-luna"] {
        assert!(
            derive_cost_usd(model, historical, &usage, None).is_some(),
            "historical model {model} is unpriced"
        );
    }
}
