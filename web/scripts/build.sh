#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

rm -rf dist
mkdir -p dist dist/lesson
cp -R \
  index.html lesson.html practice.html reference.html styles.css runner.worker.js \
  src pkg vendor content _headers \
  dist/

# One page per lesson. The lesson shell reads its id from location.pathname, so
# copying it to /lesson/<id>.html is enough for a static host that maps
# /lesson/<id> to that file (Cloudflare Pages does).
for file in content/lessons/*.json; do
  cp lesson.html "dist/lesson/$(basename "$file" .json).html"
done

echo "built dist/ with $(find dist/lesson -name '*.html' | wc -l | tr -d ' ') lesson pages"
