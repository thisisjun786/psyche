#!/usr/bin/env python3
"""Check Rust wire definitions and ensure FromEngine agrees with the decoder's KNOWN list."""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

RUST_FRAMES = "core/src/adapters/wire/frame.rs"

Schema = dict[str, "Schema"]

_IDENT = r"(?:r#)?[A-Za-z_][A-Za-z0-9_]*"
_CHAR_LIT_RE = re.compile(r"'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]+\}|.)|[^\\'\n])'")
_RAW_STR_RE = re.compile(r'b?r(#*)"')
_CFG_TEST_RE = re.compile(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]")
_STR_LIT_RE = re.compile(r"""^(?:"([^"]+)"|'([^']+)')$""")


class ParseError(ValueError):
    """Raised when frame definitions cannot be parsed cleanly."""


@dataclass
class SerdeAttrs:
    skip: bool = False
    flatten: bool = False
    untagged: bool = False
    rename: str | None = None
    rename_all: str | None = None
    tag: str | None = None
    try_from: str | None = None


@dataclass
class RustField:
    name: str
    ty: str
    attrs: SerdeAttrs = field(default_factory=SerdeAttrs)


@dataclass
class RustVariant:
    name: str
    kind: str  # "unit" | "tuple" | "struct"
    tuple_ty: str | None = None
    fields: list[RustField] = field(default_factory=list)
    attrs: SerdeAttrs = field(default_factory=SerdeAttrs)


@dataclass
class RustStruct:
    name: str
    fields: list[RustField]
    attrs: SerdeAttrs


@dataclass
class RustEnum:
    name: str
    variants: list[RustVariant]
    attrs: SerdeAttrs


def _to_snake_case(name: str) -> str:
    return re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "_", name).lower()


def _strip_raw_ident(name: str) -> str:
    return name[2:] if name.startswith("r#") else name


def _merge_schema(target: Schema, source: Schema) -> None:
    for name, child in source.items():
        if name not in target:
            target[name] = {}
        _merge_schema(target[name], child)


def _find_matching(text: str, start: int, open_ch: str, close_ch: str) -> int:
    depth = 0
    i = start
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == '"' or ch == "'":
            if ch == "'":
                if (m := _CHAR_LIT_RE.match(text, i)):
                    i = m.end()
                    continue
                i += 1
                continue
            quote = ch
            i += 1
            while i < n:
                if text[i] == "\\":
                    i += 2
                    continue
                if text[i] == quote:
                    i += 1
                    break
                i += 1
            continue
        if ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return i
        i += 1
    raise ParseError(f"unmatched {open_ch!r} at offset {start}")


def _split_top_level(text: str, sep: str) -> list[str]:
    parts: list[str] = []
    start = 0
    paren = brace = bracket = angle = 0
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == '"' or ch == "'":
            if ch == "'":
                if (m := _CHAR_LIT_RE.match(text, i)):
                    i = m.end()
                    continue
                i += 1
                continue
            quote = ch
            i += 1
            while i < n:
                if text[i] == "\\":
                    i += 2
                    continue
                if text[i] == quote:
                    i += 1
                    break
                i += 1
            continue
        if ch == "(":
            paren += 1
        elif ch == ")":
            paren -= 1
        elif ch == "{":
            brace += 1
        elif ch == "}":
            brace -= 1
        elif ch == "[":
            bracket += 1
        elif ch == "]":
            bracket -= 1
        elif ch == "<":
            angle += 1
        elif ch == ">":
            if i == 0 or text[i - 1] != "=":
                angle = max(0, angle - 1)
        elif ch == sep and paren == brace == bracket == angle == 0:
            parts.append(text[start:i])
            start = i + 1
        i += 1
    parts.append(text[start:])
    return parts


def _strip_comments(src: str) -> str:
    out: list[str] = []
    i = 0
    n = len(src)
    while i < n:
        ch = src[i]
        if src.startswith("//", i):
            end = src.find("\n", i)
            i = n if end == -1 else end
            continue
        if src.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth += 1
                    j += 2
                elif src.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            out.append("\n" * src[i:j].count("\n"))
            i = j
            continue
        if (m := _RAW_STR_RE.match(src, i)) and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            close = '"' + m[1]
            end = src.find(close, m.end())
            if end == -1:
                raise ParseError("unterminated raw string literal")
            out.append(src[i : end + len(close)])
            i = end + len(close)
            continue
        if ch == "'" and (m := _CHAR_LIT_RE.match(src, i)):
            out.append(m[0])
            i = m.end()
            continue
        if ch == '"':
            quote = ch
            j = i + 1
            while j < n:
                if src[j] == "\\":
                    j += 2
                    continue
                if src[j] == quote:
                    j += 1
                    break
                j += 1
            out.append(src[i:j])
            i = j
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _strip_rust_cfg_test(src: str) -> str:
    spans: list[tuple[int, int]] = []
    for m in _CFG_TEST_RE.finditer(src):
        j = m.end()
        while True:
            while j < len(src) and src[j].isspace():
                j += 1
            if not src.startswith("#[", j):
                break
            j = _find_matching(src, j + 1, "[", "]") + 1
        while j < len(src) and src[j] not in "{;":
            j += 1
        if j < len(src) and src[j] == "{":
            end = _find_matching(src, j, "{", "}") + 1
        else:
            end = j + 1
        spans.append((m.start(), end))
    if not spans:
        return src
    out: list[str] = []
    pos = 0
    for start, end in spans:
        if start < pos:
            continue
        out.append(src[pos:start])
        pos = end
    out.append(src[pos:])
    return "".join(out)


def _parse_serde_attrs(attr_bodies: list[str]) -> SerdeAttrs:
    attrs = SerdeAttrs()
    for body in attr_bodies:
        stripped = body.strip()
        if not stripped.startswith("serde(") or not stripped.endswith(")"):
            continue
        inner = stripped[len("serde(") : -1]
        for raw_item in _split_top_level(inner, ","):
            item = raw_item.strip()
            if not item:
                continue
            if item == "skip":
                attrs.skip = True
            elif item == "flatten":
                attrs.flatten = True
            elif item == "untagged":
                attrs.untagged = True
            elif "=" in item:
                key, value = (part.strip() for part in item.split("=", 1))
                m = _STR_LIT_RE.match(value)
                unquoted = (m[1] if m[1] is not None else m[2]) if m else None
                if key == "rename" and unquoted is not None:
                    attrs.rename = unquoted
                elif key == "rename_all" and unquoted is not None:
                    attrs.rename_all = unquoted
                elif key == "tag" and unquoted is not None:
                    attrs.tag = unquoted
                elif key == "try_from" and unquoted is not None:
                    attrs.try_from = unquoted
    return attrs


def _consume_attrs(text: str, pos: int) -> tuple[list[str], int]:
    bodies: list[str] = []
    i = pos
    n = len(text)
    while i < n:
        while i < n and text[i].isspace():
            i += 1
        if text.startswith("#[", i):
            close = _find_matching(text, i + 1, "[", "]")
            bodies.append(text[i + 2 : close])
            i = close + 1
            continue
        break
    return bodies, i


def _parse_rust_fields(body: str) -> list[RustField]:
    fields: list[RustField] = []
    for raw_entry in _split_top_level(body, ","):
        entry = raw_entry.strip()
        if not entry:
            continue
        attr_bodies, pos = _consume_attrs(entry, 0)
        rest = entry[pos:].strip()
        if not rest:
            continue
        m = re.match(rf"^(?:pub(?:\s*\([^)]*\))?\s+)?(?P<name>{_IDENT})\s*:\s*(?P<ty>.+)$", rest, re.DOTALL)
        if not m:
            raise ParseError(f"cannot parse Rust field {entry!r}")
        fields.append(RustField(_strip_raw_ident(m["name"]), m["ty"].strip(), _parse_serde_attrs(attr_bodies)))
    return fields


def _parse_rust_variants(body: str) -> list[RustVariant]:
    variants: list[RustVariant] = []
    for raw_entry in _split_top_level(body, ","):
        entry = raw_entry.strip()
        if not entry:
            continue
        attr_bodies, pos = _consume_attrs(entry, 0)
        attrs = _parse_serde_attrs(attr_bodies)
        rest = entry[pos:].strip()
        m = re.match(rf"^(?P<name>{_IDENT})\b", rest)
        if not m:
            raise ParseError(f"cannot parse Rust variant {entry!r}")
        name = _strip_raw_ident(m["name"])
        tail = rest[m.end() :].strip()
        if not tail:
            variants.append(RustVariant(name, "unit", attrs=attrs))
        elif tail.startswith("{"):
            end = _find_matching(tail, 0, "{", "}")
            variants.append(RustVariant(name, "struct", fields=_parse_rust_fields(tail[1:end]), attrs=attrs))
        elif tail.startswith("("):
            end = _find_matching(tail, 0, "(", ")")
            inner = tail[1:end].strip()
            tuple_parts = [p.strip() for p in _split_top_level(inner, ",") if p.strip()]
            if len(tuple_parts) != 1:
                raise ParseError(f"unsupported tuple variant {name}({inner})")
            variants.append(RustVariant(name, "tuple", tuple_ty=tuple_parts[0], attrs=attrs))
        else:
            raise ParseError(f"cannot parse Rust variant tail {entry!r}")
    return variants


def _parse_rust_items(src: str) -> tuple[dict[str, RustStruct], dict[str, RustEnum]]:
    cleaned = _strip_rust_cfg_test(_strip_comments(src))
    structs: dict[str, RustStruct] = {}
    enums: dict[str, RustEnum] = {}
    i = 0
    n = len(cleaned)
    while i < n:
        if cleaned[i].isspace():
            i += 1
            continue
        attr_bodies, pos = _consume_attrs(cleaned, i)
        if pos >= n:
            break
        m = re.match(r"(?:pub(?:\s*\([^)]*\))?\s+)?(?P<kind>struct|enum|impl|fn|mod|const|type|use)\b", cleaned[pos:])
        if not m:
            # Skip unexpected top-level token cleanly to next semicolon or closing brace.
            semi = cleaned.find(";", pos)
            brace = cleaned.find("{", pos)
            if brace != -1 and (semi == -1 or brace < semi):
                i = _find_matching(cleaned, brace, "{", "}") + 1
            elif semi != -1:
                i = semi + 1
            else:
                break
            continue
        kind = m["kind"]
        after = pos + m.end()
        if kind in ("struct", "enum"):
            nm = re.match(rf"\s+(?P<name>{_IDENT})", cleaned[after:])
            if not nm:
                raise ParseError(f"cannot read {kind} name near {cleaned[pos : pos + 40]!r}")
            name = _strip_raw_ident(nm["name"])
            scan = after + nm.end()
            while scan < n and cleaned[scan] not in "{;":
                scan += 1
            if scan < n and cleaned[scan] == "{":
                end = _find_matching(cleaned, scan, "{", "}")
                body = cleaned[scan + 1 : end]
                attrs = _parse_serde_attrs(attr_bodies)
                if kind == "struct":
                    structs[name] = RustStruct(name, _parse_rust_fields(body), attrs)
                else:
                    enums[name] = RustEnum(name, _parse_rust_variants(body), attrs)
                i = end + 1
            else:
                i = scan + 1
        else:
            semi = cleaned.find(";", after)
            brace = cleaned.find("{", after)
            if brace != -1 and (semi == -1 or brace < semi):
                i = _find_matching(cleaned, brace, "{", "}") + 1
            elif semi != -1:
                i = semi + 1
            else:
                break
    return structs, enums


def _unwrap_rust_type(ty: str) -> str:
    cur = ty.strip()
    while True:
        if cur.startswith("&"):
            cur = re.sub(r"^&(?:'[A-Za-z_]\w*\s+)?(?:mut\s+)?", "", cur).strip()
            continue
        m = re.match(r"^(?:Option|Box|Vec)\s*<(.+)>$", cur, re.DOTALL)
        if m:
            cur = m[1].strip()
            continue
        return cur.rsplit("::", 1)[-1].strip()


def _apply_rename(name: str, attrs: SerdeAttrs, parent_rename_all: str | None) -> str:
    if attrs.rename is not None:
        return attrs.rename
    if parent_rename_all == "snake_case":
        return _to_snake_case(name)
    return name


def _resolve_rust_struct(
    name: str,
    structs: dict[str, RustStruct],
    enums: dict[str, RustEnum],
    seen: frozenset[str],
) -> Schema:
    if name in seen:
        return {}
    st = structs[name]
    if st.attrs.try_from:
        target = st.attrs.try_from.rsplit("::", 1)[-1]
        if target not in structs:
            raise ParseError(f"struct {name} references missing try_from target {target!r}")
        return _resolve_rust_struct(target, structs, enums, seen | {name})
    return _resolve_rust_fields(st.fields, st.attrs.rename_all, structs, enums, seen | {name})


def _resolve_rust_enum_flattened(
    name: str,
    structs: dict[str, RustStruct],
    enums: dict[str, RustEnum],
    seen: frozenset[str],
) -> Schema:
    if name in seen:
        return {}
    en = enums[name]
    schema: Schema = {}
    if en.attrs.tag:
        schema[en.attrs.tag] = {}
    for var in en.variants:
        if var.kind == "struct":
            _merge_schema(schema, _resolve_rust_fields(var.fields, var.attrs.rename_all, structs, enums, seen | {name}))
        elif var.kind == "tuple" and var.tuple_ty:
            inner = _unwrap_rust_type(var.tuple_ty)
            if inner in structs:
                _merge_schema(schema, _resolve_rust_struct(inner, structs, enums, seen | {name}))
            elif inner in enums:
                _merge_schema(schema, _resolve_rust_enum_flattened(inner, structs, enums, seen | {name}))
            else:
                raise ParseError(f"flattened variant {name}::{var.name}({inner}) has unknown type")
    return schema


def _resolve_rust_fields(
    fields: list[RustField],
    parent_rename_all: str | None,
    structs: dict[str, RustStruct],
    enums: dict[str, RustEnum],
    seen: frozenset[str],
) -> Schema:
    schema: Schema = {}
    for fld in fields:
        if fld.attrs.skip:
            continue
        inner = _unwrap_rust_type(fld.ty)
        if fld.attrs.flatten:
            if inner in structs:
                _merge_schema(schema, _resolve_rust_struct(inner, structs, enums, seen))
            elif inner in enums:
                _merge_schema(schema, _resolve_rust_enum_flattened(inner, structs, enums, seen))
            else:
                raise ParseError(f"flattened field {fld.name}: {fld.ty} has unknown local type {inner!r}")
            continue
        wire_name = _apply_rename(fld.name, fld.attrs, parent_rename_all)
        child: Schema = _resolve_rust_struct(inner, structs, enums, seen) if inner in structs else {}
        if wire_name not in schema:
            schema[wire_name] = {}
        _merge_schema(schema[wire_name], child)
    return schema


def parse_rust_frames(src: str) -> tuple[dict[str, Schema], dict[str, Schema]]:
    structs, enums = _parse_rust_items(src)

    def extract(enum_name: str) -> dict[str, Schema]:
        if enum_name not in enums:
            raise ParseError(f"missing Rust enum {enum_name} in {RUST_FRAMES}")
        en = enums[enum_name]
        if en.attrs.tag != "type":
            raise ParseError(f"Rust enum {enum_name} must use #[serde(tag = \"type\", ...)]")
        frames: dict[str, Schema] = {}
        for var in en.variants:
            frame_name = _apply_rename(var.name, var.attrs, en.attrs.rename_all)
            if frame_name in frames:
                raise ParseError(f"duplicate Rust frame type {frame_name!r} in {enum_name}")
            if var.kind == "unit":
                frames[frame_name] = {}
            elif var.kind == "struct":
                frames[frame_name] = _resolve_rust_fields(var.fields, var.attrs.rename_all, structs, enums, frozenset())
            elif var.kind == "tuple" and var.tuple_ty:
                inner = _unwrap_rust_type(var.tuple_ty)
                if inner not in structs:
                    raise ParseError(f"Rust frame {enum_name}::{var.name}({inner}) references missing struct")
                frames[frame_name] = _resolve_rust_struct(inner, structs, enums, frozenset())
        return frames

    return extract("ToEngine"), extract("FromEngine")


def parse_known_frames(src: str) -> list[str]:
    cleaned = _strip_rust_cfg_test(_strip_comments(src))
    matches = list(re.finditer(r"\bconst\s+KNOWN\b", cleaned))
    if not matches:
        raise ParseError(f"missing const KNOWN in {RUST_FRAMES}")
    if len(matches) > 1:
        raise ParseError(f"multiple const KNOWN in {RUST_FRAMES}")
    eq = cleaned.find("=", matches[0].end())
    if eq == -1:
        raise ParseError(f"cannot read const KNOWN in {RUST_FRAMES}")
    start = cleaned.find("[", eq)
    if start == -1:
        raise ParseError(f"cannot read const KNOWN in {RUST_FRAMES}")
    end = _find_matching(cleaned, start, "[", "]")
    names: list[str] = []
    seen: set[str] = set()
    for raw_entry in _split_top_level(cleaned[start + 1 : end], ","):
        entry = raw_entry.strip()
        if not entry:
            continue
        m = _STR_LIT_RE.match(entry)
        if not m:
            raise ParseError(f"cannot read const KNOWN entry {entry!r} in {RUST_FRAMES}")
        name = m[1] if m[1] is not None else m[2]
        if name in seen:
            raise ParseError(f"duplicate frame name {name!r} in KNOWN")
        seen.add(name)
        names.append(name)
    return names


def _compare_known(from_engine: dict[str, Schema], known: list[str], errors: list[str]) -> None:
    known_names = set(known)
    for name in sorted(set(from_engine) - known_names):
        errors.append(f'engine->core: frame "{name}" exists only in FromEngine')
    for name in sorted(known_names - set(from_engine)):
        errors.append(f'engine->core: frame "{name}" exists only in KNOWN')


def check_sources(rust_src: str) -> list[str]:
    _, rust_engine = parse_rust_frames(rust_src)
    known = parse_known_frames(rust_src)
    errors: list[str] = []
    _compare_known(rust_engine, known, errors)
    return errors


def check_repo(repo: Path) -> list[str]:
    rust_path = repo / RUST_FRAMES
    if not rust_path.is_file():
        return [f"missing {RUST_FRAMES}"]
    try:
        return check_sources(rust_path.read_text(encoding="utf-8"))
    except ParseError as exc:
        return [f"failed to parse frame definitions: {exc}"]


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, default=Path(__file__).resolve().parents[2])
    args: Any = parser.parse_args(argv)
    errors = check_repo(args.repo)
    if errors:
        for err in errors:
            print(err, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
