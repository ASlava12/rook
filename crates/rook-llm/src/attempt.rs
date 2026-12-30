//! Physical generation evidence, with optional borrowed content observation.
//! Ordinary observers retain constant-space facts without copying content.
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use futures_util::Stream;

use crate::{Completion, Delta, Dispatch, Provider, Request, ResponseStream, Result, Usage};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttemptStatus {
    Completed,
    Failed,
    Incomplete,
    Interrupted,
}

/// Constant-space wire facts. An omitted counter never becomes a reported zero.
#[derive(Clone, Debug, Default)]
pub struct AttemptFacts {
    pub usage: Option<Usage>,
    pub usage_reported: bool,
    pub completion_confirmed: bool,
    pub reported_model: Option<String>,
    pub provider_request_ids: std::collections::BTreeMap<String, String>,
    pub request_shape: Option<crate::RequestShape>,
    pub wire_request: Option<crate::WireRequestFacts>,
    pub observed_usage: Option<crate::ObservedUsage>,
}

/// Advisory status between physical attempts; contains no provider body or prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetryWait {
    pub delay: std::time::Duration,
    pub next_attempt: u32,
    pub status: Option<u16>,
}

/// The host persists admission before any generation request is sent.
pub trait AttemptObserver: Send + Sync {
    /// Capacity waiting is not a physical generation and must not be billed
    /// or admitted as one. Observers may report it independently.
    fn waiting_for_capacity(&self) {}
    /// The sampled delay is already fixed. This does not admit or bill a request.
    fn waiting_to_retry(&self, _wait: RetryWait) {}
    fn start(&self, dispatch: Option<&Dispatch>) -> Result<Box<dyn Attempt>>;
    /// Called once per physical attempt, after routing and before entering the leaf.
    fn start_generation(
        &self,
        dispatch: Option<&Dispatch>,
        _window: usize,
        _output: u32,
    ) -> Result<Box<dyn Attempt>> {
        self.start(dispatch)
    }
}

pub trait Attempt: Send {
    fn trace_context(&self) -> Option<(crate::TraceContext, bool)> {
        None
    }
    /// Optional canonical request observation after admission and before the
    /// physical provider is entered. The default does not clone or serialize.
    /// A refusal prevents generation; the admitted attempt is interrupted.
    /// This is a Rook request, not a claim about encoded HTTP bytes.
    fn capture_request(&mut self, _request: &Request) -> Result<()> {
        Ok(())
    }
    /// Borrow an unchanged streaming delta. Opt-in consumers must bound their
    /// own copying and keep content omissions distinct from attempt outcomes.
    fn capture_delta(&mut self, _delta: &Delta) {}
    /// The non-streaming counterpart. Terminal status and actual completion
    /// evidence arrive separately through `finish`, never inferred from text.
    fn capture_response(&mut self, _response: &crate::Response) {}
    fn finish(&mut self, status: AttemptStatus, facts: &AttemptFacts) -> Result<()>;
}

struct Guard {
    sink: Option<Box<dyn Attempt>>,
    facts: AttemptFacts,
    metadata_seen: bool,
    trace: crate::RequestTrace,
}

impl Guard {
    fn new(
        observer: &dyn AttemptObserver,
        dispatch: Option<&Dispatch>,
        request: &Request,
        window: usize,
    ) -> Result<Self> {
        let sink = observer.start_generation(dispatch, window, request.max_output_tokens)?;
        let trace = crate::RequestTrace::new(sink.trace_context());
        // Construct the drop guard first: a content admission error must not
        // leave a silently open physical-attempt record or enter the provider.
        let facts = AttemptFacts {
            request_shape: Some(crate::RequestShape::canonical(request)),
            ..Default::default()
        };
        let mut guard = Self { sink: Some(sink), facts, metadata_seen: false, trace };
        guard.sink.as_mut().expect("new attempt sink").capture_request(request)?;
        Ok(guard)
    }

    fn finish(&mut self, status: AttemptStatus) -> Result<()> {
        let Some(mut sink) = self.sink.take() else { return Ok(()) };
        let evidence = self.trace.evidence();
        self.facts.provider_request_ids = evidence.ids;
        self.facts.wire_request = evidence.wire_request;
        if status != AttemptStatus::Completed {
            self.facts.observed_usage = evidence.observed_usage;
        }
        sink.finish(status, &self.facts)
    }

    fn delta(&mut self, delta: &Delta) {
        if let Some(sink) = self.sink.as_mut() {
            sink.capture_delta(delta);
        }
        match delta {
            Delta::ResponseMetadata { usage_reported, completion_confirmed } => {
                self.metadata_seen = true;
                self.facts.usage_reported = *usage_reported;
                self.facts.completion_confirmed = *completion_confirmed;
            }
            Delta::Done { usage, model, .. } => {
                self.facts.usage = Some(usage.clone());
                self.facts.reported_model = name(model);
                // Preserve the legacy Done contract without asserting native
                // counter presence. Native metadata remains authoritative.
                if !self.metadata_seen {
                    self.facts.completion_confirmed = true;
                }
            }
            _ => {}
        }
    }

    fn error(&mut self, error: &crate::LlmError) {
        if let crate::LlmError::IncompleteResponse { usage: Some(usage), .. }
        | crate::LlmError::PromptBlocked { usage: Some(usage), .. } = error
        {
            self.facts.usage = Some(usage.clone());
            self.facts.usage_reported = true;
            self.facts.completion_confirmed = false;
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // A failed write leaves the admitted attempt open in durable history.
        // Drop cannot return an error; it must never turn this into a success.
        let _ = self.finish(AttemptStatus::Interrupted);
    }
}

fn name(value: &str) -> Option<String> {
    (value.len() <= 256 && !value.chars().any(char::is_control)).then(|| value.to_owned())
}

pub(crate) async fn complete<P: Provider + ?Sized>(
    provider: &P,
    mut request: Request,
    observer: Arc<dyn AttemptObserver>,
) -> Result<Completion> {
    let dispatch = provider.dispatch_identity();
    let mut guard = Guard::new(observer.as_ref(), dispatch.as_ref(), &request, provider.context_window())?;
    request.trace = guard.trace.clone();
    match provider.complete_with_metadata(request).await {
        Ok(completed) => {
            if let Some(sink) = guard.sink.as_mut() {
                sink.capture_response(&completed.response);
            }
            guard.facts.usage = Some(completed.response.usage.clone());
            guard.facts.usage_reported = completed.usage_reported;
            guard.facts.completion_confirmed = completed.completion_confirmed;
            guard.facts.reported_model = name(&completed.response.model);
            guard.finish(if completed.completion_confirmed {
                AttemptStatus::Completed
            } else {
                AttemptStatus::Incomplete
            })?;
            Ok(completed)
        }
        Err(error) => {
            guard.error(&error);
            guard.finish(AttemptStatus::Failed)?;
            Err(error)
        }
    }
}

pub(crate) async fn stream<P: Provider + ?Sized>(
    provider: &P,
    mut request: Request,
    observer: Arc<dyn AttemptObserver>,
) -> Result<ResponseStream> {
    let dispatch = provider.dispatch_identity();
    let mut guard = Guard::new(observer.as_ref(), dispatch.as_ref(), &request, provider.context_window())?;
    request.trace = guard.trace.clone();
    match provider.stream(request).await {
        Ok(stream) => Ok(Box::pin(Observed { stream, guard, ended: false })),
        Err(error) => {
            guard.error(&error);
            guard.finish(AttemptStatus::Failed)?;
            Err(error)
        }
    }
}

struct Observed {
    stream: ResponseStream,
    guard: Guard,
    ended: bool,
}

impl Stream for Observed {
    type Item = Result<Delta>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.ended {
            return Poll::Ready(None);
        }
        match self.stream.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(delta))) => {
                self.guard.delta(&delta);
                Poll::Ready(Some(Ok(delta)))
            }
            Poll::Ready(Some(Err(error))) => {
                self.ended = true;
                self.guard.error(&error);
                let recorded = self.guard.finish(AttemptStatus::Failed);
                Poll::Ready(Some(Err(recorded.err().unwrap_or(error))))
            }
            Poll::Ready(None) => {
                self.ended = true;
                let status = if self.guard.facts.usage.is_some() && self.guard.facts.completion_confirmed {
                    AttemptStatus::Completed
                } else {
                    AttemptStatus::Incomplete
                };
                match self.guard.finish(status) {
                    Ok(()) => Poll::Ready(None),
                    Err(error) => Poll::Ready(Some(Err(error))),
                }
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LlmError, Message, Response, StopReason};
    use async_trait::async_trait;
    use futures_util::StreamExt;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Log {
        starts: AtomicUsize,
        ends: Mutex<Vec<(AttemptStatus, AttemptFacts)>>,
        reject: bool,
        reject_end: bool,
    }
    struct Sink(Arc<Log>);
    struct Recorder(Arc<Log>);
    impl AttemptObserver for Recorder {
        fn start(&self, dispatch: Option<&Dispatch>) -> Result<Box<dyn Attempt>> {
            if self.0.reject {
                return Err(LlmError::Other("admission could not be saved".into()));
            }
            assert_eq!(dispatch.unwrap().provider, "physical");
            assert!(self.0.starts.fetch_add(1, Ordering::SeqCst) < 32);
            Ok(Box::new(Sink(self.0.clone())))
        }
    }
    impl Attempt for Sink {
        fn finish(&mut self, status: AttemptStatus, facts: &AttemptFacts) -> Result<()> {
            let mut ends = self.0.ends.lock().unwrap();
            assert!(ends.len() < 32);
            ends.push((status, facts.clone()));
            if self.0.reject_end { Err(LlmError::Other("ending could not be saved".into())) } else { Ok(()) }
        }
    }

    #[derive(Clone, Copy)]
    enum Mode {
        Complete,
        MissingMarker,
        Error,
        DelayedOpening,
        Partial,
    }
    struct Leaf {
        mode: Mode,
        log: Arc<Log>,
        calls: Arc<AtomicUsize>,
    }
    impl Leaf {
        fn entered(&self) {
            let count = self.calls.fetch_add(1, Ordering::SeqCst);
            assert!(self.log.starts.load(Ordering::SeqCst) > count, "admission precedes the physical call");
        }
    }
    #[async_trait]
    impl Provider for Leaf {
        fn id(&self) -> &str {
            "physical"
        }
        fn context_window(&self) -> usize {
            65536
        }
        fn dispatch_identity(&self) -> Option<Dispatch> {
            Dispatch::bounded("physical", "model", true)
        }
        async fn complete(&self, _: Request) -> Result<Response> {
            self.entered();
            if matches!(self.mode, Mode::DelayedOpening) {
                futures_util::future::pending::<()>().await;
            }
            if matches!(self.mode, Mode::Error) {
                return Err(LlmError::Decode("private provider error".into()));
            }
            Ok(Response {
                message: Message::assistant("answer"),
                stop_reason: StopReason::EndTurn,
                usage: Usage { input_tokens: 0, output_tokens: 7, ..Default::default() },
                model: "echo".into(),
            })
        }
        async fn complete_with_metadata(&self, request: Request) -> Result<Completion> {
            Ok(Completion {
                response: self.complete(request).await?,
                dispatch: self.dispatch_identity(),
                usage_reported: true,
                completion_confirmed: !matches!(self.mode, Mode::MissingMarker),
            })
        }
        async fn stream(&self, _: Request) -> Result<ResponseStream> {
            self.entered();
            if matches!(self.mode, Mode::DelayedOpening) {
                futures_util::future::pending::<()>().await;
            }
            let signed =
                serde_json::json!({"thinking":"unchanged signed bytes","signature":"native-signature"});
            let complete = !matches!(self.mode, Mode::MissingMarker);
            let mut deltas = vec![
                Ok(Delta::ReasoningDone(signed)),
                Ok(Delta::Text("answer".into())),
                Ok(Delta::ResponseMetadata { usage_reported: complete, completion_confirmed: complete }),
                Ok(Delta::Done {
                    stop_reason: StopReason::EndTurn,
                    usage: Usage { input_tokens: 0, output_tokens: 7, ..Default::default() },
                    model: "echo".into(),
                }),
            ];
            if matches!(self.mode, Mode::Error) {
                deltas.push(Err(LlmError::Decode("private provider error".into())));
            }
            let stream = futures_util::stream::iter(deltas);
            if matches!(self.mode, Mode::Partial) {
                Ok(Box::pin(stream.chain(futures_util::stream::pending())))
            } else {
                Ok(Box::pin(stream))
            }
        }
    }

    fn setup(mode: Mode, reject: bool) -> (Leaf, Arc<dyn AttemptObserver>, Arc<Log>) {
        let log = Arc::new(Log { reject, ..Default::default() });
        let leaf = Leaf { mode, log: log.clone(), calls: Arc::new(AtomicUsize::new(0)) };
        (leaf, Arc::new(Recorder(log.clone())), log)
    }
    fn request() -> Request {
        Request::new(vec![Message::user("one request")])
    }

    #[tokio::test]
    async fn observations_preserve_deltas_zero_counter_presence_and_terminal_evidence() {
        for (mode, expected) in
            [(Mode::Complete, AttemptStatus::Completed), (Mode::MissingMarker, AttemptStatus::Incomplete)]
        {
            let (leaf, observer, log) = setup(mode, false);
            let mut stream = leaf.stream_observed(request(), observer).await.unwrap();
            let first = stream.next().await.unwrap().unwrap();
            let Delta::ReasoningDone(block) = first else { panic!("signed state was not preserved") };
            assert_eq!(
                block,
                serde_json::json!({"thinking":"unchanged signed bytes","signature":"native-signature"})
            );
            assert!(matches!(stream.next().await.unwrap().unwrap(), Delta::Text(text) if text == "answer"));
            while let Some(delta) = stream.next().await {
                delta.unwrap();
            }
            drop(stream);
            let ends = log.ends.lock().unwrap();
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0].0, expected);
            assert_eq!(ends[0].1.usage.as_ref().unwrap().input_tokens, 0);
            assert_eq!(ends[0].1.usage.as_ref().unwrap().output_tokens, 7);
            assert_eq!(ends[0].1.usage_reported, expected == AttemptStatus::Completed);
        }
    }

    #[tokio::test]
    async fn cancellation_records_one_interruption_during_opening_and_after_partial_usage() {
        for streamed in [false, true] {
            let (leaf, observer, log) = setup(Mode::DelayedOpening, false);
            let future = async {
                if streamed {
                    leaf.stream_observed(request(), observer).await.map(|_| ())
                } else {
                    leaf.complete_observed(request(), observer).await.map(|_| ())
                }
            };
            assert!(tokio::time::timeout(std::time::Duration::from_millis(20), future).await.is_err());
            let ends = log.ends.lock().unwrap();
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0].0, AttemptStatus::Interrupted);
            assert!(ends[0].1.usage.is_none());
        }
        let (leaf, observer, log) = setup(Mode::Partial, false);
        let mut stream = leaf.stream_observed(request(), observer).await.unwrap();
        for _ in 0..4 {
            stream.next().await.unwrap().unwrap();
        }
        drop(stream);
        let ends = log.ends.lock().unwrap();
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0].0, AttemptStatus::Interrupted);
        assert_eq!(ends[0].1.usage.as_ref().unwrap().output_tokens, 7);
    }

    #[tokio::test]
    async fn failures_end_once_and_an_unsaved_admission_never_calls_the_provider() {
        for streamed in [false, true] {
            let (leaf, observer, log) = setup(Mode::Error, false);
            if streamed {
                let mut stream = leaf.stream_observed(request(), observer).await.unwrap();
                while let Some(delta) = stream.next().await {
                    if delta.is_err() {
                        break;
                    }
                }
                drop(stream);
            } else {
                assert!(leaf.complete_observed(request(), observer).await.is_err());
            }
            let ends = log.ends.lock().unwrap();
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0].0, AttemptStatus::Failed);
        }
        let (leaf, observer, log) = setup(Mode::Complete, true);
        assert!(leaf.complete_observed(request(), observer.clone()).await.is_err());
        assert!(leaf.stream_observed(request(), observer).await.is_err());
        assert_eq!(leaf.calls.load(Ordering::SeqCst), 0);
        assert!(log.ends.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unsaved_ending_surfaces_once_without_drop_reclassifying_it_as_interrupted() {
        for streamed in [false, true] {
            let log = Arc::new(Log { reject_end: true, ..Default::default() });
            let leaf = Leaf { mode: Mode::Complete, log: log.clone(), calls: Arc::new(AtomicUsize::new(0)) };
            let observer: Arc<dyn AttemptObserver> = Arc::new(Recorder(log.clone()));
            if streamed {
                let mut stream = leaf.stream_observed(request(), observer).await.unwrap();
                for _ in 0..4 {
                    stream.next().await.unwrap().unwrap();
                }
                let error = stream.next().await.unwrap().unwrap_err();
                assert!(error.to_string().contains("ending could not be saved"));
                assert!(stream.next().await.is_none());
                drop(stream);
            } else {
                let error = leaf.complete_observed(request(), observer).await.unwrap_err();
                assert!(error.to_string().contains("ending could not be saved"));
            }
            let ends = log.ends.lock().unwrap();
            assert_eq!(ends.len(), 1, "a failed ending must leave its admission pending");
            assert_eq!(ends[0].0, AttemptStatus::Completed);
        }
    }

    #[derive(Default)]
    struct ContentLog {
        request: Mutex<Vec<serde_json::Value>>,
        deltas: Mutex<Vec<Delta>>,
        responses: Mutex<Vec<Response>>,
        reject_request: bool,
    }
    struct ContentRecorder {
        log: Arc<Log>,
        content: Arc<ContentLog>,
    }
    struct ContentSink {
        inner: Box<dyn Attempt>,
        log: Arc<Log>,
        content: Arc<ContentLog>,
    }
    impl AttemptObserver for ContentRecorder {
        fn start(&self, dispatch: Option<&Dispatch>) -> Result<Box<dyn Attempt>> {
            Ok(Box::new(ContentSink {
                inner: Recorder(self.log.clone()).start(dispatch)?,
                log: self.log.clone(),
                content: self.content.clone(),
            }))
        }
    }
    impl Attempt for ContentSink {
        fn capture_request(&mut self, request: &Request) -> Result<()> {
            assert_eq!(self.log.starts.load(Ordering::SeqCst), 1);
            assert!(self.log.ends.lock().unwrap().is_empty());
            self.content.request.lock().unwrap().push(serde_json::to_value(request).unwrap());
            if self.content.reject_request {
                Err(LlmError::Other("content admission refused".into()))
            } else {
                Ok(())
            }
        }
        fn capture_delta(&mut self, delta: &Delta) {
            assert!(self.log.ends.lock().unwrap().is_empty());
            self.content.deltas.lock().unwrap().push(delta.clone());
        }
        fn capture_response(&mut self, response: &Response) {
            assert!(self.log.ends.lock().unwrap().is_empty());
            self.content.responses.lock().unwrap().push(response.clone());
        }
        fn finish(&mut self, status: AttemptStatus, facts: &AttemptFacts) -> Result<()> {
            self.inner.finish(status, facts)
        }
    }

    fn with_content(mode: Mode, reject: bool) -> (Leaf, Arc<dyn AttemptObserver>, Arc<Log>, Arc<ContentLog>) {
        let log = Arc::new(Log::default());
        let content = Arc::new(ContentLog { reject_request: reject, ..Default::default() });
        let observer = Arc::new(ContentRecorder { log: log.clone(), content: content.clone() });
        let leaf = Leaf { mode, log: log.clone(), calls: Arc::new(AtomicUsize::new(0)) };
        (leaf, observer, log, content)
    }

    #[tokio::test]
    async fn optional_content_observation_keeps_the_exact_canonical_request_and_stream() {
        let (leaf, observer, log, content) = with_content(Mode::Complete, false);
        let mut request = Request::new(vec![Message::system("policy one"), Message::user("visible input")]);
        request.tools.push(crate::ToolSpec {name:"read".into(),description:"read the selected file".into(),parameters:serde_json::json!({"type":"object","properties":{"file":{"type":"string"}},"required":["file"]})});
        request.effort = Some(crate::Effort::Low);
        request.max_output_tokens = 257;
        request.cache_ttl = crate::CacheTtl::OneHour;
        let expected = serde_json::to_value(&request).unwrap();
        let mut stream = leaf.stream_observed(request, observer).await.unwrap();
        let mut delivered = Vec::new();
        while let Some(delta) = stream.next().await {
            delivered.push(delta.unwrap());
        }
        assert_eq!(content.request.lock().unwrap().as_slice(), [expected]);
        let captured = content.deltas.lock().unwrap();
        assert_eq!(captured.len(), delivered.len());
        assert_eq!(captured.len(), 4);
        assert!(matches!(&captured[0],Delta::ReasoningDone(block) if block["signature"]=="native-signature"));
        assert!(
            matches!(&delivered[0],Delta::ReasoningDone(block) if block["signature"]=="native-signature")
        );
        assert!(matches!(&captured[1],Delta::Text(text) if text=="answer"));
        assert!(content.responses.lock().unwrap().is_empty());
        assert_eq!(log.ends.lock().unwrap()[0].0, AttemptStatus::Completed);
        assert_eq!(leaf.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn nonstreaming_content_and_completion_evidence_remain_separate() {
        for (mode, status) in
            [(Mode::Complete, AttemptStatus::Completed), (Mode::MissingMarker, AttemptStatus::Incomplete)]
        {
            let (leaf, observer, log, content) = with_content(mode, false);
            let response = leaf.complete_observed(request(), observer).await.unwrap();
            assert_eq!(content.request.lock().unwrap().len(), 1);
            assert_eq!(content.responses.lock().unwrap().len(), 1);
            assert_eq!(
                content.responses.lock().unwrap()[0].message.content,
                response.response.message.content
            );
            assert!(content.deltas.lock().unwrap().is_empty());
            assert_eq!(log.ends.lock().unwrap()[0].0, status);
        }
    }

    #[tokio::test]
    async fn a_content_admission_refusal_interrupts_the_saved_attempt_without_entering_the_provider() {
        for streamed in [false, true] {
            let (leaf, observer, log, content) = with_content(Mode::Complete, true);
            let error = if streamed {
                leaf.stream_observed(request(), observer).await.err().unwrap()
            } else {
                leaf.complete_observed(request(), observer).await.unwrap_err()
            };
            assert!(error.to_string().contains("content admission refused"));
            assert_eq!(leaf.calls.load(Ordering::SeqCst), 0);
            assert_eq!(content.request.lock().unwrap().len(), 1);
            assert!(content.deltas.lock().unwrap().is_empty());
            assert!(content.responses.lock().unwrap().is_empty());
            let ends = log.ends.lock().unwrap();
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0].0, AttemptStatus::Interrupted);
            assert!(!ends[0].1.completion_confirmed);
        }
    }

    #[tokio::test]
    async fn captured_content_never_promotes_failed_incomplete_or_dropped_streams_to_completed() {
        for (mode, status) in [
            (Mode::Error, AttemptStatus::Failed),
            (Mode::MissingMarker, AttemptStatus::Incomplete),
            (Mode::Partial, AttemptStatus::Interrupted),
        ] {
            let (leaf, observer, log, content) = with_content(mode, false);
            let mut stream = leaf.stream_observed(request(), observer).await.unwrap();
            for _ in 0..4 {
                stream.next().await.unwrap().unwrap();
            }
            if !matches!(mode, Mode::Partial) {
                while let Some(delta) = stream.next().await {
                    if delta.is_err() {
                        break;
                    }
                }
            }
            drop(stream);
            assert_eq!(content.deltas.lock().unwrap().len(), 4);
            let ends = log.ends.lock().unwrap();
            assert_eq!(ends.len(), 1);
            assert_eq!(ends[0].0, status);
        }
    }

    #[tokio::test]
    async fn a_nonstreaming_error_has_a_captured_request_but_no_invented_reply() {
        let (leaf, observer, log, content) = with_content(Mode::Error, false);
        assert!(leaf.complete_observed(request(), observer).await.is_err());
        assert_eq!(content.request.lock().unwrap().len(), 1);
        assert!(content.responses.lock().unwrap().is_empty());
        assert!(content.deltas.lock().unwrap().is_empty());
        assert_eq!(log.ends.lock().unwrap()[0].0, AttemptStatus::Failed);
    }
}
