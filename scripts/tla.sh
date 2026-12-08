#!/bin/sh
# Model-checks every TLA+ spec in specs/ with TLC. Each `specs/<Name>.cfg`
# checks `specs/<Name>.tla`. Pass spec names to check only those, for
# example `sh scripts/tla.sh ExecutionLease`.
set -eu

version="v1.7.4"
sha256="936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"
root="$(cd "$(dirname "$0")/.." && pwd)"
jar="$root/target/tla/tla2tools-$version.jar"

if [ ! -f "$jar" ]; then
  mkdir -p "$(dirname "$jar")"
  part="$(mktemp "$jar.XXXXXXXX")"
  trap 'rm -f "$part"' EXIT
  trap 'exit 1' HUP INT TERM
  curl -sSfL -o "$part" \
    "https://github.com/tlaplus/tlaplus/releases/download/$version/tla2tools.jar"
  if command -v sha256sum >/dev/null 2>&1; then
    actual="$(sha256sum < "$part")"
  else
    actual="$(shasum -a 256 < "$part")"
  fi
  if [ "${actual%% *}" != "$sha256" ]; then
    echo "TLC download checksum does not match" >&2
    exit 1
  fi
  mv "$part" "$jar"
  trap - EXIT HUP INT TERM
fi

if [ "$#" -eq 0 ]; then
  for config in "$root"/specs/*.cfg; do
    [ -f "$config" ] || continue
    spec="${config##*/}"
    set -- "$@" "${spec%.cfg}"
  done
fi

states="$root/target/tla/states"
for spec in "$@"; do
  echo "== $spec"
  (cd "$root/specs" && java -XX:+UseParallelGC -cp "$jar" tlc2.TLC \
    -workers auto -deadlock -cleanup -metadir "$states/$spec" \
    -config "$spec.cfg" "$spec.tla")
done
