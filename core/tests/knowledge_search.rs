mod knowledge_search {
    mod access;
    mod discovery;
    mod evidence;
    mod history;
    mod index;
    mod paging;

    use hunin_core::{
        knowledge::{Store, retrieval::Access},
        project::{Project, ProjectBinding},
        records::{Clock, Record, RecordSchema, RecordTime, SourceDefinition, SourceHandle},
    };
    use serde_json::{Value, json};
    use std::cell::Cell;

    // avoid spending a 50 ms summary deadline contending with the other
    // sqlite stress fixtures running in the same integration-test process.
    fn timed_read() -> std::sync::MutexGuard<'static, ()> {
        static READ: std::sync::Mutex<()> = std::sync::Mutex::new(());
        READ.lock().unwrap_or_else(|error| error.into_inner())
    }

    #[derive(Default)]
    struct Grant {
        generation: Cell<u64>,
        deny: Value,
    }
    impl Access for Grant {
        fn generation(&self, _: &ProjectBinding) -> Option<u64> {
            Some(self.generation.get())
        }
        fn permits(&self, value: &Value) -> bool {
            self.deny.is_null() || value["id"] != self.deny
        }
    }

    fn setup() -> (tempfile::TempDir, Store, SourceHandle) {
        let dir = tempfile::tempdir().unwrap();
        let p = Project::create(dir.path(), "project").unwrap();
        let i = p.create_investigation("task", "why?", json!({})).unwrap();
        let run = p.create_run(&i, "run", json!({})).unwrap();
        let source = p
            .register_source(
                &run,
                SourceDefinition {
                    id: "source".into(),
                    target: None,
                    schemas: vec![RecordSchema {
                        name: "counter".into(),
                        version: 1,
                        description: "counts".into(),
                        fields: std::collections::BTreeMap::from([(
                            "count".into(),
                            hunin_core::records::FieldSchema {
                                kind: hunin_core::records::FieldType::Unsigned,
                                required: true,
                                unit: Some("events".into()),
                                meaning: "Total".into(),
                            },
                        )]),
                    }],
                    clocks: vec![Clock {
                        id: "clock".into(),
                        ticks_per_second: 1000,
                        description: "monotonic".into(),
                    }],
                    interpretation: "one sample".into(),
                    metadata: json!({}),
                },
            )
            .unwrap();
        (dir, Store::new(p), source)
    }

    fn record(n: usize, start: i64) -> Record {
        Record {
            id: format!("event-{n:04}"),
            schema: "counter".into(),
            schema_version: 1,
            subject: "canvas".into(),
            time: Some(RecordTime {
                clock: "clock".into(),
                start,
                end: Some(start + 10),
                uncertainty: 2,
            }),
            function: Some("draw".into()),
            location: None,
            operation: Some("render".into()),
            payload: json!({"count":n}),
        }
    }

    fn sync(s: &Store) {
        let rev = s.project().revision().unwrap();
        while !s.maintain(false).unwrap().complete {}
        assert_eq!(rev, s.project().revision().unwrap());
    }

    fn query() -> Value {
        json!({"selector":{"kind":"symbol","key":"draw"}})
    }

    fn contribute(s: &Store, entries: Value) -> Value {
        s.write(
            &s.project().binding(),
            &Project::new_id().unwrap(),
            json!({"entries":entries}),
        )
        .unwrap()
    }

    fn entry(receipt: &Value, slot: usize) -> Value {
        json!({"kind":"entry","id":receipt["entries"][slot]["id"],"view":receipt["revision"]})
    }
}
