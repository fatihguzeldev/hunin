use crate::project::{Result, bump_revision};
use rusqlite::Transaction;

pub(crate) fn migrate(tx: &Transaction<'_>, legacy: bool) -> Result<()> {
    tx.execute_batch("
CREATE TABLE knowledge_meta(migration INTEGER NOT NULL) STRICT;
CREATE TABLE knowledge_entries(id TEXT PRIMARY KEY,revision INTEGER NOT NULL,slot INTEGER NOT NULL,kind TEXT NOT NULL,home TEXT REFERENCES investigations(id),root TEXT NOT NULL,body TEXT NOT NULL,UNIQUE(revision,slot)) STRICT;
CREATE INDEX knowledge_home ON knowledge_entries(home,revision);
CREATE INDEX knowledge_root ON knowledge_entries(root,revision);
CREATE TABLE knowledge_edges(entry TEXT NOT NULL REFERENCES knowledge_entries(id),ordinal INTEGER NOT NULL,role TEXT NOT NULL,kind TEXT NOT NULL,run TEXT NOT NULL,source TEXT NOT NULL,id TEXT NOT NULL,view INTEGER NOT NULL,PRIMARY KEY(entry,ordinal)) STRICT;
CREATE INDEX knowledge_reverse ON knowledge_edges(kind,id,role,entry);
CREATE TABLE knowledge_heads(key TEXT NOT NULL,revision INTEGER NOT NULL,entry TEXT UNIQUE NOT NULL REFERENCES knowledge_entries(id),PRIMARY KEY(key,revision)) STRICT;
CREATE TABLE knowledge_receipts(id TEXT PRIMARY KEY,revision INTEGER NOT NULL UNIQUE,body TEXT NOT NULL,digest BLOB NOT NULL,normalization INTEGER NOT NULL DEFAULT 1) STRICT;
CREATE TABLE knowledge_controls(caller TEXT NOT NULL,id TEXT NOT NULL,revision INTEGER NOT NULL,body TEXT NOT NULL,PRIMARY KEY(caller,id,revision)) STRICT;
CREATE INDEX knowledge_launch ON knowledge_controls(json_extract(body,'$.run_id'),revision);
CREATE TABLE changed_requests(caller TEXT NOT NULL,id TEXT NOT NULL,PRIMARY KEY(caller,id)) STRICT;
CREATE TRIGGER request_insert AFTER INSERT ON control_requests BEGIN
 INSERT OR IGNORE INTO changed_requests VALUES(new.caller,new.id);
END;
CREATE TRIGGER request_update AFTER UPDATE ON control_requests BEGIN
 INSERT OR IGNORE INTO changed_requests VALUES(new.caller,new.id);
END;")?;
    tx.execute_batch(super::retrieval::SCHEMA)?;
    let revision = if legacy {
        tx.execute(
            "INSERT INTO changed_requests SELECT caller,id FROM control_requests",
            [],
        )?;
        bump_revision(tx)?
    } else {
        0
    };
    tx.execute("INSERT INTO knowledge_meta VALUES(?1)", [revision])?;
    checkpoint(tx)
}

// control may update several requests before assigning a revision. publish
// only the final state visible to a reader of the committed transaction.
pub(crate) fn checkpoint(tx: &Transaction<'_>) -> Result<()> {
    if !tx.query_row("SELECT EXISTS(SELECT 1 FROM changed_requests)", [], |r| {
        r.get::<_, bool>(0)
    })? {
        return Ok(());
    }
    tx.execute_batch(
        "
INSERT INTO knowledge_controls
 SELECT r.caller,r.id,p.revision,
 json_object('caller',r.caller,'id',r.id,'run_id',r.run_id,'action',r.action,
 'arguments',json(r.arguments),'state',r.state,'generation',r.generation,
 'result',json(r.result),'created_revision',r.created_revision,'revision',p.revision)
 FROM changed_requests d CROSS JOIN control_requests r USING(caller,id) CROSS JOIN project_info p;
DELETE FROM changed_requests;",
    )?;
    Ok(())
}
