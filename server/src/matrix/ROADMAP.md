# Matrix Support Roadmap

This document tracks the phased plan for building a complete Matrix
homeserver into OurChat, natively on [ruma](https://ruma.dev/) (MIT). The
agreed direction: native implementation, full federation as the end goal,
compatibility with all Matrix clients including Element X.

Research summary (2026-10):

- ruma 0.17 covers the Matrix 1.18+ API surface as typed request/response and
  event types, plus `ruma-signatures` (ed25519 event signing) and
  `ruma-state-res` (room state resolution). What ruma deliberately does NOT
  provide — storage, sync engine, media repo, federation queues — is what the
  phases below build.
- 2026 client compat requires: classic `/v3/sync`, native Sliding Sync
  (MSC4186) for Element X, authenticated media (MSC3916), room versions 11/12.
- Reference servers for code reading: Conduit (Famedly, Apache-2.0),
  Continuwuity and Tuwunel (conduwuit successors). All are RocksDB-based;
  OurChat uses Postgres/SeaORM, so the storage layer is ours to design.
- Identity servers (Sydent) and push gateways (Sygnal) are optional.
- Compliance is measured with Complement (black-box test harness); each phase
  below should extend `server/tests/matrix_test/` and, from the federation
  phases on, wire a Complement job.

## Architecture decisions

- **Identity mapping**: MXID = `@<escaped_ocid>:<domain>`; escaping follows the
  spec appendix (`A` → `_a`, `_` → `__`, other bytes `=XX`). Login accepts a
  bare OCID, an escaped localpart, or a full MXID, with a case-insensitive
  fallback because clients downcase localparts (`src/matrix/defines.rs`).
- **Auth**: opaque access tokens (SHA-3-256 hash stored in
  `matrix_access_tokens`), one row per device in `matrix_devices`; reuses the
  argon2 password verification, Redis login lockout, and account-status
  checks from the native login path.
- **Event model**: Matrix rooms are stored as append-only PDU event streams
  from day one (federation-ready), separate from OurChat's `session`
  snapshot model. Bridging between the two worlds lands in phase 5.
- **Wire types**: phase 1 endpoints use hand-rolled serde structs; ruma
  endpoint types implement `IncomingRequest`/`OutgoingResponse` instead of
  serde, so a Conduit-style `Ruma` extractor/response wrapper is introduced
  in phase 2 where the type coverage pays for it.

## Phases

- [x] **Phase 1 — Auth foundation** (2026-10): `GET/POST /v3/login` (password
  flow), `GET /v3/whoami`, `POST /v3/logout`; `matrix_devices` +
  `matrix_access_tokens` tables; `MatrixError` standard error format;
  `MatrixAuth` bearer extractor; OCID↔MXID escaping; tests in
  `server/tests/matrix_test/auth.rs`.
- [x] **Phase 2 — Rooms & events core** (2026-10): `matrix_rooms` (room
  version 10/11, default 11), `matrix_events` (full PDU storage: prev/auth
  chains, content/reference hashes, signatures, global `stream_ordering`),
  `matrix_room_state` current-state cache, `matrix_room_members` membership
  cache; `POST /v3/createRoom` (presets, initial_state, invites, PL
  overrides), `POST /v3/joined_rooms`, state reads (`GET /rooms/{id}/state…`);
  ed25519 server signing key persisted in `server_info.json`
  (`matrix/keys.rs`); the `Ruma`/`RumaResponse` axum↔ruma bridge
  (`matrix/ruma_wrapper.rs`); tests in `server/tests/matrix_test/rooms.rs`.
  Deferred into later phases: `matrix_state_snapshots` + full state-res (join
  paths in phase 4, federation in phase 8) and room v12.
- [x] **Phase 3 — Messaging** (2026-10): `GET /v3/sync` (initial +
  incremental with `s{stream}` tokens, long-polling, join and invite
  sections with stripped state), `PUT /v3/rooms/{id}/send/{type}/{txnId}`
  with txn idempotency (`matrix_event_txns`), `GET /v3/rooms/{id}/messages`
  pagination (`t{stream}` tokens), plus the invite/join/leave membership
  trio with power-level checks (pulled forward from phase 4 so two clients
  can message end-to-end); tests in `server/tests/matrix_test/messaging.rs`.
- [x] **Phase 4 — Full room ops** (2026-10): kick/ban/unban/forget with
  power-over-user checks (`matrix/authz.rs`), `PUT /rooms/{id}/state/…` for
  client-driven state updates, redactions with real per-room-version content
  stripping (`redact_in_place`), `GET /rooms/{id}/members|event/{id}|aliases`,
  the alias directory (`matrix_room_aliases`), profile
  displayname/avatar_url (`matrix_profiles`, OurChat name as fallback),
  global+room account data and tags surfaced as m.tag in sync
  (`matrix_account_data`, `matrix_room_tags`), filters (`matrix_filters`),
  and the sync leave section; tests in `room_ops.rs` and
  `profile_config.rs`.
- [ ] **Phase 5 — OurChat bridge**: bidirectional projection between OurChat
  `session`s and Matrix rooms so native clients and Matrix clients share one
  conversation; E2EE models stay separate (Olm/Megolm vs OurChat room keys).
- [x] **Phase 6 — E2EE plumbing** (2026-10): `POST /keys/upload` (device
  keys with device-id-vs-token validation, one-time keys, fallback keys),
  `POST /keys/query`, `POST /keys/claim` (consuming one-time keys, reusable
  fallbacks), `PUT /sendToDevice/{type}/{txnId}` with txn dedup and
  `*`-device fanout, to-device delivery + `device_one_time_keys_count` in
  sync; tables `matrix_device_keys`, `matrix_one_time_keys`,
  `matrix_to_device_messages`. Cross-signing key upload/backups deferred.
- [x] **Phase 7 — Media repository** (2026-10): authenticated media
  (MSC3916) at `/_matrix/client/v1/media/{download,thumbnail,config}` +
  authenticated `POST /_matrix/media/v3/upload`, mxc URIs mapped onto the
  `files` table and `files_storage` (media id = file key); thumbnails
  serve the original content until image resizing lands; remote media
  404s until federation.
- [x] **Phase 8 — Federation I** (2026-10, inbound): key publication at
  `GET /_matrix/key/v2/server` (self-signed ServerSigningKeys) with a
  minimal notary at `/key/v2/query/{server}`; `/.well-known/matrix/server`;
  X-Matrix request authentication middleware (origin key fetch + cache in
  `matrix_remote_server_keys`, destination check, full-request-target
  signatures); foreign-event persistence with `verify_event` (content hash
  + signature) via `persist_foreign_event`; `make_join` (public rooms only
  until federation invites exist, version negotiation) and `send_join` v2
  (state + auth chain response); `GET /federation/v1/event/{id}` and
  `/state_ids`. Server-name resolution supports test overrides, explicit
  ports and well-known delegation (SRV pending). Outbound federation,
  invites over federation and send transactions are phase 9.
- [x] **Phase 9 — Federation II** (2026-10, two-way): outbound federation
  client (`federation/outbound.rs`, X-Matrix-signed requests +
  send_transaction); inbound `PUT /federation/v1/send/{txnId}` (PDUs for
  known rooms verified and persisted, EDUs accepted-and-ignored, txn
  dedup); local events delivered to the remote servers of joined members
  (messages and membership changes; fire-and-forget, retry queue pending);
  invites both ways — outbound invites to remote users go through v2
  invite (client API and createRoom now accept remote invitees) and
  inbound v2 invites are verified, countersigned and queued for the
  local user's sync; joining remote rooms from the client API
  (make_join -> sign -> send_join, remote state persisted; stub rooms
  from invites are recognized); remote media proxied over federation.
  Backfill, state_full, device-list EDUs and the outbound retry queue
  remain; tested against an extended in-process fake homeserver
  (38 tests).
- [ ] **Phase 10 — Element X readiness**: native Sliding Sync (MSC4186),
  push rules/pushers, receipts, presence, typing.
- [ ] **Continuous**: Complement CI job; keep `just check` green.

Each phase keeps the `http.enable_matrix` flag gating and extends
`server/tests/matrix_test/`.
