# MCP audit (technical)

Scope: why the old MCP connection showed "ONLINE" but no AI client could use it.

## What the old design did

1. The app ran a local MCP server on `127.0.0.1` (this part worked and is unchanged).
2. To be reachable, it opened a public tunnel through **localtunnel.me** (a free third-party service).
3. It then POSTed `{key, tunnelUrl, token}` to `https://rustudio-mcp.vercel.app/api/register`, a relay
   **deployed by the original developer**. AI clients were supposed to call that relay.

## Findings

* The relay and the tunnel are both services the app does not control. If either refuses the app,
  nothing can reach the phone.
* `HTTP 402` is "Payment Required". It is what a Vercel deployment answers when it is disabled or over its plan.
  That matches the symptom, but **I could not confirm it**: this environment cannot reach those hosts, so the
  402 itself was not reproduced. It is an inference from the code and the status code, not a measurement.
* The status shown as ONLINE only meant "the local server socket is open". A failed relay registration was stored
  as an error string but did not change the main status, and "connected clients" counted only requests that
  reached the local server, hence `0`.
* The default relay address was hard-coded to the other developer's deployment.

## What changed

* New `studio-mobile-mcp-server/`: an independent relay where the phone connects **outbound**, so no inbound
  port, no localtunnel and no third party is needed. 13 automated tests use real sockets.
* `src/mcp/relay_link.rs`: the phone's side. Reconnects with backoff and jitter, 8 concurrent calls at most,
  executes each request on the local server with the app's own token.
* No built-in relay address any more. A saved copy of the old developer's address is ignored.
* "ONLINE" now needs a real, recent answer from the server (a probe). Otherwise the banner says CHECKING… or
  NOT RESPONDING. "Relay Live" appears only after the relay accepted the login.
* New Diagnostics tab: local server, authentication, tools discovery, relay health, phone-to-relay link and the
  complete AI-client path, each from a real request, with latency.
* Rotating the token also creates a new key, so the relay never keeps a claim made with the old token.

## Verified

* Relay: `npm test` (13/13).
* Phone link ↔ real relay ↔ stand-in local server: `cargo test --lib mcp::relay_link` (round trip, token in
  header and in path, wrong token 401, offline 503).

## Not verified

* A real deployment (none exists yet), the phone on Android, and any real AI app connecting. Those need you to
  deploy the relay and try it; the app's Diagnostics tab will then show each step.
