//! Physical generation attempts. Notes carry evidence, never a second token charge.
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
};
use std::time::Instant;

use rook_llm::{AttemptFacts, AttemptStatus, Dispatch};
use rook_store::{EventKind, Kind, NewEvent, Store};
use serde::{Deserialize, Serialize};

use crate::model_route::{MAX_BYTES, Purpose};
use crate::{CoreError, Result, Rook, Vault};

pub(crate) const LABEL: &str = "rook:model-attempt:v1";

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Started,
    Completed,
    Failed,
    Incomplete,
    Interrupted,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Record {
    pub id: String,
    pub purpose: Purpose,
    pub state: State,
    pub dispatch: Option<Dispatch>,
    pub usage: Option<rook_llm::Usage>,
    pub usage_reported: bool,
    pub completion_confirmed: bool,
    pub reported_model: Option<String>,
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<crate::model_route::Cost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<rook_llm::TraceContext>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub provider_request_ids: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_shape: Option<rook_llm::RequestShape>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire_request: Option<rook_llm::WireRequestFacts>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_usage: Option<rook_llm::ObservedUsage>,
}

impl Record {
    fn save(&self, store: &Store, session: u128) -> rook_llm::Result<()> {
        let bytes = crate::persistence::encode_with_limit(self, MAX_BYTES)
            .map_err(|error| rook_llm::LlmError::Other(format!("cannot encode model attempt: {error}")))?;
        // Admission must survive process loss once the leaf has opened HTTP.
        // Endings must also survive a later crash before the turn's usual flush.
        store
            .append_event_durable(session, NewEvent::new(EventKind::Note, Kind::Message, &bytes).label(LABEL))
            .map_err(|error| rook_llm::LlmError::Other(format!("cannot save model attempt: {error}")))?;
        Ok(())
    }

    pub(crate) fn read(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_BYTES {
            return Err(CoreError::Other(
                "saved model attempt exceeds 4096 bytes; preserve the store and inspect it".into(),
            ));
        }
        let record: Self = serde_json::from_slice(bytes)?;
        if record.trace.as_ref().is_some_and(|t| {
            rook_llm::TraceContext::bounded(&t.trace_id, &t.span_id, t.parent_span_id.as_deref()).is_none()
        }) || record.provider_request_ids.len() > 4
            || record.provider_request_ids.iter().any(|(key, value)| {
                !["x-request-id", "request-id", "x-amzn-requestid", "x-goog-request-id", "cf-ray"]
                    .contains(&key.as_str())
                    || !rook_llm::valid_request_id(value)
            })
        {
            return Err(CoreError::Other("unsupported saved correlation metadata".into()));
        }
        rook_store::parse_session_id(&record.id)
            .ok_or_else(|| CoreError::Other("unsupported saved model attempt ID".into()))?;
        if record
            .dispatch
            .as_ref()
            .is_some_and(|d| Dispatch::bounded(&d.provider, &d.model, d.input_includes_cache).is_none())
            || record
                .reported_model
                .as_ref()
                .is_some_and(|name| name.len() > 256 || name.chars().any(char::is_control))
        {
            return Err(CoreError::Other("unsupported saved model attempt identity".into()));
        }
        if record.cost.is_some() {
            crate::model_route::Receipt {
                selected: None,
                phase: "ordinary".into(),
                dispatch: record.dispatch.clone(),
                reported_model: record.reported_model.clone(),
                usage: record
                    .usage
                    .clone()
                    .ok_or_else(|| CoreError::Other("priced model attempt has no usage".into()))?,
                complete: record.completion_confirmed,
                usage_reported: record.usage_reported,
                elapsed_ms: record.elapsed_ms,
                cost: record.cost.clone(),
            }
            .validate()?;
            if matches!(record.state, State::Started) {
                return Err(CoreError::Other("model admission cannot contain a cost estimate".into()));
            }
        }
        Ok(record)
    }
}

pub(crate) fn observer(
    rook: &Rook,
    session: u128,
    vault: Arc<Vault>,
    purpose: Purpose,
) -> Arc<dyn rook_llm::AttemptObserver> {
    observer_with_prices(
        rook,
        session,
        vault,
        purpose,
        Arc::new(crate::model_route::Prices::new(&rook.config)),
    )
}

pub(crate) fn observer_with_prices(
    rook: &Rook,
    session: u128,
    vault: Arc<Vault>,
    purpose: Purpose,
    prices: Arc<crate::model_route::Prices>,
) -> Arc<dyn rook_llm::AttemptObserver> {
    observer_with_capture(rook, session, vault, purpose, prices, None, None)
}

pub(crate) fn observer_with_capture(
    rook: &Rook,
    session: u128,
    vault: Arc<Vault>,
    purpose: Purpose,
    prices: Arc<crate::model_route::Prices>,
    budget: Option<Arc<crate::model_calls::Budget>>,
    enabled: Option<bool>,
) -> Arc<Observer> {
    let settings = rook.config.telemetry.model_calls;
    Arc::new(Observer {
        store: rook.store.clone(),
        session,
        vault,
        purpose,
        prices,
        propagate_trace: rook.config.telemetry.propagate_trace,
        completed_output_limit: Arc::default(),
        capture: if enabled.unwrap_or(settings.enabled) {
            Some(budget.unwrap_or_else(|| crate::model_calls::Budget::new(settings)))
        } else {
            None
        },
    })
}

pub(crate) struct Observer {
    store: Arc<Store>,
    session: u128,
    vault: Arc<Vault>,
    purpose: Purpose,
    prices: Arc<crate::model_route::Prices>,
    propagate_trace: bool,
    capture: Option<Arc<crate::model_calls::Budget>>,
    completed_output_limit: Arc<AtomicU32>,
}

impl Observer {
    pub(crate) fn completed_output_limit(&self) -> Option<u32> {
        std::num::NonZeroU32::new(self.completed_output_limit.load(Ordering::Relaxed))
            .map(std::num::NonZeroU32::get)
    }
}

impl rook_llm::AttemptObserver for Observer {
    fn start(&self, dispatch: Option<&Dispatch>) -> rook_llm::Result<Box<dyn rook_llm::Attempt>> {
        self.start_generation(dispatch, 0, 0)
    }
    fn start_generation(
        &self,
        dispatch: Option<&Dispatch>,
        window: usize,
        output: u32,
    ) -> rook_llm::Result<Box<dyn rook_llm::Attempt>> {
        let dispatch = dispatch.and_then(|d| {
            crate::model_route::identity(&d.provider, &self.vault)?;
            crate::model_route::identity(&d.model, &self.vault)?;
            Dispatch::bounded(&d.provider, &d.model, d.input_includes_cache)
        });
        crate::remote_agents::worker::authorize(dispatch.as_ref())?;
        let ticket = crate::team_budget::current()
            .map(|b| b.reserve(&self.prices, dispatch.as_ref(), window, output))
            .transpose()?;
        let id = rook_store::format_session_id(rook_store::new_session_id());
        let trace = crate::correlation::operation(&self.store, self.session, &id);
        let record = Record {
            id,
            purpose: self.purpose,
            state: State::Started,
            dispatch,
            usage: None,
            usage_reported: false,
            completion_confirmed: false,
            reported_model: None,
            elapsed_ms: 0,
            cost: None,
            trace,
            provider_request_ids: Default::default(),
            request_shape: None,
            wire_request: None,
            observed_usage: None,
        };
        // A failed admission prevents the leaf from opening its HTTP request.
        record.save(&self.store, self.session)?;
        Ok(Box::new(Active {
            ticket,
            store: self.store.clone(),
            session: self.session,
            vault: self.vault.clone(),
            record,
            started: Instant::now(),
            prices: self.prices.clone(),
            propagate_trace: self.propagate_trace,
            capture: self.capture.as_ref().map(crate::model_calls::Capture::new),
            completed_output_limit: self.completed_output_limit.clone(),
        }))
    }
}

struct Active {
    ticket: Option<crate::team_budget::Ticket>,
    store: Arc<Store>,
    session: u128,
    vault: Arc<Vault>,
    record: Record,
    started: Instant,
    prices: Arc<crate::model_route::Prices>,
    propagate_trace: bool,
    capture: Option<crate::model_calls::Capture>,
    completed_output_limit: Arc<AtomicU32>,
}

impl rook_llm::Attempt for Active {
    fn capture_request(&mut self, request: &rook_llm::Request) -> rook_llm::Result<()> {
        if let Some(capture) = &mut self.capture {
            capture
                .request(
                    &self.store,
                    self.session,
                    &self.record.id,
                    self.record.purpose,
                    request,
                    &self.vault,
                )
                .map_err(|_| rook_llm::LlmError::Other("cannot save admitted model-call snapshot".into()))?;
        }
        Ok(())
    }
    fn capture_delta(&mut self, delta: &rook_llm::Delta) {
        if let Some(capture) = &mut self.capture {
            capture.delta(delta, &self.vault);
        }
    }
    fn capture_response(&mut self, response: &rook_llm::Response) {
        if let Some(capture) = &mut self.capture {
            capture.response(response, &self.vault);
        }
    }
    fn trace_context(&self) -> Option<(rook_llm::TraceContext, bool)> {
        self.record.trace.clone().map(|trace| (trace, self.propagate_trace))
    }
    fn finish(&mut self, status: AttemptStatus, facts: &AttemptFacts) -> rook_llm::Result<()> {
        if let Some(mut capture) = self.capture.take() {
            capture
                .finish(&self.store, self.session, &self.record.id, &self.vault)
                .map_err(|_| rook_llm::LlmError::Other("cannot save model-call outcome snapshot".into()))?;
        }
        self.record.state = match status {
            AttemptStatus::Completed => State::Completed,
            AttemptStatus::Failed => State::Failed,
            AttemptStatus::Incomplete => State::Incomplete,
            AttemptStatus::Interrupted => State::Interrupted,
        };
        self.record.usage = facts.usage.clone();
        self.record.usage_reported = facts.usage_reported;
        self.record.completion_confirmed = facts.completion_confirmed;
        self.record.reported_model =
            facts.reported_model.as_deref().and_then(|name| crate::model_route::identity(name, &self.vault));
        self.record.elapsed_ms = self.started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
        self.record.provider_request_ids = facts
            .provider_request_ids
            .iter()
            .take(4)
            .filter(|(_, value)| self.vault.redact(value) == **value && rook_llm::valid_request_id(value))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        self.record.cost = self.prices.estimate(self.record.dispatch.as_ref(), facts);
        if let Some(mut ticket) = self.ticket.take() {
            ticket.finish(self.record.cost.as_ref());
        }
        self.record.request_shape = facts.request_shape;
        self.record.wire_request = facts.wire_request;
        self.record.observed_usage = facts.observed_usage;
        self.record.save(&self.store, self.session)?;
        if status == AttemptStatus::Completed {
            let limit = facts
                .wire_request
                .and_then(|wire| wire.shape?.max_output_tokens)
                .or_else(|| facts.request_shape.and_then(|shape| shape.max_output_tokens));
            self.completed_output_limit.store(limit.unwrap_or(0), Ordering::Relaxed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rook_llm::AttemptObserver;

    fn engine(path: &std::path::Path) -> Rook {
        Rook::from_parts(
            Store::open(path.join("store")).unwrap(),
            crate::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            path.to_path_buf(),
        )
    }

    #[test]
    fn priced_attempts_survive_without_a_response_receipt_and_cannot_be_repriced_or_forged() {
        let home = tempfile::tempdir().unwrap();
        let mut rook = engine(home.path());
        rook.config.models.insert(
            "physical".into(),
            crate::ModelSource {
                model: "model".into(),
                input_usd_per_million: Some(2.0),
                output_usd_per_million: Some(6.0),
                ..Default::default()
            },
        );
        let session = rook.start_session("priced interruption").unwrap();
        let observed = observer(&rook, session, Arc::new(Vault::empty()), Purpose::Main);
        let mut active = observed.start(Dispatch::bounded("physical", "model", true).as_ref()).unwrap();
        rook.config.models.get_mut("physical").unwrap().input_usd_per_million = Some(99.0);
        active
            .finish(
                AttemptStatus::Interrupted,
                &AttemptFacts {
                    usage: Some(rook_llm::Usage { input_tokens: 10, output_tokens: 3, ..Default::default() }),
                    usage_reported: true,
                    completion_confirmed: true,
                    reported_model: Some("server".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        let end = rook.store.get_session(session).unwrap().unwrap().next_seq;
        let fork = rook.fork_session(session, end).unwrap().id;
        let event = rook.store.events(session, 0, 8).unwrap().pop().unwrap();
        let bytes = rook.store.get(&event.record.body).unwrap();
        let mut record = Record::read(&bytes).unwrap();
        assert_eq!(record.cost.as_ref().unwrap().input_usd_per_million, 2.0);
        record.cost.as_mut().unwrap().estimated_usd += 1.0;
        assert!(Record::read(&serde_json::to_vec(&record).unwrap()).is_err());
        let mut old: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        old.as_object_mut().unwrap().remove("cost");
        assert!(Record::read(&serde_json::to_vec(&old).unwrap()).unwrap().cost.is_none());
        drop(active);
        drop(observed);
        drop(rook);
        let rook = engine(home.path());
        for id in [session, fork] {
            let context = rook.context_usage(id, Some(65536)).unwrap();
            assert!(context.last_response.is_none());
            let coverage = context.cost_coverage.unwrap();
            assert_eq!(coverage.priced_attempts, 1);
            assert_eq!(coverage.unpriced_attempts, 0);
            assert!(coverage.known_subtotal_usd.is_none(), "no response receipt was saved");
            assert!((coverage.attempt_known_subtotal_usd.unwrap() - 0.000038).abs() < 1e-15);
            assert!(!coverage.complete_accounting);
            let meta = rook.store.get_session(id).unwrap().unwrap();
            assert_eq!(
                (meta.tokens_in, meta.tokens_out),
                (0, 0),
                "physical receipts add no second token charge"
            );
        }
    }

    #[test]
    fn admissions_reopen_and_fork_as_pending_until_their_saved_boundary_contains_an_ending() {
        let home = tempfile::tempdir().unwrap();
        let rook = engine(home.path());
        let session = rook.start_session("attempt history").unwrap();
        let vault = Arc::new(Vault::empty());
        let observer = Observer {
            capture: None,
            propagate_trace: false,
            completed_output_limit: Arc::default(),
            store: rook.store.clone(),
            session,
            vault: vault.clone(),
            purpose: Purpose::Main,
            prices: Arc::new(crate::model_route::Prices::new(&rook.config)),
        };
        let dispatch = Dispatch::bounded("physical", "model", true).unwrap();
        let mut first = observer.start(Some(&dispatch)).unwrap();
        let boundary = rook.store.get_session(session).unwrap().unwrap().next_seq;
        let mut second = observer.start(Some(&dispatch)).unwrap();
        let facts = AttemptFacts {
            usage: Some(rook_llm::Usage { input_tokens: 10, output_tokens: 3, ..Default::default() }),
            usage_reported: true,
            completion_confirmed: false,
            reported_model: Some("echo".into()),
            ..Default::default()
        };
        second.finish(AttemptStatus::Failed, &facts).unwrap();
        let coverage = rook.context_usage(session, Some(65536)).unwrap().cost_coverage.unwrap();
        assert_eq!(
            (coverage.attempts_started, coverage.attempts_failed, coverage.attempts_pending),
            (2, 1, 1)
        );
        assert!(coverage.known_subtotal_usd.is_none() && !coverage.complete_accounting);
        let before = rook.fork_session(session, boundary).unwrap().id;
        first.finish(AttemptStatus::Interrupted, &AttemptFacts::default()).unwrap();
        let end = rook.store.get_session(session).unwrap().unwrap().next_seq;
        let after = rook.fork_session(session, end).unwrap().id;
        let meta = rook.store.get_session(session).unwrap().unwrap();
        assert_eq!((meta.tokens_in, meta.tokens_out), (0, 0), "attempt evidence never charges usage twice");
        assert!(crate::agent::history::replay(&rook, session).unwrap().is_empty());
        drop(first);
        drop(second);
        drop(observer);
        drop(rook);
        let rook = engine(home.path());
        let historical = rook.context_usage(before, Some(65536)).unwrap().cost_coverage.unwrap();
        assert_eq!((historical.attempts_started, historical.attempts_pending), (1, 1));
        assert_eq!(historical.attempts_interrupted, 0, "a later ending cannot cross the fork boundary");
        for id in [session, after] {
            let coverage = rook.context_usage(id, Some(65536)).unwrap().cost_coverage.unwrap();
            assert_eq!(
                (
                    coverage.attempts_started,
                    coverage.attempts_failed,
                    coverage.attempts_interrupted,
                    coverage.attempts_pending
                ),
                (2, 1, 1, 0)
            );
        }
    }

    #[test]
    fn attempt_identity_and_copy_limits_hold_without_reading_oversized_bookkeeping_into_history() {
        let home = tempfile::tempdir().unwrap();
        let rook = engine(home.path());
        let session = rook.start_session("attempt bounds").unwrap();
        let vault = Arc::new(Vault::empty());
        vault.also_hide("private-token");
        let recorder = Observer {
            capture: None,
            propagate_trace: false,
            completed_output_limit: Arc::default(),
            store: rook.store.clone(),
            session,
            vault,
            purpose: Purpose::Aside,
            prices: Arc::new(crate::model_route::Prices::new(&rook.config)),
        };
        let secret = Dispatch::bounded("physical", "private-token", true).unwrap();
        let mut active = recorder.start(Some(&secret)).unwrap();
        active
            .finish(
                AttemptStatus::Failed,
                &AttemptFacts {
                    reported_model: Some("private-token".into()),
                    provider_request_ids: std::collections::BTreeMap::from([(
                        "x-request-id".into(),
                        "private-token".into(),
                    )]),
                    ..Default::default()
                },
            )
            .unwrap();
        let events = rook.store.events(session, 0, 8).unwrap();
        for event in &events {
            let body = rook.store.get(&event.record.body).unwrap();
            assert!(!String::from_utf8_lossy(&body).contains("private-token"));
            let record = Record::read(&body).unwrap();
            assert!(record.dispatch.is_none() && record.reported_model.is_none());
            assert!(record.provider_request_ids.is_empty());
        }
        let mut bytes = rook.store.get(&events[0].record.body).unwrap();
        bytes.resize(MAX_BYTES + 1, b' ');
        assert!(bytes.len() > MAX_BYTES && serde_json::from_slice::<Record>(&bytes).is_ok());
        rook.log(session, EventKind::Note, LABEL, std::str::from_utf8(&bytes).unwrap()).unwrap();
        assert!(crate::agent::history::replay(&rook, session).unwrap().is_empty());
        assert!(
            rook.context_usage(session, Some(65536)).unwrap_err().to_string().contains("exceeds 4096 bytes")
        );
    }
}
