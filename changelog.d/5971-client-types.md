---
kind: changed
---
The Go and Python clients' result types say what the server sends (#5971). **Go code that reads results may need a change to compile:**

- A count, byte size, port, pid, id, time stamp or whole `*_ms` is an `int64` (`*int64` where it may be missing) and no longer a `float64`. Fractions stay `float64`: points on a screen, percentages, rates, and durations measured as one (`BootS`, `ParkResult.StopMs`).
- A string from a closed set has a type of its own with constants and `IsKnown()`: `FarmStatusResult.Headroom[i].Verdict` is a `Verdict`, `SessionCloseResult.ResetReason` a `*ResetReason`, `BackendUsed` a `Backend`, `Platform` a `Platform`. Comparing with a string literal still compiles; passing one to a `string` needs `string(v)`. A value the client doesn't know still decodes.
- `Lease` in `Devices` and `DevicesPartial` is a `Nullable[Lease]`: null is a free device, absent one whose lease couldn't be read.
- These are structs and no longer `map[string]any`: a session's `Requirement`, `Receipt` and `ResetLeft`, `FarmStatusResult.Devices`, `A11yAuditResult.Findings`, a recording's `Video`, `DoctorResult`'s `Chip`, `Macos` and `Xcode`, `HostResult`'s `Averages` and `Thresholds`, and in the UI methods the `Bounds` of windows, alerts and texts and `ObserveResult.Focus`.
- Schemas that didn't fit what the server sends are right now: `Delete` and `ClipboardSet` return a result beside the error (nil, or the links that went with the device and the warning about a long text), `StorageResult.Bytes` and `ReclaimableBytes` and the same in `Totals` are pointers (a listing without sizes has none), and `PrototypeResult.Device` is a `json.RawMessage` (a name or an object).

In Python the same fields are `int`, `Literal` and `TypedDict` types; nothing changes at run time. `output_schema` in `methods.json` and MCP tool lists says `integer` where these do.
