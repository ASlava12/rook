//! Constant-space accounting over a fixed saved prefix, without replaying text.
use crate::model_route::{CostCoverage, Purpose, Receipt, SavedReceipt};
use crate::{CoreError, Result};
use rook_store::{Event, EventKind, Store};

#[derive(Default)]
pub(crate) struct Fold {
    pub coverage: CostCoverage,
    pub last_response: Option<SavedReceipt>,
    usage_events: u64,
    breakdown: Option<Vec<ByPurpose>>,
    models: Option<Vec<ModelUsage>>,
}

fn accounting_event(event: &Event) -> bool {
    event.record.kind == EventKind::Note
        && matches!(
            event.record.label.as_str(),
            crate::model_route::LABEL
                | crate::model_route::AUX_LABEL
                | crate::model_attempt::LABEL
                | crate::model_delegation::LABEL
        )
}

impl Fold {
    fn response(&mut self, purpose: Purpose, receipt: &Receipt, auxiliary: bool) {
        self.coverage.include(receipt, auxiliary);
        if let Some(rows) = &mut self.models {
            ModelUsage::record(rows, receipt);
        }
        let Some(rows) = self.breakdown.as_mut() else { return };
        let row = match rows.iter_mut().find(|r| r.purpose == purpose) {
            Some(row) => row,
            None => {
                rows.push(ByPurpose {
                    purpose,
                    calls: 0,
                    reported: 0,
                    input: 0,
                    output: 0,
                    cache_read: 0,
                    cache_write: 0,
                    priced: 0,
                    known_usd: None,
                });
                rows.last_mut().expect("a new accounting row was just pushed")
            }
        };
        row.calls += 1;
        if receipt.usage_reported {
            row.reported += 1;
            let u = &receipt.usage;
            row.input = row.input.saturating_add(u.input_tokens.into());
            row.output = row.output.saturating_add(u.output_tokens.into());
            row.cache_read = row.cache_read.saturating_add(u.cache_read_tokens.into());
            row.cache_write = row.cache_write.saturating_add(u.cache_write_tokens.into());
        }
        if let Some(cost) = &receipt.cost {
            row.priced += 1;
            row.known_usd = add(row.known_usd, Some(cost.estimated_usd));
        }
    }

    pub fn include(&mut self, store: &Store, event: &Event, bytes: u64) -> Result<()> {
        let kind = event.record.kind;
        let label = event.record.label.as_str();
        if accounting_event(event) {
            if bytes > crate::model_route::MAX_BYTES as u64 {
                return Err(CoreError::Other(format!(
                    "saved model accounting record {label} exceeds 4096 bytes; preserve the store and inspect it"
                )));
            }
            let body = store.get_range(&event.record.body, 0, bytes as usize)?;
            match label {
                crate::model_route::LABEL => {
                    let receipt = crate::model_route::Receipt::read(&body)?;
                    self.response(Purpose::Main, &receipt, false);
                    self.last_response = Some(SavedReceipt { event_seq: event.seq, receipt });
                }
                crate::model_route::AUX_LABEL => {
                    let aux = crate::model_route::Auxiliary::read(&body)?;
                    self.response(aux.purpose, &aux.receipt, true)
                }
                crate::model_attempt::LABEL => {
                    let attempt = crate::model_attempt::Record::read(&body)?;
                    match attempt.state {
                        crate::model_attempt::State::Started => self.coverage.attempts_started += 1,
                        crate::model_attempt::State::Completed => self.coverage.attempts_completed += 1,
                        crate::model_attempt::State::Failed => self.coverage.attempts_failed += 1,
                        crate::model_attempt::State::Incomplete => self.coverage.attempts_incomplete += 1,
                        crate::model_attempt::State::Interrupted => self.coverage.attempts_interrupted += 1,
                    }
                    if !matches!(attempt.state, crate::model_attempt::State::Started) {
                        if let Some(cost) = attempt.cost {
                            self.coverage.priced_attempts += 1;
                            self.coverage.attempt_known_subtotal_usd =
                                add(self.coverage.attempt_known_subtotal_usd, Some(cost.estimated_usd));
                        } else {
                            self.coverage.unpriced_attempts += 1;
                        }
                    }
                }
                crate::model_delegation::LABEL => {
                    self.coverage.delegated.include(&crate::model_delegation::Record::read(&body)?)
                }
                _ => {}
            }
        }
        if kind == EventKind::AssistantMessage
            || event.record.tokens_in > 0
            || event.record.tokens_out > 0
            || (kind == EventKind::Note
                && matches!(
                    label,
                    "usage" | "completion check" | "btw" | "compaction usage" | "branch summary usage"
                ))
        {
            self.usage_events += 1;
        }
        Ok(())
    }

    pub fn finish(mut self) -> (Option<CostCoverage>, Option<SavedReceipt>) {
        self.coverage.usage_events_without_receipt =
            self.usage_events.saturating_sub(self.coverage.main_receipts + self.coverage.auxiliary_receipts);
        self.coverage.attempts_pending = self.coverage.attempts_started.saturating_sub(
            self.coverage.attempts_completed
                + self.coverage.attempts_failed
                + self.coverage.attempts_incomplete
                + self.coverage.attempts_interrupted,
        );
        let delegated = &mut self.coverage.delegated;
        delegated.pending =
            delegated.started.saturating_sub(delegated.completed + delegated.failed + delegated.interrupted);
        let present = self.usage_events > 0
            || self.coverage.main_receipts + self.coverage.auxiliary_receipts > 0
            || self.coverage.attempts_started > 0
            || delegated.started > 0;
        (present.then_some(self.coverage), self.last_response)
    }
}

pub(crate) fn add(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (None, None) => None,
        _ => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)).filter(|v| v.is_finite()),
    }
}

pub(crate) fn saved(store: &Store, session: u128, through: u64) -> Result<Option<CostCoverage>> {
    Ok(scan(store, session, through, Detail::None)?.finish().0)
}

enum Detail {
    None,
    Purpose,
    Model,
}

fn scan(store: &Store, session: u128, through: u64, detail: Detail) -> Result<Fold> {
    let mut fold = Fold {
        breakdown: matches!(detail, Detail::Purpose).then(Vec::new),
        models: matches!(detail, Detail::Model).then(Vec::new),
        ..Default::default()
    };
    let mut next = 0;
    while next < through {
        let page = store.events_range_bounded(
            session,
            next,
            through,
            256,
            if matches!(detail, Detail::None) { usize::MAX } else { 65536 },
        )?;
        let Some(last) = page.last() else { break };
        next = last.seq.saturating_add(1);
        for event in page {
            let bytes = if accounting_event(&event) {
                store.stat_object(&event.record.body)?.map(|m| m.size_raw).unwrap_or(0)
            } else {
                0
            };
            fold.include(store, &event, bytes)?;
        }
    }
    Ok(fold)
}

/// Only numeric accounting and bounded purpose enums leave the store.
#[derive(serde::Serialize)]
pub struct ByPurpose {
    pub purpose: Purpose,
    pub calls: u64,
    pub reported: u64,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub priced: u64,
    pub known_usd: Option<f64>,
}

#[derive(serde::Serialize)]
pub struct SessionCosts {
    pub before: u64,
    pub branch: bool,
    pub input: u64,
    pub output: u64,
    pub breakdown: Vec<ByPurpose>,
    pub coverage: Option<CostCoverage>,
    pub known_response_usd: Option<f64>,
}

impl crate::Rook {
    /// Snapshot one saved prefix. Delegated amounts come only from the snapshots
    /// frozen at return. Physical attempts overlap response costs.
    pub fn session_costs(&self, session: u128) -> Result<SessionCosts> {
        let meta = self
            .store
            .get_session_limited(session, 65536)?
            .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(session)))?;
        let mut fold = scan(&self.store, session, meta.next_seq, Detail::Purpose)?;
        let breakdown = fold.breakdown.take().unwrap_or_default();
        let coverage = fold.finish().0;
        let known_response_usd =
            coverage.as_ref().and_then(|c| add(c.known_subtotal_usd, c.delegated.known_receipt_subtotal_usd));
        Ok(SessionCosts {
            before: meta.next_seq,
            branch: meta.parent.is_some(),
            input: meta.tokens_in,
            output: meta.tokens_out,
            breakdown,
            coverage,
            known_response_usd,
        })
    }
}

/// Direct responses only. Never assign old, unrouted responses to today's model.
/// Keep memory and wire size bounded even when every dispatch has a different name.
#[derive(Default, serde::Serialize)]
pub struct ModelUsage {
    pub model: Option<String>,
    pub other: bool,
    pub calls: u64,
    pub reported: u64,
    pub input: u64,
    pub output: u64,
    pub priced: u64,
    pub known_usd: Option<f64>,
}

impl ModelUsage {
    fn record(rows: &mut Vec<Self>, receipt: &Receipt) {
        let model = receipt
            .dispatch
            .as_ref()
            .map(|d| d.model.as_str())
            .filter(|m| !m.is_empty() && m.len() <= 256 && !m.chars().any(char::is_control));
        let index = rows.iter().position(|r| !r.other && r.model.as_deref() == model).unwrap_or_else(|| {
            let other = model.is_some() && rows.iter().filter(|r| r.model.is_some()).count() >= 24;
            if other && let Some(i) = rows.iter().position(|r| r.other) {
                return i;
            }
            rows.push(Self {
                model: model.filter(|_| !other).map(str::to_owned),
                other,
                ..Default::default()
            });
            rows.len() - 1
        });
        let row = &mut rows[index];
        row.calls += 1;
        if receipt.usage_reported {
            row.reported += 1;
            row.input = row.input.saturating_add(receipt.usage.input_tokens.into());
            row.output = row.output.saturating_add(receipt.usage.output_tokens.into());
        }
        if let Some(cost) = &receipt.cost {
            row.priced += 1;
            row.known_usd = add(row.known_usd, Some(cost.estimated_usd));
        }
    }
}

pub struct ModelReport {
    pub models: Vec<ModelUsage>,
    pub coverage: CostCoverage,
    pub branch: bool,
}

/// Fold one fixed branch prefix. Never open descendant sessions or apply current prices.
pub fn session_model_usage(store: &Store, session: u128) -> Result<ModelReport> {
    let meta = store
        .get_session_limited(session, 65536)?
        .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(session)))?;
    let mut fold = scan(store, session, meta.next_seq, Detail::Model)?;
    let models = fold.models.take().unwrap_or_default();
    Ok(ModelReport { models, coverage: fold.finish().0.unwrap_or_default(), branch: meta.parent.is_some() })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_limit_preserves_all_counts_separately_from_unknown_and_unreported_usage() {
        let mut rows = vec![];
        let mut receipt = Receipt {
            selected: Some("alias".into()),
            phase: "main".into(),
            dispatch: None,
            reported_model: Some("untrusted-echo".into()),
            usage: rook_llm::Usage { input_tokens: 10, output_tokens: 5, ..Default::default() },
            complete: true,
            usage_reported: true,
            elapsed_ms: 0,
            cost: None,
        };
        for i in 0..30 {
            receipt.dispatch = rook_llm::Dispatch::bounded("provider", &format!("m{i}"), true);
            ModelUsage::record(&mut rows, &receipt);
        }
        receipt.dispatch = rook_llm::Dispatch::bounded("provider", "m0", true);
        receipt.usage_reported = false;
        ModelUsage::record(&mut rows, &receipt);
        receipt.dispatch = None;
        ModelUsage::record(&mut rows, &receipt);
        assert_eq!(rows.len(), 26);
        assert_eq!((rows[0].calls, rows[0].reported, rows[0].input), (2, 1, 10));
        assert!(rows[24].other && rows[24].model.is_none());
        assert_eq!((rows[24].calls, rows[24].input, rows[24].output), (6, 60, 30));
        assert!(rows[25].model.is_none() && !rows[25].other && rows[25].known_usd.is_none());
        assert_eq!(rows.iter().map(|r| r.calls).sum::<u64>(), 32);
        assert_eq!(rows.iter().map(|r| r.output).sum::<u64>(), 150);
    }
}
