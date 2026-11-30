# Identity and TLS

Every engine connection is mutual TLS between SPIFFE workload identities. This page describes the certificate a
node needs, which peers it accepts, how certificates are reloaded and which signals warn before they expire. Read
it when you issue engine certificates or set up their rotation.

## Workload certificate

`CORFEDO_IDENTITY_CERTIFICATE` and `CORFEDO_IDENTITY_KEY` name the node's X.509-SVID and its key, in PEM, with
intermediates after the leaf. The certificate has:

- exactly one URI name, `spiffe://<trust domain>/engine/<search|indexer>/<node ID>`;
- `CA:FALSE`;
- `digitalSignature` key usage, without `keyCertSign` or `cRLSign`;
- both `serverAuth` and `clientAuth` when extended key usage is present.

The node takes its role, node ID and trust domain from the certificate; the role must match the subcommand. A
node ID is 1 to 128 ASCII letters, digits, `.`, `-` and `_`, and is neither `.` nor `..`. On Kubernetes it is the
pod name.

## Peers

`CORFEDO_TRUST_BUNDLE` is a PEM bundle of one or more CA certificates. Peers are accepted by SPIFFE ID, not by
host name: Control must present one of `CORFEDO_CONTROL_IDS`, and a caller of the search listener one of
`CORFEDO_GATEWAY_IDS`. Every configured ID must be in the certificate's trust domain. There are no bearer tokens,
and native trust roots are not used for engine connections.

The search listener binds any address. `CORFEDO_ADVERTISED_ENDPOINT` is the address Gateways dial; it is not
checked against the certificate. A TLS handshake on the listener may take 10 seconds; a failed handshake closes
its connection only. The listener sends HTTP/2 keepalive pings every 30 seconds and closes a connection whose
ping is unanswered for 10 seconds; idle connections otherwise stay open. Do not expose the engine services as a
public API.

## Reloading

The identity and the trust bundle are reread every 60 seconds and replaced independently.

- A new trust bundle takes effect when it holds at least one CA certificate.
- A new identity is used when its key matches, it meets the rules above and it names the same node. Otherwise
  the last loaded identity stays in use and the node is unready until an update succeeds.
- An identity that does not chain to the bundle, or is expired or not yet valid, makes the node unready. A
  `workload_identity_chain` event is logged when that result changes.

Each handshake serves the current certificate. A new identity, or a bundle without one of the previous CAs,
rebuilds the Control channel and reopens the assignment watch on it. Mount Kubernetes secrets as directories,
never with `subPath`, which receives no updates.

## Start and failure

The start fails when either file set cannot be loaded, the key does not match the certificate, the certificate
names no engine node or another role, or a configured ID is outside its trust domain.

A certificate that does not chain to the bundle, or is expired or not yet valid, starts the process unready
instead, so a restart policy does not loop on it, and replacing the files makes the node ready without a restart.
The process keeps running while unready; see [readiness and shutdown](readiness-and-shutdown.md#ready).

A call that Control refuses with `Unauthenticated`, for example after a revocation, ends the session; see [node
lifecycle](../protocol/node-lifecycle.md#losing-and-regaining-control). The node registers again, so a replaced
certificate brings it back without a restart.

## Expiry signals

Each process checks expiry with every reread, at startup and then every 60 seconds. It checks the
`CORFEDO_IDENTITY_CERTIFICATE` chain (`usage` `served` on a search node, `presented` on an indexer) and every
certificate in `CORFEDO_TRUST_BUNDLE` (`usage` `trusted`). A check is logged when a certificate's state, subject
or expiry changes, and otherwise hourly. A logged check emits one `certificate_expiry` event per certificate,
with `role` (`search` or `indexer`), `usage`, `path`, `subject`, `not_after`, `days_remaining` and `state`:

| Condition | `state` | Level | Readiness |
| --- | --- | --- | --- |
| Expires after the warning window | `valid` | debug | ready |
| Expires within the warning window | `expires_soon` | warning | ready |
| Expired or not yet valid | `expired`, `not_yet_valid` | error | not ready |
| File unreadable or without certificates | `unreadable` | error | not ready |

The warning window is one fifth of the certificate's lifetime (`not_after` − `not_before`), at most 30 days. A
one-year certificate warns 30 days before it expires, a 90-day certificate 18 days and a 24-hour certificate 4
hours 48 minutes. A certificate that an automated issuer replaces at two thirds of its lifetime therefore warns
only when a renewal did not happen. `days_remaining` counts whole days, so it is 0 during the last 24 hours,
which is the whole life of a certificate issued for 24 hours or less; `not_after` carries the exact time.

The platform logs the same event with the same fields. `corfedo-engine ready` names each failing certificate; see
[readiness and shutdown](readiness-and-shutdown.md).
