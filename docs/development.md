# Development

ProtunNext is a Rust library and low-level CLI targeting the public functionality
of [Protun v5.0.0](https://github.com/ProtonVPN/protun/tree/afc66f64f6c8d977b7ca247a18554484f960a591),
commit afc66f64f6c8d977b7ca247a18554484f960a591. This pinned release is the
authoritative upstream baseline; the upstream default branch is not a substitute.
Implementation coverage and live/device acceptance are separate.
The machine-readable ledger in `src/requirements.json` powers `status`,
`verify-code-parity` for implementation coverage and `verify-parity` for live
deployment qualification. Update live acceptance statuses only when evidence
supports them.

## Compatibility contract

The [coverage index](../tests/fixtures/compatibility.json) maps every ledger
requirement to implementation and verification locations, including ProtunNext's
existing extensions. It is an inventory, not evidence that a test or live service
was exercised. The ledger retains the actual acceptance status.

[Frozen external-consumer contracts](../tests/contracts/api.rs) typecheck common
connection methods, callback traits, 37 record/enum shapes, Unix ownership entry
points and Windows constructors/settings. Exhaustive matches and explicit field
destructuring catch accidental changes even when internal code still compiles.
The downstream checker builds them outside this package with default features,
no default features, and the no-account unix bundle. These checks complement the
executable lifecycle, account, transport and FFI tests; compilation alone does
not prove wire compatibility or live account/device acceptance.

The shared compatibility validator also checks the contract's canonical UTF-8/LF
SHA-256 from the coverage index before any external-consumer build. Preserve this
reviewed fixture; a deliberate contract change requires explicit compatibility
review and a matching checksum update. Line-ending differences between hosts do
not change its identity.

## Compatibility tests

Compare the pinned upstream commits when changing the compatibility index.
For each new upstream test, record the behavior and its downstream regression
test in `tests/fixtures/upstream-adoption.json`. Use the upstream line ID
as the key in `behaviors`. Include a specific `reason` and a `test` from the
file's `tests` list, or explain the `exclusion` for that scenario. Valid
categories are `sample`, `platform`, `engine` and `test-harness`.

Cite a Rust or Android unit test as `path::function`. Verify that the test
exercises the required behavior and passes on a supported target. Ignored
tests and successful compilation alone do not establish runtime coverage.
For a reproducible regression, check that the test fails before the fix.

## Architecture

The packet engine transfers owned reusable buffers through bounded queues.
WireGuard session handling uses the pinned ring-backed `proton-boringtun`
dependency with a narrow in-place data-crypto extension. Authentication and replay
commit precede delivery. Plaintext and tracked stale tails are cleared on recycle;
destruction clears complete allocations. Control messages, timers, cancellation
and shutdown remain responsive under backpressure.

Inside the engine, the live reactor owns readiness, budgets, timers and delivery
order; the offline worker keeps local services alive without an uplink. Packet
ownership helpers retain buffers through crypto and recycle queue rejections.
A private packet policy reports forward/consumed/filtered decisions at the
worker interface. Both workers use the same private network interface for local
services. The live reactor owns capture order: authentication/replay commit and
path confirmation precede inbound capture and policy, and outbound capture
precedes customer translation. Consumed service or probe traffic is distinct
from filtered traffic in counters.

The production receiver is serial. Complete TCP frames are extracted directly;
borrowed TLS input uses MTU-sized bounded prefetch. Linux/Android use UDP mmsg
batching with negotiated GSO/GRO where available, retaining datagram boundaries.
UDP batch size is 16 and never waits to fill. TLS uses unbuffered rustls on
Linux/Android and buffered rustls on Windows/Apple. Ordinary TLS verifies standard
certificates; Stealth retains its explicit outer policy and authenticates inner
WireGuard before delivery. Never turn Stealth into a fallback for ordinary TLS.

`Connection` manages packet-worker lifecycle and coalesced state/statistics.
The compatibility API supervisor handles peer updates, recovery, TUN replacement,
captures and account integration. The optional account thread uses published
Muon/RCRL/Local Agent SDKs. Private API/DNS/control sockets use a separate private
stack; normal customer traffic bypasses it. Requested paid settings are distinct
from applied settings and server refusals. The host supplies secure persistence.

Inside the supervisor, the private peer plan owns sanitized candidate order and
retry backoff; notifications own state coalescing, statistics requests and the
connection's timestamp origin; account coordination owns the service, pending
fork and server-observed state. Account notices yield explicit retry/rekey/fatal
actions to the supervisor, which retains worker and teardown ordering. These
components do not run on the packet thread or change the public API.

The private network module exposes one reactor contract. Its datagram adapter
owns UDP delivery/retry, the socket adapter owns nonblocking TCP readiness, and
the stream adapter connects framed TCP/TLS delivery to that contract. Unix socket
setup owns uplink binding/protection before connect; Windows retains native
socket setup beside its interface integration. TLS policy, record buffering,
Linux/Android batching and the packet engine remain separate owners.

Windows interface settings own the exact address/route rows and DNS changes;
they are dropped before the device session whose IDs they use. Android core
initialization and its public connection manager have separate owners; interface
configuration completes the service-owned builder without taking over native
connection lifecycle or descriptor transfer. Apple packet-flow ownership remains
inside its dedicated serial bridge.

Platform adapters own only resources explicitly assigned to them. Unix attaches
to a caller-owned descriptor/uplink; Android supplies VpnService protection and
network binding; Apple bridges public packet-flow APIs; Windows uses native
Wintun/IP Helper management. Cleanup must never enumerate/delete unrelated
interfaces or routes. See [deployment](deployment.md) for the host contract.

## Local checks

```sh
python scripts/check_repository.py
python -m unittest discover -s scripts -p 'test_*.py'
python -m unittest discover -s scripts/security -p 'test_*.py'
python scripts/verify-vendor.py
cargo fmt --package protun-next --check
cargo test --locked --all-targets --all-features
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo clippy --locked --all-targets --no-default-features --features unix -- -D warnings
python scripts/check-downstream.py
cargo run --locked -- verify-code-parity
cargo run --locked -- verify-parity
```

The last command checks live deployment qualification and continues to fail while
requirements are open. Source release qualification uses the workflow documented
in the [deployment guide](deployment.md#acceptance-and-updates).
Default tests use synthetic data and do not configure host networking. Real TUN
tests are opt-in; CI runs them in disposable namespaces. Account test helpers are
opt-in and do not log in merely because a feature is enabled.

CI checks Linux hosts, actual supported LTS kernels, ARM64-musl, Windows native
bindings, Apple SDK slices and Android packaging. Release security CI checks
linked erasure code on x64/ARM64 and rejects an isolated wipe-free control. That
control is never deployed or used as a tunnel. The microbenchmark under
`benches/` measures a local packet path and does not establish VPN throughput.

## Repeatable measurements

Record CPU, memory and framing measurements from an already-built portable
benchmark:

    python scripts/measure-baseline.py --build --output target/baseline/framing.json

The build option uses the ordinary default-feature release library and links
the unchanged framing harness with matching portable optimization/panic settings.
Build time is excluded. This avoids mixing Cargo bench/test panic profiles with
the package's native library outputs. The runner discards a separate warmup
process, then retains seven individual
samples, dispersion, executable hash/size, compiler, lockfile hash and source
commit/dirty state. CPU includes all process threads (100% means one core);
memory is lifetime peak process RSS/working set, including setup. This measures
framing and buffer recycling without encryption, sockets or a TUN. Its Mbps are
not VPN download speed. Native host CI retains reports separately from platform
build checks. The ARM64 measurement is native Linux, not execution of the
musl/router artifact. Reports belong in ignored build output and CI artifacts.

### Runtime comparison

Candidate validation checks portable framing on Linux x64 and ARM64, Windows
and macOS. Linux additionally compares verified 2 GiB kernel TCP downloads
through the production WireGuard UDP, TCP and Stealth worker in disposable
user and network namespaces on unprivileged runners. The runtime sees only
its sandbox filesystem, two executables, and the TUN device. Each transport
runs one IPv4 HTTP flow and eight IPv6 HTTPS flows. Both builds use the trusted
base harness and reuse the baseline peer and load generator.
Reports include download speed, CPU time per payload byte, CPU use and peak
worker memory. The samples represent synthetic Linux traffic.

Both benchmark layers collect four A/A controls and eight alternating A/B
pairs. The fixed regression margins are 5% for throughput and CPU per byte
and 10% for peak memory, with a 2 MiB minimum margin for Linux download RSS
to account for process-to-process variation. Qualification must reproduce a
gain of at least 5% on the declared platform, workload and metric, also
clearing twice the A/A spread. All measured platforms and workloads keep
their regression thresholds. Refactors require non-regression evidence.
A throughput gain also needs
headroom in the fixed peer and load generator. That headroom does not affect
CPU time per verified byte. Short or unstable measurements are inconclusive.

## Source and test fixtures

Preserve public APIs, wire formats, key and session ownership, replay checks,
partial writes, memory bounds and descriptor ABIs. Use documentation address
ranges and synthetic credentials for tests. Keep private configuration,
captures and profiling output outside the source tree.

The vendored snapshot is checksum-pinned by `UPSTREAM.json`. Only the three
declared extension files differ from the registry archive. Keep the patch,
licenses and notices together with the upstream files.

## Offline upgrade tests

Use Python 3.12 or newer, Git and a separately preserved 4.0.1 to 5.0.0
archive. Keep the trusted SHA-256 of its index separately. Run from a
trusted evaluator checkout outside the submitted tree.

~~~sh
python scripts/history_eval.py "$archive" --digest "$digest"
python scripts/history_eval.py "$archive" --digest "$digest" --case clean --destination task
python scripts/history_eval.py "$archive" --digest "$digest" --submission task/project
python scripts/evaluation_metrics.py "$archive"
cargo test --locked --all-features --test endpoint_behavior
python scripts/evaluation_mutations.py
~~~

Choose a fresh directory per run. Use `clean` for the entire upgrade,
`resume` for the first partial port and `handoff` for the second.
Give the worker only the exported project and the two reference trees
in an isolated environment without repository history, network access
to solutions, release credentials or evaluation results. Ask it to
independently implement all changed behavior and supply named tests.
Keep the same starting tree, tools and limits when comparing workers.
Return only the project sources, without build products or Git metadata.

Submission checks report inventory gaps relative to the original base.
They never execute submitted code. A complete inventory still requires
independent behavior tests, platform builds, review and performance
qualification. Compare first-pass completion and recovery separately.
Record unsuccessful attempts alongside successful ones. Compare cost
and duration only for equally qualified results.

The reference report checks the archived trees, changed paths, named
platform results, endpoint vectors and package identity. Paired metrics
describe the archived benchmark only. The mutation check needs the
release commit locally and cached Cargo dependencies. It runs the tests
on a temporary release export and requires each injected fault to fail
its designated test while the other test passes.

For timing analysis supply one directory per run ID with a completed
`run.json` containing all job attempts. Each job includes its attempt,
assignment flag, step count, revision, timestamps, name and conclusion.
Optional `usage.json` rows contain job ID, stage and pairs of estimate
source and decimal USD amount. Keep missing estimates empty. Queue and
execution totals sum job intervals, which can overlap. A successful
workflow alone does not establish that an upgrade finished.
