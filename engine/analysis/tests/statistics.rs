use hunin_analysis::{distribution, query};
use serde_json::{Value, json};

fn interval(n: usize, confidence: f64) -> Value {
    let sample = (1..=n).map(Value::from).collect::<Vec<_>>();
    distribution(
        &sample,
        &json!({"confidence":confidence,"independent":true}),
    )
    .unwrap()["interval"]
        .clone()
}

#[test]
fn nearest_rank_respects_decimal_boundaries_without_an_epsilon() {
    let values = (1..=250).map(Value::from).collect::<Vec<_>>();
    let above = 64.4_f64.next_up();
    let stats = distribution(&values, &json!({"percentiles":[64.4, above, 0.00001, 100]})).unwrap();
    assert_eq!(stats["percentiles"]["64.4"], 161);
    assert_eq!(stats["percentiles"][above.to_string()], 162);
    assert_eq!(stats["percentiles"][json!(0.00001).to_string()], 1);
    assert_eq!(stats["percentiles"]["100"], 250);
}

#[test]
fn exact_binomial_coverage_drives_boundary_decisions() {
    // Exact central binomial sums, independent of floating point recurrence.
    for (n, k, likelihood) in [
        (40, 19, 100102836405. / 274877906944.),
        (41, 20, 67282234305. / 274877906944.),
    ] {
        let at = interval(n, likelihood);
        assert_eq!(at["rank"], k);
        assert_eq!(at["coverage"], likelihood);
        assert_eq!(interval(n, likelihood.next_up())["rank"], k - 1);
    }
    assert_eq!(interval(6, 0.95)["bounds"], json!([1, 6]));
    assert!(interval(5, 0.95)["bounds"].is_null());
}

#[test]
fn large_samples_bound_coverage_and_verify_the_largest_rank() {
    // Expected values from exact integer sums of binomial coefficients.
    for (n, k, expected) in [
        (120, 49, 0.9646763174622304),
        (121, 50, 0.9549482602742642),
        (200, 86, 0.9599628083866005),
        (1000, 469, 0.9537088026395019),
        (2000, 956, 0.9534471795082162),
    ] {
        let result = interval(n, 0.95);
        assert_eq!(result["rank"], k);
        assert_eq!(result["bounds"], json!([k, n + 1 - k]));
        let lo = result["coverage_bounds"][0].as_f64().unwrap();
        let hi = result["coverage_bounds"][1].as_f64().unwrap();
        assert!(0.95 <= lo && lo <= expected && expected <= hi);
        assert!(hi - lo < 1e-10);
    }
    let ambiguous = interval(200, 0.9599628083866005);
    assert!(ambiguous["bounds"].is_null());
    assert!(ambiguous["reason"].as_str().unwrap().contains("numerical"));
}

#[test]
fn missing_observations_do_not_support_fixed_sample_intervals() {
    let spec = json!({"op":"distribution","confidence":0.95,"independent":true,"resolution":1});
    let mut rows = (1..=6).map(|x| json!({"value":x})).collect::<Vec<_>>();
    let full = query(&rows, &spec).unwrap();
    assert_eq!(full["rows"][0]["interval"]["bounds"], json!([1, 6]));
    rows.push(json!({"value":null}));
    let incomplete = query(&rows, &spec).unwrap();
    let result = &incomplete["rows"][0];
    assert_eq!(result["missing"], 1);
    assert_eq!(result["median"], 3.5);
    assert!(result["interval"]["bounds"].is_null());
    assert!(result["interval"]["reason"].is_string());
    let empty = interval(0, 0.95);
    assert!(empty["reason"].is_string());
    assert!(distribution(&[], &json!({"confidence":2})).is_err());
    assert!(distribution(&[], &json!({"percentiles":[0]})).is_err());
}

#[test]
fn interval_eligibility_is_distinct_from_a_descriptive_distribution() {
    let mut rows = vec![json!({"value":1,"eligible":true}); 6];
    let mut method =
        json!({"op":"distribution","confidence":0.95,"independent":true,"resolution":0.01});
    let interval = |rows: &[Value], method: &Value| {
        query(rows, method).unwrap()["rows"][0]["interval"].clone()
    };
    let tied = interval(&rows, &method);
    assert_eq!(tied["ties"], true);
    assert_eq!(tied["bounds"], json!([1, 1]));
    assert_eq!(tied["resolution"], 0.01);
    for (key, val) in [
        ("resolution", json!(0)),
        ("adaptive", json!("false")),
        ("independent", json!(1)),
    ] {
        let mut invalid = method.clone();
        invalid[key] = val;
        assert!(query(&rows, &invalid).is_err());
    }
    method["adaptive"] = json!(true);
    assert!(interval(&rows, &method)["bounds"].is_null());
    method["adaptive"] = json!(false);
    rows[0]["dropped"] = json!(2);
    assert!(interval(&rows, &method)["bounds"].is_null());
    rows[0]["dropped"] = json!(0);
    method["where"] = json!({"eligible":true});
    rows.push(json!({"value":500}));
    assert_eq!(
        interval(&rows, &method)["reason"],
        "indeterminate sample membership"
    );
    rows[6]["eligible"] = json!(false);
    assert_eq!(interval(&rows, &method)["bounds"], json!([1, 1]));
}

#[test]
fn cancellation_does_not_discard_small_observations() {
    for values in [[1e16, 1., -1e16], [1., -1e16, 1e16], [-1e16, 1e16, 1.]] {
        let sample = values.map(Value::from);
        let stats = distribution(&sample, &json!({})).unwrap();
        assert_eq!(stats["sum"], 1.);
        assert_eq!(stats["mean"], 1. / 3.);
        let rows = values.map(|x| json!({"value":x,"weight":1,"units":{"weight":"observations"}}));
        let mean = query(
            &rows,
            &json!({"op":"weighted_mean","weight_field":"weight"}),
        )
        .unwrap();
        assert_eq!(mean["rows"][0]["value"], 1. / 3.);
        let total = query(&rows, &json!({"op":"total"})).unwrap();
        assert_eq!(total["rows"][0]["value"], 1.);
    }
}

#[test]
fn representable_sample_deviations_survive_extreme_scales() {
    for magnitude in [1e-300, 1e300] {
        let stats = distribution(&[json!(-magnitude), json!(magnitude)], &json!({})).unwrap();
        assert_eq!(stats["mean"], 0.);
        let actual = stats["sample_stddev"].as_f64().unwrap();
        let expected = magnitude * std::f64::consts::SQRT_2;
        assert!(
            (actual / expected - 1.).abs() <= f64::EPSILON,
            "{actual} vs {expected}"
        );
    }
    let min = f64::from_bits(1);
    let stats = distribution(&[json!(min), json!(min)], &json!({})).unwrap();
    assert_eq!(stats["median"], min);
    assert_eq!(stats["sample_stddev"], 0.);
    let ticks = [9007199254740992u64, 9007199254740993, 9007199254740994].map(Value::from);
    assert_eq!(
        distribution(&ticks, &json!({})).unwrap()["sample_stddev"],
        1.
    );
}

#[test]
fn fractional_mean_divides_the_integer_total_before_conversion() {
    let sample = [9007199254740995u64, 0, 0].map(Value::from);
    let result = distribution(&sample, &json!({})).unwrap();
    assert_eq!(result["sum"], 9007199254740995u64);
    assert_eq!(result["mean"], 3002399751580331.5);
}
