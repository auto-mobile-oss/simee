# crates/sim-rtc: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

the WHIP publisher (no async runtime): `whip.rs` (RFC 9725 client), `http.rs`/`url.rs` (blocking HTTP/1.1 on `std::net`)

- `datachannel.rs` (the `simee-input` data channel protocol: versioned JSON input from the viewer, answered with `hello`, `ack`, `pong` and `error` (docs/streaming.md))
- `h264.rs` (Annex B, access units, SPS `profile-level-id`, SPS/PPS before IDRs)
- `publisher.rs` (str0m in RTP mode, one thread per publisher, the encoder callback). Docs: `docs/streaming.md`.
- `rtp.rs` (RFC 6184, FU-A)
- `sdp.rs` (what the publisher reads from SDP itself: the answer's H.264 `profile-level-id` and trickle ICE fragments (RFC 8840) for PATCH)
- `tls.rs` (the `tls` feature: `https` endpoints over rustls, the certificate and name always checked)
