use chrono::Utc;
use std::sync::Arc;

use crate::host::resource::forecast::{
    ForecastSeries, HostLoad, HostLoadForecast, MemoryScenarios, MemoryTerms,
};
use crate::host::resource::profile::{
    BaseClass, ProfileBounds, ProfileKey, ProfilePeak, ProfileQuantile, ResourceProfile,
    build_profiles,
};

#[test]
fn forecast_fit_checks_only_minutes_inside_the_profile_horizon() {
    let profile = ResourceProfile {
        key: ProfileKey {
            workspace_id: "ws".into(),
            work_class: "change".into(),
            complexity: None,
        },
        base_class: BaseClass::Change,
        delivery_count: 1,
        crew_model: None,
        crews: vec![],
        sparse: false,
        horizon_minutes: 1,
        peak_cpu_cores: ProfilePeak {
            minute: 0,
            value: 0.0,
        },
        peak_memory_bytes: ProfilePeak {
            minute: 0,
            value: 0,
        },
        delivery_peak_cpu: ProfileQuantile { p50: 0.0, p90: 0.0 },
        delivery_peak_memory_bytes: ProfileQuantile { p50: 0, p90: 0 },
        expected_core_minutes: 0.0,
        cpu_spread: 0.0,
        memory_spread: 0.0,
        build_like: vec![],
        deliveries: vec![],
        series: vec![],
    };
    let now = Utc::now();
    let series = ForecastSeries {
        baseline: Some(0.0),
        minutes: vec![1.0, 3.0],
        peak: ProfilePeak {
            minute: 1,
            value: 3.0,
        },
    };
    let mut forecast = HostLoadForecast {
        at: now,
        horizon_minutes: 2,
        host: Some(HostLoad {
            cpu_cores: Some(1.0),
            sustained_cpu: None,
            cpu_count: 4,
            memory_bytes: 0,
            memory_total_bytes: 1024,
        }),
        baseline_minute: None,
        running: vec![],
        reservations: vec![],
        cpu: series.clone(),
        memory: series,
        memory_terms: vec![MemoryScenarios::new(MemoryTerms::default()); 2],
        profiles: Arc::new(build_profiles(
            &[],
            &Default::default(),
            Default::default(),
            ProfileBounds {
                window: 10,
                min_deliveries: 1,
                horizon_cap_minutes: 2,
            },
            now,
        )),
    };
    assert!(
        forecast
            .gap(50, 75)
            .unwrap()
            .fit(&profile)
            .unwrap()
            .is_none()
    );
    forecast.cpu.minutes[0] = 3.0;
    assert_eq!(
        forecast
            .gap(50, 75)
            .unwrap()
            .fit(&profile)
            .unwrap()
            .unwrap()
            .miss
            .minute,
        0
    );
    forecast.cpu.minutes.clear();
    assert!(
        forecast
            .gap(50, 75)
            .unwrap()
            .fit(&profile)
            .unwrap()
            .is_none()
    );
}
