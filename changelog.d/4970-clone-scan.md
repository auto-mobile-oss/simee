---
kind: changed
---
iOS `clone` finds the files that name its template several times faster: it reads them on up to 8 threads and no longer clears a 1 MiB buffer for each.
