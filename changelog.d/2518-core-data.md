---
kind: added
---
`db_query` with `core_data: true` reads an iOS app's Core Data or SwiftData store by its entities' and attributes' own names (`SELECT title FROM BookEntry`), with dates and UUIDs as text, and `db_tables` says which entity each table holds and which attribute each column is.
