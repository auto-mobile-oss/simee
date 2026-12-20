---
kind: added
---
The `map` node on Android (#4098): ProtoViewer draws it with MapLibre Native, in a new optional module (`prototype-map-maplibre`) that CtrlProxy never links, over a plain offline style with no tile source or key bundled and no network request made. The camera, `fit` of markers or route, polylines, marker titles, icons and assets, and a marker tap that runs `onMarkerTap` with `markerId` in every emit it runs, match iOS; a simulated `map.markerTap` fills `markerId` through the same stamp. ProtoViewer advertises `prototype_platform_map_v1` and `prototype_platform_map_maplibre_v1`; a host that does not register the module still refuses a spec with a `map` node as before. `onCameraIdle` and `showUserLocation` are not drawn yet.
