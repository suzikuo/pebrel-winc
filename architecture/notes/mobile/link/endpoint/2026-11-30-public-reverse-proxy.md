# Public reverse proxy for mobile pairing

## Status

Debug validation only.

## Context

An Android device using mobile data can reach a public HTTPS hostname through an existing reverse proxy. The proxy terminates public TLS, while Pebrel's LAN and relay invitations pin the TLS endpoint. Remote terminal input requires desktop-approved device authorization.

## Evidence

The Android client already authenticates the host public key and derives application transport keys through the v2 Noise channel. The LAN endpoint already handles bounded, token-gated WebSocket upgrades and delegates all device approval, input permission, and revocation to the common host state.

## Decision

Use an explicit v2 `proxy` invitation with ordinary system TLS validation for a named public WSS origin. Only this invitation mode omits the TLS pin. Noise still authenticates the host and protects the application payload. The desktop debug process opts in through `PEBREL_MOBILE_PROXY_URL` and binds a dedicated WebSocket origin to IPv4 loopback. The public origin accepts the authenticated `/v2/link` upgrade, rejects browser origins, and limits both accepted connections and concurrent sessions. The origin has no short-code handler or mDNS advertisement. The independent proxy admission credential is stored in its own scoped OS credential entry. The debug process uses the direct connection's existing settings lifecycle, and Android can retain one authenticated route per advertised mode.

## Rejected alternatives

- Rewriting a pinned LAN invitation to a public hostname would keep the origin certificate pin on a connection whose peer presents the proxy certificate.
- Pinning the public edge certificate would couple paired device availability to proxy key rotation.
- Sharing the private LAN listener with the reverse proxy would let an ingress configuration error publish the LAN short-code endpoint.

## Consequences

The reverse proxy can see WebSocket handshake metadata, including the admission bearer. Desktop device approval and Noise secrets still govern access to application payloads. The loopback origin requires a connector on the desktop machine. The global admission limit bounds work and can temporarily deny legitimate new handshakes during a burst. The debug setting uses the direct connection slot while the environment variable is set.

## Validation

Desktop loopback tests exercise path and bearer rejection, v2 approval, and live revocation. Android tests cover the invitation's TLS policy and preservation of alternate routes. Live public edge and phone testing are separate acceptance steps.

## Supersedes

None.

## Revisit when

A stable release needs a persisted, independently managed public route or public-edge operational controls and abuse resistance beyond the debug endpoint.
