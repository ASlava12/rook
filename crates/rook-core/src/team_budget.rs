//! One ledger per named team prompt, shared by every native child and retry.
//! Charge in integer nano-USD, rounding ceilings down and estimates up.
use crate::model_route::{Cost, Prices};
use rook_llm::{Dispatch, LlmError, Result};
use std::sync::{Arc, Mutex};

const SCALE: f64 = 1_000_000_000.0;
tokio::task_local! { static CURRENT: Arc<Ledger>; }

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct State {
    committed: u64,
    #[serde(default)]
    allocated: u64,
    outstanding: u64,
    uncertain: u64,
    admitted: u64,
    refused: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct Report {
    limit_nano_usd: u64,
    usage: State,
}

pub(crate) struct Ledger {
    limit: u64,
    state: Mutex<State>,
    remote: Option<Checkpoint>,
    grants: Mutex<std::collections::BTreeMap<(u128, String, String), (u64, rook_store::ObjectId)>>,
}

pub(crate) const MAX_NANO: u64 = 1_000_000_000_000_000;
const LIMIT_BYTES: usize = 2048;

struct Checkpoint {
    store: Arc<rook_store::Store>,
    key: String,
    previous: Mutex<Option<Vec<u8>>>,
}

fn key(receipt: &str) -> String {
    format!("work/peer-spend/v1/{receipt}")
}

pub(crate) fn worker_report(store: &rook_store::Store, receipt: &str, limit: u64) -> crate::Result<Report> {
    let raw = store.kv_get_limited(&key(receipt), LIMIT_BYTES)?;
    decode(raw.as_deref(), limit)
}

fn decode(raw: Option<&[u8]>, limit: u64) -> crate::Result<Report> {
    let report: Report = match raw {
        Some(bytes) => serde_json::from_slice(bytes)?,
        None => Report { limit_nano_usd: limit, usage: State::default() },
    };
    if report.limit_nano_usd != limit || limit > MAX_NANO {
        return Err(crate::CoreError::Other("remote budget changed".into()));
    }
    Ok(report)
}

pub(crate) fn current() -> Option<Arc<Ledger>> {
    CURRENT.try_with(Arc::clone).ok()
}

fn error(reason: &str) -> LlmError {
    LlmError::Other(format!("team budget: {reason}"))
}

impl Ledger {
    pub(crate) fn new(usd: f64) -> crate::Result<Arc<Self>> {
        if !(0.0..=1_000_000.0).contains(&usd) {
            return Err(crate::CoreError::Other(
                "agent.team_budget_usd must be finite and between 0 and 1000000".into(),
            ));
        }
        Ok(Arc::new(Self {
            limit: (usd * SCALE).floor() as u64,
            state: Mutex::default(),
            remote: None,
            grants: Mutex::default(),
        }))
    }

    /// One managed step owns the receipt. Interrupted calls may have been billed.
    pub(crate) fn reopen(
        store: Arc<rook_store::Store>,
        receipt: &str,
        limit: u64,
    ) -> crate::Result<Arc<Self>> {
        let key = key(receipt);
        let raw = store.kv_get_limited(&key, LIMIT_BYTES)?;
        let mut state = decode(raw.as_deref(), limit)?.usage;
        state.committed = state.committed.saturating_add(state.outstanding);
        state.uncertain = state.uncertain.saturating_add(state.outstanding);
        state.outstanding = 0;
        Ok(Arc::new(Self {
            limit,
            state: Mutex::new(state),
            remote: Some(Checkpoint { store, key, previous: Mutex::new(raw) }),
            grants: Mutex::default(),
        }))
    }

    fn checkpoint(&self, state: &State) -> Result<()> {
        let Some(remote) = &self.remote else { return Ok(()) };
        let next = serde_json::to_vec(&Report { limit_nano_usd: self.limit, usage: state.clone() })
            .map_err(|_| error("cannot encode worker spending"))?;
        let mut previous = remote.previous.lock().unwrap_or_else(|e| e.into_inner());
        if !remote
            .store
            .kv_update_checked(&remote.key, previous.as_deref(), &[(&remote.key, &next)], None)
            .map_err(|_| error("cannot persist worker spending"))?
        {
            return Err(error("worker spending changed concurrently"));
        }
        *previous = Some(next);
        Ok(())
    }

    /// Assign a non-refundable slice before delivery, including an uncertain ACK.
    pub(crate) fn allocate(
        &self,
        session: u128,
        peer: &str,
        request: &str,
        amount: u64,
        text: &str,
    ) -> crate::Result<()> {
        if self.remote.is_some() {
            return Err(crate::CoreError::Other("a funded worker cannot forward a task".into()));
        }
        let mut grants = self.grants.lock().unwrap_or_else(|e| e.into_inner());
        let key = (session, peer.to_owned(), request.to_owned());
        let value = (amount, rook_store::ObjectId::of(text.as_bytes()));
        if let Some(old) = grants.get(&key) {
            return if *old == value {
                Ok(())
            } else {
                Err(crate::CoreError::Other("retry must keep the original allocation and task".into()))
            };
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let used = state.committed.saturating_add(state.outstanding);
        if used > self.limit || amount > self.limit - used {
            state.refused += 1;
            return Err(crate::CoreError::Other(
                "team budget: remote allocation exceeds remaining funds; request not sent".into(),
            ));
        }
        state.committed += amount;
        state.allocated += amount;
        grants.insert(key, value);
        Ok(())
    }

    pub(crate) async fn scope<F: std::future::Future>(self: &Arc<Self>, future: F) -> F::Output {
        CURRENT.scope(self.clone(), future).await
    }

    pub(crate) fn report(&self) -> Report {
        let usage = self.state.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Report { limit_nano_usd: self.limit, usage }
    }

    pub(crate) fn reserve(
        self: &Arc<Self>,
        prices: &Prices,
        dispatch: Option<&Dispatch>,
        window: usize,
        output: u32,
    ) -> Result<Ticket> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(rates) = dispatch.and_then(|d| prices.rates_for(d)) else {
            state.refused += 1;
            self.checkpoint(&state)?;
            return Err(error("unknown model or missing input/output price; request not sent"));
        };
        let (Some(read), Some(write)) = (rates.cache_read_usd_per_million, rates.cache_write_usd_per_million)
        else {
            state.refused += 1;
            self.checkpoint(&state)?;
            return Err(error("set cache read and cache write prices explicitly; request not sent"));
        };
        if window == 0 || window > u32::MAX as usize {
            state.refused += 1;
            self.checkpoint(&state)?;
            return Err(error("missing bounded context window"));
        }
        // Some providers have separate input and output limits. Do not rely on
        // a tokenizer estimate or on the two sharing a combined window.
        let input_rate = rates.input_usd_per_million.max(read).max(write);
        let output = if output == 0 { window as u32 } else { output };
        let amount = ((window as f64 * input_rate + f64::from(output) * rates.output_usd_per_million)
            * 1000.0)
            .ceil() as u64;
        let used = state.committed.saturating_add(state.outstanding);
        if used > self.limit || amount > self.limit - used {
            state.refused += 1;
            self.checkpoint(&state)?;
            return Err(error(&format!(
                "need {amount} nano-USD, remaining {}; request not sent",
                self.limit.saturating_sub(used)
            )));
        }
        state.outstanding += amount;
        state.admitted += 1;
        if let Err(why) = self.checkpoint(&state) {
            state.admitted -= 1;
            state.outstanding -= amount;
            state.refused += 1;
            return Err(why);
        }
        Ok(Ticket { ledger: self.clone(), amount, settled: false })
    }
}

pub(crate) struct Ticket {
    ledger: Arc<Ledger>,
    amount: u64,
    settled: bool,
}
impl Ticket {
    pub(crate) fn finish(&mut self, cost: Option<&Cost>) {
        if self.settled {
            return;
        }
        let mut state = self.ledger.state.lock().unwrap_or_else(|e| e.into_inner());
        state.outstanding -= self.amount;
        let charge = match cost {
            Some(cost) => (cost.estimated_usd * SCALE).ceil() as u64,
            None => {
                state.uncertain = state.uncertain.saturating_add(self.amount);
                self.amount
            }
        };
        state.committed = state.committed.saturating_add(charge);
        self.settled = true;
        // The pre-call reservation remains durable if this write fails.
        if let Err(why) = self.ledger.checkpoint(&state) {
            tracing::warn!("could not settle worker budget: {why}");
        }
    }
}
impl Drop for Ticket {
    fn drop(&mut self) {
        self.finish(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    fn fixture() -> (Prices, Dispatch) {
        let mut cfg = crate::Config::default();
        cfg.models.insert(
            "local".into(),
            crate::ModelSource {
                model: "one".into(),
                input_usd_per_million: Some(1.0),
                output_usd_per_million: Some(2.0),
                cache_read_usd_per_million: Some(0.5),
                cache_write_usd_per_million: Some(4.0),
                ..Default::default()
            },
        );
        (Prices::new(&cfg), Dispatch::bounded("local", "one", true).unwrap())
    }
    #[test]
    fn allocation_competes_with_local_calls_and_retries_only_the_same_payload() {
        let ledger = Ledger::new(0.01).unwrap();
        let (prices, dispatch) = fixture();
        let _hold = ledger.reserve(&prices, Some(&dispatch), 1000, 100).unwrap();
        assert!(ledger.allocate(1, "a", "job", 5_800_001, "task").is_err());
        for _ in 0..2 {
            ledger.allocate(1, "a", "job", 5_800_000, "task").unwrap();
        }
        assert!(ledger.allocate(1, "a", "job", 5_800_000, "changed").is_err());
        assert!(ledger.allocate(1, "a", "job", 1, "task").is_err());
        assert!(ledger.allocate(2, "a", "job", 1, "task").is_err());
        assert!(ledger.reserve(&prices, Some(&dispatch), 1, 1).is_err());
        assert_eq!(ledger.report().usage.allocated, 5_800_000);
    }

    #[test]
    fn worker_recovery_accounts_for_inflight_requests_and_rejects_stale_writers() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(rook_store::Store::open(dir.path().join("store")).unwrap());
        let (prices, dispatch) = fixture();
        let first = Ledger::reopen(store.clone(), "receipt", 4_200_000).unwrap();
        let stale = Ledger::reopen(store.clone(), "receipt", 4_200_000).unwrap();
        let mut ticket = first.reserve(&prices, Some(&dispatch), 1000, 100).unwrap();
        assert!(stale.reserve(&prices, Some(&dispatch), 1, 1).is_err());
        assert!(Ledger::reopen(store.clone(), "receipt", 4_200_001).is_err());
        let recovered = Ledger::reopen(store.clone(), "receipt", 4_200_000).unwrap();
        assert!(recovered.reserve(&prices, Some(&dispatch), 1, 1).is_err());
        assert!(recovered.allocate(1, "a", "b", 0, "task").is_err());
        ticket.finish(None);
        let facts = worker_report(&store, "receipt", 4_200_000).unwrap().usage;
        assert_eq!(
            (facts.committed, facts.outstanding, facts.uncertain, facts.refused),
            (4_200_000, 0, 4_200_000, 1)
        );
    }

    #[test]
    fn concurrent_admission_has_only_one_winner_and_dropped_attempt_is_not_refunded() {
        let (prices, dispatch) = fixture();
        let ledger = Ledger::new(0.0042).unwrap();
        let gate = Barrier::new(8);
        let winners = std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        gate.wait();
                        ledger.reserve(&prices, Some(&dispatch), 1000, 100).ok()
                    })
                })
                .collect();
            workers.into_iter().filter_map(|t| t.join().unwrap()).collect::<Vec<_>>()
        });
        assert_eq!(winners.len(), 1);
        assert!(ledger.reserve(&prices, Some(&dispatch), 1, 1).is_err());
        drop(winners);
        let state = ledger.state.lock().unwrap();
        assert_eq!((state.committed, state.uncertain, state.outstanding), (4_200_000, 4_200_000, 0));
        assert_eq!((state.admitted, state.refused), (1, 8));
    }
    #[test]
    fn settle_once_round_up_and_stop_after_excess_usage() {
        let (prices, dispatch) = fixture();
        let ledger = Ledger::new(0.005).unwrap();
        let mut ticket = ledger.reserve(&prices, Some(&dispatch), 1000, 100).unwrap();
        let mut cost = prices.rates_for(&dispatch).unwrap().clone();
        cost.estimated_usd = 0.0000000001;
        ticket.finish(Some(&cost));
        ticket.finish(None);
        assert_eq!(ledger.state.lock().unwrap().committed, 1);
        let mut ticket = ledger.reserve(&prices, Some(&dispatch), 1000, 100).unwrap();
        cost.estimated_usd = 0.009;
        ticket.finish(Some(&cost));
        assert!(ledger.reserve(&prices, Some(&dispatch), 1, 1).is_err());
    }
    #[tokio::test]
    async fn concurrent_prompts_do_not_share_a_ledger() {
        let one = Ledger::new(1.0).unwrap();
        let two = Ledger::new(2.0).unwrap();
        let check = |id: u64| async move {
            tokio::task::yield_now().await;
            assert_eq!(current().unwrap().limit, id);
        };
        tokio::join!(one.scope(check(1_000_000_000)), two.scope(check(2_000_000_000)));
        assert!(current().is_none());
    }
    #[test]
    fn reject_invalid_limits_and_unpriced_dispatch() {
        for n in [-1.0, f64::INFINITY, f64::NAN, 1_000_001.0] {
            assert!(Ledger::new(n).is_err());
        }
        let (prices, dispatch) = fixture();
        let ledger = Ledger::new(1.0).unwrap();
        assert!(ledger.reserve(&prices, None, 1, 1).is_err());
        assert!(ledger.reserve(&prices, Some(&dispatch), 0, 1).is_err());
        assert!(ledger.reserve(&Prices::default(), Some(&dispatch), 1, 1).is_err());
        assert_eq!(ledger.state.lock().unwrap().admitted, 0);
    }
}
