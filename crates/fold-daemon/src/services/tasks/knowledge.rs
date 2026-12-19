use fold_core::events::types;
use fold_core::tasks::knowledge::{
    self, KnowledgeAction, KnowledgeKind, KnowledgeStatus, MAX_BODY_CHARS, MAX_NOTE_CHARS,
    MAX_TITLE_CHARS,
};
use fold_core::{Actor, FoldError, KnowledgeId, NewEvent, RevisionId, codes, policy};
use fold_store::tasks::evidence;
use fold_store::tasks::knowledge::{self as store, EntryRow, NewEntry, ScopeRef, Sources};
use fold_store::{StoreError, WriteTx};
use serde_json::json;

use super::{DecisionFilter, TaskDecision, TaskError, TaskService};
use crate::services::agents::{starter_in, starter_of};
use crate::services::events::EventBuffer;

/// The most entries a search returns when it names no limit, newest first.
pub const DEFAULT_KNOWLEDGE_LIMIT: usize = 10;
/// The most entries one search returns.
pub const MAX_KNOWLEDGE_LIMIT: usize = 100;

/// What a search reads: words of the title or body, a scope, a kind, whether ended entries count, and how many.
#[derive(Debug, Clone, Default)]
pub struct KnowledgeFilter {
    pub query: String,
    /// Only entries of this scope, and for an area, goal or milestone also the entries of the whole project, which hold there too; `None` for every scope.
    pub scope: Option<ScopeRef>,
    pub kind: Option<KnowledgeKind>,
    pub statuses: Option<Vec<KnowledgeStatus>>,
    /// Rejected, retired and superseded entries too.
    pub include_ended: bool,
    pub limit: Option<usize>,
}

/// What a search finds: the matching entries, newest first, and the matching task decisions, which stay in their task descriptions.
#[derive(Debug, Clone)]
pub struct KnowledgeSearch {
    pub entries: Vec<EntryRow>,
    /// How many entries matched before the limit.
    pub matched: usize,
    pub decisions: Vec<TaskDecision>,
}

/// A new observation or proposed rule, as an agent records it.
#[derive(Debug, Clone)]
pub struct RecordKnowledge {
    pub kind: KnowledgeKind,
    pub title: String,
    pub body: String,
    pub scope: ScopeRef,
    pub sources: Sources,
    /// `None` for main's head now.
    pub revision: Option<RevisionId>,
    pub evidence: Option<String>,
    /// An older unverified observation of the same scope that this one corrects.
    pub supersedes: Option<KnowledgeId>,
}

fn not_found(id: KnowledgeId) -> FoldError {
    FoldError::new(codes::NOT_FOUND, format!("no knowledge entry {id}"))
        .with_details([("entry", json!(id.to_string()))])
        .with_hint("call search_knowledge with include_ended true to list the entries")
}

/// Whether the project has knowledge on, and who chose it and when; `set` is `None` for a project that never chose, which has it off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeSwitch {
    pub enabled: bool,
    pub set: Option<(String, fold_core::Timestamp)>,
}

impl TaskService {
    pub async fn knowledge_switch(&self) -> Result<KnowledgeSwitch, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(match store::switch(&mut conn).await? {
            Some(row) => KnowledgeSwitch {
                enabled: row.enabled,
                set: Some((row.set_by, row.set_at)),
            },
            None => KnowledgeSwitch {
                enabled: false,
                set: None,
            },
        })
    }

    /// A named human turns knowledge on or off, in one transaction with `knowledge.switched`, so it outlives a restart. Entries stay as they are either way; while it is off no agent searches or records one, and a person still decides the entries. Choosing the setting the project has already changes nothing and appends no event.
    pub async fn set_knowledge(
        &self,
        actor: &Actor,
        enabled: bool,
    ) -> Result<KnowledgeSwitch, TaskError> {
        let by = actor.event_actor();
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let starter = starter_of(tx, actor).await?;
                policy::can_set_knowledge(&starter).map_err(FoldError::from)?;
                let old = store::switch(tx.conn())
                    .await?
                    .is_some_and(|row| row.enabled);
                if old == enabled {
                    return Ok::<_, TaskError>(());
                }
                store::record_switch(tx, enabled, by.as_str(), now).await?;
                let event = NewEvent::new(types::KNOWLEDGE_SWITCHED, by.clone())?
                    .data(json!({"enabled": enabled}))?;
                buffer.append(tx, &event, now).await?;
                Ok(())
            })
            .await?;
        self.bus.publish(buffer);
        self.knowledge_switch().await
    }

    /// [`TaskService::search_knowledge`] for an agent, which knowledge must be on for (`knowledge_off`).
    pub async fn search_knowledge_as(
        &self,
        actor: &Actor,
        filter: &KnowledgeFilter,
    ) -> Result<KnowledgeSearch, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        knowledge_on(&mut conn, actor).await?;
        drop(conn);
        self.search_knowledge(filter).await
    }

    /// The entries that match `filter`, newest first, and the task decisions that match its words. An area scope also narrows the decisions to the tasks of that area. A search reads; it changes nothing.
    pub async fn search_knowledge(
        &self,
        filter: &KnowledgeFilter,
    ) -> Result<KnowledgeSearch, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let matching: Vec<EntryRow> = store::entries(&mut conn)
            .await?
            .into_iter()
            .filter(|entry| {
                let status = entry.status();
                filter.kind.is_none_or(|kind| kind == entry.kind)
                    && filter.scope.as_ref().is_none_or(|scope| {
                        *scope == entry.scope || entry.scope == ScopeRef::Project
                    })
                    && match &filter.statuses {
                        Some(statuses) => statuses.contains(&status),
                        None => filter.include_ended || status.holds(),
                    }
                    && knowledge::matches(&filter.query, &entry.title, &entry.body)
            })
            .collect();
        drop(conn);
        let matched = matching.len();
        let limit = filter
            .limit
            .unwrap_or(DEFAULT_KNOWLEDGE_LIMIT)
            .clamp(1, MAX_KNOWLEDGE_LIMIT);
        let decisions = if filter.query.trim().is_empty() {
            Vec::new()
        } else {
            let area = match &filter.scope {
                Some(ScopeRef::Area(area)) => Some(area.clone()),
                _ => None,
            };
            self.decisions(&DecisionFilter {
                query: filter.query.clone(),
                area,
                since: None,
            })
            .await?
        };
        Ok(KnowledgeSearch {
            entries: matching.into_iter().take(limit).collect(),
            matched,
            decisions,
        })
    }

    /// One entry with its decisions; `not_found` for an unknown id.
    pub async fn knowledge_entry(&self, id: KnowledgeId) -> Result<EntryRow, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(store::entry(&mut conn, id)
            .await?
            .ok_or_else(|| not_found(id))?)
    }

    /// Records an agent's observation or proposed rule in one transaction with `knowledge.recorded`. An entry is unverified until a person verifies it, and a rule binds no agent before then. It names at least one source; each source, its scope's item and its revision must exist. With `supersedes`, the older entry must be an unverified observation of the same scope, which the new one supersedes in the same transaction with `knowledge.decided`. Only an agent records, and only while the project has knowledge on (`knowledge_off`); the text never goes into an event or an error.
    pub async fn record_knowledge(
        &self,
        actor: &Actor,
        input: RecordKnowledge,
    ) -> Result<EntryRow, TaskError> {
        if !matches!(actor, Actor::Agent(_)) {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "only an agent records knowledge from its own work",
            )
            .with_hint("verify, retire or supersede the agents' entries in Requests → Knowledge")
            .into());
        }
        knowledge::check_text("title", &input.title, MAX_TITLE_CHARS)?;
        knowledge::check_text("body", &input.body, MAX_BODY_CHARS)?;
        if let Some(evidence) = &input.evidence {
            knowledge::check_text("evidence", evidence, MAX_NOTE_CHARS)?;
        }
        if input.sources.is_empty() {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "knowledge needs a source: a task, a proposal, a review comment or a check run",
            )
            .with_details([("field", json!("task"))])
            .with_hint(
                "pass the task, proposal, comment or check_run whose evidence shows the lesson",
            )
            .into());
        }
        let by = actor.event_actor();
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let number = self
            .store
            .write(async |tx| {
                knowledge_on(tx.conn(), actor).await?;
                let revision = match input.revision {
                    Some(revision) => revision,
                    None => evidence::head(tx.conn()).await?,
                };
                if let Some(field) =
                    store::missing_ref(tx.conn(), &input.scope, revision, input.sources).await?
                {
                    return Err(FoldError::new(
                        codes::NOT_FOUND,
                        format!("the {field} of the entry does not exist"),
                    )
                    .with_details([("field", json!(field))])
                    .with_hint(format!("pass an existing {field}, or leave it out"))
                    .into());
                }
                let older = match input.supersedes {
                    Some(older) => {
                        let row = store::entry(tx.conn(), older)
                            .await?
                            .ok_or_else(|| not_found(older))?;
                        policy::can_supersede_as_agent(
                            row.kind,
                            row.status(),
                            row.scope == input.scope && input.kind == KnowledgeKind::Observation,
                        )
                        .map_err(|denied| {
                            FoldError::from(denied)
                                .with_details([("entry", json!(older.to_string()))])
                        })?;
                        Some(row)
                    }
                    None => None,
                };
                let (id, number) = store::insert_entry(
                    tx,
                    &NewEntry {
                        kind: input.kind,
                        title: &input.title,
                        body: &input.body,
                        scope: &input.scope,
                        revision,
                        sources: input.sources,
                        evidence: input.evidence.as_deref(),
                        recorded_by: by.as_str(),
                        now,
                    },
                )
                .await?;
                let mut data = json!({
                    "entry": number.to_string(),
                    "kind": input.kind.as_str(),
                    "scope": input.scope.kind().as_str(),
                });
                if let Some(task) = input.sources.task {
                    data["task"] = json!(task.to_string());
                }
                let event = NewEvent::new(types::KNOWLEDGE_RECORDED, by.clone())?.data(data)?;
                buffer.append(tx, &event, now).await?;
                if let Some(older) = older {
                    supersede(tx, &mut buffer, &by, &older, (id, number), None, now).await?;
                }
                Ok::<_, TaskError>(number)
            })
            .await?;
        self.bus.publish(buffer);
        self.knowledge_entry(number).await
    }

    /// A named human's decision on an entry, in one transaction with `knowledge.decided`: verify it (a verified rule is a project rule), reject it, retire it or supersede it with the newer entry `superseded_by`. Each entry is verified at most once and ends at most once; an ended entry is `knowledge_closed`.
    pub async fn decide_knowledge(
        &self,
        actor: &Actor,
        id: KnowledgeId,
        action: KnowledgeAction,
        superseded_by: Option<KnowledgeId>,
        reason: Option<String>,
    ) -> Result<EntryRow, TaskError> {
        if let Some(reason) = &reason {
            knowledge::check_text("reason", reason, MAX_NOTE_CHARS)?;
        }
        match (action, superseded_by) {
            (KnowledgeAction::Supersede, None) => {
                return Err(FoldError::new(
                    codes::INVALID_REQUEST,
                    "a supersession names the newer entry that replaces the old one",
                )
                .with_details([("field", json!("superseded_by"))])
                .with_hint("pass superseded_by, such as K-7")
                .into());
            }
            (KnowledgeAction::Supersede, Some(newer)) if newer == id => {
                return Err(FoldError::new(
                    codes::INVALID_REQUEST,
                    "an entry cannot supersede itself",
                )
                .with_details([("field", json!("superseded_by"))])
                .with_hint("pass the newer entry that replaces this one")
                .into());
            }
            (KnowledgeAction::Supersede, Some(_)) => {}
            (_, Some(_)) => {
                return Err(FoldError::new(
                    codes::INVALID_REQUEST,
                    "only a supersession names superseded_by",
                )
                .with_details([("field", json!("superseded_by"))])
                .with_hint("leave superseded_by out")
                .into());
            }
            (_, None) => {}
        }
        let by = actor.event_actor();
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let starter = starter_of(tx, actor).await?;
                policy::can_decide_knowledge(&starter).map_err(FoldError::from)?;
                let row = store::entry(tx.conn(), id)
                    .await?
                    .ok_or_else(|| not_found(id))?;
                knowledge::decide(row.status(), action)
                    .map_err(|error| error.with_details([("entry", json!(id.to_string()))]))?;
                match superseded_by {
                    Some(newer) => {
                        let newer_row = store::entry(tx.conn(), newer)
                            .await?
                            .ok_or_else(|| not_found(newer))?;
                        if !newer_row.status().holds() {
                            return Err(FoldError::new(
                                codes::KNOWLEDGE_CLOSED,
                                format!("{newer} has ended and cannot replace another entry"),
                            )
                            .with_details([("entry", json!(newer.to_string()))])
                            .with_hint("pass an entry that still holds")
                            .into());
                        }
                        supersede(
                            tx,
                            &mut buffer,
                            &by,
                            &row,
                            (newer_row.id, newer),
                            reason.as_deref(),
                            now,
                        )
                        .await?;
                    }
                    None => {
                        store::insert_decision(
                            tx,
                            row.id,
                            action,
                            None,
                            by.as_str(),
                            reason.as_deref(),
                            now,
                        )
                        .await?;
                        let event = NewEvent::new(types::KNOWLEDGE_DECIDED, by.clone())?.data(
                            json!({"entry": id.to_string(), "action": action.as_str(), "kind": row.kind.as_str()}),
                        )?;
                        buffer.append(tx, &event, now).await?;
                    }
                }
                Ok::<_, TaskError>(())
            })
            .await?;
        self.bus.publish(buffer);
        self.knowledge_entry(id).await
    }

    /// A named human's corrected text of the entry `id`, in one transaction: a new entry of the same kind, scope and sources that applies from main's head now, with `knowledge.recorded`; the old entry superseded by it; and the new entry verified by the same person, each decision with `knowledge.decided`. The person wrote it, so it needs no second look, and a corrected rule binds the agents at once. The old entry must still hold (`knowledge_closed`).
    pub async fn correct_knowledge(
        &self,
        actor: &Actor,
        id: KnowledgeId,
        correction: KnowledgeCorrection,
    ) -> Result<EntryRow, TaskError> {
        knowledge::check_text("title", &correction.title, MAX_TITLE_CHARS)?;
        knowledge::check_text("body", &correction.body, MAX_BODY_CHARS)?;
        for (field, text) in [
            ("evidence", &correction.evidence),
            ("reason", &correction.reason),
        ] {
            if let Some(text) = text {
                knowledge::check_text(field, text, MAX_NOTE_CHARS)?;
            }
        }
        let by = actor.event_actor();
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let number = self
            .store
            .write(async |tx| {
                let starter = starter_of(tx, actor).await?;
                policy::can_decide_knowledge(&starter).map_err(FoldError::from)?;
                let old = store::entry(tx.conn(), id)
                    .await?
                    .ok_or_else(|| not_found(id))?;
                knowledge::decide(old.status(), KnowledgeAction::Supersede)
                    .map_err(|error| error.with_details([("entry", json!(id.to_string()))]))?;
                let revision = evidence::head(tx.conn()).await?;
                let (new_id, number) = store::insert_entry(
                    tx,
                    &NewEntry {
                        kind: old.kind,
                        title: &correction.title,
                        body: &correction.body,
                        scope: &old.scope,
                        revision,
                        sources: old.sources,
                        evidence: correction.evidence.as_deref(),
                        recorded_by: by.as_str(),
                        now,
                    },
                )
                .await?;
                let mut data = json!({
                    "entry": number.to_string(),
                    "kind": old.kind.as_str(),
                    "scope": old.scope.kind().as_str(),
                });
                if let Some(task) = old.sources.task {
                    data["task"] = json!(task.to_string());
                }
                let event = NewEvent::new(types::KNOWLEDGE_RECORDED, by.clone())?.data(data)?;
                buffer.append(tx, &event, now).await?;
                supersede(
                    tx,
                    &mut buffer,
                    &by,
                    &old,
                    (new_id, number),
                    correction.reason.as_deref(),
                    now,
                )
                .await?;
                store::insert_decision(
                    tx,
                    new_id,
                    KnowledgeAction::Verify,
                    None,
                    by.as_str(),
                    None,
                    now,
                )
                .await?;
                let event = NewEvent::new(types::KNOWLEDGE_DECIDED, by.clone())?.data(json!({
                    "entry": number.to_string(),
                    "action": KnowledgeAction::Verify.as_str(),
                    "kind": old.kind.as_str(),
                }))?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, TaskError>(number)
            })
            .await?;
        self.bus.publish(buffer);
        self.knowledge_entry(number).await
    }
}

/// A person's corrected text of an entry: the new title and body, optional evidence, and why the old text no longer holds.
#[derive(Debug, Clone)]
pub struct KnowledgeCorrection {
    pub title: String,
    pub body: String,
    pub evidence: Option<String>,
    pub reason: Option<String>,
}

/// Refuses `actor` while the project has knowledge off.
async fn knowledge_on(
    conn: &mut fold_store::SqliteConnection,
    actor: &Actor,
) -> Result<(), TaskError> {
    let enabled = store::switch(&mut *conn)
        .await?
        .is_some_and(|row| row.enabled);
    let starter = starter_in(&mut *conn, actor).await?;
    policy::can_use_knowledge(&starter, enabled).map_err(FoldError::from)?;
    Ok(())
}

/// Supersedes `older` with the entry `(id, number)` and appends its `knowledge.decided`.
async fn supersede(
    tx: &mut WriteTx,
    buffer: &mut EventBuffer,
    by: &fold_core::EventActor,
    older: &EntryRow,
    (id, number): (i64, KnowledgeId),
    reason: Option<&str>,
    now: fold_core::Timestamp,
) -> Result<(), TaskError> {
    store::insert_decision(
        tx,
        older.id,
        KnowledgeAction::Supersede,
        Some(id),
        by.as_str(),
        reason,
        now,
    )
    .await?;
    let event = NewEvent::new(types::KNOWLEDGE_DECIDED, by.clone())?.data(json!({
        "entry": older.number.to_string(),
        "action": KnowledgeAction::Supersede.as_str(),
        "kind": older.kind.as_str(),
        "superseded_by": number.to_string(),
    }))?;
    buffer.append(tx, &event, now).await?;
    Ok(())
}
