#!/usr/bin/env python3
"""Regenerate all legacy fixtures deterministically.

    python3 tools/legacy_harness/export.py            # uses .venv if present
    python3 tools/legacy_harness/export.py --check    # fail if committed fixtures differ

Writes tests/fixtures/golden/*.json and tests/fixtures/vectors/*.json.
"""
import os
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
VENV_PY = HERE / ".venv" / "bin" / "python"

# Re-exec inside the harness venv (flask / numpy / simplejson are needed to import app.py).
if VENV_PY.exists() and Path(sys.prefix).resolve() != (HERE / ".venv").resolve():
    os.execv(str(VENV_PY), [str(VENV_PY), __file__] + sys.argv[1:])

sys.path.insert(0, str(HERE))
sys.dont_write_bytecode = True

import jsonout  # noqa: E402
import golden  # noqa: E402
import vectors  # noqa: E402
from harness import REPO  # noqa: E402

OUT = REPO / "tests" / "fixtures"


def main():
    check = "--check" in sys.argv
    outputs = {}
    for name, build in golden.BUILDERS.items():
        outputs[OUT / "golden" / (name + ".json")] = build()
    for name, build in vectors.BUILDERS.items():
        outputs[OUT / "vectors" / (name + ".json")] = build()
    bad = 0
    total = 0
    for path, document in outputs.items():
        text = jsonout.dumps(document) + "\n"
        total += len(text)
        if check:
            if not path.exists() or path.read_text(encoding="utf-8") != text:
                print("DIFFERS:", path)
                bad += 1
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8", newline="\n")
            print("wrote %-48s %8d bytes" % (path.relative_to(REPO), len(text)))
    print("total %d bytes" % total)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
