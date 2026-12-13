# Development

ProtunNext is a Rust library and low-level CLI targeting the public functionality
of [Protun v3.0.5](https://github.com/ProtonVPN/protun/tree/a498c38ae6ffb0e68e7190b2831ef985d73fa6da),
commit a498c38ae6ffb0e68e7190b2831ef985d73fa6da. This pinned release is the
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

## Upstream release updates

The **Upstream release monitor** checks ProtonVPN every Sunday at 01:00 UTC.
A closed workflow-owned issue records the last check. Manual dispatch checks
immediately and defaults to a dry run. Each new
stable upstream commit gets one tracking issue, even when the check is retried.

The monitor can prepare a draft on GitHub-hosted runners. Proposal generation
uses the credential configured for the proposal job. If the credential is
unavailable, the tracking issue still records the update. The next Sunday run
can resume from an existing draft branch. Closing the tracking issue stops
proposal retries. The proposal job has read-only repository permissions. A separate completion job dispatches platform and linked-erasure
checks on the bot PR's exact head. Once version alignment and both checks pass,
it marks the PR ready and merges it through GitHub. Failed checks leave the
proposal pending. The monitor dispatches checks again on the merged main
commit before starting the source publisher. If publication fails after the
merge, a later monitor run retries the missing release.

Review the upstream-to-upstream diff and map each change against ProtunNext.
Record implemented changes, behavior already covered, platform-specific
differences and outstanding work in the update PR. Update the adopted tag,
commit and compatibility contracts together after reviewing the applicable
changes. Set the Cargo package and lockfile to the adopted tag's version.
CI verifies that the three version records agree and that the tag resolves to
the recorded upstream commit. For unattended adoption, the monitor enumerates
changed upstream files from the two Git commits. The draft records one
disposition for each file in `tests/fixtures/upstream-adoption.json`, with a
reason and downstream file references. Ported entries cite a file changed
by the proposal. Version metadata cannot serve as evidence. Incomplete
coverage keeps the proposal pending, and the monitor rechecks the record
before automatic publication. Run platform and erasure checks and use paired
measurements for packet-path changes. See the [release procedure](deployment.md#acceptance-and-updates)
after merging.

Retain existing module paths, generated binding contracts, feature combinations
and host ownership rules. Review any contract fixture change explicitly. One
refactor stage belongs in each PR, with scope and acceptance checks reviewed
before starting the next stage.

### Independent adoption review

The Sunday 01:00 UTC run checks for releases and resumes open work. Without
a pending update no model is invoked. The reviewer comparison is manual only.
The oldest pending release stays first. The writer gets the outstanding
checks, the upstream diff and an inventory of new Rust, Kotlin and Swift
tests extracted from Git. Claude Opus 5.5 writes the initial slice. Repeated
heads or unchanged outstanding work alternate with GPT-6.2 Sol. A base
refresh alone is not progress. Monthly performance proposals use Opus,
refactoring uses Sol and cleanup uses the default model pinned in
tools/opencode/package.json.

GPT-6 Luna reviews completed rows even while other work remains pending.
The upstream-advice artifact holds only hashes, verdict codes and retry
state. A changed row, cited blob, upstream comparison or reviewer prompt
invalidates its advisory result. The final gate always uses a fresh
GPT-6.3 Astra review of the exact candidate on current main. Advice can
never authorize publication. Each request stays within 225,000 encoded
bytes and 24,000 output tokens. A different head requires new approval.

For a file with new tests, add a behaviors object keyed by upstream test
line ID (for example L24). Each decision contains a distinct reason and
either a test from the row's tests list or an exclusion category. A mixed
file needs individual decisions. Exclusions use sample, platform, engine
or test-harness. Cite executed tests as path::function. The adoption CI
job checks Rust host results and Android unit test XML. An ignored test,
an unexecuted test or a Swift build alone cannot prove runtime coverage.
When a regression is reproducible, verify failure before and success after
the fix. Independent review assesses relevance, including the assertions.

Model identity and catalog availability are checked for every session.
Standard input and output rates are logged without a monetary ceiling.
The manual maintenance smoke exercises role selection and evaluates
synthetic Rust edits on a separate runner without inference credentials.
Never publish prompts, session exports, API keys or raw model replies.

A read-only Linux runner measures the reviewed head against the same base
with the existing framing and tunnel harnesses. The exact-head merge check
requires a successful decision. Raw paired results stay in Actions for seven days.

The Wednesday 05:24 UTC Cargo lock check uses no model.
It uses a fresh registry cache and requires a matching
index entry for every crates.io package. If any are withdrawn, it requests
targeted updates and rechecks the resulting lock. A separate job publishes the
lockfile-only draft and runs the same platform and erasure checks before merge.

## Scheduled maintenance

The **Monthly maintenance** workflow runs on the 25th of each month at 02:00 UTC
on GitHub-hosted runners. Manual dispatch defaults to preview, which evaluates
the stages without creating drafts, publishing a release or recording a completed
cycle. Each proposal uses the base commit's `AGENTS.md`.

The runner checks scope, formats Rust once, and verifies repository hygiene,
vendor hashes and compatibility. A performance proposal names its target
platform, workload, metric and hypothesis before measurement. The declared
workload selects the benchmark regardless of the source files changed.
Framing can target any qualification platform. Download workloads cover
UDP, TCP and Stealth on Linux x64 and ARM64. A repeatable gain on the declared
target is required to start full qualification.

For an unsupported workload, the decision records that benchmark review is
pending. The proposal artifact carries the reproduction notes and any separate
benchmark or optimization patch. A maintainer can review and integrate the
benchmark into the trusted harness before a later run qualifies the change.
The proposal job logs stage durations and has a 60-minute limit.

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
An inconclusive platform measurement gets one retry on a fresh runner with
the same patch, reusing measurements whose controls passed. An interrupted
qualification can retry once. An inconclusive initial screen ends that
candidate. Other stages can still qualify. The next scheduled run is on the
25th, regardless of the previous outcome.

In the pilot, the workflow opens draft PRs for independently qualified
proposals and runs the full platform and linked-erasure workflows against
each exact head. The draft stays open for maintainer review. If `main` moves
after runtime measurements, the proposal needs fresh evidence. The decision
artifact lists each stage's checks, measured result and qualification outcome.
Maintenance preserves the package version. The upstream monitor publishes
when a new upstream version has been adopted.

The report counts merged branches without open PRs. Keep personal information,
real device data and account data out of proposal prompts, logs and artifacts.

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

For runtime-changing PRs, also compare verified end-to-end downloads for UDP,
TCP and Stealth, using matched toolchains/features, network conditions, repeated
A/A controls and balanced baseline/candidate order. Include CPU, peak memory,
download speed and test/build identities in the PR. Use representative
isolated hardware when claiming device-specific results. Keep private
configuration and device identifiers out of public reports. Establish workload-specific
regression limits from measured variability; framing noise is not a VPN limit.
Unavailable live/device evidence remains unverified.

## Changes and privacy

Keep APIs, wire formats, key/session/replay ownership, partial-write ownership,
bounded memory and descriptor ABIs intact. Add meaningful regressions when
changing behavior. See [contribution guidance](../CONTRIBUTING.md).

Do not commit local machine paths, personal emails, real device/account data,
private configurations, captures or build/profiling output. Use documentation
address ranges and clearly marked synthetic fixtures. Keep legitimate project
identifiers and required third-party copyright/license notices intact.
Repository hygiene checks inspect project-owned text and local Markdown links;
they are not a complete secret scanner or a purge of Git/GitHub history.

The vendored snapshot is checksum-pinned by `UPSTREAM.json`; only its three
declared extension files differ from the registry archive. Keep upstream files,
licenses, notices and the patch together. Performance research has concluded;
new experiments require an explicit request rather than a maintenance cleanup.
