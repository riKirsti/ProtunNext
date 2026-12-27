# Deploy and integrate

ProtunNext is a runtime embedded in host applications. Qualify the intended
live services, devices and host integration before deployment.

## Shared host responsibilities

Package the matching native library and regenerated language bindings. The host
owns lifecycle, permissions, secure persistence, interface/uplink choice, routes,
addresses and DNS. Preserve the previous network state and restore only owned
resources on failure, disconnect, provider shutdown and process lifecycle events.
Use the managed connection API for peer updates/recovery, callbacks, statistics
and account settings. Applied values/refusals must come from the service.

For captive-portal detection, a native host can register a `CaptivePortalHost`
with `Connection::configure_captive_portal` after connecting. Schedule probes on
the host's uplink executor and report detections for the current uplink using
`Connection::report_captive_portal`. Reports are delivered on the control thread,
including while the tunnel is offline. The callback receives the detector's URL
as supplied.

Android consumers collect `ConnectionManager.captivePortals` before connecting.
Treat URLs as untrusted input and require user action before navigation. The
three-argument connect overload selects a canary. With no selection, probing
requires the platform captive-portal signal. Only unvalidated non-VPN uplinks
are probed. The host network security policy must permit HTTP for the selected
canary host. Keep cleartext disabled for other destinations.

Keep private configurations and keys outside source control with restricted
access. Never ship public test credentials or trust the fixture CA. Avoid logging
tokens, selectors, keys, captures or personal device/network identifiers. Captures
are opt-in sensitive data; keep them disabled for ordinary operation and timing.
The host must supply an appropriate secure cache policy for credentials.

Connection capture writes PCAP on a separate thread. When the queue reaches its
limit of 64 records, capture stops accepting records and logs the reason. The
VPN keeps forwarding. An interrupted nonseekable output may end with a partial
record. Supply a dedicated Unix pipe or socket descriptor since its nonblocking
flag is shared with duplicate descriptors while a write is in progress. Normal
stop drains pending records and flushes the output. The low-level capture API
waits up to one second for the writer. Managed start and stop requests run
asynchronously. Managed disconnect stops the tunnel before giving pending
capture work up to 100 ms to finish. A regular file stuck in OS I/O may take
longer to close in the background.

## Linux

The caller creates/configures a TUN and its addresses/routes/DNS, then passes
the descriptor and an explicit physical uplink. Raw descriptors use
`IFF_TUN | IFF_NO_PI`. Attachment duplicates ownership and makes the shared file
description nonblocking. Do not close a descriptor already consumed by an API.

For receive coalescing, create a **new, exclusively owned** Linux TUN with
`IFF_TUN | IFF_NO_PI | IFF_VNET_HDR`, call
`linux::prepare_receive_coalescing(fd)` before attachment, then attach normally.
Discard the new descriptor if preparation fails; setup ioctls are not
transactional. Never silently convert a raw caller descriptor. Negotiation uses
ten-byte little-endian headers and disables kernel-to-user offloads. Unsupported
packet groups retain ordinary delivery; aggregate rejection disables coalescing
and retries originals. Do not alter global NIC/sysctl settings to enable this.

The low-level CLI accepts an already-open inherited descriptor:

```sh
protun-next-cli check-config /path/to/private-config.conf
protun-next-cli run-udp /path/to/private-config.conf TUN_FD UPLINK_INTERFACE
protun-next-cli run-tcp /path/to/private-config.conf TUN_FD UPLINK_INTERFACE
protun-next-cli run-tls /path/to/private-config.conf TUN_FD UPLINK_INTERFACE SERVER_NAME
protun-next-cli run-stealth /path/to/private-config.conf TUN_FD UPLINK_INTERFACE random
```

Replace descriptor/interface placeholders with host-owned values. `run-tls` uses
ordinary certificate/name verification. Stealth also accepts `top` or an explicit
DNS SNI strategy; it retains its distinct policy plus inner WireGuard identity.
The CLI does not implement the managed account/application lifecycle and should
not be treated as an unattended production service or automatic router setup.
TCP/TLS MTU must not exceed 16,351 bytes under normal framing.

## Windows

Package the matching signed `wintun.dll` beside the host executable, along with
its license. The runtime loads only its absolute application-package location;
it does not search the current directory/PATH or download a driver. Adapter
creation and native address/route/DNS management need an elevated host. Creating
an adapter must remain an explicit application action. The runtime tracks owned
resources; do not remove other applications' routes or adapters during cleanup.
See [packaging commands](building.md#windows).

## Android

Android applications supply VpnService consent, notifications, network selection,
cache policy and lifecycle handling. Do not pass account configurations/tokens
through Intents. Test handover, always-on, revocation and process restoration on
real devices. See [building for Android](building.md#android) for the AAR and
the pinned toolchain.

Initialize one `ProtunNextCore` in `Application.onCreate`, including process
restoration. Supply a notification factory and system event handler in
`Dependencies`. Create the notification channel before returning a notification.
Use the process-restored and always-on callbacks to select the configuration and
connect. Call `connectionManager.prepare()` from the UI and launch any returned
consent intent before connecting. Observe `state`, `events`, `connectionStats`
and `localAgentStats`. Use explicit cache and certificate clearing when switching
accounts.

The Android package is `io.github.rikirsti.protunnext.android`. Generated records
are in `io.github.rikirsti.protunnext.generated`. Use `PersistentCacheCipher` for
encrypted application-private persistence. Without a cipher, values are plaintext
in private application preferences. Cipher failures retain memory state and remove
stale persisted bytes.

## Apple

Apple applications supply NetworkExtension entitlements, provider lifecycle and
packet tunnel settings before connecting. Use the public packet-flow bridge;
do not extract a private utun FD through undocumented APIs. Stop/join native
work before releasing the bridge. See [building for Apple](building.md#apple)
for supported SDK slices.

Transfer `PacketFlowBridge.takeNativeDescriptor()` to `Connection.unixConnect`,
which consumes it. Retain the bridge for the connection lifetime and call
`start()` after transferring the descriptor. The bridge retains one outstanding
read, pauses under backpressure and delivers replies in batches of at most 64.
Handle the failure callback by recovering or disconnecting. Stop and join the
native connection before calling `bridge.stop()`.

## Acceptance and updates

Validate the actual target OS/CPU, transport, account feature set, persistence,
disconnect/reconnect, network changes and teardown before deployment. Preserve
portable compiler defaults; CPU-native/PGO artifacts require separate exact-target
qualification and fresh representative training. No historical benchmark profile
is a general deployment artifact. Keep dependencies locked and verify vendor
provenance when updating. Use `cargo run --locked -- verify-parity` to check
the requirements ledger for complete live service and device verification.

Verify the source release against the stable Cargo version, implementation
coverage, frozen API contracts, vendor hashes, platform tests and linked
erasure checks for the exact source commit. Verify live service and device
behavior separately on each deployment target.

### Package discovery

After publishing a stable source release, the optional repository secret
`OPENWRT_DISPATCH_TOKEN` enables an immediate request to run the package
updater on its default branch. Scope a dedicated fine-grained token to
`riKirsti/openwrt-tools` with Actions write access only. The receiver
resolves the latest stable tag independently and checks the source commit.
Without the secret or if delivery is uncertain, scheduled discovery recovers
the update. Do not resend an ambiguous publication request.
