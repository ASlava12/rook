# Phone controller proposal

[Bootstrap diagnostics](../remote-agents.md#mainline-bootstrap-diagnostics)
are available through `rook discovery`. The core library implements the in-memory invitation
exchange and [local controller registry](../remote-agents.md#local-controller-registry).
The core can submit, inspect and cancel tasks and read completed replies
over mutually authenticated TLS. Windows hosts can store an identity with
current-user DPAPI, [pair a device interactively](../remote-agents.md#interactive-enrollment-on-windows)
and start a [controller listener](../remote-agents.md#windows-controller-listener). A [Windows CLI client](../remote-agents.md#windows-controller-client) can control a paired host directly.
The scanner UI, phone
keystore, rendezvous and phone task control remain proposed. The existing [remote agent
protocol](../remote-agents.md) already supports scoped submission, status,
result pages, messages and cancellation. Keep one controller on the owner's
phone and one local admission point per computer. Leave the local daemon
and its general administration API on loopback.

## Pairing and control

1. The owner initiates pairing at the computer and scans a short-lived,
   single-use QR invitation on the phone. Confirm both device identities
   locally before granting access. Store a separate device key in each
   platform's protected key store. Require phone unlock for submission.
2. Authenticate both endpoints with a maintained TLS 1.3 implementation
   and pinned device credentials. Disable early data for commands. Check
   the local device allowlist on every operation, including result reads.
   Revocation closes active connections and prevents later resumption.
   See [TLS 1.3 client authentication and replay considerations](https://www.rfc-editor.org/rfc/rfc8446.html).
3. Give each device an explicit local route and allowed workspaces.
   The controller chooses a registered agent and submits a task. The host
   decides local approval policy and spending limits. Never expose a shell,
   credentials, arbitrary paths or daemon configuration through this channel.
4. Persist the device, request ID, expiry, payload identity and receipt
   before scheduling work. A retry returns the prior receipt. Reject a
   changed body under the same ID. Reconcile uncertain work after a crash.

### Implemented invitation exchange

`rook_core::remote_agents::pairing` has no listener, storage or implicit
permissions. The local operator chooses a route. The QR payload is
`rook-pair:v1:<host pin>:<random secret>` with two 32-byte fields in
unpadded base64url. The pending offer retains a SHA-256 digest of the
payload. Keep the QR private and discard it after scanning. A new
process has no outstanding offers.

The library requires an independent return scan at the computer,
following the verification concern in
[RFC 8628 §3.3.1](https://www.rfc-editor.org/rfc/rfc8628.html#section-3.3.1).
The scanner UI and phone keystore remain to be built.

1. The host calls `Identity::invite` for a local route. The phone scans
   the invitation. The owner returns the phone's public DER certificate
   through the local scanner. Keep that certificate for subsequent probes.
2. On an existing stream, `Offer::receive` sends the host public DER
   certificate with a two-byte big-endian length. This frame is visible
   to observers and can identify the host. Both certificates are limited
   to 4096 bytes. `Identity::pair` checks the scanned host pin before
   sending any bytes.
3. Both peers authenticate through [TLS CertificateVerify](https://www.rfc-editor.org/rfc/rfc8446.html#section-4.4.3)
   and require the separate [ALPN](https://www.rfc-editor.org/rfc/rfc7301.html)
   value `rook-pair/1`. Only then does the phone send the fixed-length
   invitation over TLS. The handshake and invitation exchange have a
   ten-second timeout. The whole offer expires after five minutes.
4. The owner can discard the pending request or call `Pending::confirm`.
   This checks the route again and persists the registration locally.
   Keep the returned ID before calling `Receipt::send`. A lost receipt
   leaves a registered device visible to `rook devices list`. Revoke
   that ID before pairing the same phone again. No daemon key is issued.
5. The phone receives the 16-byte registration ID and keeps the verified
   host certificate. A new probe connection retains the original ID and
   calls `Registry::authorize` with both pins before each request.
   Never refresh the ID on an existing connection.

### Controller channel

The library accepts an existing bidirectional stream. Each caller supplies
its own identity and the peer's public DER certificate. A pin is SHA-256
of the entire DER certificate. Rotation requires new pairing. Each side
uses one peer as its sole trust anchor, checks the exact negotiated leaf
and requires TLS 1.3 with ALPN `rook-controller/1`. The host certificate
must cover `controller.rook.invalid`. This constant names the TLS service
and is never resolved by the channel. Session tickets, client resumption
and early data are disabled.

The probe-only server accepts byte 1 (ping) and returns byte 2 (pong). The server closes
after 32 requests or a 10-second read timeout. While waiting it rechecks
registration every two seconds. An invalid registration ends the channel.
An interrupted client probe drops its stream to discard any late reply.

### Registered daemon connections

The standalone connections described above take one certificate. On the
dedicated daemon socket, `Identity::serve_registered` builds a fresh trust
store from up to 32 scanned phone certificates for this host. It checks
the exact client leaf against that snapshot and requires ALPN
`rook-registered/1`. After mutual authentication, `connect_registered`
sends the 16-byte binary registration ID inside TLS and requires a
successful probe before handing the stream to the client. A stale ID
cannot silently switch to a new route. Request processing takes a
daemon drain permit and borrows the engine only during local operations.
No engine lock is held while a peer sends a frame.


### Task admission

`Identity::serve_tasks` explicitly enables byte 3 (submit) on a controller
stream. The phone sends a four-byte big-endian size followed by a JSON
object containing only `request_id` (16 random bytes as lowercase hex),
`expires_at` (Unix seconds, up to 120 seconds in the future) and `text`
(up to 16 KiB). Both configured request limits apply. The reply is
length-prefixed JSON with `receipt` and `duplicate`, at most 256 bytes.
No workspace, task instructions, limits or approval settings come from
the wire. A receipt means the request reached the durable inbound queue.
It does not indicate task completion.

Persist the submission on the phone and retry the identical request
after an uncertain disconnect while it remains valid. The device
registration and request ID identify the delivery. Changed content
under the same ID is rejected. The operator cannot forget a receipt
during the replay window. Expiry applies to admission, not execution.
The launch check takes the registry writer lock and rechecks the
registration and policy. Revocation prevents pending launches. Work
already admitted to the task supervisor needs ordinary task controls.

The phone still needs an application.

### Controller status, result and cancellation

Byte 4 carries a length-prefixed JSON query of up to 512 bytes on task
channels. The request names a receipt and one action. The receiver checks
the original registration, current route and exact run generation. Even
another paired device on the same route cannot operate on this receipt.

* `status` returns the receipt ID, status, iteration and token counters.
  A null status means waiting for dispatch. No workspace paths, task
  instructions or answer text are returned by this action.
* `{"result":{"offset":0,"source":null}}` reads a completed reply.
  The host masks the current route credential before pagination. Use
  the returned source digest and next byte offset together. Pages hold
  up to 4096 bytes of UTF-8. A stale digest requires restarting at zero.
* `cancel` cancels a pending receipt or requests cancellation of its
  original run. Repeating cancellation is safe. An active tool may finish
  before the supervisor stops.

Responses are capped at 32 KiB. An invalid query closes the stream.
The client must reconnect after cancellation of an in-flight exchange.

For a complete answer use `channel::request::ResultDownload::new(host_pin,
receipt, byte_limit)`. Keep this cursor in memory and call
`advance(&mut channel)` once per page. When `remaining_commands()` is
zero and the answer is incomplete, open a fresh authenticated channel
before advancing. The registration probe counts as one command.
After transport loss reconnect
with the same pairing and continue with the same cursor. The client
checks the peer certificate before sending the receipt. It rejects a
changed total or version and verifies the digest over the assembled
UTF-8 bytes before `result()` exposes any text. `received()` reports
progress. Restart from zero after a version change or process restart.
The byte limit applies to the complete redacted answer.

## Discovery

The current `rook discovery --lookup` tests bounded multi-hop routing
with an ephemeral random target. It does not publish or retrieve host
records.

The core library also implements `Settings::resolve_host` using BEP 44
`get` on the same bounded routing walk. It chooses the newest authenticated
record returned during the walk, discarding versions below the caller's
saved sequence. No controller connection is opened by this function.

Generate one `record::Publisher` per registration. Its reader has the
Ed25519 public key and an independent symmetric key. Keep the reader
private. The mutable item contains a 47-byte value with a 12-byte random
nonce, a 19-byte encrypted address and a 16-byte ChaCha20-Poly1305 tag.
The authenticated data binds the version, original host certificate
fingerprint, registration ID, publisher key and sequence. The sequence
is the Unix timestamp in seconds. A publisher instance rejects repeated
or decreasing timestamps. Resend the identical record on retries. Readers
reject records aged 300 seconds or older and clock skew over 30 seconds
into the future. The routing target is stable for a given publisher, so
observers can correlate requests.

The library supports explicit single-record publication through
`Settings::publish_host`. It validates the local record before network
access, then requests write tokens through the bounded BEP 44 lookup.
A newer or conflicting authenticated record aborts publication. The
publisher sends the sealed item to up to eight distinct closest responding
node IDs with tokens, using each original connected UDP socket. It counts
acknowledgements matching both the transaction and the node ID. A reply
does not establish durable storage. Missing acknowledgements leave
delivery uncertain. Retries reuse the exact same sealed record.

The [Windows CLI](../remote-agents.md#finding-a-paired-windows-host)
can now publish and refresh, provision readers and discover a paired
host. Command byte 5 on a registered controller connection requests the
64-byte reader (32-byte verification key followed by a 32-byte decryption
key). Both roles persist the sequence with their DPAPI-protected keys. The controller must keep
using its original certificate pin and registration for every connection.

Use [Mainline DHT](https://www.bittorrent.org/beps/bep_0005.html) only to
locate a rendezvous. Support multiple public bootstrap addresses, a
user-supplied list, and a private-only setting that never falls back to
public bootstrap. Bootstrap selection does not authorize devices or make
the DHT private. Default to disabled until the owner opts in.

Use [BEP 44](https://www.bittorrent.org/beps/bep_0044.html) mutable records
with short-lived encrypted connection hints and sequence checks. Use
separate discovery and device credentials. Publish no prompts, task results,
stable user labels, tokens or local paths. Disclose that network participants
may observe IP addresses and timing. A stale record or failed lookup must
never weaken identity checks.

Direct connectivity can fail behind NAT. Offer an optional relay carrying
only the authenticated encrypted channel. The relay has no control role.

## Acceptance tests before exposing a listener

Use isolated test peers. Check a paired phone, an unknown phone, a revoked
phone with an existing connection, a swapped worker, stale discovery data,
a hostile bootstrap response, replay after restart, a repeated submission
after a lost acknowledgement and two workers with the same project name.
Verify that public discovery is silent in private-only mode and that a
failed direct connection cannot cause plaintext fallback.
