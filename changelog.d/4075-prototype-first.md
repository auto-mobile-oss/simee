---
kind: added
---
Prototypes: a derived value can read one field of the first matching row, `reduce: {op: "first", field: "title"}` on a `collection`. With a `where` on the selected id, a detail screen reads its row from the same data as the list: text, formats, conditions, and lists inside the row as a repeat's source (#4075).
