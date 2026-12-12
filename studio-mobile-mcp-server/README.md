# STUDIO MOBILE MCP relay

A small, independent server that lets an AI app (Claude, ChatGPT, a CLI) reach the MCP server
inside the STUDIO MOBILE app on your phone, over the internet, **without** any other developer's
server or a third-party tunnel.

## How it works

```
AI app --HTTPS POST /mcp/<key>--> relay <==WebSocket (opened by the phone)==> phone app --> local MCP server (127.0.0.1)
```

* The phone opens **one outbound** WebSocket to `wss://<relay>/device` and logs in with a *key* and a *token*.
* An AI app calls `https://<relay>/mcp/<key>` with `Authorization: Bearer <token>`, or
  `https://<relay>/mcp/<key>/<token>` for apps that cannot send headers.
* The relay checks the token, turns the request into a frame, and sends it to the phone. The phone runs it
  against its own local MCP server and sends the answer back. **The app on the phone stays the only authority
  over the project.** The relay stores no project data and changes nothing.
* If the phone is offline the relay answers `503 device offline`. It never invents an answer.

The first phone to use a key claims it (trust on first use). Only a SHA-256 hash of the token is kept.
Wrong key and wrong token both give `401`, so keys cannot be probed.

## Run it

```
npm install
npm test          # 13 tests with real sockets
npm start         # listens on $PORT (default 8080)
```

or `docker build -t studio-mobile-relay . && docker run -p 8080:8080 studio-mobile-relay`.

All settings are environment variables, see `.env.example`. Nothing secret lives in the repository.

## Endpoints

| Path | Purpose |
|---|---|
| `GET /health`, `/healthz` | Liveness. Reports only counts, never keys. |
| `WS /device` | The phone's connection. |
| `POST /mcp/<key>[/<token>]` | MCP over Streamable HTTP, JSON-RPC 2.0. |
| `GET /stats`, `DELETE /admin/keys/<key>` | Only with `ADMIN_TOKEN` set. |

## Limits (all configurable)

Body 8 MiB, answer 16 MiB, 32 requests in flight per phone, 240 requests/minute per key, 20 wrong tokens/minute
per address, 120 s per call (then `504` and the phone is told to cancel), heartbeat every 25 s,
graceful shutdown that lets running calls finish.

## Deploying: what is honest to say

* **Nothing is deployed from this repository.** You must run it somewhere reachable over HTTPS and put its
  URL in the app (MCP panel → Settings → Relay URL). Until then the app shows "No relay set" and offers only the
  temporary direct tunnel.
* The relay needs a host that keeps a **long-running process with WebSockets**. Serverless platforms that only
  run short functions (including Vercel's) do not fit. A small VM or a container host does.
* Free tiers exist but change often and may sleep an idle app (the phone reconnects on its own when it wakes),
  have monthly limits, or need a payment card. Check the current terms of the host you pick. Nothing here
  promises free, unlimited or always-on hosting.
* Put TLS in front (hosts usually do this). Set `TRUST_PROXY_HOPS=1` behind one proxy.
* `STATE_FILE` keeps claimed keys across restarts. Without it a restart forgets them and phones simply claim
  them again; between the restart and that reconnect, someone who knew a key could claim it first, so use
  `STATE_FILE` on a persistent disk if that matters to you.

## Which AI apps can use it

Any client that speaks MCP Streamable HTTP to a URL can connect. I have only tested with a scripted client
(`npm test`); the table below is what the apps document, not something verified end to end here.

| Client | Remote MCP by URL |
|---|---|
| Claude (Connectors / custom connector) | Supported by Anthropic for remote MCP servers on some plans; you paste the URL. |
| Claude Code (`claude mcp add --transport http`) | Supported. |
| ChatGPT (developer-mode connectors) | Depends on plan and region. |
| Chat apps without any connector option | Cannot use it. There is no trick that makes them. |
