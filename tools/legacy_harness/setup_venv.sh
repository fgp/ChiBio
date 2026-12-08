#!/bin/sh
# Create tools/legacy_harness/.venv with the packages app.py needs at import time.
# Works on Debian/Ubuntu without python3-venv's ensurepip: the venv is created
# without pip and populated with the system pip's --python option (pip >= 22.3).
set -eu
cd "$(dirname "$0")"
rm -rf .venv
python3 -m venv --without-pip .venv 2>/dev/null || python3 -m venv .venv
if .venv/bin/python -m pip --version >/dev/null 2>&1; then
    .venv/bin/python -m pip install -q flask numpy simplejson
else
    python3 -m pip --python .venv/bin/python install -q flask numpy simplejson
fi
.venv/bin/python -c "import flask, numpy, simplejson; print('legacy harness venv ready')"
