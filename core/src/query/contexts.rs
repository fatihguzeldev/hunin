use super::*;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Context {
    pub id: String,
    pub subject: String,
    pub origin: Origin,
    pub value: Value,
    pub corrects: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextCursor {
    binding: project::ProjectBinding,
    run: Reference,
    revision: u64,
    after: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContextEntry {
    pub context: Option<Context>,
    pub value: ValueRef,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContextPage {
    pub revision: u64,
    pub contexts: Vec<ContextEntry>,
    pub continuation: Option<ContextCursor>,
}

impl Context {
    fn check_contribution(&self, tx: &Connection, run: &str, check: bool) -> Result<()> {
        let validate = |current: &Context| -> Result<()> {
            let protected =
                current.id == "output-check" || current.subject == checks::CHECK_SUBJECT;
            let same_scope =
                current.value["scope"].is_string() && current.value["scope"] == self.value["scope"];
            if current.origin != Origin::Contributed || protected != check || (check && !same_scope)
            {
                return Err(Error::Invalid(
                    "protected or incompatible context chain".into(),
                ));
            }
            Ok(())
        };
        validate(self)?;
        let mut previous = self.corrects.clone();
        while let Some(id) = previous {
            let body: String = tx
                .prepare_cached("SELECT body FROM contexts WHERE run=?1 AND id=?2")?
                .query_row(params![run, id], |row| row.get(0))
                .optional()?
                .ok_or_else(|| Error::NotFound("context predecessor".into()))?;
            let current: Context = serde_json::from_str(&body)?;
            validate(&current)?;
            previous = current.corrects;
        }
        Ok(())
    }
}

impl Project {
    pub fn add_context(&self, run: &Reference, context: Context) -> Result<u64> {
        self.write_context(run, context, None)
    }

    /// only a check grant may extend a contributed check chain, in its original scope.
    pub fn contribute_context(
        &self,
        run: &Reference,
        context: Context,
        check: bool,
    ) -> Result<u64> {
        self.write_context(run, context, Some(check))
    }

    fn write_context(&self, run: &Reference, context: Context, check: Option<bool>) -> Result<u64> {
        self.check_reference(run)?;
        project::validate_id(&context.id)?;
        project::validate_id(&context.subject)?;
        if let Some(corrects) = &context.corrects {
            project::validate_id(corrects)?;
        }
        let body = project::encode_bounded(&context)?;
        self.transaction(|transaction| {
            project::require_run(transaction, &run.id)?;
            if let Some(check) = check {
                context.check_contribution(transaction, &run.id, check)?;
            }
            let existing: Option<(String, u64)> = transaction
                .query_row(
                    "SELECT body,revision FROM contexts WHERE run=?1 AND id=?2",
                    params![run.id, context.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((old, revision)) = existing {
                return if old == body {
                    Ok(revision)
                } else {
                    Err(Error::Conflict(format!("context {}", context.id)))
                };
            }
            if check.is_none()
                && let Some(corrects) = &context.corrects
            {
                let found: bool = transaction.query_row(
                    "SELECT EXISTS(SELECT 1 FROM contexts WHERE run=?1 AND id=?2)",
                    params![run.id, corrects],
                    |row| row.get(0),
                )?;
                if !found {
                    return Err(Error::NotFound(format!("context {corrects}")));
                }
            }
            let revision = project::bump_revision(transaction)?;
            transaction.execute(
                "INSERT INTO contexts(run,id,subject,origin,body,corrects,revision)
                 VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![
                    run.id,
                    context.id,
                    context.subject,
                    context.origin.name(),
                    body,
                    context.corrects,
                    revision
                ],
            )?;
            Ok(revision)
        })
    }

    pub fn contexts(
        &self,
        run: &Reference,
        view: Option<u64>,
        limits: QueryLimits,
        cursor: Option<&ContextCursor>,
    ) -> Result<ContextPage> {
        self.check_reference(run)?;
        limits.validate()?;
        if let Some(cursor) = cursor {
            if cursor.binding != self.binding() {
                return Err(Error::ForeignProject);
            }
            if cursor.run != *run
                || cursor.after < 0
                || view.is_some_and(|view| view != cursor.revision)
            {
                return Err(Error::Conflict("context continuation mismatch".into()));
            }
        }
        let budget = QueryControl::default().budget()?;
        let mut connection = self.reader(&budget)?;
        let transaction = connection.transaction()?;
        project::require_run(&transaction, &run.id)?;
        let revision = checked_view(&transaction, cursor.map(|cursor| cursor.revision).or(view))?;
        let mut after = cursor.map_or(0, |cursor| cursor.after);
        let token = ContextCursor {
            binding: self.binding(),
            run: run.clone(),
            revision,
            after: i64::MAX,
        };
        let mut page = ContextPage {
            revision,
            contexts: Vec::new(),
            continuation: Some(token.clone()),
        };
        let mut used = encoded_size(&page)?;
        let mut statement = transaction.prepare(
            "SELECT c.seq,c.id,length(CAST(c.body AS BLOB)) FROM contexts c
             WHERE c.run=?1 AND c.revision<=?2 AND c.seq>?3
               AND NOT EXISTS(SELECT 1 FROM contexts n
                              WHERE n.run=c.run AND n.corrects=c.id AND n.revision<=?2)
             ORDER BY c.seq LIMIT ?4",
        )?;
        let mut rows = statement.query(params![run.id, revision, after, limits.max_rows + 1])?;
        let mut more = false;
        while let Some(row) = rows.next()? {
            budget.check()?;
            if page.contexts.len() == limits.max_rows {
                more = true;
                break;
            }
            let seq: i64 = row.get(0)?;
            let id: String = row.get(1)?;
            let bytes: usize = row.get(2)?;
            let value = self.stored_value(
                StoredKind::Context,
                seq,
                (&run.id, None),
                id,
                bytes,
                revision,
            );
            let mut entry = ContextEntry {
                context: None,
                value,
            };
            let minimum = encoded_size(&entry)? + 1;
            if used + minimum > limits.max_bytes {
                if page.contexts.is_empty() {
                    return Err(Error::Limit("context reference exceeds page budget".into()));
                }
                more = true;
                break;
            }
            if used + minimum + bytes <= limits.max_bytes {
                entry.context = Some(entry.value.load(&transaction)?);
            }
            used += encoded_size(&entry)? + 1;
            after = seq;
            page.contexts.push(entry);
        }
        page.continuation = more.then_some(ContextCursor { after, ..token });
        if encoded_size(&page)? > limits.max_bytes {
            return Err(Error::Limit("context page exceeds budget".into()));
        }
        Ok(page)
    }
}
