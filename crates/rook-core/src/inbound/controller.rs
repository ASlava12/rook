//! Only the authenticated controller channel calls this adapter. Neither the
//! workspace nor the route credential crosses that channel.
use super::*;
use crate::remote_agents::{
    channel::request::{Accepted, Lookup, LookupReply, Query, ResultPage, Submission, TaskAction, TaskView},
    signature,
};
/// One already masked reply per live controller channel. Authorization,
/// run metadata and the route credential are checked again on every page.
pub(crate) struct ResultSnapshot {
    receipt: String,
    header: ObjectId,
    identity: rook_proto::work::RunIdentity,
    iterations: u32,
    tokens: u64,
    credential: ObjectId,
    masked: String,
    source: String,
}
impl Rook {
    pub(crate) fn receive_controller(
        &self,
        route: &str,
        id: &str,
        submission: &Submission,
    ) -> Result<Accepted> {
        let now = managed::now();
        submission.validate(now).map_err(|e| bad(e.to_string()))?;
        let mut registration = [0; 16];
        hex::decode_to_slice(id, &mut registration).map_err(|_| bad("invalid controller ID"))?;
        let ingress = Ingress::Controller { registration, expires_at: submission.expires_at };
        let registry = Registry::operator();
        registry.validate_task(&registration, route, &self.config).map_err(|e| bad(e.to_string()))?;
        let handler = self.config.inbound.routes.get(route).ok_or_else(|| bad("controller route missing"))?;
        let vault = crate::Vault::load()?;
        let secret =
            vault.value(&handler.secret).ok_or_else(|| bad("controller route credential unavailable"))?;
        let delivery = format!("controller:{id}:{}", submission.request_id());
        let timestamp = now.to_string();
        let body = crate::persistence::encode_with_limit(
            &json!({"protocol":"rook-controller/1","text":vault.redact(&submission.text),
            "expires_at":submission.expires_at,"text_hash":ObjectId::of(submission.text.as_bytes()).to_hex()}),
            self.config.inbound.body_bytes,
        )?;
        let signed = signature(b"rook-inbound-v1\0", route, &delivery, &timestamp, &body, secret.as_bytes())?;
        let value = self.receive_from(
            Delivery { route, id: &delivery, timestamp: &timestamp, signature: &signed, body: &body },
            &vault,
            ingress,
            None,
        )?;
        Ok(Accepted {
            receipt: value["id"].as_str().ok_or_else(|| bad("missing receipt"))?.to_owned(),
            duplicate: value["duplicate"] == true,
        })
    }

    pub(crate) fn lookup_controller_receipt(
        &self,
        route: &str,
        id: &str,
        lookup: Lookup,
    ) -> Result<LookupReply> {
        let Lookup { request_id, expires_at } = lookup;
        if request_id.len() != 32
            || !request_id.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || expires_at == 0
        {
            return Err(bad("invalid controller lookup"));
        }
        let mut registration = [0; 16];
        hex::decode_to_slice(id, &mut registration).map_err(|_| bad("invalid controller registration"))?;
        let _changes = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
        let registry = Registry::operator();
        let _guard = registry.lock().map_err(|e| bad(e.to_string()))?;
        registry.validate_task(&registration, route, &self.config).map_err(|e| bad(e.to_string()))?;
        let (_, book) = read(self)?;
        let delivery = format!("controller:{id}:{request_id}");
        let saved = book.receipts.iter().find(|r| {
            r.route == route
                && r.delivery == delivery
                && r.ingress == Some(Ingress::Controller { registration, expires_at })
        });
        if let Some(receipt) = saved {
            self.receipt_route(receipt)?;
        }
        Ok(LookupReply { request_id, expires_at, receipt: saved.map(|r| r.id.clone()) })
    }

    /// One bounded receipt-book read for the Android dashboard. Never include a
    /// task body, result or session ID. Missing and foreign receipts look alike.
    pub(crate) fn controller_overview(
        &self,
        route: &str,
        id: &str,
        receipts: &[String],
    ) -> Result<Vec<TaskView>> {
        use rook_proto::work::Status;
        let mut registration = [0; 16];
        hex::decode_to_slice(id, &mut registration).map_err(|_| bad("invalid registration"))?;
        let _changes = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
        let registry = Registry::operator();
        let _guard = registry.lock().map_err(|e| bad(e.to_string()))?;
        registry.validate_task(&registration, route, &self.config).map_err(|e| bad(e.to_string()))?;
        let (_, book) = read(self)?;
        let mut views = Vec::new();
        for receipt in receipts {
            let Some(saved) = book.receipts.iter().find(|r| r.route == route && r.id == *receipt
                && matches!(r.ingress, Some(Ingress::Controller { registration: owner, .. }) if owner == registration))
            else { continue };
            if self.receipt_route(saved).is_err() {
                continue;
            }
            let mut view =
                TaskView { receipt: receipt.clone(), status: None, iterations: 0, tokens: 0, page: None };
            if let Some(identity) = &saved.run {
                let Ok(bytes) = managed::header_bytes(self, &identity.id) else { continue };
                let Ok(header) = serde_json::from_slice::<managed::Saved>(&bytes) else { continue };
                if header.run.identity() != *identity {
                    continue;
                }
                view.status = Some(header.run.status);
                view.iterations = header.run.iterations;
                view.tokens = header.run.tokens;
            } else if saved.state == "cancelled" {
                view.status = Some(Status::Cancelled);
            }
            views.push(view);
        }
        Ok(views)
    }

    pub(crate) fn controller_task(
        &self,
        route: &str,
        id: &str,
        query: Query,
        cache: &mut Option<ResultSnapshot>,
    ) -> Result<TaskView> {
        use rook_proto::work::{Action, IdentifiedControl, Status};
        let Query { receipt, action } = query;
        if rook_store::parse_session_id(&receipt).is_none() {
            return Err(bad("invalid controller receipt"));
        }
        let mut registration = [0; 16];
        hex::decode_to_slice(id, &mut registration).map_err(|_| bad("invalid controller registration"))?;
        // Use the same lock order as launch. A pending cancellation cannot
        // race a transition into the task supervisor.
        let (bytes, identity, credential) = {
            let _changes = CHANGES.lock().unwrap_or_else(|e| e.into_inner());
            let _guard = Registry::operator().lock().map_err(|e| bad(e.to_string()))?;
            let (_, book) = read(self)?;
            let saved=book.receipts.iter().find(|r| r.route==route && r.id==receipt &&
                matches!(r.ingress,Some(Ingress::Controller{registration:owner,..}) if owner==registration))
                .ok_or_else(||bad("unknown controller receipt"))?;
            let handler = self.receipt_route(saved)?;
            let mut view =
                TaskView { receipt: receipt.clone(), status: None, iterations: 0, tokens: 0, page: None };
            let Some(identity) = &saved.run else {
                if matches!(action, TaskAction::Result { .. }) {
                    return Err(bad("no result"));
                }
                if saved.state == "cancelled" {
                    view.status = Some(Status::Cancelled);
                } else if matches!(action, TaskAction::Cancel) {
                    self.event_request_locked(Request::Cancel { id: receipt })?;
                    view.status = Some(Status::Cancelled);
                }
                return Ok(view);
            };
            let bytes = managed::header_bytes(self, &identity.id)?;
            if matches!(action, TaskAction::Result { .. }) {
                (bytes, identity.clone(), handler.secret.clone())
            } else {
                let mut run = serde_json::from_slice::<managed::Saved>(&bytes)?.run;
                if run.identity() != *identity {
                    return Err(bad("controller task generation changed"));
                }
                if matches!(action, TaskAction::Cancel) && run.status != Status::Cancelled {
                    let key = ObjectId::of(format!("controller-cancel\0{id}\0{receipt}").as_bytes()).to_hex();
                    run = managed::control_identified(
                        self,
                        &identity.id,
                        IdentifiedControl {
                            id: key,
                            generation: identity.generation.clone(),
                            action: Action::Cancel,
                        },
                    )?
                    .run;
                }
                view.status = Some(run.status);
                view.iterations = run.iterations;
                view.tokens = run.tokens;
                return Ok(view);
            }
        };
        let TaskAction::Result { offset, source } = action else {
            return Err(bad("expected controller result request"));
        };
        // The digest covers status, generation, counters and the inline reply
        // or its companion digest. Do not retain unmasked bytes in the cache.
        let header = ObjectId::of(&bytes);
        let reusable = cache
            .as_ref()
            .is_some_and(|c| c.receipt == receipt && c.identity == identity && c.header == header);
        let changed = if reusable {
            None
        } else {
            *cache = None;
            let saved: managed::Saved = serde_json::from_slice(&bytes)?;
            if saved.run.identity() != identity || saved.run.status != Status::Completed {
                return Err(bad("controller task generation changed or incomplete"));
            }
            Some(saved)
        };
        drop(bytes);
        // Resolving an external vault source can take time. Never hold the
        // inbound or registry lock while doing so. The channel checks again before sending.
        let vault = crate::Vault::load()?;
        let value = vault
            .value(&credential)
            .filter(|s| (16..=4096).contains(&s.len()))
            .ok_or_else(|| bad("route credential unavailable"))?;
        let credential = ObjectId::of(value.as_bytes());
        if cache.as_ref().is_some_and(|c| c.credential != credential) {
            return Err(bad("route credential changed during download"));
        }
        if let Some(saved) = changed {
            let reply = match saved.reply_digest {
                Some(digest) => managed::read_reply(self, &identity.id, &digest)?,
                None => saved.run.reply,
            };
            let masked = vault
                .redact_bounded(&reply, managed::MAX_INBOUND_REPLY)
                .ok_or_else(|| bad("masked reply exceeds limit"))?;
            let source = ObjectId::of(masked.as_bytes()).to_hex();
            *cache = Some(ResultSnapshot {
                receipt: receipt.clone(),
                header,
                credential,
                identity,
                iterations: saved.run.iterations,
                tokens: saved.run.tokens,
                masked,
                source,
            });
        }
        let cached = cache.as_ref().expect("loaded result snapshot");
        let page = ResultPage::from_snapshot(&cached.masked, &cached.source, offset, source.as_deref())
            .ok_or_else(|| bad("invalid or stale result cursor"))?;
        let view = TaskView {
            receipt,
            status: Some(Status::Completed),
            iterations: cached.iterations,
            tokens: cached.tokens,
            page: Some(page),
        };
        if view.page.as_ref().is_some_and(|p| p.next_offset.is_none()) {
            *cache = None;
        }
        Ok(view)
    }
}
