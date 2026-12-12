# crates/sim-aap: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The Android Auto projection protocol's head unit side (#2244), over any `Read + Write` byte stream: no FFI, no Google key material. The head unit's certificate and key are the user's (`credentials.rs`). Written from openly published protocol descriptions only; docs/research/car-head-unit-protocol.md records what was read and what is not yet covered (video, input, sensors, audio).

- `control.rs`: the control channel's messages (version, authentication, discovery, channel open, ping, shutdown) and `Control`, the head unit's answers to the phone's requests
- `credentials.rs`: where the user's certificate and key come from (`SIMEE_CAR_CERT`, `SIMEE_CAR_KEY`) and what to say when they are missing
- `discovery.rs`: the service discovery response: the head unit's identity and the channels it offers
- `frame.rs`: frames on the wire, splitting a message into frames and putting them back together
- `lib.rs`: the error type and the crate's exports
- `proto.rs`: the small protobuf writer and reader the messages need
- `session.rs`: the blocking head unit connection: version exchange, TLS handshake, authentication, then messages in and out
- `tls.rs`: rustls as the head unit (a client that presents the user's certificate and doesn't verify the phone), behind the `tls` feature
