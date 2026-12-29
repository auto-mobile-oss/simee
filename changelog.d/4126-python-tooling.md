---
kind: fixed
---
The Python client passes `mypy --strict`: five generated methods that take `params` (`plan_run`, `db_query` and others) declared the name twice (#4126). ruff and mypy, pinned in its `uv.lock`, check it in CI (`scripts/python-client.sh`).
