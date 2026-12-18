use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Relationship {
    pub id: String,
    pub from: RecordRef,
    pub to: RecordRef,
    pub kind: String,
    pub origin: Origin,
    pub corrects: Option<String>,
    pub metadata: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    Forward,
    Reverse,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RelationshipCursor {
    binding: project::ProjectBinding,
    record: RecordRef,
    direction: Direction,
    revision: u64,
    after: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelationshipEntry {
    pub relationship: Option<Relationship>,
    pub from_present: bool,
    pub to_present: bool,
    pub value: ValueRef,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RelationshipPage {
    pub revision: u64,
    pub relationships: Vec<RelationshipEntry>,
    pub continuation: Option<RelationshipCursor>,
}

impl Project {
    pub fn add_relationship(&self, run: &Reference, relationship: Relationship) -> Result<u64> {
        self.add_relationships(run, std::slice::from_ref(&relationship))
    }

    pub fn add_relationships(
        &self,
        run: &Reference,
        relationships: &[Relationship],
    ) -> Result<u64> {
        self.check_reference(run)?;
        if relationships.len() > 256 {
            return Err(Error::Limit("relationship batch exceeds 256".into()));
        }
        let mut bodies = Vec::new();
        let mut bytes = 0_usize;
        for relationship in relationships {
            for id in [&relationship.id, &relationship.kind] {
                project::validate_id(id)?;
            }
            self.check_record_ref(&relationship.from)?;
            self.check_record_ref(&relationship.to)?;
            let body = project::encode_bounded(relationship)?;
            bytes += body.len();
            if bytes > 4 * 1024 * 1024 {
                return Err(Error::Limit("relationship batch exceeds 4 mib".into()));
            }
            bodies.push(body);
        }
        let budget = QueryControl::default().budget()?;
        self.transaction(|transaction| {
            project::require_run(transaction, &run.id)?;
            let mut revision = project::revision(transaction)?;
            let mut changed = false;
            for (relationship, body) in relationships.iter().zip(bodies) {
                budget.check()?;
                let existing: Option<(String, u64)> = transaction.prepare_cached(
                    "SELECT body,revision FROM relationships WHERE run=?1 AND id=?2"
                )?.query_row(
                    params![run.id, relationship.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                ).optional()?;
                if let Some((existing, prior)) = existing {
                    if existing != body {
                        return Err(Error::Conflict(format!("relationship {}", relationship.id)));
                    }
                    if relationships.len() == 1 {
                        return Ok(prior);
                    }
                    continue;
                }
                for endpoint in [&relationship.from, &relationship.to] {
                    project::require_run(transaction, &endpoint.run)?;
                }
                if let Some(corrects) = &relationship.corrects {
                    let found: bool = transaction.query_row(
                        "SELECT EXISTS(SELECT 1 FROM relationships WHERE run=?1 AND id=?2)",
                        params![run.id, corrects],
                        |row| row.get(0),
                    )?;
                    if !found {
                        return Err(Error::NotFound(format!("relationship {corrects}")));
                    }
                }
                if !changed {
                    revision = project::bump_revision(transaction)?;
                    changed = true;
                }
                transaction.prepare_cached(
                    "INSERT INTO relationships(run,id,from_run,from_source,from_id,to_run,to_source,
                                               to_id,kind,origin,body,corrects,revision)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)"
                )?.execute(params![
                    run.id, relationship.id,
                    relationship.from.run, relationship.from.source, relationship.from.id,
                    relationship.to.run, relationship.to.source, relationship.to.id,
                    relationship.kind, relationship.origin.name(), body, relationship.corrects, revision
                ])?;
                if matches!(relationship.kind.as_str(), "parent" | "part_of" | "causes")
                    && cyclic(transaction, relationship, &budget)? {
                    return Err(Error::Invalid("causal or parent relationship closes a cycle".into()));
                }
            }
            Ok(revision)
        })
    }

    pub fn relationships(
        &self,
        record: &RecordRef,
        direction: Direction,
        view: Option<u64>,
        limits: QueryLimits,
        cursor: Option<&RelationshipCursor>,
    ) -> Result<RelationshipPage> {
        self.check_record_ref(record)?;
        limits.validate()?;
        if let Some(cursor) = cursor {
            if cursor.binding != self.binding() {
                return Err(Error::ForeignProject);
            }
            if cursor.record != *record
                || cursor.direction != direction
                || cursor.after < 0
                || view.is_some_and(|view| view != cursor.revision)
            {
                return Err(Error::Conflict("relationship continuation mismatch".into()));
            }
        }
        let budget = QueryControl::default().budget()?;
        let mut connection = self.reader(&budget)?;
        let transaction = connection.transaction()?;
        let revision = checked_view(&transaction, cursor.map(|cursor| cursor.revision).or(view))?;
        let mut after = cursor.map_or(0, |cursor| cursor.after);
        let token = RelationshipCursor {
            binding: self.binding(),
            record: record.clone(),
            direction,
            revision,
            after: i64::MAX,
        };
        let mut page = RelationshipPage {
            revision,
            relationships: Vec::new(),
            continuation: Some(token.clone()),
        };
        let mut used = encoded_size(&page)?;
        let endpoint = match direction {
            Direction::Forward => "from",
            Direction::Reverse => "to",
        };
        let sql = format!(
            "SELECT r.seq,r.run,r.id,length(CAST(r.body AS BLOB)),
                    r.from_run,r.from_source,r.from_id,r.to_run,r.to_source,r.to_id
             FROM relationships r
             WHERE r.{endpoint}_run=?1 AND r.{endpoint}_source=?2 AND r.{endpoint}_id=?3
               AND r.revision<=?4 AND r.seq>?5
               AND NOT EXISTS(SELECT 1 FROM relationships n
                              WHERE n.run=r.run AND n.corrects=r.id AND n.revision<=?4)
             ORDER BY r.seq LIMIT ?6"
        );
        let mut statement = transaction.prepare(&sql)?;
        let mut rows = statement.query(params![
            record.run,
            record.source,
            record.id,
            revision,
            after,
            limits.max_rows + 1
        ])?;
        let mut more = false;
        while let Some(row) = rows.next()? {
            budget.check()?;
            if page.relationships.len() == limits.max_rows {
                more = true;
                break;
            }
            let seq: i64 = row.get(0)?;
            let run: String = row.get(1)?;
            let id: String = row.get(2)?;
            let bytes: usize = row.get(3)?;
            let from = RecordRef {
                project: self.id().to_owned(),
                run: row.get(4)?,
                source: row.get(5)?,
                id: row.get(6)?,
            };
            let to = RecordRef {
                project: self.id().to_owned(),
                run: row.get(7)?,
                source: row.get(8)?,
                id: row.get(9)?,
            };
            let value = self.stored_value(
                StoredKind::Relationship,
                seq,
                (&run, None),
                id,
                bytes,
                revision,
            );
            let mut entry = RelationshipEntry {
                relationship: None,
                from_present: present(&transaction, &from, revision)?,
                to_present: present(&transaction, &to, revision)?,
                value,
            };
            let minimum = encoded_size(&entry)? + 1;
            if used + minimum > limits.max_bytes {
                if page.relationships.is_empty() {
                    return Err(Error::Limit("relationship reference exceeds budget".into()));
                }
                more = true;
                break;
            }
            if used + minimum + bytes <= limits.max_bytes {
                entry.relationship = Some(entry.value.load(&transaction)?);
            }
            used += encoded_size(&entry)? + 1;
            after = seq;
            page.relationships.push(entry);
        }
        page.continuation = more.then_some(RelationshipCursor { after, ..token });
        if encoded_size(&page)? > limits.max_bytes {
            return Err(Error::Limit("relationship page exceeds budget".into()));
        }
        Ok(page)
    }
}

fn cyclic(
    connection: &Connection,
    relationship: &Relationship,
    budget: &QueryBudget,
) -> Result<bool> {
    use std::collections::{HashSet, VecDeque};
    let start = (
        relationship.to.run.clone(),
        relationship.to.source.clone(),
        relationship.to.id.clone(),
    );
    let target = (
        &relationship.from.run,
        &relationship.from.source,
        &relationship.from.id,
    );
    let mut visited = HashSet::from([start.clone()]);
    let mut pending = VecDeque::from([start]);
    let mut edges = 0;
    let mut statement = connection.prepare_cached(
        "SELECT r.to_run,r.to_source,r.to_id FROM relationships r
         WHERE r.from_run=?1 AND r.from_source=?2 AND r.from_id=?3 AND r.kind=?4
           AND NOT EXISTS(SELECT 1 FROM relationships n WHERE n.run=r.run AND n.corrects=r.id)
         LIMIT 8193",
    )?;
    while let Some((run, source, id)) = pending.pop_front() {
        budget.check()?;
        if (&run, &source, &id) == target {
            return Ok(true);
        }
        let mut rows = statement.query(params![run, source, id, relationship.kind])?;
        let mut fanout = 0;
        while let Some(row) = rows.next()? {
            budget.check()?;
            edges += 1;
            fanout += 1;
            if edges > 65536 || fanout > 8192 {
                return Err(Error::Limit(
                    "causal validation exceeds 65536 edges or 8192 outgoing edges".into(),
                ));
            }
            let next: (String, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
            if visited.insert(next.clone()) {
                pending.push_back(next);
            }
            if pending.len() > 8192 {
                return Err(Error::Limit(
                    "causal validation frontier exceeds 8192 identities".into(),
                ));
            }
        }
    }
    Ok(false)
}

fn present(connection: &Connection, reference: &RecordRef, revision: u64) -> Result<bool> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM records WHERE run=?1 AND source=?2 AND id=?3 AND revision<=?4",
            params![reference.run, reference.source, reference.id, revision],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}
