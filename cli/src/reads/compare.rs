use super::{Context, Output, Result, label, reference};
use serde_json::{Value, json};
use std::fmt::Write;

#[derive(clap::Args)]
pub(crate) struct Compare {
    /// comma-separated run ids or entry:<id> selections
    #[arg(value_delimiter = ',', num_args = 1, required = true)]
    baseline: Vec<String>,
    /// comma-separated run ids or entry:<id> selections
    #[arg(value_delimiter = ',', num_args = 1, required = true)]
    changed: Vec<String>,
    /// capture_elapsed, process_cpu, or a project-defined quantity
    #[arg(long, alias = "metric")]
    quantity: String,
    /// group a project quantity by case or a named condition
    #[arg(long)]
    group_by: Option<String>,
    /// require the same observed condition in both arms
    #[arg(long, value_delimiter = ',')]
    control: Vec<String>,
    /// fail on a larger increase in percent (exit 3, or 4 if inconclusive)
    #[arg(long, conflicts_with = "max_decrease")]
    max_increase: Option<f64>,
    /// fail on a larger decrease in percent (exit 3, or 4 if inconclusive)
    #[arg(long)]
    max_decrease: Option<f64>,
}

#[derive(Clone, Copy)]
struct Gate {
    increase: bool,
    percent: f64,
}

fn decision(data: &Value, gate: Gate) -> u8 {
    let Some(groups) = data.get("groups") else {
        return evaluate(&data["result"], gate);
    };
    let Some(groups) = groups.as_array().filter(|g| !g.is_empty()) else {
        return 4;
    };
    groups
        .iter()
        .map(|group| {
            if group["controls"]
                .as_object()
                .is_none_or(|m| m.values().any(|value| value != "matched"))
            {
                return 4;
            }
            evaluate(&group["comparison"]["result"], gate)
        })
        .max()
        .unwrap_or(4)
}

fn evaluate(r: &Value, gate: Gate) -> u8 {
    if r["status"] != "compatible"
        || r["checks_preserved"] != true
        || r.get("incomplete").is_some_and(|v| v != false)
        || r.get("excluded")
            .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
        || !r["baseline_mean"].as_f64().is_some_and(|n| n > 0.)
    {
        return 4;
    }
    let Some(ratio) = r["ratio"].as_f64() else {
        return 4;
    };
    let limit = gate.percent / 100.;
    if if gate.increase {
        ratio > 1. + limit
    } else {
        ratio < 1. - limit
    } {
        3
    } else {
        0
    }
}

impl Compare {
    pub(super) fn run(self, cx: &Context) -> Result<Output> {
        let gate = self.max_increase.or(self.max_decrease).map(|percent| Gate {
            increase: self.max_increase.is_some(),
            percent,
        });
        if gate.is_some_and(|g| !g.percent.is_finite() || g.percent < 0.) {
            return Err("threshold must be a finite non-negative percentage".into());
        }
        let arm = |ids: &[String]| {
            ids.iter()
                .map(|id| reference(cx, id))
                .collect::<Result<Vec<_>>>()
        };
        let mut args = json!({"quantity":self.quantity,"baseline":arm(&self.baseline)?,"changed":arm(&self.changed)?});
        if let Some(group) = self.group_by {
            args["group_by"] = json!(group);
        }
        if !self.control.is_empty() {
            args["controls"] = json!(self.control);
        }
        let mut reply = cx.call("compare", args)?;
        let data = &reply["data"];
        let unit = if matches!(self.quantity.as_str(), "capture_elapsed" | "process_cpu") {
            " (ns)"
        } else {
            ""
        };
        let mut text = format!(
            "{}{unit} · {} baseline, {} changed\n",
            self.quantity,
            self.baseline.len(),
            self.changed.len()
        );
        if let Some(groups) = data["groups"].as_array() {
            for g in groups {
                writeln!(text, "case {} · controls {}", g["case"], g["controls"])?;
                if !g["missing"].is_null() {
                    writeln!(text, "  missing {}", label(&g["missing"]))?;
                } else {
                    report(&mut text, &g["comparison"]["result"])?;
                }
            }
        } else {
            if self.quantity == "capture_elapsed"
                && let Some(scope) = data["result"]["method"].as_str()
            {
                writeln!(text, "  {scope}")?;
            }
            report(&mut text, &data["result"])?;
        }
        let mut code = 0;
        if let Some(gate) = gate {
            code = decision(data, gate);
            let verdict = match code {
                0 => "passed",
                3 => "threshold exceeded",
                _ => "inconclusive",
            };
            let direction = if gate.increase {
                "increase"
            } else {
                "decrease"
            };
            writeln!(text, "max {direction} {}% · {verdict}", gate.percent)?;
            reply["gate"] = json!({"direction":direction,"percent":gate.percent,"verdict":verdict});
        }
        let mut output = Output::new(reply, text);
        output.code = code;
        Ok(output)
    }
}

fn report(text: &mut String, r: &Value) -> std::fmt::Result {
    writeln!(text, "  {}", label(&r["status"]))?;
    if !r["baseline_mean"].is_null() {
        writeln!(
            text,
            "  mean baseline {} → changed {}",
            r["baseline_mean"], r["changed_mean"]
        )?;
    }
    if let Some(delta) = r["difference"].as_f64() {
        write!(text, "  difference {delta:+}")?;
        if let Some(ratio) = r["ratio"].as_f64() {
            write!(text, " ({:+.2}%)", (ratio - 1.) * 100.)?;
        }
        writeln!(text)?;
    }
    for reason in r["qualifications"].as_array().into_iter().flatten() {
        writeln!(text, "  · {}", label(reason))?;
    }
    for trial in r["excluded"].as_array().into_iter().flatten() {
        writeln!(
            text,
            "  excluded {} · {}",
            label(&trial["run"]),
            label(&trial["reason"])
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gates_require_complete_verified_measurements_in_every_group() {
        let gate = Gate {
            increase: true,
            percent: 5.,
        };
        let mut result =
            json!({"baseline_mean":100,"status":"compatible","checks_preserved":true,"ratio":1.05});
        assert_eq!(evaluate(&result, gate), 0);
        result["ratio"] = json!(1.051);
        assert_eq!(evaluate(&result, gate), 3);
        result["ratio"] = json!(0.9);
        assert_eq!(
            evaluate(
                &result,
                Gate {
                    increase: false,
                    ..gate
                }
            ),
            3
        );
        for (field, value) in [
            ("checks_preserved", json!(false)),
            ("incomplete", json!(true)),
            ("excluded", json!([{}])),
            ("ratio", Value::Null),
            ("baseline_mean", json!(-1)),
            ("status", json!("conditional")),
        ] {
            let mut bad = result.clone();
            bad[field] = value;
            assert_eq!(evaluate(&bad, gate), 4, "{field}");
        }
        let mut data = json!({"groups":[{"controls":{"mode":"matched"},"comparison":{"result":result}},{"missing":"changed","controls":{}}]});
        assert_eq!(decision(&data, gate), 4);
        data["groups"].as_array_mut().unwrap().pop();
        assert_eq!(decision(&data, gate), 0);
        data["groups"][0]["controls"]["mode"] = json!("different");
        assert_eq!(decision(&data, gate), 4);
    }
}
