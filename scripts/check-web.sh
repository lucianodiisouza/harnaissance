#!/bin/sh
# Type-checks the web app, installing its dependencies first in a fresh worktree.
set -e
cd "$(dirname "$0")/../web"
if [ ! -d node_modules ]; then
  npm ci --no-audit --no-fund
fi
npx tsc -b
