//! compare measurements from finalized captures in a retained project.
use crate::{Error, knowledge::Calculation};
use hunin_core::{
    compare::{Comparison, ComparisonStatus, MeasurementMeaning, Series, Trial, compare},
    control::Controller,
    project::{Project, Reference},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Copy, Debug)]
pub enum CaptureMetric {
    /// delta of user and system counters across the observed process population.
    ProcessCpu,
    /// elapsed time within the recorded workload or native command boundary.
    CaptureElapsed,
}

/// equality of the input identities declared by the caller across all repetitions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeclaredInputs {
    Match,
    Differ,
    Unknown,
}

const INPUT_IDENTITY: &str = "declared workload inputs";

pub struct RunComparison {
    pub inputs: DeclaredInputs,
    pub revision: u64,
    pub baseline: Series,
    pub changed: Series,
    /// descriptive differences; conditions qualify comparability and output checks.
    pub summary: Comparison,
}

/// select distinct runs, each containing a single launch with recorded measurements.
/// a caller can declare the workload input under `input`, `inputs`, or `input_sha256`
/// in the run or capture conditions. without an input identity, the difference is conditional.
/// grouping repetitions with different cpu population sizes is rejected.
/// output checks come from the caller that knows the expected output.
/// sources, runs and checks may be read after the original programs and recordings are gone.
pub fn compare_runs(
    project: &Project,
    baseline: &[Reference],
    changed: &[Reference],
    metric: CaptureMetric,
) -> Result<RunComparison, Error> {
    if baseline.is_empty() || changed.is_empty() || baseline.len() + changed.len() > 256 {
        return Err(Error::Invalid(
            "select two nonempty groups totaling at most 256 runs",
        ));
    }
    let mut selected = HashSet::new();
    for run in baseline.iter().chain(changed) {
        if !selected.insert(run) {
            return Err(Error::Invalid(
                "each repetition must select a different run",
            ));
        }
    }
    let revision = project.revision()?;
    let mut qualifications = std::collections::BTreeSet::new();
    let mut calculation = Calculation::profile(project);
    let mut read_group = |runs: &[Reference]| -> Result<Series, Error> {
        let mut trials = Vec::with_capacity(runs.len());
        let mut group_meaning = None;
        for run in runs {
            let (trial, meaning) = recorded_trial(
                project,
                run,
                revision,
                metric,
                &mut qualifications,
                &mut calculation,
            )?;
            if group_meaning
                .as_ref()
                .is_some_and(|first| first != &meaning)
            {
                return Err(Error::Invalid(
                    "a comparison group mixes measurement methods or populations",
                ));
            }
            group_meaning = Some(meaning);
            trials.push(trial);
        }
        Ok(Series {
            meaning: group_meaning.expect("nonempty group"),
            trials,
        })
    };
    let baseline = read_group(baseline)?;
    let changed = read_group(changed)?;
    if project.revision()? != revision {
        return Err(Error::Invalid(
            "project changed while reading compared runs; retry comparison",
        ));
    }
    let mut summary = compare(&baseline, &changed).map_err(|err| Error::Invalid(err.0))?;
    let trials = baseline.trials.iter().chain(&changed.trials);
    let first = baseline.trials[0].conditions.get(INPUT_IDENTITY);
    let inputs = if trials
        .clone()
        .any(|t| !t.conditions.contains_key(INPUT_IDENTITY))
    {
        qualifications.insert("no workload input identity was declared for at least one run");
        DeclaredInputs::Unknown
    } else if trials
        .clone()
        .all(|t| t.conditions.get(INPUT_IDENTITY) == first)
    {
        DeclaredInputs::Match
    } else {
        qualifications.insert("declared workload inputs differ between runs");
        DeclaredInputs::Differ
    };
    if !qualifications.is_empty() && summary.status == ComparisonStatus::Compatible {
        summary.status = ComparisonStatus::Conditional;
    }
    summary
        .conditions
        .extend(qualifications.into_iter().map(String::from));
    Ok(RunComparison {
        inputs,
        revision,
        baseline,
        changed,
        summary,
    })
}

fn recorded_trial(
    project: &Project,
    run: &Reference,
    revision: u64,
    metric: CaptureMetric,
    qualifications: &mut std::collections::BTreeSet<&'static str>,
    calculation: &mut Calculation<'_>,
) -> Result<(Trial, MeasurementMeaning), Error> {
    let launch = Controller::new(project.clone()).launch_for_run(run)?;
    if !matches!(launch.state.as_str(), "succeeded" | "failed") {
        return Err(Error::Invalid(
            "selected launch has no finalized measurements",
        ));
    }
    let result = launch
        .result
        .ok_or(Error::Invalid("missing capture result"))?;
    let args = &launch.arguments;
    if args.get("import").is_some() || result.get("parser_success").is_some() {
        return Err(Error::Invalid(
            "a decoder does not measure historical workload cost",
        ));
    }
    if args.get("sdk").is_some_and(|v| *v != 1)
        || args.get("native_command").is_some_and(|v| *v != 1)
        || args.get("measurement").is_some_and(|m| m["version"] != 1)
    {
        return Err(Error::Invalid("unsupported measurement plan"));
    }
    let direct = args["native_command"] == 1;
    if direct && matches!(metric, CaptureMetric::ProcessCpu) {
        return Err(Error::Invalid("direct capture did not measure process CPU"));
    }
    let string = |key: &str| {
        result[key]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(Error::Invalid(
                "capture measurement or scope is unavailable",
            ))
    };
    let (name, key, scope, aggregation) = match metric {
        CaptureMetric::ProcessCpu => (
            "process CPU time",
            "cpu_ns",
            "cpu_scope",
            "sum of process counter deltas",
        ),
        CaptureMetric::CaptureElapsed => (
            "capture elapsed time",
            "elapsed_ns",
            "elapsed_scope",
            "one elapsed interval",
        ),
    };
    let value = result[key]
        .as_u64()
        .or_else(|| result[key].as_str()?.parse::<u64>().ok())
        .ok_or(Error::Invalid(
            "selected run has no retained measurement in nanoseconds",
        ))?;
    if value as f64 as u128 != u128::from(value) {
        return Err(Error::Invalid(
            "nanosecond value loses precision in comparison",
        ));
    }
    let code = project
        .source(
            run,
            string(if direct {
                "source"
            } else {
                "collection_source"
            })?,
        )?
        .definition()?;
    let (host, population, method) = if direct {
        qualifications
            .insert("direct command elapsed time includes collector startup and process reaping");
        qualifications.insert("a comparable host boot identity was not recorded");
        let language = args["language"]
            .as_str()
            .ok_or(Error::Invalid("missing direct language"))?;
        (
            Value::Null,
            format!("one direct {language} command"),
            crate::direct::ELAPSED_SCOPE.to_owned(),
        )
    } else {
        let family = if args["sdk"] == 1 {
            qualifications.insert(match metric {
                CaptureMetric::ProcessCpu => {
                    "sdk process cpu includes instrumentation and export work"
                }
                CaptureMetric::CaptureElapsed => {
                    "sdk elapsed time includes in-work instrumentation"
                }
            });
            args["plan"]["runtime"].as_str()
        } else {
            ["runtime", "browser_kind", "native"]
                .into_iter()
                .find_map(|key| args[key].as_str())
        }
        .ok_or(Error::Invalid(
            "retained launch lacks the capture family needed to establish measurement scope",
        ))?;
        let resources = result["resource_sources"]
            .as_array()
            .filter(|ids| !ids.is_empty())
            .ok_or(Error::Invalid("capture resource population is unavailable"))?;
        let primary = resources[0]
            .as_str()
            .ok_or(Error::Invalid("missing primary resource source"))?;
        let resource = project.source(run, primary)?.definition()?;
        let platform = resource.metadata["platform"]
            .as_str()
            .ok_or(Error::Invalid("resource platform is unavailable"))?;
        let policy = &code.producer_metadata()["resource_population"];
        let population = policy["scope"]
            .as_str()
            .or_else(|| policy["resource_scope"].as_str())
            .ok_or(Error::Invalid("resource collection scope is unavailable"))?;
        if matches!(metric, CaptureMetric::ProcessCpu)
            && launch.arguments.get("browser_kind").is_some()
        {
            qualifications.insert(if family == "Safari" {
                "Safari process CPU includes a shared application and can contain unrelated work"
            } else {
                "browser process membership is selected independently for each capture"
            });
        }
        let instance = &resource.metadata["instance"];
        if !instance["boot_identity"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
        {
            qualifications.insert("a comparable host boot identity was not recorded");
        }
        let host = serde_json::json!([platform, instance["boot_identity"], instance["namespace"]]);
        let population = match metric {
            CaptureMetric::ProcessCpu => format!(
                "{family} on {platform}; {population}; {} selected process(es)",
                resources.len()
            ),
            CaptureMetric::CaptureElapsed => {
                format!("one {family} execution on {platform}")
            }
        };
        (host, population, string(scope)?.to_owned())
    };
    let run_conditions = project.run_conditions(run)?;
    let mut inputs = BTreeMap::new();
    for (origin, values) in [
        ("run", &run_conditions),
        ("capture", &launch.arguments["conditions"]),
        (
            "measurement",
            &launch.arguments["measurement"]["conditions"],
        ),
    ] {
        for key in ["input", "inputs", "input_sha256"] {
            if let Some(value) = values.get(key)
                && !value.is_null()
                && !value.as_str().is_some_and(|s| s.trim().is_empty())
            {
                inputs.insert((origin, key), value);
            }
        }
    }
    let hashes = &code.producer_metadata()["preparation_artifacts"]["sha256"];
    if !hashes.as_object().is_some_and(|object| !object.is_empty()) {
        qualifications.insert("capture preparation build identities are unavailable");
    }
    if result["application_success"] != true {
        qualifications.insert("an application did not report a successful outcome");
    }
    // keep comparison inputs bounded and avoid returning target environment values.
    // the original values are retained on the run, launch and collection source.
    let fingerprint = |v: &Value| format!("{:x}", Sha256::digest(v.to_string().as_bytes()));
    let mut conditions = BTreeMap::from([
        ("host boot and namespace".into(), fingerprint(&host)),
        ("run conditions".into(), fingerprint(&run_conditions)),
        (
            "launch configuration".into(),
            fingerprint(&launch.arguments),
        ),
        ("preparation artifacts".into(), fingerprint(hashes)),
        ("collector interpretation".into(), code.interpretation),
    ]);
    if !inputs.is_empty() {
        // tuples preserve origin, field name and json type in the identity.
        let entries: Vec<_> = inputs.into_iter().collect();
        conditions.insert(
            INPUT_IDENTITY.into(),
            fingerprint(&serde_json::to_value(entries)?),
        );
    }
    let trial = Trial {
        run: run.id.clone(),
        value: value as f64,
        conditions,
        complete_coverage: result["collection_complete"] == true,
        required_output_checks: if args.get("measurement").is_some()
            || args["intent"]["checks"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
        {
            calculation.capture_checks(run, revision)?
        } else {
            project.output_checks(run, revision)?
        },
    };
    let meaning = MeasurementMeaning {
        quantity: name.into(),
        unit: "ns".into(),
        method,
        population,
        denominator: "one declared workload execution".into(),
        aggregation: aggregation.into(),
    };
    Ok((trial, meaning))
}
