// SPDX-License-Identifier: AGPL-3.0-only
use psys_masking::rules::SECRET;

#[test]
fn ordinary_fields_stay_under_a_millisecond_after_initialization() {
    use std::time::{Duration, Instant};

    let field = "Build finished in 0.4111111111111111 seconds. Payment: 4111111111111111";
    let expected = format!("Build finished in 0.4111111111111111 seconds. Payment: {SECRET}");
    let policies: [fn(&str) -> String; 2] = [psys_masking::rules::model_content, |text| {
        psys_masking::rules::file_content(text, false)
    }];
    for detect in policies {
        assert_eq!(detect(field), expected);
        let mut samples = [Duration::ZERO; 101];
        for sample in &mut samples {
            let start = Instant::now();
            let masked = detect(std::hint::black_box(field));
            *sample = start.elapsed();
            assert_eq!(masked, expected);
        }
        samples.sort_unstable();
        eprintln!(
            "101 warmed fields, median {:?}, p95 {:?}",
            samples[50], samples[95]
        );
        assert!(samples[50] < Duration::from_millis(1));
    }
}
