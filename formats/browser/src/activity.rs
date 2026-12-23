//! Browser-native stages are annotations on their original observations.
//! A render callback, a submitted surface and presentation feedback describe
//! different boundaries. None establishes physical display in a headless run.
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) fn category(event: &Value, expected: &str) -> bool {
    event["cat"]
        .as_str()
        .is_some_and(|s| s.split(',').any(|value| value == expected))
}

fn reading(row: &mut Value, key: &str, value: &Value, unit: &str) {
    if value.is_number() {
        row[key] = value.clone();
        row["units"][key] = json!(unit);
        row["fields"][key] = json!({"unit":unit,"additive":false});
    }
}

// Surface and display IDs are signed 64-bit trace identifiers. Encode them as
// decimal strings to preserve distinct identities through JavaScript clients.
fn identifier(id: &Value) -> Option<String> {
    if (id.is_i64() || id.is_u64()) && id != 0 {
        Some(id.to_string())
    } else {
        None
    }
}

fn pipeline(row: &mut Value, data: &Value, budget: &mut usize) {
    let stage = match data["step"].as_str() {
        Some("STEP_ISSUE_BEGIN_FRAME") => "begin",
        Some("STEP_RECEIVE_BEGIN_FRAME") => "begin received",
        Some("STEP_RECEIVE_BEGIN_FRAME_DISCARD") => "discarded begin",
        Some("STEP_GENERATE_COMPOSITOR_FRAME") => "generated",
        Some("STEP_SUBMIT_COMPOSITOR_FRAME") => "submitted",
        Some("STEP_RECEIVE_COMPOSITOR_FRAME") => "received",
        Some("STEP_DID_NOT_PRODUCE_COMPOSITOR_FRAME" | "STEP_DID_NOT_PRODUCE_FRAME") => {
            "not produced"
        }
        Some("STEP_SURFACE_AGGREGATION") => "aggregated",
        Some("STEP_DRAW_AND_SWAP") => "draw and swap",
        Some("STEP_SEND_BUFFER_SWAP") => "swap requested",
        Some("STEP_BUFFER_SWAP_POST_SUBMIT") => "swap submitted",
        Some("STEP_FINISH_BUFFER_SWAP") => "swap finished",
        Some("STEP_SWAP_BUFFERS_ACK") => "swap acknowledged",
        _ => return,
    };
    row["browser_phase"] = json!("compositor");
    row["frame_stage"] = json!(stage);
    if let Some(id) = identifier(&data["surface_frame_trace_id"]) {
        row["surface_frame"] = json!(id);
    }
    let Some(display) = identifier(&data["display_trace_id"]) else {
        return;
    };
    row["display_frame"] = json!(display);
    if stage == "aggregated"
        && let Some(items) = data["aggregated_surface_frame_trace_ids"].as_array()
    {
        let surfaces = items
            .iter()
            .take(128.min(*budget))
            .filter_map(identifier)
            .collect::<BTreeSet<_>>();
        *budget -= surfaces.len();
        if surfaces.len() != items.len() {
            row["surface_links_unresolved"] = json!(items.len() - surfaces.len());
        }
        row["links"] = Value::Array(
            surfaces
                .into_iter()
                .map(|id| {
                    json!({
                        "from":{"surface_frame":id},"to":{"display_frame":display},
                        "type":"surface aggregation","authority":"Chromium Viz"
                    })
                })
                .collect(),
        );
    }
}

pub(super) fn chromium(row: &mut Value, event: &Value, budget: &mut usize) {
    let args = &event["args"];
    let data = &args["data"];
    let name = event["name"].as_str().unwrap_or("");
    if category(event, "blink.user_timing") {
        row["browser_phase"] = json!("user timing");
        return;
    }
    if name == "Graphics.Pipeline" && category(event, "viz") {
        pipeline(row, &args["chrome_graphics_pipeline"], budget);
        return;
    }
    if category(event, "cc") && name == "PipelineReporter" && event["ph"] == "b" {
        let report = &args["frame_reporter"];
        row["browser_phase"] = json!("compositor");
        row["frame_stage"] = json!("outcome report");
        row["time_basis"] = json!("report interval start");
        row["frame_outcome"] = json!(match report["state"].as_str() {
            Some("STATE_PRESENTED_ALL") => "presented",
            Some("STATE_PRESENTED_PARTIAL") => "partially presented",
            Some("STATE_DROPPED") => "dropped",
            Some("STATE_NO_UPDATE_DESIRED") => "no update requested",
            _ => "unknown",
        });
        if let Some(id) = identifier(&report["surface_frame_trace_id"]) {
            row["surface_frame"] = json!(id);
        }
        if let Some(id) = identifier(&report["display_trace_id"]) {
            row["display_frame"] = json!(id);
        }
        return;
    }
    if category(event, "cc") && name == "FramePresented" {
        row["browser_phase"] = json!("presentation feedback");
        return;
    }
    if !category(event, "devtools.timeline")
        && !category(event, "disabled-by-default-devtools.timeline")
    {
        return;
    }
    let phase = match name {
        "RunTask" | "RunMicrotasks" => "task",
        "FunctionCall" | "EvaluateScript" | "EvaluateModule" => "script",
        "TimerInstall" | "TimerRemove" | "TimerFire" => {
            if data["timerId"].is_i64() {
                row["timer_id"] = data["timerId"].clone();
            }
            reading(row, "requested_timeout_ms", &data["timeout"], "ms");
            "timer"
        }
        "FireAnimationFrame" | "RequestAnimationFrame" | "CancelAnimationFrame" => {
            "animation callback"
        }
        "UpdateLayoutTree" | "ScheduleStyleRecalculation" | "RecalculateStyles" => "style",
        "Layout" | "InvalidateLayout" => "layout",
        "PrePaint" | "Paint" | "RasterTask" => "paint",
        "CompositeLayers" | "BeginCommitCompositorFrame" => "compositor",
        "AnimationFrame::Presentation" | "AnimationFrame" => {
            if let Some(id) = args["id"]
                .as_str()
                .filter(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                row["animation_frame"] = json!(id);
            }
            if name == "AnimationFrame" {
                "animation frame"
            } else {
                "presentation feedback"
            }
        }
        "UpdateCounters" => {
            reading(row, "js_heap_bytes", &data["jsHeapSizeUsed"], "bytes");
            reading(row, "documents", &data["documents"], "count");
            reading(row, "dom_nodes", &data["nodes"], "count");
            reading(row, "listeners", &data["jsEventListeners"], "count");
            "memory"
        }
        "MinorGC" | "MajorGC" => {
            reading(
                row,
                "heap_before_bytes",
                &args["usedHeapSizeBefore"],
                "bytes",
            );
            reading(row, "heap_after_bytes", &args["usedHeapSizeAfter"], "bytes");
            "gc"
        }
        _ => return,
    };
    row["browser_phase"] = json!(phase);
}

pub(super) fn gecko(row: &mut Value, name: &str, data: &Value) {
    let phase = match (data["type"].as_str(), name) {
        (Some("Styles"), _) => {
            reading(row, "elements_styled", &data["elementsStyled"], "count");
            reading(
                row,
                "elements_traversed",
                &data["elementsTraversed"],
                "count",
            );
            "style"
        }
        (Some("StackMarker"), "Reflow (sync)" | "Reflow (interruptible)") => "layout",
        (Some("StackMarker"), "Perform microtasks") => "task",
        (Some("StackMarker"), "requestAnimationFrame callbacks") => "animation callback",
        (Some("TextStack"), "RefreshDriverTick") => "refresh driver",
        (Some("AddRemoveTimer"), _) => "timer",
        (Some("GCMinor"), _) => {
            let nursery = &data["nursery"];
            if nursery["status"] == "complete" {
                reading(row, "nursery_used_bytes", &nursery["bytes_used"], "bytes");
                reading(
                    row,
                    "nursery_tenured_bytes",
                    &nursery["bytes_tenured"],
                    "bytes",
                );
            }
            "gc"
        }
        (Some("GCSlice" | "GCMajor"), _) => "gc",
        (Some("CC"), _) => "cycle collection",
        (Some("UserTiming"), _) => "user timing",
        _ => return,
    };
    row["browser_phase"] = json!(phase);
}
