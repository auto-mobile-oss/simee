# wear-surface fixtures

Copied byte for byte from AutoMobile (auto-mobile-oss/auto-mobile at `9064fa8e98`), where each
was captured from a Wear OS 7.0 / API 37 emulator. Read by `wear_surface/providers.rs`'s tests
and `wear_surface/tests.rs`.

| File | AutoMobile path | What it is |
| --- | --- | --- |
| `tiles-query-services-components-api37.txt` | `test/fixtures/wear-tiles/query-services-components-api37.txt` | `cmd package query-services --components -a androidx.wear.tiles.action.BIND_TILE_PROVIDER` |
| `complication-providers-query-services.txt` | `test/fixtures/wear/surface/complication-providers-query-services.txt` | `cmd package query-services -a android.support.wearable.complications.ACTION_COMPLICATION_UPDATE_REQUEST`. AutoMobile excerpted it: it starts mid-dump, at the first service's `name=` line, with no `N services found` header. |
| `complication-replies.txt` | `test/fixtures/wear/surface/complication-replies.txt` | `DEBUG_SURFACE` replies, one `command -> result=N, data="..."` line each |
| `watchface-roundtrip.txt` | `test/fixtures/wear/surface/watchface-roundtrip.txt` | `set-watchface` and `set-complication` replies, each followed by its readback |
| `watchface-failures.txt` | `test/fixtures/wear/surface/watchface-failures.txt` | `set-watchface` and `set-complication` failures (and the `version` query) |
