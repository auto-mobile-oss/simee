# crates/sim-prototype: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

- `budget.rs`: node and image budgets per stack screen and for the whole spec (the screen that is drawn is charged its own subtree plus what is drawn with it).
- `capability.rs`: the capability gate table (`GATES`), `required_capabilities`, and the "Unsupported capabilities" refusal; gates are ported one at a time.
- `check_pattern.rs`: the `prototype_checks_v1` portable regex grammar a `pattern` check may use (no lookaround, backreferences or nested variable repetition, at most two variable quantifiers, bounds up to 100), ported from AutoMobile's `prototypeCheckPattern.ts`.
- `conflict.rs`: conflict answers: `DataWriteLog` and `data_patch_guard` (`baseRevision` required, `Conflict { revision, paths }`), and `parse_patch_reply` for a device's patch reply.
- `contract.rs`: the embedded `contract/prototype-spec-contract.json` as a rule tree, its limits and runtime budgets, and its patterns compiled once.
- `events.rs`: per-prototype event buffering: `EventBuffer` (bounded at 64, high-water sequence, destructive filtered take) and `EventBuffers` keyed by session, device and prototype.
- `json.rs`: JSON helpers with JavaScript semantics (UTF-16 length and order, `JSON.stringify` sizes, structural equality, the 32-byte number cost) and strict decoding (no duplicate members, no lone surrogates, nesting 128).
- `patch.rs`: `apply_patch` for `/data`, `/state` and `replaceNode` ops: atomic, pure, errors with the op's path; `patch_touches_state` and `patch_data_paths`.
- `platform.rs`: platform calls (`platform` actions and `pasteButton`): the `platformModules` call table, declared modules, permissions, background modes, arguments, share, `links.open` and `permissions.request` rules, `into`, user gestures, and the strict policy's share and map marker asset check, ported from AutoMobile's `prototypePlatform.ts` and `prototypeShareValidation.ts`.
- `platform_blocks.rs`: the platform root blocks in AutoMobile's `ROOT_BLOCK_CHECKS` order: realtime `channels` (URL, headers, protocols, callbacks, `statusKey`, reconnect, routes), the `auth`, `commerce`, secure storage, `location`, `sensors` and `notifications` blocks, `media` players and queues, `videoPlayer`, `map`, `webView`, captions, `castButton`, `cameraPreview` and `requires`, ported from `prototypePlatform.ts` and the block modules it calls.
- `policy.rs`: secure storage (`storage.secure`, `secureAuth`, then, after the platform calls, the bindings a secure key may not reach) and the library policy (shaders, privileged windows, host requests and channels, secure text field values kept out of requests, payloads and storage), ported from AutoMobile's `prototypeSecureStorage.ts` and `prototypeStrictPolicy.ts`.
- `pointer.rs`: RFC 6901 data pointers: validity, tokens, array indexes and resolution.
- `revisions.rs`: `Revisions`, the spec revision store: per-id numbering that a re-show never rewinds, 20 kept per id, a 32 MiB cap, session filters and the lookup errors.
- `semantic.rs`: checks over the whole tree after the contract walk (grid span, swipe actions, pagers, stacks, repeat sources, list limits).
- `state_types.rs`: the state type checks, run last: controls against the declared state they bind (adaptive, text fields, toggles, sliders, pickers, chips, progress, selection, trailing controls, modals, refresh, `atEndKey`), state actions, `setState` values against the controls a key drives, request and platform status and progress keys, and validation checks; per repeat item for templated keys. Ported from AutoMobile's `prototypeBindingValidation.ts`, `prototypeAdaptive.ts` and `prototypeCheckValidation.ts`.
- `validate.rs`: the validator: the contract walk with limits, discriminators, unions and constraints, strict entry points for text, bytes and decoded values, and `ValidationOptions`.
