#!/usr/bin/env bash
# Re-dump packages/client/graphql/schema.graphql from a Python environment
# with dagster-graphql installed (use the version your deployments run):
#
#   scripts/refresh-schema.sh /path/to/venv/bin/python
#   DAGSTER_PYTHON=/path/to/venv/bin/python scripts/refresh-schema.sh
#
# Then update SCHEMA_VERSION in packages/client/src/lib.rs and run the client
# tests.
set -euo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
python="${1:-${DAGSTER_PYTHON:-python3}}"
if ! "$python" -I -c 'import dagster_graphql' 2>/dev/null; then
  echo "$python cannot import dagster_graphql; pass a venv's python or set DAGSTER_PYTHON" >&2
  exit 1
fi
"$python" -I -c 'from dagster_graphql.schema import create_schema; print(str(create_schema()))' \
  > "$repo_root/packages/client/graphql/schema.graphql"
"$python" -I -c 'import dagster; print("dagster", dagster.__version__)'
echo "wrote packages/client/graphql/schema.graphql"
