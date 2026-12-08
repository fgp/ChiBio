"""Compact, deterministic, diff-friendly JSON writer.

Containers whose one-line form fits in ``width`` characters are written on
one line; larger ones are expanded one element per line.  So a trace becomes
one record per line.
"""
import json

WIDTH = 120


def dumps(obj, indent=0, width=WIDTH):
    flat = json.dumps(obj, separators=(", ", ": "), ensure_ascii=False)
    if len(flat) + indent <= width or not isinstance(obj, (dict, list)) or not obj:
        return flat
    pad = " " * (indent + 2)
    if isinstance(obj, dict):
        items = ["%s%s: %s" % (pad, json.dumps(k), dumps(v, indent + 2, width)) for k, v in obj.items()]
        return "{\n" + ",\n".join(items) + "\n" + " " * indent + "}"
    items = [pad + dumps(v, indent + 2, width) for v in obj]
    return "[\n" + ",\n".join(items) + "\n" + " " * indent + "]"


def write(path, obj):
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(dumps(obj))
        f.write("\n")
