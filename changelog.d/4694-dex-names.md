---
kind: fixed
---
`host_test` on host ART (#4694) runs tests whose names a dex can't hold, such as Kotlin's `` `a, b` `` or `` `it's` ``. D8 refused each such class, so `backend: auto` ran the whole module in stock, and `test-dex.py` lost a D8 pass to every one. The names are now changed in the class files before D8 sees them and turned back in the results, and `filter` takes the source's name.
