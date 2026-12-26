//! Project permission and derived memory. No provider calls inside transactions.
use super::{Store, bump_generation, read::VISIBLE_PREDICATE};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

pub(crate) struct Snapshot {
    pub id: i64,
    pub hash: String,
    pub objective: String,
    pub response: String,
}

fn extract(conn: &Connection, id: i64, hash: String) -> Result<Snapshot> {
    let text = |role: &str, order: &str| -> Result<String> {
        Ok(conn
            .prepare_cached(&format!(
                "SELECT substr(content,1,1800) FROM messages
            WHERE session_id=?1 AND role=?2 AND kind='text' AND undone=0 AND trim(content)<>''
            ORDER BY seq {order} LIMIT 1"
            ))?
            .query_row(params![id, role], |r| r.get(0))
            .optional()?
            .unwrap_or_default())
    };
    Ok(Snapshot {
        id,
        hash,
        objective: text("user", "ASC")?,
        response: text("assistant", "DESC")?,
    })
}

fn save(
    conn: &Connection,
    s: &Snapshot,
    model: &str,
    summary: &str,
    decisions: &str,
    tasks: &str,
) -> Result<()> {
    conn.execute("INSERT INTO session_summaries(session_id,input_hash,model,prompt_version,summary,decisions,open_tasks,created_at)
        VALUES(?1,?2,?3,1,?4,?5,?6,?7)
        ON CONFLICT(session_id) DO UPDATE SET input_hash=excluded.input_hash,model=excluded.model,
        prompt_version=excluded.prompt_version,summary=excluded.summary,decisions=excluded.decisions,
        open_tasks=excluded.open_tasks,created_at=excluded.created_at",
        params![s.id,s.hash,model,summary,decisions,tasks,crate::time::now()])?;
    Ok(())
}

pub(super) fn refresh_local(conn: &Connection, id: i64, epoch: &str) -> Result<()> {
    let hash=conn.prepare_cached(&format!("SELECT s.content_hash FROM sessions s
        JOIN project_intelligence i ON i.project_id=s.project_id
        WHERE s.id=?2 AND {VISIBLE_PREDICATE} AND NOT EXISTS
        (SELECT 1 FROM session_summaries m WHERE m.session_id=s.id AND m.input_hash=s.content_hash AND m.prompt_version=1)"))?
        .query_row(params![epoch,id],|r|r.get::<_,String>(0)).optional()?;
    if let Some(hash) = hash {
        let s = extract(conn, id, hash)?;
        let mut parts = Vec::new();
        for (label, text) in [("Goal", &s.objective), ("Last reply", &s.response)] {
            if !text.trim().is_empty() {
                parts.push(format!(
                    "{label} — {}",
                    text.trim().chars().take(380).collect::<String>()
                ));
            }
        }
        if !parts.is_empty() {
            save(conn, &s, "local-extract", &parts.join("\n"), "[]", "[]")?
        }
    }
    Ok(())
}

impl Store {
    pub fn project_modes(&self) -> Result<Value> {
        if self.schema_version()? < 4 {
            return Ok(json!([]));
        }
        let mut stmt=self.conn.prepare("SELECT p.identity_key, i.mode FROM project_intelligence i JOIN projects p ON p.id=i.project_id")?;
        let rows = stmt.query_map([], |r| {
            Ok(json!({"key":r.get::<_,String>(0)?,"mode":r.get::<_,String>(1)?}))
        })?;
        Ok(Value::Array(rows.collect::<rusqlite::Result<_>>()?))
    }
    pub fn configure_intelligence(&mut self, epoch: &str, key: &str, mode: &str) -> Result<()> {
        ensure!(
            matches!(mode, "off" | "local" | "review"),
            "Invalid project mode"
        );
        let tx = self.conn.transaction()?;
        let pid: i64 = tx
            .query_row(
                "SELECT id FROM projects WHERE identity_key=?1",
                [key],
                |r| r.get(0),
            )
            .optional()?
            .context("Unknown project")?;
        if mode == "off" {
            tx.execute(
                "DELETE FROM project_intelligence WHERE project_id=?1",
                [pid],
            )?;
        } else {
            tx.execute("INSERT INTO project_intelligence VALUES(?1,?2) ON CONFLICT(project_id) DO UPDATE SET mode=excluded.mode",params![pid,mode])?;
            let ids = tx
                .prepare("SELECT id FROM sessions WHERE project_id=?1")?
                .query_map([pid], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for id in ids {
                refresh_local(&tx, id, epoch)?
            }
        }
        bump_generation(&tx)?;
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn review_snapshot(
        &self,
        epoch: &str,
        key: &str,
        tool: &str,
        external: &str,
    ) -> Result<Snapshot> {
        ensure!(self.schema_version()? >= 4, "Enable project review first");
        let (id,hash)=self.conn.query_row(&format!("SELECT s.id,s.content_hash FROM sessions s
            JOIN projects p ON p.id=s.project_id JOIN project_intelligence i ON i.project_id=p.id
            WHERE {VISIBLE_PREDICATE} AND p.identity_key=?2 AND s.tool=?3 AND s.external_id=?4 AND i.mode='review'"),
            params![epoch,key,tool,external],|r|Ok((r.get(0)?,r.get(1)?))).optional()?.context("Session unavailable or project review disabled")?;
        extract(&self.conn, id, hash)
    }
    pub(crate) fn save_generated(
        &mut self,
        snapshots: &[Snapshot],
        model: &str,
        results: &[(usize, Value)],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        for (index, data) in results {
            let s = snapshots.get(*index).context("Invalid session reference")?;
            save(
                &tx,
                s,
                model,
                data["summary"].as_str().context("Missing summary")?,
                &data["decisions"].to_string(),
                &data["open_tasks"].to_string(),
            )?;
        }
        bump_generation(&tx)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn batch_candidates(
        &self,
        epoch: &str,
        project: &str,
        offset: usize,
    ) -> Result<Value> {
        if self.schema_version()? < 4 {
            return Ok(json!({"sessions":[],"total":0}));
        }
        let query=format!("FROM sessions s JOIN projects p ON p.id=s.project_id
            JOIN project_intelligence i ON i.project_id=p.id AND i.mode='review'
            JOIN session_summaries b ON b.session_id=s.id AND b.input_hash=s.content_hash AND b.model='local-extract'
            WHERE {VISIBLE_PREDICATE} AND (?2='' OR p.identity_key=?2)");
        let total: i64 = self.conn.query_row(
            &format!("SELECT count(*) {query}"),
            params![epoch, project],
            |r| r.get(0),
        )?;
        let mut stmt=self.conn.prepare(&format!("SELECT s.id,p.name,s.title,s.tool,coalesce(s.ended_at,s.started_at,s.ingested_at) AS ts
            {query} ORDER BY ts DESC,s.id DESC LIMIT 100 OFFSET ?3"))?;
        let sessions=stmt.query_map(params![epoch,project,i64::try_from(offset)?],|r|Ok(json!({
            "ref":r.get::<_,i64>(0)?.to_string(),"project":r.get::<_,String>(1)?,
            "title":r.get::<_,Option<String>>(2)?,"tool":r.get::<_,String>(3)?,"timestamp":r.get::<_,i64>(4)?
        })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"sessions":sessions,"total":total,"revision":self.generation()?}))
    }

    pub(crate) fn batch_snapshot(&self, epoch: &str, id: i64) -> Result<(String, Snapshot)> {
        let (key,hash)=self.conn.prepare_cached(&format!("SELECT p.identity_key,s.content_hash FROM sessions s
            JOIN projects p ON p.id=s.project_id
            JOIN project_intelligence i ON i.project_id=p.id AND i.mode='review'
            JOIN session_summaries b ON b.session_id=s.id AND b.input_hash=s.content_hash AND b.model='local-extract'
            WHERE {VISIBLE_PREDICATE} AND s.id=?2"))?.query_row(params![epoch,id],|r|Ok((r.get::<_,String>(0)?,r.get(1)?))).optional()?.context("Selection no longer eligible. Refresh the queue.")?;
        Ok((key, extract(&self.conn, id, hash)?))
    }
    pub fn session_brief(&self, epoch: &str, tool: &str, id: &str) -> Result<Option<Value>> {
        if self.schema_version()? < 4 {
            return Ok(None);
        }
        Ok(self.conn.query_row(&format!("SELECT m.model,m.summary,m.decisions,m.open_tasks,m.created_at FROM sessions s
          JOIN project_intelligence i ON s.project_id=i.project_id
          JOIN session_summaries m ON m.session_id=s.id AND m.input_hash=s.content_hash
          WHERE {VISIBLE_PREDICATE} AND s.tool=?2 AND s.external_id=?3"),
          params![epoch,tool,id],|r|Ok(json!({"model":r.get::<_,String>(0)?,"summary":r.get::<_,String>(1)?,
          "decisions":serde_json::from_str::<Value>(&r.get::<_,String>(2)?).unwrap_or_default(),
          "open_tasks":serde_json::from_str::<Value>(&r.get::<_,String>(3)?).unwrap_or_default(),"created_at":r.get::<_,i64>(4)?}))).optional()?)
    }
}

impl Store {
    /// Read-through evidence for the project page. This never invokes a model
    /// or persists a new summary, even with project intelligence enabled.
    pub fn project_evidence(
        &self,
        epoch: &str,
        sessions: &[super::VisibleSession],
    ) -> Result<Vec<Value>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT m.seq, substr(m.content,1,2400)
             FROM sessions s JOIN messages m ON m.session_id=s.id
             WHERE {VISIBLE_PREDICATE} AND s.tool=?2 AND s.external_id=?3
             AND m.role='assistant' AND m.kind='text' AND m.undone=0 AND trim(m.content)<>''
             ORDER BY m.seq DESC LIMIT 1"
        ))?;
        let mut evidence = Vec::new();
        for session in sessions.iter().take(5) {
            let tool = &session.tool;
            let id = &session.external_id;
            let last = statement
                .query_row(params![epoch, tool, id], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
                })
                .optional()?;
            let Some((seq, reply)) = last else { continue };
            let brief = self.session_brief(epoch, tool, id)?;
            evidence
                .push(json!({"tool":tool,"external_id":id,"seq":seq,"reply":reply,"brief":brief}));
        }
        Ok(evidence)
    }
}
