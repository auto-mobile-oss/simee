"""Each method's output schema and an example reply, and a check of a reply against them.

For the tests of a program that uses simee: feed it `example("farm_status")` where a server would answer,
and `check` a reply you recorded or wrote. The client itself never checks a reply.
"""

import copy
import functools
import importlib.resources
import json
from collections.abc import Mapping
from typing import Any, Optional


class SchemaMismatch(ValueError):
    """A reply that doesn't fit its method's output schema: `path` is where (`$.devices[0].id`)."""

    def __init__(self, method: str, path: str, why: str) -> None:
        super().__init__(f"`{method}`: {path} {why}")
        self.method = method
        self.path = path


@functools.lru_cache(maxsize=1)
def _file() -> dict[str, Any]:
    text = importlib.resources.files(__package__).joinpath("schemas.json").read_text(encoding="utf-8")
    file: dict[str, Any] = json.loads(text)
    return file


def _method(name: str) -> dict[str, Any]:
    found: Optional[dict[str, Any]] = _file()["methods"].get(name)
    if found is None:
        raise KeyError(f"no method `{name}` in the table this client was generated from")
    return found


def methods() -> list[str]:
    """Every method's name."""
    return list(_file()["methods"])


def output_schema(method: str) -> dict[str, Any]:
    """The JSON Schema of what `method` answers. A `{"$ref": "#/defs/<name>"}` in it is `definition(name)`."""
    schema: dict[str, Any] = copy.deepcopy(_method(method)["output_schema"])
    return schema


def definition(name: str) -> dict[str, Any]:
    """The JSON Schema of a type several methods share."""
    schema: dict[str, Any] = copy.deepcopy(_file()["defs"][name])
    return schema


def example(method: str) -> Any:
    """A made-up reply of `method` that fits its schema, a new copy each time.

    The common methods' are as a server answers. The others show every key a reply can have, where a
    real one has those that apply.
    """
    return copy.deepcopy(_method(method)["example"])


def check(method: str, reply: Any) -> None:
    """Raise `SchemaMismatch` unless `reply` fits the output schema of `method`.

    A key the schema doesn't name is fine: a newer server may add one. A string outside a closed set is
    not, and neither is `5.0` for an integer, or one past 64 bits. A method that answers null may answer
    `{"unparked": True}` where the call unparked its device first.
    """
    found = _mismatch(_method(method)["output_schema"], reply, "$")
    if found is not None:
        raise SchemaMismatch(method, *found)


def _is(kind: str, value: Any) -> bool:
    if kind == "null":
        return value is None
    if kind == "boolean":
        return isinstance(value, bool)
    if kind == "integer":
        # As the Go client decodes it: an int64.
        return isinstance(value, int) and not isinstance(value, bool) and -(2**63) <= value < 2**63
    if kind == "number":
        return isinstance(value, (int, float)) and not isinstance(value, bool)
    if kind == "string":
        return isinstance(value, str)
    return isinstance(value, list) if kind == "array" else isinstance(value, Mapping)


def _mismatch(schema: Mapping[str, Any], value: Any, at: str) -> Optional[tuple[str, str]]:
    """Where and how `value` doesn't fit, as `sim_api::mismatch` finds it."""
    if "$ref" in schema:
        return _mismatch(_file()["defs"][schema["$ref"].rsplit("/", 1)[1]], value, at)
    shown = repr(value)[:80]
    if "anyOf" in schema:
        each = []
        for alternative in schema["anyOf"]:
            found = _mismatch(alternative, value, at)
            if found is None:
                return None
            each.append(" ".join(found))
        return at, f"is none of {len(each)} shapes ({'; '.join(each)})"
    if "enum" in schema:
        # `True == 1` in Python; every choice is a string or null.
        fits = value is None or isinstance(value, str)
        return None if fits and value in schema["enum"] else (at, f"is {shown}, not one of {schema['enum']}")
    kinds = schema.get("type", [])
    kinds = [kinds] if isinstance(kinds, str) else kinds
    if kinds and not any(_is(kind, value) for kind in kinds):
        return at, f"is {shown}, not {' or '.join(kinds)}"
    if isinstance(value, Mapping):
        for key in schema.get("required", []):
            if key not in value:
                return at, f"has no `{key}`"
        named, rest = schema.get("properties", {}), schema.get("additionalProperties")
        for key, item in value.items():
            of = named.get(key, rest)
            found = _mismatch(of, item, f"{at}.{key}") if isinstance(of, Mapping) else None
            if found is not None:
                return found
    elif isinstance(value, list) and "items" in schema:
        for i, item in enumerate(value):
            found = _mismatch(schema["items"], item, f"{at}[{i}]")
            if found is not None:
                return found
    return None
