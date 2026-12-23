// Temporary references are ordinals in one decoded file. Only publication
// assigns recording, delivery and row identities.
use super::*;
use hunin_analysis::freeze;
use sha2::{Digest, Sha256};

fn fingerprint(context: &str, value: &[Value]) -> Result<String> {
    let mut hash = Sha256::new();
    serde_json::to_writer(&mut hash, &(context, value))?;
    Ok(format!("{:x}", hash.finalize()))
}

fn decode(bytes: &[u8], format: &str) -> Result<Vec<Value>> {
    let mut rows = hunin_analysis::decode(format, bytes)?;
    let origin = digest(bytes);
    for (i, row) in rows.iter_mut().enumerate() {
        row["_index"] = json!(i);
        if let Some(event) = row.get("event_id") {
            ensure!(
                event.is_string() || event.is_u64(),
                "invalid event identity at index {i}"
            );
            // The file is the sole producer in this temporary view.
            row["_origin"] = json!(fingerprint(&origin, std::slice::from_ref(event))?);
        }
    }
    Ok(rows)
}

fn indices(answer: &Value) -> Result<Vec<usize>> {
    answer["inputs"]
        .as_array()
        .context("missing membership")?
        .iter()
        .map(|r| Ok(r["_index"].as_u64().context("missing input ordinal")? as usize))
        .collect()
}

// Filters can hide a conflicting report, a counter reset, a loss marker
// or a stack definition. Replay with only the proposed inputs before offering
// that option. The original excluded count stays on the inspection.
fn independent(rows: &[Value], indices: &[usize], q: &Value, answer: &Value) -> Result<()> {
    ensure!(
        !indices.is_empty(),
        "an empty selection requires the original population"
    );
    ensure!(
        answer["indeterminate"] == 0,
        "uncertain membership requires the original population"
    );
    ensure!(
        !rows.iter().any(|r| r.get("stack_ref").is_some()),
        "stack references require the original dictionary"
    );
    if indices.len() == rows.len() {
        return Ok(());
    }
    ensure!(
        !rows.iter().any(|r| r["lost"] == true),
        "the profile reports loss outside a complete selection"
    );
    let mut kept = vec![false; rows.len()];
    let mut origins = std::collections::HashSet::new();
    for &index in indices {
        kept[index] = true;
        if let Some(origin) = rows[index].get("_origin") {
            origins.insert(origin);
        }
    }
    for (row, &keep) in rows.iter().zip(&kept) {
        if !keep {
            ensure!(
                !origins.contains(&row["_origin"]),
                "all reports of the selected event must remain available"
            );
            ensure!(
                row["complete"] != false
                    && row["coverage"] != "partial"
                    && row["dropped"].as_u64().unwrap_or(0) == 0,
                "selection would omit a loss report"
            );
        }
    }
    hunin_analysis::check_retained_history(rows, &kept)?;
    let subset = indices.iter().map(|i| rows[*i].clone()).collect::<Vec<_>>();
    let mut replay = freeze(&subset, q)?;
    replay["excluded"] = answer["excluded"].clone();
    ensure!(
        replay == *answer,
        "the calculation depends on excluded observations"
    );
    Ok(())
}

fn review(
    rows: &[Value],
    bytes: &[u8],
    format: &str,
    decoded: &str,
    q: &Value,
) -> Result<(Value, Vec<usize>)> {
    ensure!(q.is_object(), "inspection query required");
    // Publication assigns new ordinal and event identities. A calculation
    // using those values as data would no longer answer the inspected query.
    for key in ["field", "group_by", "sort", "denominator", "weight_field"] {
        let fields = q[key]
            .as_array()
            .map_or(std::slice::from_ref(&q[key]), Vec::as_slice);
        ensure!(
            !fields
                .iter()
                .any(|v| v.as_str().is_some_and(|name| name.starts_with('_'))),
            "calculation on temporary metadata requires import first"
        );
    }
    let frozen = freeze(rows, q)?;
    let members = indices(&frozen)?;
    let refusal = independent(rows, &members, q, &frozen)
        .err()
        .map(|e| e.to_string());
    let proof = json!({"format":format,"sha256":digest(bytes),"size":bytes.len(),
        "decoded":decoded,"query":q,"analysis_version":frozen["version"],
        "answer":fingerprint(format,std::slice::from_ref(&frozen))?,"observations":rows.len(),"members":members.len(),
        "outside":rows.len()-members.len(),"selected_unavailable":refusal});
    Ok((proof, members))
}

pub fn inspect(args: &Value) -> Result<Value> {
    let bytes = file(args)?;
    let format = text(args, "format")?;
    let rows = decode(&bytes, format)?;
    let mut q = args.get("query").cloned().unwrap_or(json!({}));
    let decoded = fingerprint(format, &rows)?;
    let scope = digest(&serde_json::to_vec(&(
        &args["project"],
        digest(&bytes),
        &decoded,
        &q,
    ))?);
    continuation(args, &scope, &mut q)?;
    q["limit"] = json!(limit(args, 100, 1000)?);
    let page = hunin_analysis::query(&rows, &q)?;
    let fields = q.as_object_mut().context("query object required")?;
    fields.remove("offset");
    fields.remove("limit");
    let next = page["next_offset"]
        .as_u64()
        .map(|n| URL_SAFE_NO_PAD.encode(json!({"query":scope,"offset":n}).to_string()));
    let mut out = json!({"sha256":digest(&bytes),"size":bytes.len(),"format":format,"decoded":decoded,"cursor":next,
    "temporary":true,"result":page,"retention":{
        "destination":args["project"],"access":"readers of the destination recording",
        "original":"all bytes and all decoded observations, including data outside the filter and page",
        "selected":"matching observations across all pages plus query and provenance. original export and reinterpretation require the external file"
    }});
    match review(&rows, &bytes, format, &decoded, &q) {
        Ok((proof, _)) => out["inspection"] = proof,
        Err(e) => out["save_unavailable"] = json!(e.to_string()),
    }
    Ok(out)
}

pub fn read_inspection(args: &Value) -> Result<Value> {
    let bytes = file(args)?;
    let format = text(args, "format")?;
    let rows = decode(&bytes, format)?;
    ensure!(
        args["decoded"] == fingerprint(format, &rows)?,
        "interpretation changed, inspect again"
    );
    let i = usize::try_from(args["index"].as_u64().context("index required")?)?;
    let row = rows.get(i).context("observation unavailable")?;
    let value = row
        .pointer(text(args, "pointer")?)
        .context("unknown pointer")?;
    let mut page = bytes_page(args, &serde_json::to_vec(value)?)?;
    page["temporary"] = json!(true);
    page["index"] = json!(i);
    page["sha256"] = args["sha256"].clone();
    Ok(page)
}

pub fn save_inspection(c: &Change, args: &Value) -> Result<Value> {
    let narrow = match text(args, "retention")? {
        "original" => false,
        "selected" => true,
        _ => bail!("choose original or selected retention"),
    };
    let proof = &args["inspection"];
    let format = text(proof, "format")?;
    let bytes = file(args)?;
    ensure!(
        proof["sha256"] == digest(&bytes),
        "input changed since inspection, inspect again"
    );
    let mut rows = decode(&bytes, format)?;
    let mut q = proof["query"].clone();
    let (checked, members) = review(&rows, &bytes, format, &fingerprint(format, &rows)?, &q)?;
    ensure!(
        &checked == proof,
        "interpretation or selection changed, inspect again"
    );
    let observations = rows.len();
    if narrow {
        if let Some(reason) = proof["selected_unavailable"].as_str() {
            bail!("cannot save selected observations alone: {reason}");
        }
        rows = members.iter().map(|i| rows[*i].take()).collect();
    }
    for row in &mut rows {
        let data = row.as_object_mut().context("observation required")?;
        data.remove("_index");
        data.remove("_origin");
    }
    let recording = id();
    let mut item = c.put(
        json!({"kind":"recording","id":recording,"title":args["title"],
        "status":"active","origin":"import","format":format}),
    )?;
    let partial = rows.iter().any(|r| r["lost"] == true);
    let mut retained = json!({"retention":args["retention"],"format":format,
        "input_sha256":proof["sha256"],"input_size":bytes.len(),"rows":rows.len(),
        "omitted":observations-rows.len()});
    if narrow {
        retained["delivery"] = c.publish(&recording, "import", &recording, &id(), &rows, None)?;
        item["original_indices"] = json!(members);
        retained["external"] = json!(
            "original export, reinterpretation and omitted observations require the caller's file"
        );
    } else {
        let mut original = c.retain(&recording, "import", format, &bytes)?;
        interpret(
            c,
            &recording,
            "import",
            format,
            &mut original,
            None,
            Ok(rows),
        )?;
        ensure!(
            original["delivery"].is_object(),
            "cannot publish inspected observations: {}",
            original["reason"]
        );
        retained["original"] = original;
    }
    let incomplete = partial || retained["omitted"] != 0;
    item["status"] = json!(if incomplete { "partial" } else { "complete" });
    item["summary"] = json!({"coverage":if incomplete {"partial"} else {"unknown"},"provenance":"imported","retained":retained});
    c.put(item)?;
    if let Some(track) = q.get_mut("track") {
        track["_recording"] = json!(recording);
        track["_source"] = json!("import");
        track["_generation"] = json!(recording);
        if !narrow {
            track["_artifact"] = retained["original"]["id"].clone();
        }
    }
    let mut save = json!({"id":recording,"title":args["title"],"query":q,"source":"import"});
    if !narrow {
        save["artifact"] = retained["original"]["id"].clone();
    }
    let mut answer = query(c, &save, None, true)?;
    // Rebinding to project metadata must not silently change membership.
    let published = indices(&answer["result"])?;
    ensure!(
        if narrow {
            published.iter().copied().eq(0..members.len())
        } else {
            published == members
        },
        "selection depends on temporary metadata, revise the query"
    );
    answer["inspection"] = checked;
    let mut receipt = put_selection(c, &save, &c.revision, answer)?;
    receipt["recording"] = json!(recording);
    receipt["retained"] = retained;
    receipt["members"] = json!(members.len());
    receipt["interpretation"] = json!(if partial { "partial" } else { "complete" });
    Ok(receipt)
}
