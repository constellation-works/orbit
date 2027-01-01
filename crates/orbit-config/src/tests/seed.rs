//! `orbit init` seeding at the config boundary: the default crew, the enabled
//! flags and valid pool references across detected-family combinations [ORB-14671].
//! No system lane is seeded: system work draws from the pools [ORB-15663].

use toml::Table;

use crate::ConfigSeed;

const POOL_KEYS: [&str; 4] = [
    "low_complexity_crews",
    "medium_complexity_crews",
    "hard_complexity_crews",
    "xhard_complexity_crews",
];

fn workflow_pool(config: &Table, key: &str) -> Vec<String> {
    config["workflow"][key]
        .as_array()
        .unwrap_or_else(|| panic!("workflow.{key} is a list"))
        .iter()
        .map(|entry| entry.as_str().expect("pool entry is a string").to_string())
        .collect()
}

fn pools(config: &Table) -> [Vec<String>; 4] {
    POOL_KEYS.map(|key| workflow_pool(config, key))
}

fn lane(config: &Table, key: &str) -> Option<String> {
    config["workflow"]
        .get(key)
        .map(|value| value.as_str().expect("lane is a string").to_string())
}

#[test]
fn every_family_combination_seeds_valid_defaults_pools_and_enabled_flags() {
    let families = ["claude", "codex", "antigravity", "grok", "copilot", "muse"];
    for mask in 0u32..(1 << families.len()) {
        let detected = families
            .iter()
            .enumerate()
            .filter(|(bit, _)| mask & (1 << bit) != 0)
            .map(|(_, family)| *family)
            .collect::<Vec<_>>();
        let seed = ConfigSeed::from_families(&detected);
        let crews = seed.seeded_crews();
        let workflow = crate::seed::render_workflow_crew_keys(&seed, &crews)
            .expect("family combination renders valid workflow keys");
        let config: Table = format!("[workflow]\n{workflow}")
            .parse()
            .expect("rendered workflow is valid TOML");
        assert_eq!(
            lane(&config, "system_crew"),
            None,
            "ORB-15663: fresh seeds never write the retired system lane"
        );
        if detected.is_empty() {
            assert_eq!(lane(&config, "default_crew"), None);
        } else {
            let default = lane(&config, "default_crew").expect("detected families have a default");
            assert!(!default.trim().is_empty());
            assert!(
                crews.get(&default).is_some_and(|crew| crew.enabled),
                "families {detected:?}: default `{default}` names an enabled defined crew"
            );
        }
        for (name, crew) in &crews {
            assert_eq!(
                crew.enabled,
                detected.contains(&crew.assignment.provider.as_str()),
                "families {detected:?}: crew `{name}` follows its provider's availability"
            );
            assert!(
                !crew.assignment.model.trim().is_empty(),
                "crew `{name}` has a model"
            );
        }
        let agy_crews: Vec<(&str, &str)> = crews
            .iter()
            .filter(|(_, crew)| crew.assignment.provider == "antigravity")
            .map(|(name, crew)| (name.as_str(), crew.assignment.model.as_str()))
            .collect();
        assert_eq!(
            agy_crews,
            [
                (
                    "carbon",
                    orbit_common::model_defaults::ANTIGRAVITY_CARBON_MODEL
                ),
                (
                    "helium",
                    orbit_common::model_defaults::ANTIGRAVITY_HELIUM_MODEL
                ),
                (
                    "hydrogen",
                    orbit_common::model_defaults::ANTIGRAVITY_HYDROGEN_MODEL
                ),
                (
                    "neon",
                    orbit_common::model_defaults::ANTIGRAVITY_DEFAULT_MODEL
                ),
            ],
            "Antigravity ships carbon, helium, hydrogen and neon (default neon/gemini-4-neon-high)"
        );
        if detected == ["antigravity"] {
            assert_eq!(lane(&config, "default_crew").as_deref(), Some("neon"));
            assert_eq!(
                pools(&config),
                [
                    vec!["hydrogen".to_string()],
                    vec!["helium".to_string()],
                    vec!["neon".to_string()],
                    vec!["carbon".to_string()],
                ],
                "Antigravity alone seeds hydrogen (low), helium (medium), neon (hard), carbon (xhard)"
            );
            let purposes = config["workflow"]["purpose_crews"]
                .as_table()
                .expect("antigravity seed writes purpose pools");
            assert_eq!(
                purposes["review"].as_array().unwrap(),
                &[
                    toml::Value::String("helium".into()),
                    toml::Value::String("neon".into()),
                ]
            );
            assert_eq!(
                purposes["task_pilot"].as_array().unwrap(),
                &[toml::Value::String("hydrogen@high".into())]
            );
            assert_eq!(
                purposes["failure_recovery"].as_array().unwrap(),
                &[toml::Value::String("hydrogen".into())]
            );
            assert_eq!(
                purposes["auto_fix"].as_array().unwrap(),
                &[toml::Value::String("hydrogen".into())]
            );
            assert_eq!(
                purposes["baseline_red_repair"].as_array().unwrap(),
                &[
                    toml::Value::String("helium".into()),
                    toml::Value::String("neon".into()),
                ]
            );
            assert_eq!(
                purposes["pre_landing_review"].as_array().unwrap(),
                &[toml::Value::String("hydrogen".into())]
            );
            assert!(
                !purposes.contains_key("pilot_warning_triage"),
                "Antigravity must stay out of pilot_warning_triage while antigravity.yaml lacks inspection_args"
            );
        }
        assert!(
            !workflow.contains("@xhigh"),
            "families {detected:?}: rendered workflow must not use @xhigh:\n{workflow}"
        );
        let muse_crews: Vec<(&str, &str)> = crews
            .iter()
            .filter(|(_, crew)| crew.assignment.provider == "muse")
            .map(|(name, crew)| (name.as_str(), crew.assignment.model.as_str()))
            .collect();
        assert_eq!(
            muse_crews,
            [
                ("muse-ember", orbit_common::model_defaults::MUSE_EMBER_MODEL),
                ("muse-spark", orbit_common::model_defaults::MUSE_SPARK_MODEL),
                (
                    "muse-wonder",
                    orbit_common::model_defaults::MUSE_WONDER_MODEL
                ),
                (
                    "muse-wonder-full",
                    orbit_common::model_defaults::MUSE_WONDER_FULL_MODEL
                ),
            ],
            "Muse ships muse-ember, muse-spark, muse-wonder and muse-wonder-full"
        );
        if detected == ["muse"] {
            assert_eq!(lane(&config, "default_crew").as_deref(), Some("muse-ember"));
            assert_eq!(
                pools(&config),
                [
                    vec!["muse-ember".to_string()],
                    vec!["muse-wonder".to_string()],
                    vec!["muse-wonder-full".to_string()],
                    Vec::<String>::new(),
                ],
                "Muse alone seeds muse-ember (low), muse-wonder (medium), muse-wonder-full (hard), and nothing in xhard"
            );
        }
        assert!(
            !workflow.contains("muse-spark"),
            "families {detected:?}: rendered workflow must not seed muse-spark:\n{workflow}"
        );
        // A lane appended later must not move a host's default crew: with any
        // earlier family detected, adding `muse` keeps it. [ORB-16577]
        if detected.contains(&"muse") && detected.len() > 1 {
            let without = ConfigSeed::from_families(detected.iter().filter(|f| **f != "muse"));
            assert_eq!(
                seed.recommended_default_crew(),
                without.recommended_default_crew(),
                "families {detected:?}: detecting muse moved the default crew"
            );
        }
        let purposes = config["workflow"]["purpose_crews"]
            .as_table()
            .expect("every seed writes the purpose pools");
        let recovery = [
            ("codex", "sol:100"),
            ("claude", "opus:100"),
            ("antigravity", "neon:100"),
        ]
        .into_iter()
        .filter(|(family, _)| detected.contains(family))
        .map(|(_, entry)| toml::Value::String(entry.into()))
        .collect::<Vec<_>>();
        assert_eq!(
            purposes["final_recovery"].as_array().unwrap(),
            &recovery,
            "ORB-44894: seed only enabled final recovery crews with equal explicit weights for {detected:?}"
        );
        let purpose_pools = purposes.keys().map(|purpose| {
            let pool = purposes[purpose]
                .as_array()
                .expect("purpose pool is a list")
                .iter()
                .map(|entry| entry.as_str().expect("pool entry is a string").to_string())
                .collect::<Vec<_>>();
            (format!("purpose_crews.{purpose}"), pool)
        });
        let complexity_pools = POOL_KEYS
            .into_iter()
            .map(str::to_string)
            .zip(pools(&config));
        for (key, pool) in complexity_pools.chain(purpose_pools) {
            if pool.is_empty() {
                continue;
            }
            let canonical = crate::canonical_crew_pool(&pool, &crews, &key)
                .expect("rendered pool parses and references defined crews");
            for entry in canonical.entries {
                assert!(
                    crews[orbit_types::identity::crew_reference_base(&entry.name)].enabled,
                    "families {detected:?}: pool entry `{}` must be enabled",
                    entry.name
                );
            }
        }
    }
}

#[test]
fn rendering_refuses_a_pool_entry_the_seed_does_not_write_enabled() {
    let seed = ConfigSeed::from_families(["claude", "codex", "grok"]);
    let crews = seed.seeded_crews();
    let pools = seed.complexity_pools();
    let (key, victim) = POOL_KEYS
        .into_iter()
        .zip(pools)
        .find_map(|(key, pool)| pool.first().copied().map(|name| (key, name)))
        .expect("detected families seed a pool entry to fault");
    let default = crews
        .iter()
        .find(|(name, crew)| crew.enabled && name.as_str() != victim)
        .map(|(name, _)| name.clone())
        .expect("another enabled crew can be the default");
    let seed = seed.with_default_crew(default);

    for missing in [false, true] {
        let mut crews = crews.clone();
        if missing {
            crews.remove(victim);
        } else {
            crews
                .get_mut(victim)
                .expect("pool member is defined")
                .enabled = false;
        }
        let error = crate::seed::render_workflow_crew_keys(&seed, &crews)
            .expect_err("missing or disabled pool member is refused");
        assert!(
            error.to_string().contains(&format!("workflow.{key}")),
            "error names the offending pool: {error}"
        );
        assert!(
            error.to_string().contains(&format!("`{victim}`")),
            "error names the offending crew: {error}"
        );
    }
}
