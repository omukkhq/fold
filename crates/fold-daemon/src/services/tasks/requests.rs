use std::time::Duration;

use fold_core::events::types;
use fold_core::messages::{line_excerpt, text_lines};
use fold_core::object::{ObjectHash, ObjectKind};
use fold_core::policy::PolicyDenied;
use fold_core::requests::{
    AttachmentFacts, CodeAnchor, CodeRef, CodeSelection, DraftCard, DraftEdge, RequestKind,
    RequestState, RequestStep, Requester, check_attachments, drafter_lapsed, excerpt, request_text,
    request_title, validate_draft,
};
use fold_core::reviews::Side;
use fold_core::tasks::similar::{Candidate, CandidateId, names_token, similar};
use fold_core::tasks::{PlanRef, PlannedTask};
use fold_core::tree::EntryKind;
use fold_core::{
    Actor, AreaName, EventActor, FoldError, IdKind, MessageId, NewEvent, ProposalId, RequestId,
    TaskDescription, TaskId, TaskKind, TaskStatus, TaskTitle, Timestamp, WorkerName, codes, policy,
};
use fold_store::reviews::checks::{FlakyCheck, flaky_checks};
use fold_store::tasks::requests::{self, NewAttachment, NewRequest, RequestRow};
pub use fold_store::tasks::requests::{AttachmentRow as RequestAttachment, RequestFilter};
use fold_store::workspaces as revisions;
use fold_store::{SqliteConnection, StoreError, WriteTx, counters};
use fold_store::{agents, messages, reviews};
use fold_vcs::browse;
use fold_vcs::objects::ObjectStore;
use serde_json::json;

use super::plans::{PlanGate, insert_plan_in_tx};
use super::requesters::{RequesterFacts, notify_ended_requester_draft_in_tx, requester_facts};
use super::watches::from_message;
use super::{TaskError, TaskService, areas_of, require_labels, task_not_found, worker_row};
use crate::services::agents::starter_of;
use crate::services::events::EventBuffer;
use crate::services::page_limit;
use crate::services::reviews::checks::FLAKY_DAYS_DEFAULT;
use crate::support::blocking;

/// The most requests one list returns.
pub const MAX_REQUEST_LIST: u32 = 200;

/// The requests an agent's list returns when it names no limit.
pub const DEFAULT_REQUEST_LIST: u32 = 50;

/// A file dropped on a new request. The transports read it from a workspace path or an upload; the service stores its bytes as a blob before the row that names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRequestAttachment {
    pub name: String,
    pub media_type: String,
    pub bytes: Vec<u8>,
}

impl NewRequestAttachment {
    /// An attachment whose media type is guessed from its name's extension, `application/octet-stream` when the extension says nothing.
    pub fn named(name: String, bytes: Vec<u8>) -> Self {
        let media_type = mime_guess::from_path(&name)
            .first_or_octet_stream()
            .essence_str()
            .to_owned();
        Self {
            name,
            media_type,
            bytes,
        }
    }
}

/// A request with public ids only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestView {
    pub id: RequestId,
    /// `None` until an orchestrator claims and sorts the request.
    pub kind: Option<RequestKind>,
    /// `None` until an orchestrator claims and names the request.
    pub title: Option<String>,
    /// The start of the body, which a list shows while the request has no title.
    pub excerpt: String,
    pub body: String,
    pub state: RequestState,
    pub requester: Requester,
    /// The area whose lead hears of the request first; `None` for a request in no area.
    pub area: Option<AreaName>,
    /// When fold told the main agent and every area lead of the request because nobody claimed it in time.
    pub escalated_at: Option<Timestamp>,
    pub drafter: Option<WorkerName>,
    pub drafter_since: Option<Timestamp>,
    pub close_reason: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub latest_version: Option<u32>,
    /// The code the request was made on.
    pub code: Option<CodeRef>,
}

impl From<RequestRow> for RequestView {
    fn from(row: RequestRow) -> Self {
        let (drafter, drafter_since) = match row.drafter {
            Some(drafter) => (Some(drafter.worker), Some(drafter.since)),
            None => (None, None),
        };
        RequestView {
            id: row.id,
            kind: row.kind,
            title: row.title,
            excerpt: excerpt(&row.body),
            body: row.body,
            state: row.state,
            requester: row.requester,
            area: row.area,
            escalated_at: row.escalated_at,
            drafter,
            drafter_since,
            close_reason: row.close_reason,
            created_at: row.created_at,
            updated_at: row.updated_at,
            latest_version: row.latest_version,
            code: row.code,
        }
    }
}

/// One draft version. `author` is the actor label of the drafter's worker or of the requester.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestDraft {
    pub version: u32,
    pub author: String,
    pub note: Option<String>,
    pub created_at: Timestamp,
    pub cards: Vec<DraftCard>,
    pub edges: Vec<DraftEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestComment {
    pub version: u32,
    pub author: String,
    pub body: String,
    pub created_at: Timestamp,
}

/// The request's clarification thread at a glance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestThread {
    /// The id of the thread's first message.
    pub id: MessageId,
    pub messages: u32,
    pub last_at: Timestamp,
}

/// A request with everything that belongs to it: attachment metadata, every draft version, the requester's comments, its clarification thread and the tasks its approval created.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestDetail {
    pub request: RequestView,
    pub attachments: Vec<RequestAttachment>,
    pub drafts: Vec<RequestDraft>,
    pub comments: Vec<RequestComment>,
    /// `None` before anyone wrote about the request.
    pub thread: Option<RequestThread>,
    pub tasks: Vec<TaskId>,
    /// Whether the viewer may take the requester's steps (approve, ask for changes, edit, close) as the request's state allows them: the request is not approved or closed and [`policy::can_decide_on_request`] admits the viewer. `false` when the read names no viewer.
    pub can_decide: bool,
}

/// A draft as a drafter or the requester sends it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubmitDraft {
    pub cards: Vec<DraftCard>,
    pub edges: Vec<DraftEdge>,
    pub note: Option<String>,
}

/// What an approval made: the request, now approved, and one task per card in card order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedRequest {
    pub request: RequestView,
    pub tasks: Vec<TaskId>,
}

/// An open task or request whose text shares rare tokens with a new request's body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SimilarItem {
    pub id: CandidateId,
    /// The task's title; for a request its title, or the start of its body while it has none.
    pub title: String,
    /// The task's status or the request's state.
    pub status: &'static str,
    /// The shared `@path` mentions and rare words, at most three.
    pub shared: Vec<String>,
}

/// A new request with the open work that may already cover it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedRequest {
    pub request: RequestView,
    /// At most five open tasks and requests, the best match first.
    pub similar: Vec<SimilarItem>,
    /// The checks of the last [`FLAKY_DAYS_DEFAULT`] days with flaky failures whose name the body names as a whole token.
    pub flaky: Vec<FlakyCheck>,
}

/// Request commands. A request belongs to the tasks domain because its approval creates tasks; messages about a request never move its state.
impl TaskService {
    /// Creates an `open` request with no kind and no title: the requester writes only the message, in Markdown, with optional attachments. Mentions such as `#T-12` or `@web/src/board.ts` stay text in the body; nothing parses them. The attachment bytes are written to the object store under the project's object lock before the transaction that records them.
    pub async fn create_request(
        &self,
        actor: &Actor,
        body: &str,
        attachments: Vec<NewRequestAttachment>,
    ) -> Result<RequestView, TaskError> {
        self.create_request_in(actor, body, attachments, None).await
    }

    /// [`TaskService::create_request`] in `area`, whose lead hears of the request first; without `area`, the area of the requester's worker, and none for a human, the main agent or a worker outside an area. An area that does not exist is `area_not_found`.
    pub async fn create_request_in(
        &self,
        actor: &Actor,
        body: &str,
        attachments: Vec<NewRequestAttachment>,
        area: Option<AreaName>,
    ) -> Result<RequestView, TaskError> {
        let requester = policy::can_create_request(actor).map_err(FoldError::from)?;
        self.create(actor, requester, body, attachments, None, area)
            .await
    }

    /// [`TaskService::create_request_in`], with the open tasks and requests whose text matches the body by `fold_core::tasks::similar` and the flaky checks the body names. The matches are read before the request is written, so a failed read creates nothing and the new request is never its own match.
    pub async fn create_request_noting_similar(
        &self,
        actor: &Actor,
        body: &str,
        attachments: Vec<NewRequestAttachment>,
        area: Option<AreaName>,
    ) -> Result<CreatedRequest, TaskError> {
        policy::can_create_request(actor).map_err(FoldError::from)?;
        let (similar, flaky) = self.similar_open_work(body).await?;
        let request = self
            .create_request_in(actor, body, attachments, area)
            .await?;
        Ok(CreatedRequest {
            request,
            similar,
            flaky,
        })
    }

    /// The open tasks and requests that match `body`, and the recently flaky checks it names, read in one read transaction. Done and archived tasks and approved and closed requests are left out.
    async fn similar_open_work(
        &self,
        body: &str,
    ) -> Result<(Vec<SimilarItem>, Vec<FlakyCheck>), TaskError> {
        let window = Duration::from_secs(u64::from(FLAKY_DAYS_DEFAULT) * 86_400);
        let since = self
            .clock
            .now()
            .checked_sub(window)
            .unwrap_or(Timestamp::EPOCH);
        let mut tx = self.store.read().begin().await.map_err(StoreError::from)?;
        let tasks = fold_store::tasks::list_conn(&mut tx, false).await?;
        let requests = requests::list(&mut tx, &RequestFilter::default()).await?;
        let flaky = flaky_checks(&mut *tx, since).await?;
        tx.commit().await.map_err(StoreError::from)?;
        let mut open: Vec<(SimilarItem, &str, &str)> = Vec::new();
        for task in tasks.iter().filter(|task| task.status != TaskStatus::Done) {
            let item = SimilarItem {
                id: CandidateId::Task(task.id),
                title: task.title.as_str().to_owned(),
                status: task.status.as_str(),
                shared: Vec::new(),
            };
            open.push((item, task.title.as_str(), task.description.as_str()));
        }
        for request in requests.iter().filter(|request| !request.state.is_final()) {
            let item = SimilarItem {
                id: CandidateId::Request(request.id),
                title: request
                    .title
                    .clone()
                    .unwrap_or_else(|| excerpt(&request.body)),
                status: request.state.as_str(),
                shared: Vec::new(),
            };
            let title = request.title.as_deref().unwrap_or_default();
            open.push((item, title, request.body.as_str()));
        }
        let candidates: Vec<Candidate<'_>> = open
            .iter()
            .map(|(item, title, body)| Candidate {
                id: item.id,
                title,
                body,
            })
            .collect();
        let matches = similar(body, &candidates);
        let found = matches
            .into_iter()
            .filter_map(|found| {
                open.iter()
                    .find(|(item, _, _)| item.id == found.id)
                    .map(|(item, _, _)| SimilarItem {
                        shared: found.shared,
                        ..item.clone()
                    })
            })
            .collect();
        let flaky = flaky
            .into_iter()
            .filter(|check| names_token(body, &check.check))
            .collect();
        Ok((found, flaky))
    }

    /// Creates an `open` request about lines a human selected in a revision of main or in one side of a proposal version, the same request as [`TaskService::create_request`] makes with the code location added. The path must be a relative, normalised path of a text file in that tree (`invalid_path`; `unknown_comment_path` with the reason `missing`, `not_a_file`, `binary` or `too_large`), and the lines must exist there (`invalid_comment_range`); the request keeps a short excerpt of them, read from the tree.
    pub async fn create_code_request(
        &self,
        actor: &Actor,
        body: &str,
        selection: CodeSelection,
    ) -> Result<RequestView, TaskError> {
        let requester = policy::can_create_request(actor).map_err(FoldError::from)?;
        let code = self.code_ref(selection).await?;
        self.create(actor, requester, body, Vec::new(), Some(code), None)
            .await
    }

    async fn create(
        &self,
        actor: &Actor,
        requester: Requester,
        body: &str,
        attachments: Vec<NewRequestAttachment>,
        code: Option<CodeRef>,
        area: Option<AreaName>,
    ) -> Result<RequestView, TaskError> {
        let body = request_text(body, "body", false)?.unwrap_or_default();
        let facts: Vec<AttachmentFacts<'_>> = attachments
            .iter()
            .map(|attachment| AttachmentFacts {
                name: &attachment.name,
                media_type: &attachment.media_type,
                size: u64::try_from(attachment.bytes.len()).unwrap_or(u64::MAX),
            })
            .collect();
        check_attachments(&facts)?;
        let mut metadata = Vec::with_capacity(attachments.len());
        let mut blobs = Vec::with_capacity(attachments.len());
        for attachment in attachments {
            metadata.push((
                attachment.name,
                attachment.media_type,
                u64::try_from(attachment.bytes.len()).unwrap_or(u64::MAX),
            ));
            blobs.push(attachment.bytes);
        }
        let (_objects, hashes) = self.store_blobs(blobs).await?;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let id = self
            .store
            .write(async |tx| {
                let area = request_area(tx, actor, area.clone()).await?;
                let id = next_request_id(tx).await?;
                let new = NewRequest {
                    number: id,
                    body: &body,
                    requester: &requester,
                    area: area.as_ref(),
                    now,
                };
                requests::insert(tx, &new).await?;
                for (position, ((name, media_type, size), object)) in
                    (1..).zip(metadata.iter().zip(&hashes))
                {
                    let attachment = NewAttachment {
                        position,
                        name,
                        media_type,
                        size: *size,
                        object,
                    };
                    requests::insert_attachment(tx, id, &attachment, now).await?;
                }
                let mut data = json!({
                    "request": id.to_string(),
                    "attachments": hashes.len(),
                    "requester": requester.label(),
                });
                if let Some(area) = &area {
                    data["area"] = json!(area.as_str());
                }
                if let Some(code) = &code {
                    requests::insert_code_ref(tx, id, code).await?;
                    match code.anchor {
                        CodeAnchor::Revision(revision) => {
                            data["code_revision"] = json!(revision.to_string());
                        }
                        CodeAnchor::Version {
                            proposal, version, ..
                        } => {
                            data["code_proposal"] = json!(proposal.to_string());
                            data["code_version"] = json!(version);
                        }
                    }
                }
                let event =
                    NewEvent::new(types::REQUEST_CREATED, actor.event_actor())?.data(data)?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, TaskError>(id)
            })
            .await?;
        self.bus.publish(buffer);
        self.request_view(id).await
    }

    /// The selection checked against the tree it names, with the excerpt of its lines.
    async fn code_ref(&self, selection: CodeSelection) -> Result<CodeRef, TaskError> {
        let path = browse::parse_path(&selection.path)?.ok_or_else(|| {
            FoldError::new(codes::INVALID_PATH, "a request on code needs a file path")
                .with_details([("field", json!("path"))])
                .with_hint("name the file the lines belong to")
        })?;
        if selection.start_line == 0 || selection.start_line > selection.end_line {
            return Err(range_refusal(&selection, None));
        }
        let read = self.store.read();
        let tree = match selection.anchor {
            CodeAnchor::Revision(revision) => {
                revisions::get_by_number(read, revision).await?.tree_hash
            }
            CodeAnchor::Version {
                proposal,
                version,
                side,
            } => {
                let target = reviews::version_target(read, proposal, version)
                    .await?
                    .ok_or_else(|| version_refusal(proposal, version))?;
                match side {
                    Side::Old => target.base_tree,
                    Side::New => target.tree,
                }
            }
        };
        let access = self.object_access()?;
        let text = blocking(move || {
            let objects = ObjectStore::open_existing(&access.fold_dir)?;
            let file = match browse::read_file(&objects, &tree, &path) {
                Ok(file) => file,
                Err(error) if error.code() == codes::NOT_FOUND => {
                    let directory = browse::read_dir(&objects, &tree, Some(&path)).is_ok();
                    return Ok(Err(if directory { "not_a_file" } else { "missing" }));
                }
                Err(error) => return Err(error),
            };
            Ok(match file.kind {
                EntryKind::File | EntryKind::Executable if file.too_large => Err("too_large"),
                EntryKind::File | EntryKind::Executable if file.binary => Err("binary"),
                EntryKind::File | EntryKind::Executable => {
                    Ok(String::from_utf8_lossy(&file.bytes).into_owned())
                }
                EntryKind::Symlink | EntryKind::Directory => Err("not_a_file"),
            })
        })
        .await?
        .map_err(|reason| unknown_code_path(&selection, reason))?;
        let (excerpt, excerpt_cut) = line_excerpt(&text, selection.start_line, selection.end_line)
            .ok_or_else(|| {
                let lines = u32::try_from(text_lines(&text).len()).unwrap_or(u32::MAX);
                range_refusal(&selection, Some(lines))
            })?;
        Ok(CodeRef {
            anchor: selection.anchor,
            path: selection.path,
            start_line: selection.start_line,
            end_line: selection.end_line,
            excerpt,
            excerpt_cut,
        })
    }

    /// Writes each blob and returns the object lock guard, held until the caller's transaction has committed, with the hashes in order. A request without attachments needs neither the store nor the lock.
    async fn store_blobs(
        &self,
        blobs: Vec<Vec<u8>>,
    ) -> Result<
        (
            Option<tokio::sync::OwnedRwLockReadGuard<()>>,
            Vec<ObjectHash>,
        ),
        TaskError,
    > {
        if blobs.is_empty() {
            return Ok((None, Vec::new()));
        }
        let access = self.object_access()?;
        let guard = access.lock.read_owned().await;
        let fold_dir = access.fold_dir;
        let hashes = blocking(move || {
            let objects = ObjectStore::open_existing(&fold_dir)?;
            Ok(blobs
                .iter()
                .map(|bytes| objects.write(ObjectKind::Blob, bytes))
                .collect::<Result<Vec<_>, _>>()?)
        })
        .await?;
        Ok((Some(guard), hashes))
    }

    /// Makes the actor's worker the drafter, sorts the request as `kind` and names it `title`; an `open` request becomes `drafting`. Only the main agent or an area lead claims (`orchestrator_required`); an area lead judges for itself whether the request concerns its area. A request whose drafter's agent has had no open session for `lease_minutes` is taken over (`taken_over: true`); any other held request is `already_claimed`. A repeat claim by the drafter changes nothing.
    pub async fn claim_request(
        &self,
        actor: &Actor,
        request: RequestId,
        kind: RequestKind,
        title: &str,
    ) -> Result<RequestView, TaskError> {
        let title = request_title(title)?;
        let lease_minutes = self.lease_minutes().await?;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let role = match actor {
                    Actor::Agent(agent) => agents::find_worker_process(tx.conn(), &agent.agent)
                        .await?
                        .map(|process| process.role),
                    Actor::Human { .. } | Actor::System => None,
                };
                let claimant = policy::can_claim_request(actor, role).map_err(FoldError::from)?;
                let worker = worker_row(tx, claimant).await?;
                let row = open_row(tx, request).await?;
                let next = row.state.after(RequestStep::Claim, request)?;
                let mut data = json!({
                    "request": request.to_string(),
                    "worker": worker.name.as_str(),
                    "kind": kind.as_str(),
                    "taken_over": false,
                });
                if let Some(drafter) = &row.drafter {
                    if drafter.worker_id == worker.id {
                        return Ok(());
                    }
                    let (open, last_end) =
                        agents::agent_activity(tx.conn(), drafter.agent_id).await?;
                    if !drafter_lapsed(open, last_end, drafter.since, now, lease_minutes) {
                        return Err(FoldError::new(
                            codes::ALREADY_CLAIMED,
                            format!("{request} is drafted by {}", drafter.worker),
                        )
                        .with_details([
                            ("request", json!(request.to_string())),
                            ("holder", json!(drafter.worker.as_str())),
                        ])
                        .with_hint(format!(
                            "{} drafts it: call send_message to {} with request {request} to add what you know, or call list_requests to pick another request",
                            drafter.worker, drafter.worker
                        ))
                        .into());
                    }
                    data["taken_over"] = json!(true);
                    data["from"] = json!(drafter.worker.as_str());
                }
                requests::claim(tx, request, worker.id, next, kind, &title, now).await?;
                let event =
                    NewEvent::new(types::REQUEST_CLAIMED, actor.event_actor())?.data(data)?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, TaskError>(())
            })
            .await?;
        self.bus.publish(buffer);
        self.request_view(request).await
    }

    /// Tells the main agent and every area lead of each request in an area that nobody claimed within `escalate_minutes` of its creation, or of the end of the latest pause when that is later, at the clock's `now`: one `request.escalated` by fold per request, with its requester and area, in the write that marks it escalated. While the project's agents are paused no lead can claim, so nothing is escalated. A request is escalated once, so a repeated run tells nobody again; one that a drafter claimed or that closed since the read is left alone. Returns how many requests it escalated.
    pub async fn escalate_due_requests(&self, escalate_minutes: u64) -> Result<usize, TaskError> {
        let now = self.clock.now();
        let wait = std::time::Duration::from_secs(escalate_minutes.saturating_mul(60));
        let Some(before) = now.checked_sub(wait) else {
            return Ok(0);
        };
        let pause = agents::pause_state(self.store.read()).await?;
        if pause.is_paused() || pause.resumed_at.is_some_and(|resumed| resumed >= before) {
            return Ok(0);
        }
        let due = requests::waiting_area_requests(self.store.read(), before).await?;
        let mut escalated = 0;
        for waiting in due {
            let mut buffer = EventBuffer::new();
            let done =
                self.store
                    .write(async |tx| {
                        if agents::pause_state(tx.conn()).await?.is_paused() {
                            return Ok::<_, TaskError>(false);
                        }
                        let Some(row) = requests::fetch(tx.conn(), waiting.id).await? else {
                            return Ok::<_, TaskError>(false);
                        };
                        if row.state != RequestState::Open || row.drafter.is_some() {
                            return Ok(false);
                        }
                        if !requests::mark_escalated(tx, waiting.id, now).await? {
                            return Ok(false);
                        }
                        let event = NewEvent::new(types::REQUEST_ESCALATED, EventActor::fold())?
                            .data(json!({
                                "request": waiting.id.to_string(),
                                "requester": row.requester.label(),
                                "area": waiting.area.as_str(),
                            }))?;
                        buffer.append(tx, &event, now).await?;
                        Ok(true)
                    })
                    .await?;
            self.bus.publish(buffer);
            escalated += usize::from(done);
        }
        Ok(escalated)
    }

    /// Gives the request up. A `drafting` request returns to `open`; a request with a draft keeps its state for the next drafter or the requester.
    pub async fn release_request(
        &self,
        actor: &Actor,
        request: RequestId,
    ) -> Result<RequestView, TaskError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let row = open_row(tx, request).await?;
                let drafter = row.drafter.as_ref().map(|drafter| &drafter.worker);
                policy::is_drafter(actor, drafter).map_err(FoldError::from)?;
                let next = row.state.after(RequestStep::Release, request)?;
                requests::release(tx, request, next, now).await?;
                let event = NewEvent::new(types::REQUEST_RELEASED, actor.event_actor())?.data(
                    json!({"request": request.to_string(), "worker": drafter.map(WorkerName::as_str)}),
                )?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, TaskError>(())
            })
            .await?;
        self.bus.publish(buffer);
        self.request_view(request).await
    }

    /// Adds the next draft version written by the drafter's agent, which may re-sort and rename the request. The request becomes `draft_ready`. When its requester is an agent whose worker has ended, the same write tells the requester's deputy and the main agent once for the version. A card label that does not exist is `label_not_found`.
    pub async fn submit_request_draft(
        &self,
        actor: &Actor,
        request: RequestId,
        draft: SubmitDraft,
        kind: Option<RequestKind>,
        title: Option<&str>,
    ) -> Result<RequestView, TaskError> {
        let title = title.map(request_title).transpose()?;
        self.add_draft(actor, request, draft, (kind, title), Role::Drafter)
            .await
    }

    /// Adds the next draft version written by the requester, who changes the cards themselves instead of asking. The request becomes `draft_ready`.
    pub async fn edit_request_draft(
        &self,
        actor: &Actor,
        request: RequestId,
        draft: SubmitDraft,
    ) -> Result<RequestView, TaskError> {
        self.add_draft(actor, request, draft, (None, None), Role::Requester)
            .await
    }

    async fn add_draft(
        &self,
        actor: &Actor,
        request: RequestId,
        draft: SubmitDraft,
        (kind, title): (Option<RequestKind>, Option<String>),
        role: Role,
    ) -> Result<RequestView, TaskError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let row = open_row(tx, request).await?;
                let step = match role {
                    Role::Drafter => {
                        let drafter = row.drafter.as_ref().map(|drafter| &drafter.worker);
                        policy::is_drafter(actor, drafter).map_err(FoldError::from)?;
                        RequestStep::Submit
                    }
                    Role::Requester => {
                        require_requester(tx, actor, &row).await?;
                        RequestStep::Edit
                    }
                };
                let next = row.state.after(step, request)?;
                let checked = validate_draft(draft.cards.clone(), draft.edges.clone())
                    .map_err(FoldError::from)?;
                let labels: Vec<_> = checked
                    .cards()
                    .iter()
                    .filter_map(|card| card.label.clone())
                    .collect();
                require_labels(tx, &labels).await?;
                require_card_tasks(tx, actor, checked.cards()).await?;
                let note = match &draft.note {
                    Some(note) => request_text(note, "note", true)?,
                    None => None,
                };
                let version = row.latest_version.map_or(1, |latest| latest + 1);
                let author = actor.event_actor();
                requests::insert_draft(
                    tx,
                    request,
                    version,
                    author.as_str(),
                    note.as_deref(),
                    &checked,
                    now,
                )
                .await?;
                requests::set_state(tx, request, next, now).await?;
                if let Some(kind) = kind {
                    requests::set_kind(tx, request, kind, now).await?;
                }
                if let Some(title) = &title {
                    requests::set_title(tx, request, title, now).await?;
                }
                let event = NewEvent::new(types::REQUEST_DRAFT_SUBMITTED, author)?.data(json!({
                    "request": request.to_string(),
                    "version": version,
                    "role": role.as_str(),
                    "cards": checked.cards().len(),
                    "edges": checked.edges().len(),
                }))?;
                buffer.append(tx, &event, now).await?;
                // A draft the requester's side writes is that side's own decision; only the drafter's draft waits for someone.
                if let Role::Drafter = role {
                    let row = requests::fetch(tx.conn(), request)
                        .await?
                        .ok_or_else(|| request_not_found(request))?;
                    notify_ended_requester_draft_in_tx(tx, &mut buffer, &row, now)
                        .await
                        .map_err(from_message)?;
                }
                Ok::<_, TaskError>(())
            })
            .await?;
        self.bus.publish(buffer);
        self.request_view(request).await
    }

    /// The requester sends the latest draft version back with a comment; the request becomes `changes_requested` and the drafter owes a new version. An older version is `stale_version`.
    pub async fn request_draft_changes(
        &self,
        actor: &Actor,
        request: RequestId,
        version: u32,
        comment: &str,
    ) -> Result<RequestView, TaskError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let row = open_row(tx, request).await?;
                require_requester(tx, actor, &row).await?;
                let next = row.state.after(RequestStep::RequestChanges, request)?;
                require_latest(&row, version)?;
                let comment = request_text(comment, "comment", false)?.unwrap_or_default();
                let author = actor.event_actor();
                requests::insert_comment(tx, request, version, author.as_str(), &comment, now)
                    .await?;
                requests::set_state(tx, request, next, now).await?;
                let event = NewEvent::new(types::REQUEST_CHANGES_REQUESTED, author)?
                    .data(json!({"request": request.to_string(), "version": version}))?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, TaskError>(())
            })
            .await?;
        self.bus.publish(buffer);
        self.request_view(request).await
    }

    /// The requester approves the latest draft version: one task per card with the card's kind, created by the insertion of `create_task_plan` and linked to the request, one direct dependency per edge and per needed existing task by the same rules as `add_dependency`, a recompute seeded with the new tasks so each lands in its calculated column, and `request.approved` naming the tasks, all in one transaction. A version other than the latest is `stale_version`.
    pub async fn approve_request_draft(
        &self,
        actor: &Actor,
        request: RequestId,
        expected_version: u32,
    ) -> Result<ApprovedRequest, TaskError> {
        let review_all = self.human_review_all().await;
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        let tasks = self
            .store
            .write(async |tx| {
                let row = open_row(tx, request).await?;
                require_requester(tx, actor, &row).await?;
                let next = row.state.after(RequestStep::Approve, request)?;
                require_latest(&row, expected_version)?;
                let draft = requests::drafts(tx.conn(), request)
                    .await?
                    .into_iter()
                    .find(|draft| draft.version == expected_version)
                    .ok_or(StoreError::Corrupt("request_drafts.version"))?;
                let approver = actor.event_actor();
                if draft.author == approver.as_str() && self.supervised_in(tx.conn(), actor).await? {
                    return Err(FoldError::new(
                        codes::PLAN_APPROVAL_REQUIRED,
                        "supervised main cannot approve a request draft it wrote",
                    )
                    .with_hint("ask the requester to decide if eligible, or stage the work as a plan for human approval")
                    .into());
                }
                let plan = draft_plan(&draft.cards, &draft.edges)?;
                let created: Vec<TaskId> = insert_plan_in_tx(
                    tx,
                    &mut buffer,
                    actor,
                    PlanGate::ApprovedDraft,
                    &plan,
                    review_all,
                    now,
                )
                .await?
                .into_iter()
                .map(|(_, task)| task)
                .collect();
                for task in &created {
                    requests::set_task_request(tx, *task, request).await?;
                }
                requests::set_state(tx, request, next, now).await?;
                let names: Vec<String> = created.iter().map(TaskId::to_string).collect();
                let drafter = row.drafter.as_ref().map(|drafter| drafter.worker.as_str());
                let event =
                    NewEvent::new(types::REQUEST_APPROVED, approver)?.data(json!({
                        "request": request.to_string(),
                        "version": expected_version,
                        "tasks": names,
                        "drafter": drafter,
                    }))?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, TaskError>(created)
            })
            .await?;
        self.bus.publish(buffer);
        Ok(ApprovedRequest {
            request: self.request_view(request).await?,
            tasks,
        })
    }

    /// The requester closes the request with a reason; it then only reads.
    pub async fn close_request(
        &self,
        actor: &Actor,
        request: RequestId,
        reason: &str,
    ) -> Result<RequestView, TaskError> {
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let row = open_row(tx, request).await?;
                require_requester(tx, actor, &row).await?;
                row.state.after(RequestStep::Close, request)?;
                let reason = request_text(reason, "reason", false)?.unwrap_or_default();
                requests::close(tx, request, &reason, now).await?;
                let mut data = json!({"request": request.to_string()});
                // The draft waited for the requester, so the close ends an item of a human's Needs you.
                if row.state == RequestState::DraftReady {
                    data["draft_waiting"] = json!(true);
                }
                let event =
                    NewEvent::new(types::REQUEST_CLOSED, actor.event_actor())?.data(data)?;
                buffer.append(tx, &event, now).await?;
                Ok::<_, TaskError>(())
            })
            .await?;
        self.bus.publish(buffer);
        self.request_view(request).await
    }

    async fn request_view(&self, request: RequestId) -> Result<RequestView, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let row = requests::fetch(&mut conn, request)
            .await?
            .ok_or_else(|| request_not_found(request))?;
        Ok(row.into())
    }

    /// The request with its attachment metadata, drafts, comments and created tasks.
    pub async fn get_request(&self, request: RequestId) -> Result<RequestDetail, TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let row = requests::fetch(&mut conn, request)
            .await?
            .ok_or_else(|| request_not_found(request))?;
        let attachments = requests::attachments(&mut conn, request).await?;
        let drafts = requests::drafts(&mut conn, request)
            .await?
            .into_iter()
            .map(|draft| RequestDraft {
                version: draft.version,
                author: draft.author,
                note: draft.note,
                created_at: draft.created_at,
                cards: draft.cards,
                edges: draft.edges,
            })
            .collect();
        let comments = requests::comments(&mut conn, request)
            .await?
            .into_iter()
            .map(|comment| RequestComment {
                version: comment.version,
                author: comment.author,
                body: comment.body,
                created_at: comment.created_at,
            })
            .collect();
        let tasks = requests::tasks_of(&mut conn, request).await?;
        let thread = match messages::request_thread(&mut conn, request).await? {
            Some(id) => {
                let rows = messages::thread(&mut conn, id).await?;
                Some(RequestThread {
                    id,
                    messages: u32::try_from(rows.len()).unwrap_or(u32::MAX),
                    last_at: rows.last().map_or(Timestamp::EPOCH, |row| row.created_at),
                })
            }
            None => None,
        };
        Ok(RequestDetail {
            request: row.into(),
            attachments,
            drafts,
            comments,
            thread,
            tasks,
            can_decide: false,
        })
    }

    /// [`Self::get_request`] with `can_decide` set for `viewer`, by the policy and the requester's standing that the draft commands read. A read that names no viewer gets `false`.
    pub async fn get_request_for(
        &self,
        viewer: Option<&Actor>,
        request: RequestId,
    ) -> Result<RequestDetail, TaskError> {
        let mut detail = self.get_request(request).await?;
        let Some(viewer) = viewer else {
            return Ok(detail);
        };
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        let row = requests::fetch(&mut conn, request)
            .await?
            .ok_or_else(|| request_not_found(request))?;
        detail.can_decide =
            !row.state.is_final() && decider_verdict(&mut conn, viewer, &row).await?.is_ok();
        Ok(detail)
    }

    /// [`Self::get_request`] for an `actor` that the read gate admits. The HTTP routes read without one, because the session or the socket admits them.
    pub async fn read_request(
        &self,
        actor: &Actor,
        request: RequestId,
    ) -> Result<RequestDetail, TaskError> {
        policy::can_read_request(actor).map_err(FoldError::from)?;
        self.get_request(request).await
    }

    /// [`Self::request_attachment`] for an `actor` that the read gate admits.
    pub async fn read_request_attachment(
        &self,
        actor: &Actor,
        request: RequestId,
        position: u32,
    ) -> Result<(RequestAttachment, Vec<u8>), TaskError> {
        policy::can_read_request(actor).map_err(FoldError::from)?;
        self.request_attachment(request, position).await
    }

    /// One attachment's metadata and bytes, by its 1-based position. A position the request does not have is `not_found`.
    pub async fn request_attachment(
        &self,
        request: RequestId,
        position: u32,
    ) -> Result<(RequestAttachment, Vec<u8>), TaskError> {
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        if requests::fetch(&mut conn, request).await?.is_none() {
            return Err(request_not_found(request));
        }
        let attachment = requests::attachments(&mut conn, request)
            .await?
            .into_iter()
            .find(|attachment| attachment.position == position)
            .ok_or_else(|| {
                FoldError::new(
                    codes::NOT_FOUND,
                    format!("{request} has no attachment {position}"),
                )
                .with_details([
                    ("request", json!(request.to_string())),
                    ("position", json!(position)),
                ])
                .with_hint("call get_request to see the attachments")
            })?;
        drop(conn);
        let access = self.object_access()?;
        let hash = attachment.object;
        let bytes = blocking(move || {
            Ok(ObjectStore::open_existing(&access.fold_dir)?
                .read_expecting(&hash, ObjectKind::Blob)?
                .payload)
        })
        .await?;
        Ok((attachment, bytes))
    }

    fn object_access(&self) -> Result<super::ObjectAccess, TaskError> {
        Ok(self.objects.clone().ok_or_else(|| {
            FoldError::new(
                codes::INTERNAL_ERROR,
                "this service has no object store for attachments",
            )
        })?)
    }

    /// The requests `filter` selects, newest first. A limit of 0 is `invalid_request`; one over [`MAX_REQUEST_LIST`] is lowered to it.
    pub async fn list_requests(
        &self,
        filter: &RequestFilter,
    ) -> Result<Vec<RequestView>, TaskError> {
        let filter = RequestFilter {
            limit: page_limit(filter.limit, MAX_REQUEST_LIST)?,
            ..filter.clone()
        };
        let mut conn = self
            .store
            .read()
            .acquire()
            .await
            .map_err(StoreError::from)?;
        Ok(requests::list(&mut conn, &filter)
            .await?
            .into_iter()
            .map(RequestView::from)
            .collect())
    }
}

#[derive(Debug, Clone, Copy)]
enum Role {
    Drafter,
    Requester,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Role::Drafter => "drafter",
            Role::Requester => "requester",
        }
    }
}

/// The area of a new request: the one the requester named, which must exist, else the area of the requester's worker. A human, the main agent and a worker outside an area make a request in no area.
async fn request_area(
    tx: &mut WriteTx,
    actor: &Actor,
    named: Option<AreaName>,
) -> Result<Option<AreaName>, TaskError> {
    if let Some(area) = named {
        if agents::find_area(tx.conn(), &area).await?.is_none() {
            return Err(FoldError::new(codes::AREA_NOT_FOUND, format!("area {area} does not exist"))
                .with_details([("area", json!(area.as_str()))])
                .with_hint("leave area out to use the area of your worker, or name an area that list_agents shows")
                .into());
        }
        return Ok(Some(area));
    }
    let Actor::Agent(agent) = actor else {
        return Ok(None);
    };
    Ok(agents::find_worker_process(tx.conn(), &agent.agent)
        .await?
        .filter(|process| process.role != fold_core::roles::Role::Main)
        .and_then(|process| process.area))
}

async fn next_request_id(tx: &mut WriteTx) -> Result<RequestId, TaskError> {
    let number = counters::allocate(tx, IdKind::Request).await?;
    Ok(RequestId::from_number(number).ok_or(StoreError::Corrupt("counters.next"))?)
}

/// Refuses `actor` unless [`policy::can_decide_on_request`] lets it decide on the request's drafts, with the actor's standing and the requester's deputy and standing as the stored worker processes and sessions show them now.
async fn require_requester(
    tx: &mut WriteTx,
    actor: &Actor,
    row: &RequestRow,
) -> Result<(), TaskError> {
    decider_verdict(tx.conn(), actor, row)
        .await?
        .map_err(FoldError::from)?;
    Ok(())
}

async fn decider_verdict(
    conn: &mut SqliteConnection,
    actor: &Actor,
    row: &RequestRow,
) -> Result<Result<(), PolicyDenied>, StoreError> {
    let actor_standing = agents::standing_of(&mut *conn, actor).await?;
    let RequesterFacts { deputy, standing } = requester_facts(conn, &row.requester).await?;
    Ok(policy::can_decide_on_request(
        actor,
        actor_standing,
        &row.requester,
        deputy.as_ref(),
        standing,
    ))
}

/// The request read in the command's transaction, refused when it does not exist or only reads.
async fn open_row(tx: &mut WriteTx, request: RequestId) -> Result<RequestRow, TaskError> {
    let row = requests::fetch(tx.conn(), request)
        .await?
        .ok_or_else(|| request_not_found(request))?;
    row.state.require_open(request)?;
    Ok(row)
}

fn require_latest(row: &RequestRow, version: u32) -> Result<(), TaskError> {
    if row.latest_version == Some(version) {
        return Ok(());
    }
    let latest = row.latest_version.map_or_else(
        || "no draft".to_owned(),
        |latest| format!("version {latest}"),
    );
    Err(FoldError::new(
        codes::STALE_VERSION,
        format!("{} is at {latest}, not version {version}", row.id),
    )
    .with_details([
        ("expected", json!(version)),
        ("latest", json!(row.latest_version)),
    ])
    .with_hint("call get_request to read the latest version")
    .into())
}

pub(crate) fn request_not_found(request: RequestId) -> TaskError {
    TaskError::Fold(request_missing(request))
}

pub(crate) fn request_missing(request: RequestId) -> FoldError {
    FoldError::new(
        codes::REQUEST_NOT_FOUND,
        format!("{request} does not exist"),
    )
    .with_hint("call list_requests to see the requests")
}

/// Where the selection's lines are, for an error detail: the anchor's ids and the path, never the lines.
fn anchor_details(selection: &CodeSelection) -> Vec<(&'static str, serde_json::Value)> {
    let mut details = vec![("path", json!(selection.path))];
    match selection.anchor {
        CodeAnchor::Revision(revision) => details.push(("revision", json!(revision.to_string()))),
        CodeAnchor::Version {
            proposal,
            version,
            side,
        } => {
            details.push(("proposal", json!(proposal.to_string())));
            details.push(("version", json!(version)));
            details.push(("side", json!(side.as_str())));
        }
    }
    details
}

/// `reason` says why the path holds no lines to quote: `missing`, `not_a_file` (a directory or a symlink), `binary` or `too_large`.
fn unknown_code_path(selection: &CodeSelection, reason: &str) -> TaskError {
    let message = match reason {
        "missing" => "the selected tree has no file at this path",
        "not_a_file" => "the selected path is a directory or a symlink, not a file",
        "binary" => "the selected file is binary, so it has no lines",
        _ => "the selected file is too large to quote its lines",
    };
    let mut details = vec![("field", json!("path")), ("reason", json!(reason))];
    details.extend(anchor_details(selection));
    FoldError::new(codes::UNKNOWN_COMMENT_PATH, message)
        .with_details(details)
        .with_hint("select lines of a text file in that revision or version")
        .into()
}

fn range_refusal(selection: &CodeSelection, lines: Option<u32>) -> TaskError {
    let message = match lines {
        Some(lines) => format!(
            "lines {}-{} run past the end of the file, which has {lines}",
            selection.start_line, selection.end_line
        ),
        None => format!(
            "lines {}-{} are not a forward run of lines from line 1",
            selection.start_line, selection.end_line
        ),
    };
    let mut details = vec![
        ("field", json!("end_line")),
        ("start_line", json!(selection.start_line)),
        ("end_line", json!(selection.end_line)),
    ];
    details.extend(anchor_details(selection));
    if let Some(lines) = lines {
        details.push(("line_count", json!(lines)));
    }
    FoldError::new(codes::INVALID_COMMENT_RANGE, message)
        .with_details(details)
        .with_hint("select lines that exist in that revision or version")
        .into()
}

/// The proposal does not exist, or has no such version: one lookup answers both.
fn version_refusal(proposal: ProposalId, version: u32) -> TaskError {
    FoldError::new(
        codes::PROPOSAL_NOT_FOUND,
        format!("{proposal} v{version} does not exist"),
    )
    .with_details([
        ("proposal", json!(proposal.to_string())),
        ("version", json!(version)),
    ])
    .with_hint("call list_proposals for the proposals and get_proposal for the versions of one")
    .into()
}

/// The plan an approved draft creates: each card a task of its kind and label, needing its existing tasks and, through the edges, the cards before it. The kind gate ran when the version was written.
fn draft_plan(cards: &[DraftCard], edges: &[DraftEdge]) -> Result<Vec<PlannedTask>, TaskError> {
    cards
        .iter()
        .map(|card| {
            let mut needs: Vec<PlanRef> =
                card.needs.iter().copied().map(PlanRef::Existing).collect();
            needs.extend(
                edges
                    .iter()
                    .filter(|edge| edge.dependent == card.key)
                    .map(|edge| PlanRef::Key(edge.prerequisite.clone())),
            );
            Ok(PlannedTask {
                key: card.key.clone(),
                title: TaskTitle::parse(&card.title)
                    .map_err(|_| StoreError::Corrupt("request_draft_cards.title"))?,
                description: TaskDescription::new(card.description.clone()),
                labels: card.label.iter().cloned().collect(),
                kind: card.kind,
                needs,
                parent: None,
                human_review: None,
                hold: None,
                checklist: Vec::new(),
                main_approves: false,
                feature: false,
                expected_paths: Vec::new(),
            })
        })
        .collect()
}

/// Every existing task a card needs must exist, and a card of a kind without a proposal is written only by whoever may create such a task in the card's area, the same gate as `create_task` with a kind. Approval then creates the tasks as written.
async fn require_card_tasks(
    tx: &mut WriteTx,
    actor: &Actor,
    cards: &[DraftCard],
) -> Result<(), TaskError> {
    for card in cards {
        for need in &card.needs {
            if fold_store::tasks::fetch(tx.conn(), *need).await?.is_none() {
                return Err(task_not_found(*need));
            }
        }
        if card.kind != TaskKind::Proposal {
            let starter = starter_of(tx, actor).await?;
            let areas = areas_of(tx, &card.label.iter().cloned().collect::<Vec<_>>()).await?;
            policy::can_choose_no_proposal(&starter, &areas).map_err(FoldError::from)?;
        }
    }
    Ok(())
}
