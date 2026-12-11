---
kind: added
---
`device_lease` (#2461): an owner leases a device for a time, and other owners' mutating calls on it are refused with `device_owned_by_other` while reads still work; requests to one device are serialized.
