# Compaction comparison admission

Build the real experiment example and run without Python optimization:

```sh
cargo build --locked -p rook-core --example compaction-ab
python3 xtask/probes/compaction-comparison/run.py \
  --binary target/debug/examples/compaction-ab --output /fresh/report.json
```

Use `.exe` on Windows. The probe owns temporary configs/stores and a local HTTP
provider. It creates synthetic protocol fixtures, never reads a user transcript,
and does not call a live model, installed daemon or agent tool. Its twelve flags
require stopping after one incomplete, empty, usage-unreported or token-limited response,
retaining failed-arm usage/diagnostics without quality scores, and preserving
normal A/B then B/A flow for confirmed text and reasoning summaries. Additional
cases verify explicit token-limit termination, measured request/output metadata,
and rejection of a malformed later fixture before any generation request. The report
binds results to the example binary SHA256. Reports are created exclusively.

The baseline marks four source-fallback records available after incomplete SSE
while still recording token usage. The corrected example admits only a committed
summary with a confirmed model receipt and reported usage. Metadata is read with
explicit byte limits rather than inferred from prose or a truncated display.

Each arm pins the selected summarizer; fallback to another model cannot change
the controlled comparison. The report distinguishes the configured output budget
from the request admitted at the provider boundary. A transport may apply further
wire-specific limits. Reaching the output limit retains the source transcript and
reported usage, excludes the partial summary from comparison and records confirmed
truncation. The report records separate text and reasoning byte counts. Unconfirmed
or unknown stop reasons leave truncation unknown. All fixture
entry/check limits are validated before provider construction and generation.

These are harness regressions, not summarizer quality measurements. R17-7 still
requires paired real-transcript results and semantic review; the default output
budget remains unchanged. See [the experiment record](../../../docs/reference-r17-adoption.md#summarizer-experiment).
