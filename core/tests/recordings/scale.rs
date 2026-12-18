use super::record;
use crate::fixtures::prepared_source;
use hunin_core::project::{Error, Project};
use hunin_core::query::{FieldFilter, Query, QueryLimits, TimeFilter};
use serde_json::json;

#[test]
#[ignore = "measured 100k/1m SQLite operating-range check"]
fn query_scale_keeps_exact_sets_bounded_pages_and_stable_views() {
    use hunin_core::query::QueryControl;
    use std::time::{Duration, Instant};
    let directory = tempfile::tempdir().unwrap();
    let project = Project::create(directory.path(), "scale").unwrap();
    let (run, source) = prepared_source(&project);
    let mut inserted = 0;
    let ingest = Instant::now();
    for count in [100000, 1000000] {
        while inserted < count {
            let end = (inserted + 256).min(count);
            let records: Vec<_> = (inserted..end)
                .map(|n| {
                    let mut record = record(&format!("item-{n}"), n as u64);
                    record.function = Some(format!("function-{}", n % 1000));
                    record.operation = Some(format!("operation-{}", n % 100));
                    record.time.as_mut().unwrap().start = n as i64;
                    record.time.as_mut().unwrap().end = Some(n as i64 + 1);
                    record
                })
                .collect();
            source.append(&records).unwrap();
            inserted = end;
        }
        let limits = QueryLimits {
            max_rows: 31,
            max_bytes: 32768,
        };
        let mut query = Query::new(run.clone());
        query.function = Some("function-7".into());
        let start = Instant::now();
        let first = project.query(&query, limits, None).unwrap();
        let revision = first.revision;
        let mut cursor = first.continuation;
        let mut ids = first
            .records
            .into_iter()
            .map(|entry| entry.reference.id)
            .collect::<Vec<_>>();
        let mut pages = 1;
        while let Some(token) = cursor {
            let page = project.query(&query, limits, Some(&token)).unwrap();
            assert_eq!(page.revision, revision);
            assert!(serde_json::to_vec(&page).unwrap().len() <= limits.max_bytes);
            ids.extend(page.records.into_iter().map(|entry| entry.reference.id));
            cursor = page.continuation;
            pages += 1;
        }
        let expected: Vec<_> = (7..count)
            .step_by(1000)
            .map(|n| format!("item-{n}"))
            .collect();
        assert_eq!(ids, expected);
        let function_time = start.elapsed();
        let mut exact = Query::new(run.clone());
        exact.fields.push(FieldFilter {
            name: "count".into(),
            value: json!(count - 1),
        });
        let start = Instant::now();
        let exact_page = project.query(&exact, limits, None).unwrap();
        assert_eq!(exact_page.records.len(), 1);
        assert_eq!(
            exact_page.records[0].reference.id,
            format!("item-{}", count - 1)
        );
        let field_time = start.elapsed();
        let mut timed = Query::new(run.clone());
        timed.time = Some(TimeFilter {
            clock: "clock-a".into(),
            start: count as i64 - 10,
            end: count as i64,
        });
        let start = Instant::now();
        let time_page = project.query(&timed, limits, None).unwrap();
        assert_eq!(time_page.records.len(), 11);
        let time_cost = start.elapsed();
        let mut slow = Query::new(run.clone());
        slow.subject = Some("absent-subject".into());
        let control = QueryControl {
            timeout: Duration::from_millis(1),
            ..QueryControl::default()
        };
        let start = Instant::now();
        assert!(matches!(
            project.query_with_control(&slow, limits, None, &control),
            Err(Error::Interrupted(_))
        ));
        let cancel_cost = start.elapsed();
        eprintln!(
            "storage-scale records={count} ingest_total_ms={} function_pages={pages} function_ms={} field_ms={} time_ms={} cancelled_ms={} sqlite={}",
            ingest.elapsed().as_millis(),
            function_time.as_millis(),
            field_time.as_millis(),
            time_cost.as_millis(),
            cancel_cost.as_millis(),
            rusqlite::version()
        );
    }
}
